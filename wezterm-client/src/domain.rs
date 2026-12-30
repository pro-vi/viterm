use crate::client::Client;
use crate::pane::ClientPane;
use anyhow::{anyhow, bail};
use async_trait::async_trait;
use codec::{ListPanesResponse, SpawnV2, SplitPane};
use config::keyassignment::SpawnTabDomain;
use config::{SshDomain, TlsDomainClient, UnixDomain};
use mux::connui::{ConnectionUI, ConnectionUIParams};
use mux::domain::{alloc_domain_id, Domain, DomainId, DomainState, SplitSource};
use mux::pane::{Pane, PaneId};
use mux::tab::{SplitRequest, Tab, TabId};
use mux::window::WindowId;
use mux::{Mux, MuxNotification};
use portable_pty::CommandBuilder;
use promise::spawn::spawn_into_new_thread;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use wezterm_term::TerminalSize;

#[derive(Default)]
struct KnownRemoteIds {
    windows: HashSet<WindowId>,
    tabs: HashSet<TabId>,
    panes: HashSet<PaneId>,
}

/// The local windows that show tabs of a client domain, each with those
/// domains, in the order in which they first did.
static WINDOW_DOMAINS: Mutex<Vec<(WindowId, DomainId)>> = Mutex::new(Vec::new());

/// The domain that a local window takes its title, name and workspace from:
/// the first of those whose windows are shown in it. The window can also show
/// tabs of other domains, whose servers have windows of their own with other
/// titles. Applying those here would send them on to the first domain's
/// server, and a workspace would take that domain's tabs along.
fn window_owner(local_window_id: WindowId) -> Option<DomainId> {
    let domains: Vec<DomainId> = WINDOW_DOMAINS
        .lock()
        .unwrap()
        .iter()
        .filter(|(window_id, _)| *window_id == local_window_id)
        .map(|(_, domain_id)| *domain_id)
        .collect();
    let mux = Mux::get();
    domains.into_iter().find(|domain_id| {
        mux.get_domain(*domain_id).map_or(false, |domain| {
            domain
                .downcast_ref::<ClientDomain>()
                .map_or(false, |domain| {
                    domain.local_to_remote_window_id(local_window_id).is_some()
                })
        })
    })
}

pub struct ClientInner {
    pub client: Client,
    pub local_domain_id: DomainId,
    pub local_echo_threshold_ms: Option<u64>,
    pub overlay_lag_indicator: bool,
    remote_to_local_window: Mutex<HashMap<WindowId, WindowId>>,
    remote_to_local_tab: Mutex<HashMap<TabId, TabId>>,
    remote_to_local_pane: Mutex<HashMap<PaneId, PaneId>>,
    pub focused_remote_pane_id: Mutex<Option<PaneId>>,
}

impl ClientInner {
    fn remote_to_local_window(&self, remote_window_id: WindowId) -> Option<WindowId> {
        let map = self.remote_to_local_window.lock().unwrap();
        map.get(&remote_window_id).cloned()
    }

    pub(crate) fn expire_stale_mappings(&self) {
        let mux = Mux::get();

        self.remote_to_local_pane
            .lock()
            .unwrap()
            .retain(|_remote_pane_id, local_pane_id| mux.get_pane(*local_pane_id).is_some());

        self.remote_to_local_tab
            .lock()
            .unwrap()
            .retain(
                |remote_tab_id, local_tab_id| match mux.get_tab(*local_tab_id) {
                    Some(tab) => {
                        for pos in tab.iter_panes_ignoring_zoom() {
                            if pos.pane.domain_id() == self.local_domain_id {
                                return true;
                            }
                        }
                        log::trace!(
                            "expire_stale_mappings: domain: {}. will remove \
                            {remote_tab_id} -> {local_tab_id} tab mapping \
                            because tab contains no panes from this domain",
                            self.local_domain_id,
                        );
                        false
                    }
                    None => false,
                },
            );

        self.remote_to_local_window
            .lock()
            .unwrap()
            .retain(
                |_remote_window_id, local_window_id| match mux.get_window(*local_window_id) {
                    Some(w) => {
                        for tab in w.iter_tabs() {
                            for pos in tab.iter_panes_ignoring_zoom() {
                                if pos.pane.domain_id() == self.local_domain_id {
                                    return true;
                                }
                            }
                        }
                        false
                    }
                    None => false,
                },
            );
    }

    fn record_remote_to_local_window_mapping(
        &self,
        remote_window_id: WindowId,
        local_window_id: WindowId,
    ) {
        {
            let mut domains = WINDOW_DOMAINS.lock().unwrap();
            let entry = (local_window_id, self.local_domain_id);
            if !domains.contains(&entry) {
                domains.push(entry);
            }
        }
        let mut map = self.remote_to_local_window.lock().unwrap();
        map.insert(remote_window_id, local_window_id);
        log::trace!(
            "record_remote_to_local_window_mapping: {} -> {}",
            remote_window_id,
            local_window_id
        );
    }

    fn local_to_remote_tab(&self, local_tab_id: TabId) -> Option<TabId> {
        let map = self.remote_to_local_tab.lock().unwrap();
        for (remote, local) in map.iter() {
            if *local == local_tab_id {
                return Some(*remote);
            }
        }
        None
    }

    fn local_to_remote_window(&self, local_window_id: WindowId) -> Option<WindowId> {
        let map = self.remote_to_local_window.lock().unwrap();
        for (remote, local) in map.iter() {
            if *local == local_window_id {
                return Some(*remote);
            }
        }
        None
    }

    pub fn remote_to_local_pane_id(&self, remote_pane_id: PaneId) -> Option<TabId> {
        let mut pane_map = self.remote_to_local_pane.lock().unwrap();

        if let Some(id) = pane_map.get(&remote_pane_id) {
            return Some(*id);
        }

        let mux = Mux::get();

        for pane in mux.iter_panes() {
            if pane.domain_id() != self.local_domain_id {
                continue;
            }
            if let Some(pane) = pane.downcast_ref::<ClientPane>() {
                if pane.remote_pane_id() == remote_pane_id {
                    let local_pane_id = pane.pane_id();
                    pane_map.insert(remote_pane_id, local_pane_id);
                    return Some(local_pane_id);
                }
            }
        }
        None
    }
    pub fn remove_old_pane_mapping(&self, remote_pane_id: PaneId) {
        let mut pane_map = self.remote_to_local_pane.lock().unwrap();
        pane_map.remove(&remote_pane_id);
    }

    pub fn remove_old_tab_mapping(&self, remote_tab_id: TabId) {
        let mut tab_map = self.remote_to_local_tab.lock().unwrap();
        let old = tab_map.remove(&remote_tab_id);
        log::trace!("remove_old_tab_mapping: {remote_tab_id} -> {old:?}");
    }

    fn record_remote_to_local_tab_mapping(&self, remote_tab_id: TabId, local_tab_id: TabId) {
        let mut map = self.remote_to_local_tab.lock().unwrap();
        let prior = map.insert(remote_tab_id, local_tab_id);
        log::trace!(
            "record_remote_to_local_tab_mapping: {} -> {} \
             (prior={prior:?}, domain={})",
            remote_tab_id,
            local_tab_id,
            self.local_domain_id,
        );
    }

    pub fn remote_to_local_tab_id(&self, remote_tab_id: TabId) -> Option<TabId> {
        let map = self.remote_to_local_tab.lock().unwrap();
        map.get(&remote_tab_id).copied()
    }

    /// The remote ids this client has local copies of, taken before it asks
    /// the server for its pane list. An id in here that the list leaves out
    /// was removed on the server. An id the client learned of while the
    /// request was in flight, such as a tab whose spawn reply arrived first,
    /// is missing from the list only because the list is older, and is not
    /// in here.
    fn known_remote_ids(&self) -> KnownRemoteIds {
        KnownRemoteIds {
            windows: self
                .remote_to_local_window
                .lock()
                .unwrap()
                .keys()
                .copied()
                .collect(),
            tabs: self
                .remote_to_local_tab
                .lock()
                .unwrap()
                .keys()
                .copied()
                .collect(),
            panes: self
                .remote_to_local_pane
                .lock()
                .unwrap()
                .keys()
                .copied()
                .collect(),
        }
    }

    pub fn is_local(&self) -> bool {
        self.client.is_local
    }
}

#[derive(Clone, Debug)]
pub enum ClientDomainConfig {
    Unix(UnixDomain),
    Tls(TlsDomainClient),
    Ssh(SshDomain),
}

impl ClientDomainConfig {
    pub fn name(&self) -> &str {
        match self {
            ClientDomainConfig::Unix(unix) => &unix.name,
            ClientDomainConfig::Tls(tls) => &tls.name,
            ClientDomainConfig::Ssh(ssh) => &ssh.name,
        }
    }

    pub fn local_echo_threshold_ms(&self) -> Option<u64> {
        match self {
            ClientDomainConfig::Unix(unix) => unix.local_echo_threshold_ms,
            ClientDomainConfig::Tls(tls) => tls.local_echo_threshold_ms,
            ClientDomainConfig::Ssh(ssh) => ssh.local_echo_threshold_ms,
        }
    }

    pub fn overlay_lag_indicator(&self) -> bool {
        match self {
            ClientDomainConfig::Unix(unix) => unix.overlay_lag_indicator,
            ClientDomainConfig::Tls(tls) => tls.overlay_lag_indicator,
            ClientDomainConfig::Ssh(ssh) => ssh.overlay_lag_indicator,
        }
    }

    pub fn label(&self) -> String {
        match self {
            ClientDomainConfig::Unix(unix) => format!("unix mux {}", unix.socket_path().display()),
            ClientDomainConfig::Tls(tls) => format!("TLS mux {}", tls.remote_address),
            ClientDomainConfig::Ssh(ssh) => {
                if let Some(user) = &ssh.username {
                    format!("SSH mux {}@{}", user, ssh.remote_address)
                } else {
                    format!("SSH mux {}", ssh.remote_address)
                }
            }
        }
    }

    pub fn connect_automatically(&self) -> bool {
        match self {
            ClientDomainConfig::Unix(unix) => unix.connect_automatically,
            ClientDomainConfig::Tls(tls) => tls.connect_automatically,
            ClientDomainConfig::Ssh(ssh) => ssh.connect_automatically,
        }
    }
}

impl ClientInner {
    pub fn new(
        local_domain_id: DomainId,
        client: Client,
        local_echo_threshold_ms: Option<u64>,
        overlay_lag_indicator: bool,
    ) -> Self {
        Self {
            client,
            local_domain_id,
            local_echo_threshold_ms,
            overlay_lag_indicator,
            remote_to_local_window: Mutex::new(HashMap::new()),
            remote_to_local_tab: Mutex::new(HashMap::new()),
            remote_to_local_pane: Mutex::new(HashMap::new()),
            focused_remote_pane_id: Mutex::new(None),
        }
    }
}

pub struct ClientDomain {
    config: ClientDomainConfig,
    label: String,
    inner: Mutex<Option<Arc<ClientInner>>>,
    local_domain_id: DomainId,
}

async fn update_remote_workspace(
    local_domain_id: DomainId,
    pdu: codec::SetWindowWorkspace,
) -> anyhow::Result<()> {
    let inner = ClientDomain::get_client_inner_for_domain(local_domain_id)?;
    inner.client.set_window_workspace(pdu).await?;
    Ok(())
}

fn mux_notify_client_domain(local_domain_id: DomainId, notif: MuxNotification) -> bool {
    let mux = Mux::get();
    let domain = match mux.get_domain(local_domain_id) {
        Some(domain) => domain,
        None => return false,
    };
    let client_domain = match domain.downcast_ref::<ClientDomain>() {
        Some(c) => c,
        None => return false,
    };

    match notif {
        MuxNotification::ActiveWorkspaceChanged(_client_id) => {
            // TODO: advice remote host of interesting workspaces
        }
        MuxNotification::WorkspaceRenamed {
            old_workspace,
            new_workspace,
        } => {
            if let Some(inner) = client_domain.inner() {
                let owns_a_window = mux
                    .iter_windows_in_workspace(&old_workspace)
                    .into_iter()
                    .any(|window_id| window_owner(window_id) == Some(local_domain_id));
                if owns_a_window {
                    promise::spawn::spawn(async move {
                        inner
                            .client
                            .rename_workspace(codec::RenameWorkspace {
                                old_workspace,
                                new_workspace,
                            })
                            .await
                    })
                    .detach();
                }
            }
        }
        MuxNotification::WindowWorkspaceChanged(window_id) => {
            // Mux::get_window() may trigger a borrow error if called
            // immediately; defer the bulk of this work.
            // <https://github.com/wezterm/wezterm/issues/2638>
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::get();
                let domain = match mux.get_domain(local_domain_id) {
                    Some(domain) => domain,
                    None => return,
                };
                let domain = match domain.downcast_ref::<ClientDomain>() {
                    Some(domain) => domain,
                    None => return,
                };
                if domain.window_has_another_owner(window_id) {
                    return;
                }
                if let Some(remote_window_id) = domain.local_to_remote_window_id(window_id) {
                    if let Some(workspace) = mux
                        .get_window(window_id)
                        .map(|w| w.get_workspace().to_string())
                    {
                        promise::spawn::spawn_into_main_thread(async move {
                            let request = codec::SetWindowWorkspace {
                                window_id: remote_window_id,
                                workspace,
                            };
                            let _ = update_remote_workspace(local_domain_id, request).await;
                        })
                        .detach();
                    }
                } else {
                    log::debug!(
                        "local window id {window_id} has no known remote window \
                        id while reconciling a local WindowWorkspaceChanged event"
                    );
                }
            })
            .detach();
        }
        MuxNotification::WindowNameChanged { window_id, .. }
        | MuxNotification::WindowTitleChanged { window_id, .. }
            if client_domain.window_has_another_owner(window_id) => {}
        MuxNotification::TabTitleChanged { tab_id, title } => {
            if let Some(remote_tab_id) = client_domain.local_to_remote_tab_id(tab_id) {
                if let Some(inner) = client_domain.inner() {
                    promise::spawn::spawn(async move {
                        inner
                            .client
                            .set_tab_title(codec::TabTitleChanged {
                                tab_id: remote_tab_id,
                                title,
                            })
                            .await
                    })
                    .detach();
                }
            }
        }
        MuxNotification::WindowNameChanged { window_id, name } => {
            if let Some(remote_window_id) = client_domain.local_to_remote_window_id(window_id) {
                if let Some(inner) = client_domain.inner() {
                    promise::spawn::spawn(async move {
                        if let Err(err) = inner
                            .client
                            .set_window_name(codec::SetWindowName {
                                window_id: remote_window_id,
                                name,
                            })
                            .await
                        {
                            log::error!("naming remote window {remote_window_id}: {err:#}");
                        }
                    })
                    .detach();
                }
            }
        }
        MuxNotification::WindowTitleChanged {
            window_id,
            title: _,
        } => {
            if let Some(remote_window_id) = client_domain.local_to_remote_window_id(window_id) {
                if let Some(inner) = client_domain.inner() {
                    promise::spawn::spawn_into_main_thread(async move {
                        // De-bounce the title propagation.
                        // There is a bit of a race condition with these async
                        // updates that can trigger a cycle of WindowTitleChanged
                        // PDUs being exchanged between client and server if the
                        // title is changed twice in quick succession.
                        // To avoid that, here on the client, we wait a second
                        // and then report the now-current name of the window, rather
                        // than propagating the title encoded in the MuxNotification.
                        smol::Timer::after(std::time::Duration::from_secs(1)).await;
                        if let Some(mux) = Mux::try_get() {
                            let title = mux
                                .get_window(window_id)
                                .map(|win| win.get_title().to_string());
                            if let Some(title) = title {
                                inner
                                    .client
                                    .set_window_title(codec::WindowTitleChanged {
                                        window_id: remote_window_id,
                                        title,
                                    })
                                    .await?;
                            }
                        }
                        anyhow::Result::<()>::Ok(())
                    })
                    .detach();
                }
            }
        }
        _ => {}
    }
    true
}

impl ClientDomain {
    pub fn new(config: ClientDomainConfig) -> Self {
        let local_domain_id = alloc_domain_id();
        let label = config.label();
        Mux::get().subscribe(move |notif| mux_notify_client_domain(local_domain_id, notif));
        Self {
            config,
            label,
            inner: Mutex::new(None),
            local_domain_id,
        }
    }

    fn inner(&self) -> Option<Arc<ClientInner>> {
        self.inner.lock().unwrap().as_ref().map(Arc::clone)
    }

    pub fn connect_automatically(&self) -> bool {
        self.config.connect_automatically()
    }

    pub fn perform_detach(&self) {
        log::info!("detached domain {}", self.local_domain_id);
        self.inner.lock().unwrap().take();
        let mux = Mux::get();
        mux.domain_was_detached(self.local_domain_id);
    }

    pub fn remote_to_local_pane_id(&self, remote_pane_id: TabId) -> Option<TabId> {
        let inner = self.inner()?;
        inner.remote_to_local_pane_id(remote_pane_id)
    }

    pub fn remote_to_local_window_id(&self, remote_window_id: WindowId) -> Option<WindowId> {
        let inner = self.inner()?;
        inner.remote_to_local_window(remote_window_id)
    }

    pub fn local_to_remote_window_id(&self, local_window_id: WindowId) -> Option<WindowId> {
        let inner = self.inner()?;
        inner.local_to_remote_window(local_window_id)
    }

    /// Whether another domain gives a local window its title, name and
    /// workspace, so that they are neither changed for this one nor sent to it.
    pub fn window_has_another_owner(&self, local_window_id: WindowId) -> bool {
        window_owner(local_window_id).map_or(false, |owner| owner != self.local_domain_id)
    }

    pub fn local_to_remote_tab_id(&self, local_tab_id: TabId) -> Option<TabId> {
        let inner = self.inner()?;
        inner.local_to_remote_tab(local_tab_id)
    }

    pub fn get_client_inner_for_domain(domain_id: DomainId) -> anyhow::Result<Arc<ClientInner>> {
        let mux = Mux::get();
        let domain = mux
            .get_domain(domain_id)
            .ok_or_else(|| anyhow!("invalid domain id {}", domain_id))?;
        let domain = domain
            .downcast_ref::<Self>()
            .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", domain_id))?;

        if let Some(inner) = domain.inner() {
            Ok(inner)
        } else {
            bail!("domain has no assigned client");
        }
    }

    /// The reader in the mux may have decided to give up on one or
    /// more tabs at the time that a disconnect was detected, and
    /// it's also possible that another client connected and adjusted
    /// the set of tabs since we were connected, so we need to re-sync.
    pub async fn reattach(domain_id: DomainId, ui: ConnectionUI) -> anyhow::Result<()> {
        let inner = Self::get_client_inner_for_domain(domain_id)?;
        Self::sync_with_server(inner).await?;

        ui.close();
        Ok(())
    }

    pub async fn resync(&self) -> anyhow::Result<()> {
        if let Some(inner) = self.inner() {
            Self::sync_with_server(inner).await?;
        }
        Ok(())
    }

    /// Ask the server for its pane list and make the local mux match it.
    async fn sync_with_server(inner: Arc<ClientInner>) -> anyhow::Result<()> {
        let known = inner.known_remote_ids();
        let panes = inner.client.list_panes().await?;
        Self::process_pane_list(inner, panes, None, known)
    }

    pub fn process_remote_window_title_change(&self, remote_window_id: WindowId, title: String) {
        if let Some(inner) = self.inner() {
            if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                if self.window_has_another_owner(local_window_id) {
                    return;
                }
                if let Some(mut window) = Mux::get().get_window_mut(local_window_id) {
                    window.set_title(&title);
                }
            }
        }
    }

    /// The server renamed a workspace. It also reports each window that this
    /// moved, and where another domain owns a window in the workspace of that
    /// name here, those reports alone move the windows of this domain.
    pub fn process_remote_workspace_rename(&self, old_workspace: &str, new_workspace: &str) {
        let mux = Mux::get();
        let shared = mux
            .iter_windows_in_workspace(old_workspace)
            .into_iter()
            .any(|window_id| self.window_has_another_owner(window_id));
        if !shared {
            mux.rename_workspace(old_workspace, new_workspace);
        }
    }

    pub fn process_remote_tab_title_change(&self, remote_tab_id: TabId, title: String) {
        if let Some(inner) = self.inner() {
            if let Some(local_tab_id) = inner.remote_to_local_tab_id(remote_tab_id) {
                if let Some(tab) = Mux::get().get_tab(local_tab_id) {
                    tab.set_title(&title);
                }
            }
        }
    }

    fn process_pane_list(
        inner: Arc<ClientInner>,
        panes: ListPanesResponse,
        mut primary_window_id: Option<WindowId>,
        known: KnownRemoteIds,
    ) -> anyhow::Result<()> {
        let mux = Mux::get();
        log::debug!(
            "domain {}: ListPanes result {:#?}",
            inner.local_domain_id,
            panes
        );

        // The caller "marked" the remote ids it knew of before it asked for
        // `panes`; we "Sweep" any of them that `panes` does not reference at
        // the bottom, garbage collection style
        let KnownRemoteIds {
            windows: mut remote_windows_to_forget,
            tabs: mut remote_tabs_to_forget,
            panes: mut remote_panes_to_forget,
        } = known;

        for (tabroot, tab_title) in panes.tabs.into_iter().zip(panes.tab_titles.iter()) {
            let root_size = match tabroot.root_size() {
                Some(size) => size,
                None => continue,
            };

            if let Some((remote_window_id, remote_tab_id)) = tabroot.window_and_tab_ids() {
                let tab;

                remote_windows_to_forget.remove(&remote_window_id);
                remote_tabs_to_forget.remove(&remote_tab_id);

                if let Some(tab_id) = inner.remote_to_local_tab_id(remote_tab_id) {
                    match mux.get_tab(tab_id) {
                        Some(t) => tab = t,
                        None => {
                            // We likely decided that we hit EOF on the tab and
                            // removed it from the mux.  Let's add it back, but
                            // with a new id.
                            log::trace!(
                                "we had remote_to_local_tab_id mapping of \
                                 {remote_tab_id} -> {tab_id}, but the local \
                                 tab is not in the mux, make a new tab"
                            );
                            inner.remove_old_tab_mapping(remote_tab_id);
                            tab = Arc::new(Tab::new(&root_size));
                            inner.record_remote_to_local_tab_mapping(remote_tab_id, tab.tab_id());
                            mux.add_tab_no_panes(&tab);
                        }
                    };
                } else {
                    tab = Arc::new(Tab::new(&root_size));
                    mux.add_tab_no_panes(&tab);
                    inner.record_remote_to_local_tab_mapping(remote_tab_id, tab.tab_id());
                }

                tab.set_title(tab_title);

                log::debug!("domain: {} tree: {:#?}", inner.local_domain_id, tabroot);
                let mut workspace = None;
                tab.sync_with_pane_tree(root_size, tabroot, |entry| {
                    workspace.replace(entry.workspace.clone());
                    remote_panes_to_forget.remove(&entry.pane_id);
                    if let Some(pane_id) = inner.remote_to_local_pane_id(entry.pane_id) {
                        match mux.get_pane(pane_id) {
                            Some(pane) => {
                                if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                                    client_pane.set_remote_tab_id(entry.tab_id);
                                }
                                pane
                            }
                            None => {
                                // We likely decided that we hit EOF on the tab and
                                // removed it from the mux.  Let's add it back, but
                                // with a new id.
                                inner.remove_old_pane_mapping(entry.pane_id);
                                let pane: Arc<dyn Pane> = Arc::new(ClientPane::new(
                                    &inner,
                                    entry.tab_id,
                                    entry.pane_id,
                                    entry.size,
                                    &entry.title,
                                ));
                                mux.add_pane(&pane).expect("failed to add pane to mux");
                                pane
                            }
                        }
                    } else {
                        let pane: Arc<dyn Pane> = Arc::new(ClientPane::new(
                            &inner,
                            entry.tab_id,
                            entry.pane_id,
                            entry.size,
                            &entry.title,
                        ));
                        log::debug!(
                            "domain: {} attaching to remote pane {:?} -> local pane_id {}",
                            inner.local_domain_id,
                            entry,
                            pane.pane_id()
                        );
                        mux.add_pane(&pane).expect("failed to add pane to mux");
                        pane
                    }
                });

                if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                    let mut window = mux
                        .get_window_mut(local_window_id)
                        .expect("no such window!?");
                    log::debug!(
                        "domain: {} adding tab to existing local window {}",
                        inner.local_domain_id,
                        local_window_id
                    );
                    if window.get_tab_idx_for_id(tab.tab_id()).is_none() {
                        window.push_tab(&tab);
                    }
                    continue;
                }

                if let Some(local_window_id) = primary_window_id {
                    // Verify that the workspace is consistent between the local and remote
                    // windows
                    if Some(
                        mux.get_window(local_window_id)
                            .expect("primary window to be valid")
                            .get_workspace(),
                    ) == workspace.as_deref()
                    {
                        // Yes! We can use this window
                        log::debug!(
                            "adding remote window {} as tab to local window {}",
                            remote_window_id,
                            local_window_id
                        );
                        inner.record_remote_to_local_window_mapping(
                            remote_window_id,
                            local_window_id,
                        );
                        mux.add_tab_to_window(&tab, local_window_id)?;
                        primary_window_id.take();
                        continue;
                    }
                }
                log::debug!(
                    "making new local window for remote {} in workspace {:?}",
                    remote_window_id,
                    workspace
                );
                let position = None;
                let local_window_id = mux.new_empty_window(workspace.take(), position);
                inner.record_remote_to_local_window_mapping(remote_window_id, *local_window_id);
                mux.add_tab_to_window(&tab, *local_window_id)?;
            }
        }

        for (remote_window_id, window_title) in panes.window_titles {
            if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                if window_owner(local_window_id).map_or(false, |id| id != inner.local_domain_id) {
                    continue;
                }
                let mut window = mux
                    .get_window_mut(local_window_id)
                    .expect("no such window!?");
                window.set_title(&window_title);
            }
        }

        // "Sweep" away our mapping for ids that are no longer present in the
        // latest sync, and the local copy of each tab that is gone
        log::debug!(
            "after sync, remote_windows_to_forget={remote_windows_to_forget:?}, \
                    remote_tabs_to_forget={remote_tabs_to_forget:?}, \
                    remote_panes_to_forget={remote_panes_to_forget:?}"
        );
        if !remote_windows_to_forget.is_empty() {
            let mut windows = inner.remote_to_local_window.lock().unwrap();
            for w in remote_windows_to_forget {
                windows.remove(&w);
            }
        }
        let removed_tabs: Vec<TabId> = {
            let mut tabs = inner.remote_to_local_tab.lock().unwrap();
            remote_tabs_to_forget
                .iter()
                .filter_map(|t| tabs.remove(t))
                .collect()
        };
        for local_tab_id in removed_tabs {
            Self::remove_stale_tab(&inner, local_tab_id);
        }
        if !remote_panes_to_forget.is_empty() {
            let mut panes = inner.remote_to_local_pane.lock().unwrap();
            for p in remote_panes_to_forget {
                panes.remove(&p);
            }
        }

        Ok(())
    }

    /// The server no longer has the tab that `local_tab_id` mirrors: remove
    /// it from the local mux without asking the server to kill any of its
    /// panes. A pane the server moved into another tab is shown there now,
    /// and stays; a pane that no tab holds is gone on the server as well, and
    /// is removed here. A local window left with no tabs is then pruned,
    /// which is how the copy of a window the server removed goes away.
    fn remove_stale_tab(inner: &ClientInner, local_tab_id: TabId) {
        let mux = Mux::get();
        let tab = match mux.remove_tab_keep_panes(local_tab_id) {
            Some(tab) => tab,
            None => return,
        };
        log::debug!(
            "domain {}: removed local tab {local_tab_id}, which the server no longer has",
            inner.local_domain_id
        );
        for pos in tab.iter_panes_ignoring_zoom() {
            if let Some(pane) = pos.pane.downcast_ref::<ClientPane>() {
                if mux.resolve_pane_id(pane.pane_id()).is_none() {
                    pane.ignore_next_kill();
                    mux.remove_pane(pane.pane_id());
                }
            }
        }
    }

    fn finish_attach(
        domain_id: DomainId,
        client: Client,
        panes: ListPanesResponse,
        primary_window_id: Option<WindowId>,
    ) -> anyhow::Result<()> {
        let mux = Mux::get();
        let domain = mux
            .get_domain(domain_id)
            .ok_or_else(|| anyhow!("invalid domain id {}", domain_id))?;
        let domain = domain
            .downcast_ref::<Self>()
            .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", domain_id))?;
        let threshold = domain.config.local_echo_threshold_ms();
        let overlay_lag_indicator = domain.config.overlay_lag_indicator();

        let inner = Arc::new(ClientInner::new(
            domain_id,
            client,
            threshold,
            overlay_lag_indicator,
        ));
        *domain.inner.lock().unwrap() = Some(Arc::clone(&inner));

        // `inner` is new, so there is nothing yet that `panes` could leave out
        Self::process_pane_list(inner, panes, primary_window_id, KnownRemoteIds::default())?;

        Ok(())
    }
}

#[async_trait(?Send)]
impl Domain for ClientDomain {
    fn domain_id(&self) -> DomainId {
        self.local_domain_id
    }

    fn domain_name(&self) -> &str {
        self.config.name()
    }

    async fn domain_label(&self) -> String {
        self.label.to_string()
    }

    async fn spawn_pane(
        &self,
        _size: TerminalSize,
        _command: Option<CommandBuilder>,
        _command_dir: Option<String>,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        anyhow::bail!("spawn_pane not implemented for ClientDomain")
    }

    /// Forward the request to the remote; we need to translate the local ids
    /// to those that match the remote for the request, resync the changed
    /// structure, and then translate the results back to local
    async fn move_pane_to_new_tab(
        &self,
        pane_id: PaneId,
        window_id: Option<WindowId>,
        workspace_for_new_window: Option<String>,
    ) -> anyhow::Result<Option<(Arc<Tab>, WindowId)>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;

        let local_pane = Mux::get()
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {} is invalid", pane_id))?;
        let pane = local_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {} is not a ClientPane", pane_id))?;

        let remote_window_id =
            window_id.and_then(|local_window| self.local_to_remote_window_id(local_window));

        let result = inner
            .client
            .move_pane_to_new_tab(codec::MovePaneToNewTab {
                pane_id: pane.remote_pane_id,
                window_id: remote_window_id,
                workspace_for_new_window,
            })
            .await?;

        self.resync().await?;

        let local_tab_id = inner
            .remote_to_local_tab_id(result.tab_id)
            .ok_or_else(|| anyhow!("remote tab {} didn't resolve after resync", result.tab_id))?;

        let local_win_id = self
            .remote_to_local_window_id(result.window_id)
            .ok_or_else(|| {
                anyhow!(
                    "remote window {} didn't resolve after resync",
                    result.window_id
                )
            })?;

        let tab = Mux::get()
            .get_tab(local_tab_id)
            .ok_or_else(|| anyhow!("local tab {local_tab_id} is invalid"))?;

        Ok(Some((tab, local_win_id)))
    }

    async fn spawn(
        &self,
        size: TerminalSize,
        command: Option<CommandBuilder>,
        command_dir: Option<String>,
        window: WindowId,
    ) -> anyhow::Result<Arc<Tab>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;

        let workspace = Mux::get().active_workspace();

        let result = inner
            .client
            .spawn_v2(SpawnV2 {
                domain: SpawnTabDomain::DefaultDomain,
                window_id: inner.local_to_remote_window(window),
                size,
                command,
                command_dir,
                workspace,
            })
            .await?;

        inner.record_remote_to_local_window_mapping(result.window_id, window);

        let pane: Arc<dyn Pane> = Arc::new(ClientPane::new(
            &inner,
            result.tab_id,
            result.pane_id,
            size,
            "wezterm",
        ));
        let tab = Arc::new(Tab::new(&size));
        tab.assign_pane(&pane);
        inner.remove_old_tab_mapping(result.tab_id);
        inner.record_remote_to_local_tab_mapping(result.tab_id, tab.tab_id());

        let mux = Mux::get();
        mux.add_tab_and_active_pane(&tab)?;
        mux.add_tab_to_window(&tab, window)?;

        Ok(tab)
    }

    async fn split_pane(
        &self,
        source: SplitSource,
        tab_id: TabId,
        pane_id: PaneId,
        split_request: SplitRequest,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;

        let mux = Mux::get();

        let tab = mux
            .get_tab(tab_id)
            .ok_or_else(|| anyhow!("tab_id {} is invalid", tab_id))?;
        let local_pane = mux
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {} is invalid", pane_id))?;
        let pane = local_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {} is not a ClientPane", pane_id))?;

        let (command, command_dir, move_pane_id) = match source {
            SplitSource::Spawn {
                command,
                command_dir,
            } => (command, command_dir, None),
            SplitSource::MovePane(move_pane_id) => (None, None, Some(move_pane_id)),
        };

        let result = inner
            .client
            .split_pane(SplitPane {
                domain: SpawnTabDomain::CurrentPaneDomain,
                pane_id: pane.remote_pane_id,
                split_request,
                command,
                command_dir,
                move_pane_id,
            })
            .await?;

        let pane: Arc<dyn Pane> = Arc::new(ClientPane::new(
            &inner,
            result.tab_id,
            result.pane_id,
            result.size,
            "wezterm",
        ));

        let pane_index = match tab
            .iter_panes()
            .iter()
            .find(|p| p.pane.pane_id() == pane_id)
        {
            Some(p) => p.index,
            None => anyhow::bail!("invalid pane id {}", pane_id),
        };

        tab.split_and_insert(pane_index, split_request, Arc::clone(&pane))
            .ok();

        mux.add_pane(&pane)?;

        Ok(pane)
    }

    async fn attach(&self, window_id: Option<WindowId>) -> anyhow::Result<()> {
        if self.state() == DomainState::Attached {
            // Already attached
            return Ok(());
        }

        let domain_id = self.local_domain_id;
        let config = self.config.clone();

        let activity = mux::activity::Activity::new();
        let ui = ConnectionUI::with_params(ConnectionUIParams {
            window_id,
            ..Default::default()
        });
        ui.title("wezterm: Connecting...");

        ui.async_run_and_log_error({
            let ui = ui.clone();
            async move {
                let mut cloned_ui = ui.clone();
                let client = spawn_into_new_thread(move || match &config {
                    ClientDomainConfig::Unix(unix) => {
                        let initial = true;
                        let no_auto_start = false;
                        Client::new_unix_domain(
                            Some(domain_id),
                            unix,
                            initial,
                            &mut cloned_ui,
                            no_auto_start,
                        )
                    }
                    ClientDomainConfig::Tls(tls) => Client::new_tls(domain_id, tls, &mut cloned_ui),
                    ClientDomainConfig::Ssh(ssh) => Client::new_ssh(domain_id, ssh, &mut cloned_ui),
                })
                .await?;

                ui.output_str("Checking server version\n");
                client.verify_version_compat(&ui).await?;

                ui.output_str("Version check OK!  Requesting pane list...\n");
                let panes = client.list_panes().await?;
                ui.output_str(&format!(
                    "Server has {} tabs.  Attaching to local UI...\n",
                    panes.tabs.len()
                ));
                ClientDomain::finish_attach(domain_id, client, panes, window_id)
            }
        })
        .await
        .map_err(|e| {
            ui.output_str(&format!("Error during attach: {:#}\n", e));
            e
        })?;

        ui.output_str("Attached!\n");
        drop(activity);
        ui.close();
        Ok(())
    }

    fn detachable(&self) -> bool {
        true
    }

    fn detach(&self) -> anyhow::Result<()> {
        self.perform_detach();
        Ok(())
    }

    fn state(&self) -> DomainState {
        if self.inner.lock().unwrap().is_some() {
            DomainState::Attached
        } else {
            DomainState::Detached
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::client::SentRequests;
    use codec::Pdu;
    use mux::renderable::StableCursorPosition;
    use mux::tab::{PaneEntry, PaneNode, SplitDirection, SplitDirectionAndSize};
    use promise::spawn::SimpleExecutor;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::MutexGuard;

    /// The mux and the executor are process globals, so these tests take
    /// turns.
    static SERIAL: Mutex<()> = Mutex::new(());

    const WINDOW: WindowId = 100;

    /// `_serial` is last so that the next test starts only once this one's
    /// leftover tasks are dropped.
    struct Fixture {
        mux: Arc<Mux>,
        inner: Arc<ClientInner>,
        sent: SentRequests,
        executor: SimpleExecutor,
        _serial: MutexGuard<'static, ()>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            Mux::shutdown();
            // The tasks still queued, and those that dropping the mux and the
            // client wakes, belong to this thread and must be dropped here,
            // not by the next test when it installs its own scheduler.
            promise::spawn::set_schedulers(Box::new(drop), Box::new(drop));
        }
    }

    impl Fixture {
        fn new() -> Self {
            let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
            config::use_test_configuration();
            let mux = Arc::new(Mux::new(None));
            Mux::set_mux(&mux);
            let executor = SimpleExecutor::new();
            let (client, sent) = Client::dummy();
            let inner = Arc::new(ClientInner::new(alloc_domain_id(), client, None, false));
            Self {
                mux,
                inner,
                sent,
                executor,
                _serial: serial,
            }
        }

        /// Apply a pane list as `sync_with_server` does.
        fn resync(&self, panes: ListPanesResponse) {
            self.resync_knowing(panes, self.inner.known_remote_ids());
        }

        fn resync_knowing(&self, panes: ListPanesResponse, known: KnownRemoteIds) {
            ClientDomain::process_pane_list(Arc::clone(&self.inner), panes, None, known).unwrap();
        }

        fn local_pane(&self, remote_pane_id: PaneId) -> PaneId {
            self.inner.remote_to_local_pane_id(remote_pane_id).unwrap()
        }

        fn local_tab(&self, remote_tab_id: TabId) -> TabId {
            self.inner.remote_to_local_tab_id(remote_tab_id).unwrap()
        }

        /// The local tabs of the local window, each as its local pane ids.
        fn window_tabs(&self) -> Vec<Vec<PaneId>> {
            let window_id = self.inner.remote_to_local_window(WINDOW).unwrap();
            let window = self.mux.get_window(window_id).unwrap();
            window
                .iter_tabs()
                .map(|tab| {
                    tab.iter_panes_ignoring_zoom()
                        .iter()
                        .map(|pos| pos.pane.pane_id())
                        .collect()
                })
                .collect()
        }

        /// The remote panes the client asked the server to kill. Each round
        /// runs the tasks queued before it; three rounds also run the tasks
        /// those queue, two levels down, as a kill deferred to the main
        /// thread is.
        fn kills_sent(&self) -> Vec<PaneId> {
            for _ in 0..3 {
                let done = Arc::new(AtomicBool::new(false));
                let flag = Arc::clone(&done);
                promise::spawn::spawn_into_main_thread(async move {
                    flag.store(true, Ordering::SeqCst);
                })
                .detach();
                while !done.load(Ordering::SeqCst) {
                    self.executor.tick().unwrap();
                }
            }
            self.sent
                .take()
                .into_iter()
                .filter_map(|pdu| match pdu {
                    Pdu::KillPane(kill) => Some(kill.pane_id),
                    _ => None,
                })
                .collect()
        }
    }

    fn leaf(tab_id: TabId, pane_id: PaneId, size: TerminalSize) -> PaneNode {
        PaneNode::Leaf(PaneEntry {
            window_id: WINDOW,
            tab_id,
            pane_id,
            title: format!("pane {pane_id}"),
            size,
            working_dir: None,
            is_active_pane: true,
            is_zoomed_pane: false,
            workspace: "default".to_string(),
            cursor_pos: StableCursorPosition::default(),
            physical_top: 0,
            top_row: 0,
            left_col: 0,
            tty_name: None,
        })
    }

    fn size(cols: usize) -> TerminalSize {
        TerminalSize {
            rows: 24,
            cols,
            ..TerminalSize::default()
        }
    }

    /// A pane list of one window holding `tabs`, each a remote tab id and the
    /// remote panes in it, side by side.
    fn pane_list(tabs: &[(TabId, &[PaneId])]) -> ListPanesResponse {
        let mut list = ListPanesResponse {
            tabs: vec![],
            tab_titles: vec![],
            window_titles: HashMap::new(),
        };
        for (tab_id, pane_ids) in tabs {
            let node = match pane_ids {
                [one] => leaf(*tab_id, *one, size(80)),
                [first, second] => PaneNode::Split {
                    left: Box::new(leaf(*tab_id, *first, size(40))),
                    right: Box::new(leaf(*tab_id, *second, size(39))),
                    node: SplitDirectionAndSize {
                        direction: SplitDirection::Horizontal,
                        first: size(40),
                        second: size(39),
                    },
                },
                _ => unimplemented!("one or two panes per tab"),
            };
            list.tabs.push(node);
            list.tab_titles.push(format!("tab {tab_id}"));
        }
        list
    }

    /// One window that shows the tabs of two servers.
    mod shared_window {
        use super::*;
        use crate::client::process_unilateral;
        use codec::{DecodedPdu, RenameWorkspace, WindowTitleChanged, WindowWorkspaceChanged};
        use std::time::{Duration, Instant};

        struct Server {
            domain: Arc<ClientDomain>,
            sent: SentRequests,
        }

        impl Server {
            /// Attach a server whose one window has the title `name`.
            fn attach(f: &Fixture, name: &str, window: Option<WindowId>) -> Self {
                let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(UnixDomain {
                    name: name.to_string(),
                    ..Default::default()
                })));
                let registered: Arc<dyn Domain> = domain.clone();
                f.mux.add_domain(&registered);
                let (client, sent) = Client::dummy();
                let mut panes = pane_list(&[(1, &[10])]);
                panes.window_titles.insert(WINDOW, name.to_string());
                let id = domain.local_domain_id;
                ClientDomain::finish_attach(id, client, panes, window).unwrap();
                Self { domain, sent }
            }

            /// Attach two servers to one window.
            fn attach_two(f: &Fixture) -> (Self, Self, WindowId) {
                let host = Self::attach(f, "host", None);
                let window_id = host.domain.remote_to_local_window_id(WINDOW).unwrap();
                let guest = Self::attach(f, "guest", Some(window_id));
                assert_eq!(
                    guest.domain.remote_to_local_window_id(WINDOW),
                    Some(window_id)
                );
                (host, guest, window_id)
            }

            fn says(&self, f: &Fixture, pdu: Pdu) {
                let id = self.domain.local_domain_id;
                process_unilateral(Some(id), DecodedPdu { serial: 0, pdu }).unwrap();
                f.kills_sent();
            }

            /// The kinds of requests about a window or a workspace that this
            /// server was sent.
            fn told(&self) -> Vec<&'static str> {
                let mut told = vec![];
                for pdu in self.sent.take() {
                    match pdu {
                        Pdu::WindowTitleChanged(_) => told.push("title"),
                        Pdu::SetWindowName(_) => told.push("name"),
                        Pdu::SetWindowWorkspace(_) => told.push("workspace"),
                        Pdu::RenameWorkspace(_) => told.push("rename"),
                        _ => {}
                    }
                }
                told.sort();
                told.dedup();
                told
            }
        }

        fn title_and_workspace(f: &Fixture, window_id: WindowId) -> (String, String) {
            let window = f.mux.get_window(window_id).unwrap();
            (
                window.get_title().to_string(),
                window.get_workspace().to_string(),
            )
        }

        #[test]
        fn a_second_server_does_not_retitle_or_move_the_window() {
            let f = Fixture::new();
            let (host, guest, window_id) = Server::attach_two(&f);
            let before = title_and_workspace(&f, window_id);
            assert_eq!(before, ("host".to_string(), "default".to_string()));

            guest.says(
                &f,
                Pdu::WindowTitleChanged(WindowTitleChanged {
                    window_id: WINDOW,
                    title: "other".to_string(),
                }),
            );
            assert_eq!(title_and_workspace(&f, window_id), before);
            guest.says(
                &f,
                Pdu::RenameWorkspace(RenameWorkspace {
                    old_workspace: "default".to_string(),
                    new_workspace: "other".to_string(),
                }),
            );
            assert_eq!(title_and_workspace(&f, window_id), before);
            guest.says(
                &f,
                Pdu::WindowWorkspaceChanged(WindowWorkspaceChanged {
                    window_id: WINDOW,
                    workspace: "other".to_string(),
                }),
            );
            assert_eq!(title_and_workspace(&f, window_id), before);
            assert_eq!(host.told(), Vec::<&str>::new());
        }

        #[test]
        fn only_the_first_server_is_told_of_the_window() {
            let f = Fixture::new();
            let (host, guest, window_id) = Server::attach_two(&f);
            {
                let mut window = f.mux.get_window_mut(window_id).unwrap();
                window.set_name("name");
                window.set_title("title");
            }
            f.mux.rename_workspace("default", "other");
            // A title is sent after a second.
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(1500) {
                f.kills_sent();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(host.told(), ["name", "rename", "title", "workspace"]);
            assert_eq!(guest.told(), Vec::<&str>::new());
        }

        #[test]
        fn the_first_server_still_retitles_and_moves_the_window() {
            let f = Fixture::new();
            let (host, _guest, window_id) = Server::attach_two(&f);
            host.says(
                &f,
                Pdu::WindowTitleChanged(WindowTitleChanged {
                    window_id: WINDOW,
                    title: "new title".to_string(),
                }),
            );
            host.says(
                &f,
                Pdu::RenameWorkspace(RenameWorkspace {
                    old_workspace: "default".to_string(),
                    new_workspace: "new".to_string(),
                }),
            );
            assert_eq!(
                title_and_workspace(&f, window_id),
                ("new title".to_string(), "new".to_string())
            );
        }

        #[test]
        fn a_window_left_to_the_second_server_is_its_own() {
            let f = Fixture::new();
            let (host, guest, window_id) = Server::attach_two(&f);
            host.domain.perform_detach();
            guest.says(
                &f,
                Pdu::WindowTitleChanged(WindowTitleChanged {
                    window_id: WINDOW,
                    title: "left over".to_string(),
                }),
            );
            assert_eq!(title_and_workspace(&f, window_id).0, "left over");
        }
    }

    /// `wezterm cli split-pane --move-pane-id` moves the only pane of one
    /// tab into another, and the server removes the emptied tab. The resync
    /// that follows must drop the local copy of that tab, which otherwise
    /// keeps showing the moved pane, and must not ask the server to kill the
    /// pane, which lives on in the other tab.
    #[test]
    fn a_tab_emptied_by_a_move_is_dropped_and_its_pane_kept() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (p10, p20) = (f.local_pane(10), f.local_pane(20));
        let t2 = f.local_tab(2);
        assert_eq!(f.window_tabs(), vec![vec![p10], vec![p20]]);

        f.resync(pane_list(&[(1, &[10, 20])]));

        assert_eq!(f.window_tabs(), vec![vec![p10, p20]]);
        assert!(f.mux.get_tab(t2).is_none());
        assert!(f.mux.get_pane(p20).is_some());
        assert_eq!(f.kills_sent(), Vec::<PaneId>::new());
    }

    /// A pane the server moved keeps its wrapper, which then names the tab
    /// the server lists it in.
    #[test]
    fn a_moved_pane_names_its_new_tab() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        f.resync(pane_list(&[(1, &[10, 20])]));
        let pane = f.mux.get_pane(f.local_pane(20)).unwrap();
        let pane = pane.downcast_ref::<ClientPane>().unwrap();
        assert_eq!(pane.remote_tab_id(), 1);
    }

    /// A tab whose panes the server no longer lists at all is dropped with
    /// them, and no kill is sent for panes that are already gone there.
    #[test]
    fn a_tab_the_server_closed_is_dropped_with_its_panes() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20, 21])]));
        let p10 = f.local_pane(10);
        let (p20, p21) = (f.local_pane(20), f.local_pane(21));

        f.resync(pane_list(&[(1, &[10])]));

        assert_eq!(f.window_tabs(), vec![vec![p10]]);
        assert!(f.mux.get_pane(p20).is_none());
        assert!(f.mux.get_pane(p21).is_none());
        assert_eq!(f.kills_sent(), Vec::<PaneId>::new());
    }

    /// A list requested before the client learned of a tab (a spawn whose
    /// reply arrived before the list) does not show that tab, and must not
    /// remove it.
    #[test]
    fn a_tab_learned_after_the_request_is_kept() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10])]));
        let known_before_request = f.inner.known_remote_ids();
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (p10, p20) = (f.local_pane(10), f.local_pane(20));
        let t2 = f.local_tab(2);

        f.resync_knowing(pane_list(&[(1, &[10])]), known_before_request);

        assert_eq!(f.window_tabs(), vec![vec![p10], vec![p20]]);
        assert_eq!(f.inner.remote_to_local_tab_id(2), Some(t2));
        assert_eq!(f.kills_sent(), Vec::<PaneId>::new());
    }
}
