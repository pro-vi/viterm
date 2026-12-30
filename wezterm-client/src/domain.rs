use crate::client::Client;
use crate::pane::ClientPane;
use anyhow::{anyhow, bail};
use async_trait::async_trait;
use codec::{ListPanesResponse, SpawnV2, SplitPane};
use config::keyassignment::SpawnTabDomain;
use config::{SshDomain, TlsDomainClient, UnixDomain};
use mux::client::ClientId;
use mux::connui::{ConnectionUI, ConnectionUIParams};
use mux::domain::{alloc_domain_id, Domain, DomainId, DomainState, SplitSource};
use mux::pane::{Pane, PaneId};
use mux::tab::{SplitRequest, Tab, TabId};
use mux::window::WindowId;
use mux::{Mux, MuxNotification};
use portable_pty::CommandBuilder;
use promise::spawn::spawn_into_new_thread;
use smol::channel::{bounded, Receiver, Sender};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use wezterm_term::TerminalSize;

/// Set while a pane list from the server is being applied. A Resize sent in
/// that window carries a size the server just reported, so it is counted
/// separately from the sizes the GUI's own layout produces.
static APPLYING_PANE_LIST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

struct ApplyingPaneList;

impl ApplyingPaneList {
    fn begin() -> Self {
        APPLYING_PANE_LIST.store(true, std::sync::atomic::Ordering::Relaxed);
        Self
    }
}

impl Drop for ApplyingPaneList {
    fn drop(&mut self) {
        APPLYING_PANE_LIST.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn is_applying_pane_list() -> bool {
    APPLYING_PANE_LIST.load(std::sync::atomic::Ordering::Relaxed)
}

/// What a client knew before it asked the server for its pane list: the
/// remote ids it had copies of, and how many tab moves it had queued.
#[derive(Default)]
struct KnownRemoteIds {
    windows: HashSet<WindowId>,
    tabs: HashSet<TabId>,
    panes: HashSet<PaneId>,
    tab_moves_queued: u64,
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
    // All panes relaying raw commands on this connection share one
    // allowance, independent of keyboard and mouse admission.
    pub(crate) relay_bytes: Arc<std::sync::atomic::AtomicUsize>,
    pub local_domain_id: DomainId,
    pub local_echo_threshold_ms: Option<u64>,
    pub overlay_lag_indicator: bool,
    remote_to_local_window: Mutex<HashMap<WindowId, WindowId>>,
    remote_to_local_tab: Mutex<HashMap<TabId, TabId>>,
    remote_to_local_pane: Mutex<HashMap<PaneId, PaneId>>,
    tab_order_support: Mutex<TabOrderSupport>,
    /// The tab moves made in this client's windows, and those whose
    /// requests are queued for the server. A pane list shows the server's
    /// order only when every move made has been queued and none was queued
    /// after the list was asked for: the server answers one client's
    /// requests in order, so that list reflects every move. A move that
    /// sends nothing stops counting as made, since no list can predate it.
    tab_moves: Mutex<TabMoves>,
    /// Set when a pane list's tab order was not shown because of a move
    /// made here; the order is read again once every move is queued.
    tab_order_skipped: Mutex<bool>,
    pub focused_remote_pane_id: Mutex<Option<PaneId>>,
    pub(crate) password_input: parking_lot::Mutex<crate::pane::password::PasswordInput>,
    pub(crate) images:
        Mutex<lru::LruCache<([u8; 32], Option<u32>), Arc<termwiz::image::ImageData>>>,
}

#[derive(Clone, Copy, Debug, Default)]
struct TabMoves {
    made: u64,
    queued: u64,
}

/// Whether the server takes `SetWindowTabOrder`, which a client learns once
/// per connection by sending it an empty order, or from a move it refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabOrderSupport {
    Unknown,
    Yes,
    No,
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

    /// The remote windows mapped to a local window. Usually one; two spawns
    /// into a window that has no remote window yet each get one.
    fn remote_windows_of(&self, local_window_id: WindowId) -> Vec<WindowId> {
        self.remote_to_local_window
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, local)| **local == local_window_id)
            .map(|(remote, _)| *remote)
            .collect()
    }

    /// The order of a local window's tabs, in remote ids, as one request for
    /// each of `remote_windows`, since each server window orders only its
    /// own tabs; none when the local window is gone.
    fn tab_order_requests(
        &self,
        local_window_id: WindowId,
        remote_windows: &[WindowId],
    ) -> Vec<codec::SetWindowTabOrder> {
        let mux = Mux::get();
        let tab_ids: Vec<TabId> = match mux.get_window(local_window_id) {
            Some(window) => window
                .iter_tabs()
                .filter_map(|tab| self.local_to_remote_tab(tab.tab_id()))
                .collect(),
            None => return vec![],
        };
        remote_windows
            .iter()
            .map(|window_id| codec::SetWindowTabOrder {
                window_id: *window_id,
                tab_ids: tab_ids.clone(),
            })
            .collect()
    }

    fn tab_order_support(&self) -> TabOrderSupport {
        *self.tab_order_support.lock().unwrap()
    }

    fn set_tab_order_support(&self, support: TabOrderSupport) {
        *self.tab_order_support.lock().unwrap() = support;
    }

    /// Learn whether the server takes tab orders, unless that is known, with
    /// an empty order for a remote window this client already maps: that
    /// moves nothing on a server that takes the request. Any answer settles
    /// it (see `note_tab_order_refusal`); only a request that got no answer
    /// leaves it to the next sync.
    async fn learn_tab_order_support(&self) {
        if self.tab_order_support() != TabOrderSupport::Unknown {
            return;
        }
        let window_id = match self.remote_to_local_window.lock().unwrap().keys().next() {
            Some(window_id) => *window_id,
            None => return,
        };
        let answer = self
            .client
            .set_window_tab_order(codec::SetWindowTabOrder {
                window_id,
                tab_ids: vec![],
            })
            .await;
        match answer {
            Ok(_) => self.set_tab_order_support(TabOrderSupport::Yes),
            Err(err) => self.note_tab_order_refusal(&err),
        }
    }

    /// A server that predates `SetWindowTabOrder` cannot decode it and
    /// answers that the PDU is invalid; it is not sent another, and the log
    /// says so once. Any other error the server answers, such as that the
    /// window is gone, shows that it decoded the request, so it takes tab
    /// orders.
    fn note_tab_order_refusal(&self, err: &anyhow::Error) {
        let error = format!("{err:#}");
        if error.contains("invalid PDU") {
            if self.tab_order_support() != TabOrderSupport::No {
                log::info!("the mux server predates tab orders; tab moves here stay local");
            }
            self.set_tab_order_support(TabOrderSupport::No);
        } else if error.contains("unexpected response") {
            // `rpc!` reports every error response as an unexpected response,
            // an older server's invalid PDU included, so the invalid PDU test
            // above must stay first.
            self.set_tab_order_support(TabOrderSupport::Yes);
        } else {
            log::debug!("set_window_tab_order: {error}");
        }
    }

    fn tab_moves(&self) -> TabMoves {
        *self.tab_moves.lock().unwrap()
    }

    /// Count a tab move made here. Done when the move is made, before
    /// anything is deferred, so that a pane list asked for earlier and
    /// applied in between does not put the old order back.
    fn count_tab_move(&self) {
        self.tab_moves.lock().unwrap().made += 1;
    }

    /// Send the order of a moved local window to `remote_windows`, unless
    /// the server is known to predate the request, for a move counted with
    /// `count_tab_move`. A move with requests counts as queued in the same
    /// poll that queues every one of them, which are started together so
    /// that none waits behind an answer; a pane list asked for afterwards is
    /// behind all of them on the wire. A move with none stops counting as
    /// made.
    async fn send_tab_orders(&self, local_window_id: WindowId, remote_windows: Vec<WindowId>) {
        let requests =
            if crate::passive::is_passive() || self.tab_order_support() == TabOrderSupport::No {
                vec![]
            } else {
                self.tab_order_requests(local_window_id, &remote_windows)
            };
        {
            let mut moves = self.tab_moves.lock().unwrap();
            debug_assert!(
                moves.made > moves.queued,
                "a tab move sent without being counted"
            );
            if requests.is_empty() {
                moves.made -= 1;
            } else {
                moves.queued += 1;
            }
        }
        let answers = futures::future::join_all(
            requests
                .into_iter()
                .map(|request| self.client.set_window_tab_order(request)),
        )
        .await;
        for err in answers.into_iter().filter_map(Result::err) {
            self.note_tab_order_refusal(&err);
        }
        // A list read while moves were in flight did not show the server's
        // order; read it again once every move is queued, so the new list is
        // behind every queued request. The server's own notice of a reorder
        // does not cover this: it sends none for a move that changed nothing
        // or that it refused. The client is taken from the domain, as for
        // every other sync, so that nothing is read once it has detached.
        let moves = self.tab_moves();
        if moves.made == moves.queued
            && std::mem::take(&mut *self.tab_order_skipped.lock().unwrap())
        {
            if let Ok(inner) = ClientDomain::get_client_inner_for_domain(self.local_domain_id) {
                if let Err(err) = ClientDomain::sync_with_server(inner).await {
                    log::debug!("reading the tab order again: {err:#}");
                }
            }
        }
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

    /// The remote ids this client has local copies of, and how many tab
    /// moves it has queued, taken before it asks the server for its pane
    /// list. An id in here that the list leaves out was removed on the
    /// server. An id the client learned of while the request was in flight,
    /// such as a tab whose spawn reply arrived first, is missing from the
    /// list only because the list is older, and is not in here.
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
            tab_moves_queued: self.tab_moves().queued,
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
            relay_bytes: Default::default(),
            local_domain_id,
            local_echo_threshold_ms,
            overlay_lag_indicator,
            remote_to_local_window: Mutex::new(HashMap::new()),
            remote_to_local_tab: Mutex::new(HashMap::new()),
            remote_to_local_pane: Mutex::new(HashMap::new()),
            tab_order_support: Mutex::new(TabOrderSupport::Unknown),
            tab_moves: Mutex::new(TabMoves::default()),
            tab_order_skipped: Mutex::new(false),
            focused_remote_pane_id: Mutex::new(None),
            password_input: Default::default(),
            images: Mutex::new(lru::LruCache::new(
                std::num::NonZeroUsize::new(128).unwrap(),
            )),
        }
    }
}

pub struct ClientDomain {
    config: ClientDomainConfig,
    label: String,
    /// Set by an attach, which holds the receiver until it is over. Dropping
    /// the sender cancels it.
    attaching: Mutex<Option<Sender<()>>>,
    inner: Mutex<Option<Arc<ClientInner>>>,
    local_domain_id: DomainId,
    resync_state: Mutex<ResyncState>,
}

/// Whether a resync of this domain is running, and whether another was asked
/// for while it ran. A burst of TabResized messages from the server asks for
/// one resync per message, and each resync re-reads every tab, so requests
/// that arrive while one runs fold into a single resync after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ResyncState {
    #[default]
    Idle,
    Running,
    RunningAndQueued,
}

impl ResyncState {
    /// A resync was asked for. Returns true when the caller is to run it.
    fn request(&mut self) -> bool {
        match self {
            Self::Idle => {
                *self = Self::Running;
                true
            }
            Self::Running | Self::RunningAndQueued => {
                *self = Self::RunningAndQueued;
                false
            }
        }
    }

    /// The running resync finished, with or without an error. Returns true
    /// when a request arrived meanwhile and the caller is to run once more.
    fn finish(&mut self) -> bool {
        match self {
            Self::RunningAndQueued => {
                *self = Self::Running;
                true
            }
            Self::Running | Self::Idle => {
                *self = Self::Idle;
                false
            }
        }
    }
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
    if crate::passive::is_passive() {
        return true;
    }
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
        MuxNotification::WindowTabOrderChanged(window_id) => {
            if let Some(inner) = client_domain.inner() {
                let remote_windows = inner.remote_windows_of(window_id);
                if !remote_windows.is_empty() {
                    inner.count_tab_move();
                    // Deferred, since sending awaits the server's answers and
                    // a mux subscriber returns at once
                    promise::spawn::spawn_into_main_thread(async move {
                        inner.send_tab_orders(window_id, remote_windows).await;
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
            attaching: Mutex::new(None),
            inner: Mutex::new(None),
            local_domain_id,
            resync_state: Mutex::new(ResyncState::Idle),
        }
    }

    /// Resyncs unless a resync is already running, in which case the request
    /// is folded into one more resync after the running one ends.
    pub async fn resync_coalesced(&self) -> anyhow::Result<()> {
        if !self.resync_state.lock().unwrap().request() {
            return Ok(());
        }
        loop {
            let result = self.resync().await;
            if !self.resync_state.lock().unwrap().finish() {
                return result;
            }
            if let Err(err) = result {
                log::error!("resync failed, running the queued one: {err:#}");
            }
        }
    }

    fn inner(&self) -> Option<Arc<ClientInner>> {
        self.inner.lock().unwrap().as_ref().map(Arc::clone)
    }

    pub fn connect_automatically(&self) -> bool {
        self.config.connect_automatically()
    }

    /// Claim the one attach that this domain can have under way.
    fn begin_attach(&self) -> anyhow::Result<Receiver<()>> {
        let mut attaching = self.attaching.lock().unwrap();
        if attaching.as_ref().map_or(false, |tx| !tx.is_closed()) {
            bail!("domain {} is already being attached", self.config.name());
        }
        let (cancel, cancelled) = bounded(1);
        attaching.replace(cancel);
        Ok(cancelled)
    }

    /// The connection of a client has ended. The domain may have been
    /// detached since, and attached again with another client, which stays.
    pub(crate) fn client_ended(&self, client_id: &ClientId) {
        if self
            .inner()
            .map_or(false, |inner| inner.client.client_id == *client_id)
        {
            self.perform_detach();
        }
    }

    pub fn perform_detach(&self) {
        log::info!("detached domain {}", self.local_domain_id);
        self.inner.lock().unwrap().take();
        let mux = Mux::get();
        mux.domain_was_detached(self.local_domain_id);
    }

    /// The id by which this domain's server knows a local pane. Every server
    /// numbers its own panes, so the id of a pane of another domain names an
    /// unrelated pane here.
    fn remote_pane_id(&self, pane_id: PaneId) -> anyhow::Result<PaneId> {
        let pane = Mux::get()
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {pane_id} is invalid"))?;
        let client_pane = pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {pane_id} is not a ClientPane"))?;
        if pane.domain_id() != self.local_domain_id {
            bail!(
                "the panes are on different servers: pane {pane_id} is not in domain {}",
                self.config.name()
            );
        }
        Ok(client_pane.remote_pane_id)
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

    /// Leave passive attach mode and explicitly reconcile every active layout
    /// pane belonging to this domain against its server-observed size. Returns
    /// `true` only to the single caller that won the promotion transition.
    pub fn promote_from_passive(&self) -> bool {
        if !crate::passive::begin_promote() {
            return false;
        }
        struct PromoteGuard;
        impl Drop for PromoteGuard {
            fn drop(&mut self) {
                crate::passive::finish_promote();
            }
        }
        let _guard = PromoteGuard;
        // While passive, this client recorded which pane another one focused,
        // so as not to echo that. The server has no focus on record for this
        // one, so the next paint must announce even that same pane.
        if let Some(inner) = self.inner() {
            inner.focused_remote_pane_id.lock().unwrap().take();
        }
        let mut panes_to_reconcile = vec![];
        if let Some(mux) = Mux::try_get() {
            let domain_id = self.domain_id();
            for window_id in mux.iter_windows() {
                if let Some(window) = mux.get_window(window_id) {
                    for tab in window.iter_tabs() {
                        for pos in tab.iter_panes() {
                            if pos.pane.domain_id() == domain_id {
                                panes_to_reconcile.push(Arc::clone(&pos.pane));
                            }
                        }
                    }
                }
            }
        }
        for pane in panes_to_reconcile {
            if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                client_pane.reconcile_after_promotion();
            }
        }
        true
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
        // The server may have been replaced while the connection was down.
        inner.set_tab_order_support(TabOrderSupport::Unknown);
        Self::sync_with_server(Arc::clone(&inner)).await?;
        crate::pane::password::reconnected(&inner);

        ui.close();
        Ok(())
    }

    pub async fn resync(&self) -> anyhow::Result<()> {
        if let Some(inner) = self.inner() {
            let started = std::time::Instant::now();
            Self::sync_with_server(inner).await?;
            metrics::counter!("mux.client.resync").increment(1);
            metrics::histogram!("mux.client.resync").record(started.elapsed());
        }
        Ok(())
    }

    /// Ask the server for its pane list and make the local mux match it.
    async fn sync_with_server(inner: Arc<ClientInner>) -> anyhow::Result<()> {
        // Learned before the list is asked for, so that nothing waits
        // between the list arriving and being applied
        inner.learn_tab_order_support().await;
        let known = inner.known_remote_ids();
        let panes = inner.client.list_panes().await?;
        // A detach while the list was asked for removed the local windows
        // this client still maps, so the list is applied only while the
        // domain holds this same client.
        let attached = Self::get_client_inner_for_domain(inner.local_domain_id)
            .map_or(false, |current| Arc::ptr_eq(&current, &inner));
        if !attached {
            return Ok(());
        }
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
        let _applying = ApplyingPaneList::begin();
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
            tab_moves_queued,
        } = known;
        let mut tab_order: HashMap<WindowId, Vec<TabId>> = HashMap::new();

        for (tabroot, tab_title) in panes.tabs.into_iter().zip(panes.tab_titles.iter()) {
            let root_size = match tabroot.root_size() {
                Some(size) => size,
                None => continue,
            };

            if let Some((remote_window_id, remote_tab_id)) = tabroot.window_and_tab_ids() {
                let tab;

                remote_windows_to_forget.remove(&remote_window_id);
                remote_tabs_to_forget.remove(&remote_tab_id);
                tab_order
                    .entry(remote_window_id)
                    .or_default()
                    .push(remote_tab_id);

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
                let mut reported_sizes = vec![];
                let topology_changed = tab.sync_with_pane_tree(root_size, tabroot, |entry| {
                    workspace.replace(entry.workspace.clone());
                    remote_panes_to_forget.remove(&entry.pane_id);
                    let reported_size = entry.size;
                    let pane = if let Some(pane_id) = inner.remote_to_local_pane_id(entry.pane_id) {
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
                    };
                    reported_sizes.push((Arc::clone(&pane), reported_size));
                    // A pane draws nothing until the server pushes a change,
                    // so one that stays quiet would report no working directory
                    // for as long as it is quiet; the listing carries it.
                    if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                        client_pane.seed_working_dir(entry.working_dir.clone().map(Into::into));
                    }
                    pane
                });
                // The sizes this tab's layout gives its panes: the one
                // pane a zoomed tab shows, and every pane otherwise. A
                // pane the server holds at another size is answered with
                // that layout size; a pane behind a zoom keeps the size
                // the server reported, as the zoom resizes only the pane
                // it shows.
                let tab_size = tab.get_size();
                let layout_sizes: HashMap<PaneId, TerminalSize> = tab
                    .iter_panes()
                    .iter()
                    .map(|pos| {
                        (
                            pos.pane.pane_id(),
                            TerminalSize {
                                cols: pos.width,
                                rows: pos.height,
                                pixel_width: pos.pixel_width,
                                pixel_height: pos.pixel_height,
                                dpi: tab_size.dpi,
                            },
                        )
                    })
                    .collect();
                for (pane, reported) in reported_sizes {
                    if let Some(pane) = pane.downcast_ref::<ClientPane>() {
                        match layout_sizes.get(&pane.pane_id()) {
                            Some(size) => pane.reconcile_server_size(reported, *size),
                            None if topology_changed => pane.adopt_server_size(reported),
                            None => {}
                        }
                    }
                }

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
                    if mux.get_window(local_window_id).map_or(false, |window| {
                        Some(window.get_workspace()) == workspace.as_deref()
                    }) {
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

        // A server that takes tab orders owns them, so show its order, unless
        // a move made here is not yet queued or was queued after this list
        // was asked for, which then predates it. A server that does not, or
        // one not asked yet, keeps its own order, so a move made here stays
        // as it is. Applied without WindowTabOrderChanged, which would send
        // the order back. A skipped order is recorded, and `send_tab_orders`
        // reads it again.
        let moves = inner.tab_moves();
        if inner.tab_order_support() == TabOrderSupport::Yes {
            if moves.made == moves.queued && moves.queued == tab_moves_queued {
                for (remote_window_id, order) in tab_order {
                    if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                        let local: Vec<TabId> = order
                            .iter()
                            .filter_map(|remote_tab_id| {
                                inner.remote_to_local_tab_id(*remote_tab_id)
                            })
                            .collect();
                        if let Some(mut window) = mux.get_window_mut(local_window_id) {
                            window.set_tab_order(&local);
                        }
                    }
                }
            } else {
                *inner.tab_order_skipped.lock().unwrap() = true;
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
    /// is removed here. A window that shows the tab first activates the tab
    /// holding the focused pane, when there is one. A local window left with
    /// no tabs is then pruned, which is how the copy of a window the server
    /// removed goes away.
    fn remove_stale_tab(inner: &ClientInner, local_tab_id: TabId) {
        let mux = Mux::get();
        Self::activate_tab_of_focused_pane(inner, local_tab_id);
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

    /// When the tab a window shows is about to be removed and the focused
    /// pane is in another tab of that window, activate that tab, with the
    /// pane active in it, rather than the neighbour (or, with
    /// `switch_to_last_active_tab_when_closing_tab`, the last active tab)
    /// that the removal would pick. A tab rebuilt on the server, by moving
    /// its panes into a new tab and focusing one of them, needs this: the
    /// server's `PaneFocused` can be applied before the resync that moves
    /// the pane, so it selects the old tab, where the pane still is, and it
    /// is not sent again.
    fn activate_tab_of_focused_pane(inner: &ClientInner, local_tab_id: TabId) -> Option<()> {
        let mux = Mux::get();
        let window_id = mux.window_containing_tab(local_tab_id)?;
        if mux.get_window(window_id)?.get_active_tab()?.tab_id() != local_tab_id {
            return None;
        }
        let remote_pane_id = (*inner.focused_remote_pane_id.lock().unwrap())?;
        let pane = mux.get_pane(inner.remote_to_local_pane_id(remote_pane_id)?)?;
        let tab = {
            let mut window = mux.get_window_mut(window_id)?;
            let (idx, tab) = window.iter_tabs().cloned().enumerate().find(|(_, tab)| {
                tab.tab_id() != local_tab_id && tab.contains_pane(pane.pane_id())
            })?;
            // The tab left behind is about to be removed
            window.set_active_tab_idx_without_saving(idx);
            tab
        };
        tab.set_active_pane(&pane);
        Some(())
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
        if let Some(window_id) = primary_window_id {
            if mux.get_window(window_id).is_none() {
                bail!(
                    "window {window_id} was closed while domain {} was being attached to it",
                    domain.config.name()
                );
            }
        }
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

        let remote_pane_id = self.remote_pane_id(pane_id)?;

        let remote_window_id =
            window_id.and_then(|local_window| self.local_to_remote_window_id(local_window));

        let result = inner
            .client
            .move_pane_to_new_tab(codec::MovePaneToNewTab {
                pane_id: remote_pane_id,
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

        let remote_pane_id = self.remote_pane_id(pane_id)?;

        let (command, command_dir, remote_move_pane_id) = match source {
            SplitSource::Spawn {
                command,
                command_dir,
            } => (command, command_dir, None),
            SplitSource::MovePane(move_pane_id) => {
                (None, None, Some(self.remote_pane_id(move_pane_id)?))
            }
        };

        let result = inner
            .client
            .split_pane(SplitPane {
                domain: SpawnTabDomain::CurrentPaneDomain,
                pane_id: remote_pane_id,
                split_request,
                command,
                command_dir,
                move_pane_id: remote_move_pane_id,
            })
            .await?;

        if let Some(remote_move) = remote_move_pane_id {
            // The server already moved the pane. Reparent the existing local
            // wrapper; do not wrap it again and do not resync (resync leaves
            // the source tab holding the same ClientPane).
            let local_move_id = inner
                .remote_to_local_pane_id(remote_move)
                .ok_or_else(|| anyhow!("remote pane {remote_move} has no local mapping"))?;
            let (_domain, _window, src_tab_id) = mux
                .resolve_pane_id(local_move_id)
                .ok_or_else(|| anyhow!("pane {local_move_id} not found"))?;
            let src_tab = mux
                .get_tab(src_tab_id)
                .ok_or_else(|| anyhow!("Invalid tab id {src_tab_id}"))?;
            let moved = src_tab
                .remove_pane(local_move_id)
                .ok_or_else(|| anyhow!("pane {local_move_id} not found in its containing tab!?"))?;
            if src_tab.is_dead() {
                mux.remove_tab(src_tab.tab_id());
            }

            let tab = mux
                .get_tab(tab_id)
                .ok_or_else(|| anyhow!("tab_id {tab_id} is invalid"))?;
            let pane_index = match tab
                .iter_panes()
                .iter()
                .find(|p| p.pane.pane_id() == pane_id)
            {
                Some(p) => p.index,
                None => anyhow::bail!("invalid pane id {pane_id}"),
            };
            // split_and_insert resizes the wrapper, and that request names
            // its tab, so the tab id is set first.
            if let Some(client_pane) = moved.downcast_ref::<ClientPane>() {
                client_pane.set_remote_tab_id(result.tab_id);
            }
            tab.split_and_insert(pane_index, split_request, Arc::clone(&moved))?;
            return Ok(moved);
        }

        let tab = mux
            .get_tab(tab_id)
            .ok_or_else(|| anyhow!("tab_id {} is invalid", tab_id))?;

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
        let cancelled = self.begin_attach()?;

        let domain_id = self.local_domain_id;
        let config = self.config.clone();

        let activity = mux::activity::Activity::new();
        let ui = ConnectionUI::with_params(ConnectionUIParams {
            window_id,
            ..Default::default()
        });
        ui.title("wezterm: Connecting...");

        let attach = ui.async_run_and_log_error({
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
        });
        let cancel = async {
            cancelled.recv().await.ok();
            ui.close();
            Err(anyhow!(
                "the domain was detached while it was being attached"
            ))
        };
        smol::future::or(cancel, attach).await.map_err(|e| {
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
        self.attaching.lock().unwrap().take();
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
pub(crate) mod test {
    use super::*;
    use crate::client::SentRequests;
    use codec::{ErrorResponse, Pdu, SetWindowTabOrder, UnitResponse};
    use mux::renderable::StableCursorPosition;
    use mux::tab::{PaneEntry, PaneNode, SplitDirection, SplitDirectionAndSize};
    use promise::spawn::SimpleExecutor;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::MutexGuard;

    /// The mux and the executor are process globals, so these tests take
    /// turns.
    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    const WINDOW: WindowId = 100;
    const OTHER_WINDOW: WindowId = 101;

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

        /// A fixture whose client is the one a registered `ClientDomain`
        /// holds, as after an attach.
        fn with_domain() -> (Self, Arc<ClientDomain>) {
            let mut f = Self::new();
            let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(
                UnixDomain::default(),
            )));
            let (client, sent) = Client::dummy();
            f.inner = Arc::new(ClientInner::new(
                domain.local_domain_id,
                client,
                None,
                false,
            ));
            f.sent = sent;
            domain.inner.lock().unwrap().replace(Arc::clone(&f.inner));
            let registered: Arc<dyn Domain> = domain.clone();
            f.mux.add_domain(&registered);
            (f, domain)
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

        fn local_window(&self) -> WindowId {
            self.inner.remote_to_local_window(WINDOW).unwrap()
        }

        /// The local tabs of the local window, each as its local pane ids.
        fn window_tabs(&self) -> Vec<Vec<PaneId>> {
            let window = self.mux.get_window(self.local_window()).unwrap();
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

        /// The local tabs of the local window, in order.
        fn window_tab_ids(&self) -> Vec<TabId> {
            let window = self.mux.get_window(self.local_window()).unwrap();
            window.iter_tabs().map(|tab| tab.tab_id()).collect()
        }

        /// Reorder the local window's tabs, which moving a tab in the GUI
        /// also does.
        fn move_tabs_locally(&self, order: &[TabId]) {
            let window_id = self.local_window();
            assert!(self
                .mux
                .get_window_mut(window_id)
                .unwrap()
                .set_tab_order(order));
        }

        /// Run the queued tasks. Each round runs the tasks queued before it;
        /// three rounds also run the tasks those queue, two levels down, as
        /// a kill deferred to the main thread is.
        fn run_queued(&self) {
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
        }

        /// Run `task` with the server answering each tab order it sends, or
        /// refusing it with `refusal` as a server does, in an error response,
        /// and return the tab orders sent.
        fn tab_orders_answered(
            &self,
            refusal: Option<&str>,
            task: impl std::future::Future<Output = ()> + 'static,
        ) -> Vec<SetWindowTabOrder> {
            self.run_queued();
            self.sent.take();
            promise::spawn::spawn(task).detach();
            self.run_queued();
            let sent = self.sent.answer(|pdu| match (pdu, refusal) {
                (Pdu::SetWindowTabOrder(_), Some(refusal)) => {
                    Ok(Pdu::ErrorResponse(ErrorResponse {
                        reason: refusal.to_string(),
                    }))
                }
                _ => Ok(Pdu::UnitResponse(UnitResponse {})),
            });
            self.run_queued();
            sent.into_iter()
                .filter_map(|pdu| match pdu {
                    Pdu::SetWindowTabOrder(request) => Some(request),
                    _ => None,
                })
                .collect()
        }

        /// Send the local window's order, as a move does, with the server
        /// answering it.
        fn send_tab_orders(&self) -> Vec<SetWindowTabOrder> {
            let inner = Arc::clone(&self.inner);
            let local = self.local_window();
            self.tab_orders_answered(None, async move {
                inner.send_tab_orders(local, vec![WINDOW]).await
            })
        }

        /// The remote panes the client asked the server to kill.
        fn kills_sent(&self) -> Vec<PaneId> {
            self.run_queued();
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

    fn leaf(window_id: WindowId, tab_id: TabId, pane_id: PaneId, size: TerminalSize) -> PaneNode {
        PaneNode::Leaf(PaneEntry {
            window_id,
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
        let tabs: Vec<_> = tabs.iter().map(|(t, p)| (WINDOW, *t, *p)).collect();
        pane_list_of(&tabs)
    }

    /// A pane list of the tabs given, each in the remote window named first.
    fn pane_list_of(tabs: &[(WindowId, TabId, &[PaneId])]) -> ListPanesResponse {
        let mut list = ListPanesResponse {
            tabs: vec![],
            tab_titles: vec![],
            window_titles: HashMap::new(),
        };
        for &(w, t, pane_ids) in tabs {
            let node = match pane_ids {
                [one] => leaf(w, t, *one, size(80)),
                [first, second] => PaneNode::Split {
                    left: Box::new(leaf(w, t, *first, size(40))),
                    right: Box::new(leaf(w, t, *second, size(39))),
                    node: SplitDirectionAndSize {
                        direction: SplitDirection::Horizontal,
                        first: size(40),
                        second: size(39),
                        ratio: None,
                    },
                },
                _ => unimplemented!("one or two panes per tab"),
            };
            list.tabs.push(node);
            list.tab_titles.push(format!("tab {t}"));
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

    /// Two servers in one mux, each with a pane 10 and a pane 20.
    mod two_servers {
        use super::*;
        use futures::FutureExt;
        use mux::tab::SplitRequest;

        struct Server {
            domain: Arc<ClientDomain>,
            sent: SentRequests,
        }

        impl Server {
            fn attach(f: &Fixture, name: &str) -> Self {
                let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(UnixDomain {
                    name: name.to_string(),
                    ..Default::default()
                })));
                let registered: Arc<dyn Domain> = domain.clone();
                f.mux.add_domain(&registered);
                let (client, sent) = Client::dummy();
                ClientDomain::finish_attach(
                    domain.local_domain_id,
                    client,
                    pane_list(&[(1, &[10]), (2, &[20])]),
                    None,
                )
                .unwrap();
                Self { domain, sent }
            }

            fn pane(&self, remote_pane_id: PaneId) -> PaneId {
                self.domain.remote_to_local_pane_id(remote_pane_id).unwrap()
            }
        }

        /// How a split ends when no server answers: None when it waits for
        /// an answer.
        fn split(
            f: &Fixture,
            pane_id: PaneId,
            source: SplitSource,
            domain: SpawnTabDomain,
        ) -> Option<String> {
            f.mux
                .split_pane(pane_id, SplitRequest::default(), source, domain)
                .now_or_never()
                .map(|result| format!("{:#}", result.map(|_| ()).unwrap_err()))
        }

        #[test]
        fn a_pane_does_not_move_beside_a_pane_of_another_server() {
            let f = Fixture::new();
            let (a, b) = (Server::attach(&f, "a"), Server::attach(&f, "b"));
            let error = split(
                &f,
                a.pane(20),
                SplitSource::MovePane(b.pane(10)),
                SpawnTabDomain::CurrentPaneDomain,
            );
            assert_eq!(a.sent.take(), vec![]);
            assert_eq!(b.sent.take(), vec![]);
            let error = error.unwrap();
            assert!(error.contains("different servers"), "{}", error);
        }

        #[test]
        fn a_server_does_not_split_a_pane_of_another_server() {
            let f = Fixture::new();
            let (a, b) = (Server::attach(&f, "a"), Server::attach(&f, "b"));
            let error = split(
                &f,
                a.pane(20),
                SplitSource::Spawn {
                    command: None,
                    command_dir: None,
                },
                SpawnTabDomain::DomainId(b.domain.local_domain_id),
            );
            assert_eq!(a.sent.take(), vec![]);
            assert_eq!(b.sent.take(), vec![]);
            let error = error.unwrap();
            assert!(error.contains("different servers"), "{}", error);
        }

        #[test]
        fn a_pane_moves_beside_a_pane_of_its_own_server() {
            let f = Fixture::new();
            let (_a, b) = (Server::attach(&f, "a"), Server::attach(&f, "b"));
            let error = split(
                &f,
                b.pane(20),
                SplitSource::MovePane(b.pane(10)),
                SpawnTabDomain::CurrentPaneDomain,
            );
            assert_eq!(error, None);
            match &b.sent.take()[..] {
                [Pdu::SplitPane(split)] => {
                    assert_eq!((split.pane_id, split.move_pane_id), (20, Some(10)));
                }
                sent => panic!("{:?}", sent),
            }
        }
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

    mod attaching {
        use super::*;

        fn domain(f: &Fixture) -> Arc<ClientDomain> {
            let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(
                UnixDomain::default(),
            )));
            let registered: Arc<dyn Domain> = domain.clone();
            f.mux.add_domain(&registered);
            domain
        }

        #[test]
        fn a_window_that_closed_meanwhile_is_an_error() {
            let f = Fixture::new();
            let domain = domain(&f);
            let gone = *f.mux.new_empty_window(None, None);
            f.mux.kill_window(gone);
            let (client, _sent) = Client::dummy();
            let id = domain.local_domain_id;
            let result =
                ClientDomain::finish_attach(id, client, pane_list(&[(1, &[10])]), Some(gone));
            let error = result.unwrap_err().to_string();
            assert!(error.contains("was closed"), "{}", error);
            assert!(domain.state() == DomainState::Detached);
        }

        #[test]
        fn a_connection_that_ends_leaves_a_later_one_attached() {
            let f = Fixture::new();
            let domain = domain(&f);
            let (client, _sent) = Client::dummy();
            let (current, earlier) = (client.client_id.clone(), ClientId::new());
            let id = domain.local_domain_id;
            ClientDomain::finish_attach(id, client, pane_list(&[(1, &[10])]), None).unwrap();

            domain.client_ended(&earlier);
            assert!(domain.state() == DomainState::Attached);
            domain.client_ended(&current);
            assert!(domain.state() == DomainState::Detached);
        }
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

    /// The server keeps the split of a tab whose domain is detached, so the
    /// size that a pane takes here while its neighbor is removed is not sent.
    #[test]
    fn detaching_sends_no_sizes_for_a_split_tab() {
        let f = Fixture::new();
        let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(
            UnixDomain::default(),
        )));
        let registered: Arc<dyn Domain> = domain.clone();
        f.mux.add_domain(&registered);
        let (client, sent) = Client::dummy();
        let id = domain.local_domain_id;
        ClientDomain::finish_attach(id, client, pane_list(&[(1, &[10, 11])]), None).unwrap();
        let tab_id = domain.inner().unwrap().remote_to_local_tab_id(1).unwrap();
        let resizes = || {
            f.kills_sent();
            let pdus = sent.take();
            pdus.iter()
                .filter(|pdu| matches!(pdu, Pdu::Resize(_)))
                .count()
        };

        f.mux.get_tab(tab_id).unwrap().resize(size(100));
        assert!(resizes() > 0, "a size given while attached is sent");
        domain.perform_detach();
        assert_eq!(resizes(), 0);
        assert!(f.mux.get_tab(tab_id).is_none());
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

    #[test]
    fn requests_during_a_resync_fold_into_one_more() {
        let mut state = ResyncState::Idle;
        assert!(state.request(), "the first request runs");
        for _ in 0..40 {
            assert!(!state.request(), "requests while it runs do not");
        }
        assert_eq!(state, ResyncState::RunningAndQueued);
        assert!(state.finish(), "one more runs after it");
        assert_eq!(state, ResyncState::Running);
        assert!(!state.finish(), "and then nothing");
        assert_eq!(state, ResyncState::Idle);
    }

    #[test]
    fn a_finished_resync_with_nothing_queued_goes_idle() {
        let mut state = ResyncState::Idle;
        assert!(state.request());
        assert!(!state.finish());
        assert!(state.request(), "a later request runs again");
    }

    /// A tab moved here is sent to the server as the window's new order, in
    /// the server's ids, to each remote window mapped to the local window:
    /// two spawns into one window that has no remote window yet each get a
    /// remote window of their own.
    #[test]
    fn a_local_move_makes_a_tab_order_request_for_each_remote_window() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let local = f.local_window();
        f.inner
            .record_remote_to_local_window_mapping(OTHER_WINDOW, local);
        f.resync(pane_list_of(&[
            (WINDOW, 1, &[10]),
            (WINDOW, 2, &[20]),
            (OTHER_WINDOW, 3, &[30]),
        ]));
        let (t1, t2, t3) = (f.local_tab(1), f.local_tab(2), f.local_tab(3));
        f.move_tabs_locally(&[t3, t1, t2]);

        let remote_windows = f.inner.remote_windows_of(local);
        let mut requests = f.inner.tab_order_requests(local, &remote_windows);
        requests.sort_by_key(|request| request.window_id);
        assert_eq!(
            requests,
            vec![
                SetWindowTabOrder {
                    window_id: WINDOW,
                    tab_ids: vec![3, 1, 2],
                },
                SetWindowTabOrder {
                    window_id: OTHER_WINDOW,
                    tab_ids: vec![3, 1, 2],
                },
            ]
        );
    }

    /// The client asks once whether the server takes tab orders, with an
    /// empty order: a server that calls the PDU invalid predates them, and
    /// one that gives any other answer, an error included, takes them.
    #[test]
    fn the_server_is_asked_whether_it_takes_tab_orders() {
        let cases: [(&str, Option<&str>, TabOrderSupport); 3] = [
            ("answered", None, TabOrderSupport::Yes),
            (
                "older server",
                Some("Error: invalid PDU Invalid { ident: 63 }"),
                TabOrderSupport::No,
            ),
            (
                "window gone",
                Some("Error: window 100 is invalid"),
                TabOrderSupport::Yes,
            ),
        ];
        for (case, refusal, support) in cases {
            let f = Fixture::new();
            f.resync(pane_list(&[(1, &[10])]));
            let inner = Arc::clone(&f.inner);
            let asked =
                f.tab_orders_answered(
                    refusal,
                    async move { inner.learn_tab_order_support().await },
                );
            assert_eq!(
                asked,
                vec![SetWindowTabOrder {
                    window_id: WINDOW,
                    tab_ids: vec![],
                }],
                "{case}"
            );
            assert_eq!(f.inner.tab_order_support(), support, "{case}");
        }

        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10])]));
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        let inner = Arc::clone(&f.inner);
        let asked =
            f.tab_orders_answered(None, async move { inner.learn_tab_order_support().await });
        assert_eq!(asked, vec![]);
    }

    /// A question that gets no answer settles nothing; the next sync asks
    /// again.
    #[test]
    fn a_question_with_no_answer_is_asked_again() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10])]));
        f.run_queued();
        f.sent.take();
        let inner = Arc::clone(&f.inner);
        promise::spawn::spawn(async move { inner.learn_tab_order_support().await }).detach();
        f.run_queued();
        let asked = f
            .sent
            .answer(|_| Err(anyhow!("no answer: the connection is gone")));
        f.run_queued();
        assert!(matches!(asked[..], [Pdu::SetWindowTabOrder(_)]));
        assert_eq!(f.inner.tab_order_support(), TabOrderSupport::Unknown);
    }

    /// A move that the server refuses as an invalid PDU shows that it
    /// predates tab orders, so the next move is not sent.
    #[test]
    fn a_move_refused_as_an_invalid_pdu_stops_further_moves() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let local = f.local_window();
        let move_once = || {
            f.inner.count_tab_move();
            let inner = Arc::clone(&f.inner);
            async move { inner.send_tab_orders(local, vec![WINDOW]).await }
        };
        let refusal = Some("Error: invalid PDU Invalid { ident: 63 }");

        assert_eq!(f.tab_orders_answered(refusal, move_once()).len(), 1);
        assert_eq!(f.inner.tab_order_support(), TabOrderSupport::No);
        assert_eq!(f.tab_orders_answered(refusal, move_once()), vec![]);
    }

    /// A move that sends nothing, here because its window is gone, leaves
    /// nothing on the server for a pane list to predate, so the next list's
    /// order is shown.
    #[test]
    fn a_move_that_sends_nothing_does_not_hold_back_a_list() {
        let f = Fixture::new();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));
        let known_before_the_move = f.inner.known_remote_ids();
        f.inner.count_tab_move();
        let gone_window = f.local_window() + 1000;
        let inner = Arc::clone(&f.inner);
        let sent = f.tab_orders_answered(None, async move {
            inner.send_tab_orders(gone_window, vec![WINDOW]).await
        });
        assert_eq!(sent, vec![]);

        f.resync_knowing(pane_list(&[(2, &[20]), (1, &[10])]), known_before_the_move);
        assert_eq!(f.window_tab_ids(), vec![t2, t1]);
    }

    /// A move is counted by the handler of its notification, before the
    /// send is deferred, so a pane list asked for earlier and applied before
    /// the send runs keeps the move.
    #[test]
    fn a_move_is_counted_before_its_send_is_deferred() {
        let (f, _domain) = Fixture::with_domain();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));
        let known_before_the_move = f.inner.known_remote_ids();
        f.move_tabs_locally(&[t2, t1]);
        f.mux
            .notify(MuxNotification::WindowTabOrderChanged(f.local_window()));

        f.resync_knowing(pane_list(&[(1, &[10]), (2, &[20])]), known_before_the_move);
        assert_eq!(f.window_tab_ids(), vec![t2, t1]);
    }

    /// A server that takes tab orders owns them: a tab another client added
    /// and moved before this client's next pane list is shown in the
    /// server's place, not after the tabs this client already had.
    #[test]
    fn a_tab_added_and_moved_elsewhere_takes_the_servers_place() {
        let f = Fixture::new();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));

        f.resync(pane_list(&[(3, &[30]), (1, &[10]), (2, &[20])]));

        assert_eq!(f.window_tab_ids(), vec![f.local_tab(3), t1, t2]);
    }

    /// A move made here that another client undid before this client's next
    /// pane list is undone here too: the server's order is shown, whatever
    /// the list before it said.
    #[test]
    fn a_move_undone_on_the_server_is_undone_here() {
        let f = Fixture::new();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));
        f.move_tabs_locally(&[t2, t1]);

        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));

        assert_eq!(f.window_tab_ids(), vec![t1, t2]);
    }

    /// A pane list asked for before this client sent a move predates the
    /// move, however late it is applied, so it leaves the tabs where they
    /// are; a list asked for after the move shows the server's order.
    #[test]
    fn a_list_requested_before_a_move_keeps_the_move() {
        let f = Fixture::new();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20]), (3, &[30])]));
        let (t1, t2, t3) = (f.local_tab(1), f.local_tab(2), f.local_tab(3));
        let known_before_the_move = f.inner.known_remote_ids();
        f.move_tabs_locally(&[t2, t3, t1]);
        f.inner.count_tab_move();

        f.resync_knowing(
            pane_list(&[(2, &[20]), (1, &[10]), (3, &[30])]),
            known_before_the_move,
        );
        assert_eq!(f.window_tab_ids(), vec![t2, t3, t1]);

        f.send_tab_orders();
        f.resync(pane_list(&[(3, &[30]), (1, &[10]), (2, &[20])]));
        assert_eq!(f.window_tab_ids(), vec![t3, t1, t2]);
    }

    /// A pane list asked for after a move was made but before its request
    /// was queued is ahead of that request on the wire, so it predates the
    /// move and leaves the tabs where they are.
    #[test]
    fn a_list_requested_before_a_move_is_queued_keeps_the_move() {
        let f = Fixture::new();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));
        f.move_tabs_locally(&[t2, t1]);
        f.inner.count_tab_move();
        let known_before_the_request = f.inner.known_remote_ids();
        f.send_tab_orders();

        f.resync_knowing(
            pane_list(&[(1, &[10]), (2, &[20])]),
            known_before_the_request,
        );

        assert_eq!(f.window_tab_ids(), vec![t2, t1]);
    }

    /// A move queues its request to every remote window in one step, so
    /// that no pane list can be asked for between two of them.
    #[test]
    fn a_move_queues_a_request_for_each_remote_window_at_once() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10])]));
        let local = f.local_window();
        f.inner
            .record_remote_to_local_window_mapping(OTHER_WINDOW, local);
        f.inner.count_tab_move();
        let inner = Arc::clone(&f.inner);

        let first_batch = f.tab_orders_answered(None, async move {
            inner
                .send_tab_orders(local, vec![WINDOW, OTHER_WINDOW])
                .await
        });

        assert_eq!(first_batch.len(), 2);
    }

    /// A move made while the server is known to predate tab orders sends
    /// nothing and stops counting as made, so the server's order is shown
    /// again once a later connection learns the server takes it.
    #[test]
    fn a_move_not_sent_to_an_older_server_does_not_stop_its_order_later() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));
        f.inner.set_tab_order_support(TabOrderSupport::No);
        f.move_tabs_locally(&[t2, t1]);
        f.inner.count_tab_move();
        assert_eq!(f.send_tab_orders(), vec![]);

        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));

        assert_eq!(f.window_tab_ids(), vec![t1, t2]);
    }

    /// A list whose tab order is not shown because a move made here is in
    /// flight is followed, once that move is answered, by a fresh list,
    /// whose order is shown: here another client's move, which the skipped
    /// list carried.
    #[test]
    fn a_skipped_order_is_read_again_once_the_move_is_answered() {
        let (f, _domain) = Fixture::with_domain();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let (t1, t2) = (f.local_tab(1), f.local_tab(2));
        let known_before_the_move = f.inner.known_remote_ids();
        f.inner.count_tab_move();
        let inner = Arc::clone(&f.inner);
        let local = f.local_window();
        promise::spawn::spawn(async move { inner.send_tab_orders(local, vec![WINDOW]).await })
            .detach();
        f.run_queued();

        f.resync_knowing(pane_list(&[(2, &[20]), (1, &[10])]), known_before_the_move);
        assert_eq!(f.window_tab_ids(), vec![t1, t2]);

        f.sent.answer(|_| Ok(Pdu::UnitResponse(UnitResponse {})));
        f.run_queued();
        let read_again = f.sent.answer(|pdu| match pdu {
            Pdu::ListPanes(_) => Ok(Pdu::ListPanesResponse(pane_list(&[(2, &[20]), (1, &[10])]))),
            _ => Ok(Pdu::UnitResponse(UnitResponse {})),
        });
        f.run_queued();

        assert!(read_again
            .iter()
            .any(|pdu| matches!(pdu, Pdu::ListPanes(_))));
        assert_eq!(f.window_tab_ids(), vec![t2, t1]);
    }

    /// A domain that detaches while a move is in flight reads nothing once
    /// the move is answered: its local copies are gone, and a list applied
    /// now would bring them back.
    #[test]
    fn a_skipped_order_is_not_read_after_a_detach() {
        let (f, domain) = Fixture::with_domain();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let known_before_the_move = f.inner.known_remote_ids();
        f.inner.count_tab_move();
        let inner = Arc::clone(&f.inner);
        let local = f.local_window();
        promise::spawn::spawn(async move { inner.send_tab_orders(local, vec![WINDOW]).await })
            .detach();
        f.run_queued();
        f.resync_knowing(pane_list(&[(2, &[20]), (1, &[10])]), known_before_the_move);

        domain.perform_detach();
        f.sent.answer(|_| Ok(Pdu::UnitResponse(UnitResponse {})));
        f.run_queued();

        let after_the_detach = f.sent.answer(|_| Ok(Pdu::UnitResponse(UnitResponse {})));
        assert!(!after_the_detach
            .iter()
            .any(|pdu| matches!(pdu, Pdu::ListPanes(_))));
    }

    /// A domain that detaches while a pane list is unanswered applies
    /// nothing when the list arrives: detach removed the local windows its
    /// client still maps.
    #[test]
    fn a_list_answered_after_a_detach_is_not_applied() {
        let (f, domain) = Fixture::with_domain();
        f.inner.set_tab_order_support(TabOrderSupport::Yes);
        f.resync(pane_list(&[(1, &[10]), (2, &[20])]));
        let inner = Arc::clone(&f.inner);
        promise::spawn::spawn(async move { ClientDomain::sync_with_server(inner).await }).detach();
        f.run_queued();

        domain.perform_detach();
        f.sent.answer(|pdu| match pdu {
            Pdu::ListPanes(_) => Ok(Pdu::ListPanesResponse(pane_list(&[(1, &[10]), (2, &[20])]))),
            _ => Ok(Pdu::UnitResponse(UnitResponse {})),
        });
        f.run_queued();

        assert!(f.mux.iter_panes().is_empty());
    }

    /// A server that does not take tab orders keeps its own order. A resync
    /// must not undo the move made in this client, also when the server
    /// added a tab since.
    #[test]
    fn a_local_move_survives_a_server_that_does_not_take_orders() {
        let f = Fixture::new();
        f.inner.set_tab_order_support(TabOrderSupport::No);
        f.resync(pane_list(&[(1, &[10]), (2, &[20]), (3, &[30])]));
        let (t1, t2, t3) = (f.local_tab(1), f.local_tab(2), f.local_tab(3));
        f.move_tabs_locally(&[t3, t1, t2]);

        f.resync(pane_list(&[(1, &[10]), (2, &[20]), (3, &[30]), (4, &[40])]));

        assert_eq!(f.window_tab_ids(), vec![t3, t1, t2, f.local_tab(4)]);
    }

    /// The shown tab 2 is rebuilt as tab 4 in two resyncs: the first moves
    /// the focused pane 20 out, the second moves 21 and drops tab 2. The
    /// window must then show tab 4 with pane 20 active, not tab 3 beside
    /// tab 2, and the tab shown before tab 2 stays the last active tab.
    /// Setting `focused_remote_pane_id` stands in for the `PaneFocused` that
    /// was applied before the first resync, while pane 20 was still in tab 2.
    #[test]
    fn a_shown_tab_the_server_removed_gives_way_to_the_focused_panes_tab() {
        let f = Fixture::new();
        f.resync(pane_list(&[(1, &[10]), (2, &[20, 21]), (3, &[30])]));
        let window_id = f.inner.remote_to_local_window(WINDOW).unwrap();
        f.mux
            .get_window_mut(window_id)
            .unwrap()
            .remember_and_set_active_tab_idx(1);
        *f.inner.focused_remote_pane_id.lock().unwrap() = Some(20);

        f.resync(pane_list(&[(1, &[10]), (2, &[21]), (3, &[30]), (4, &[20])]));
        // Every leaf is marked active and the last wins, so tab 4 ends with
        // 21 active
        f.resync(pane_list(&[(1, &[10]), (3, &[30]), (4, &[20, 21])]));

        let window = f.mux.get_window(window_id).unwrap();
        let active = window.get_active_tab().unwrap();
        assert_eq!(active.tab_id(), f.local_tab(4));
        assert_eq!(
            active.get_active_pane().map(|pane| pane.pane_id()),
            Some(f.local_pane(20))
        );
        assert_eq!(window.get_last_active_tab_idx(), Some(0));
    }
}
