use crate::domain::{ClientDomain, ClientDomainConfig};
use crate::pane::ClientPane;
use anyhow::{anyhow, bail, Context};
use async_ossl::AsyncSslStream;
use async_trait::async_trait;
use codec::*;
use config::{configuration, SshDomain, TlsDomainClient, UnixDomain, UnixTarget};
use filedescriptor::FileDescriptor;
use mux::client::ClientId;
use mux::connui::ConnectionUI;
use mux::domain::DomainId;
use mux::pane::PaneId;
use mux::ssh::ssh_connect_with_ui;
use mux::Mux;
use openssl::ssl::{SslConnector, SslFiletype, SslMethod};
use openssl::x509::X509;
use portable_pty::Child;
use smol::channel::{bounded, unbounded, Receiver, Sender};
use smol::prelude::*;
use smol::{block_on, Async};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::marker::Unpin;
use std::net::TcpStream;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{AsRawSocket, AsSocket, BorrowedSocket, RawSocket};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use thiserror::Error;
use wezterm_uds::UnixStream;

#[derive(Error, Debug)]
#[error("Timeout")]
struct Timeout;

#[derive(Error, Debug)]
#[error("ChannelSendError")]
struct ChannelSendError;

pub(crate) use wezterm_term::InputCharge;

fn reserve_input(
    total: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pdu: &Pdu,
) -> anyhow::Result<Option<InputCharge>> {
    if !cfg!(target_os = "macos") || InputReceipts::target(pdu).is_none() {
        return Ok(None);
    }
    let payload = match pdu {
        Pdu::WriteToPane(write) => write.data.capacity(),
        Pdu::SendPaste(paste) => paste.data.capacity(),
        _ => 0,
    };
    Ok(Some(InputCharge::reserve::<ReaderMessage>(total, payload)?))
}

enum ReaderMessage {
    SendPdu {
        pdu: Pdu,
        promise: Sender<anyhow::Result<Pdu>>,
        charge: Option<InputCharge>,
    },
}

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Reconnection reuses a Client and its local pane map. Only the transport
/// loop knows when that map can no longer identify a live attachment.
#[derive(Clone)]
struct ConnectionEpoch(Arc<AtomicU64>);

impl ConnectionEpoch {
    fn allocate(ready: bool) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(2);
        NEXT.fetch_add(2, Ordering::Relaxed) | u64::from(ready)
    }

    fn new() -> Self {
        Self(Arc::new(AtomicU64::new(Self::allocate(true))))
    }

    fn disconnected(&self) -> u64 {
        let syncing = Self::allocate(false);
        self.0.store(syncing, Ordering::Release);
        syncing
    }

    fn synchronized(&self, syncing: u64) {
        // The transport may already have failed again while list_panes
        // was running. Its reply cannot revive a newer connection.
        let _ = self
            .0
            .compare_exchange(syncing, syncing | 1, Ordering::AcqRel, Ordering::Acquire);
    }

    fn current(&self) -> Option<u64> {
        let value = self.0.load(Ordering::Acquire);
        (value & 1 != 0).then_some(value)
    }
}

#[test]
fn a_delayed_resync_cannot_reopen_a_disconnected_transport() {
    let state = ConnectionEpoch::new();
    let first = state.current().unwrap();
    let stale = state.disconnected();
    let next = state.disconnected();
    state.synchronized(stale);
    assert!(state.current().is_none());
    state.synchronized(next);
    assert_ne!(state.current().unwrap(), first);
}

#[derive(Clone)]
pub struct Client {
    connection_epoch: ConnectionEpoch,
    sender: Sender<ReaderMessage>,
    input_bytes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    local_domain_id: Option<DomainId>,
    pub client_id: ClientId,
    client_domain_config: ClientDomainConfig,
    pub is_reconnectable: bool,
    pub is_local: bool,
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error(
    "Please install the same version of wezterm on both the client and server!\n\
     The server version is {} (codec version {}),\n\
     which is not compatible with our version \n\
     {} (codec version {}).",
    version,
    codec_vers,
    config::wezterm_version(),
    CODEC_VERSION
)]
pub struct IncompatibleVersionError {
    pub version: String,
    pub codec_vers: usize,
}

macro_rules! rpc {
    // Pane input must enter the transport in dispatch order. The pane
    // schedules only the reply, while ordinary callers retain the async API.
    ($method_name:ident, $request_type:ident, UnitResponse, $dispatch:ident) => {
        pub(crate) fn $dispatch(&self, pdu: $request_type) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<UnitResponse>> + 'static> {
            let pdu = Pdu::$request_type(pdu);
            let charge = reserve_input(&self.input_bytes, &pdu)?;
            self.send_input(pdu, charge, stringify!($method_name))
        }

        pub async fn $method_name(&self, pdu: $request_type) -> anyhow::Result<UnitResponse> {
            self.$dispatch(pdu)?.await
        }
    };

    ($method_name:ident, $request_type:ident, $response_type:ident) => {
        pub async fn $method_name(&self, pdu: $request_type) -> anyhow::Result<$response_type> {
            let start = std::time::Instant::now();
            let result = self.send_pdu(Pdu::$request_type(pdu)).await;
            let elapsed = start.elapsed();
            metrics::histogram!("rpc", "method" => stringify!($method_name)).record(elapsed);
            metrics::counter!("rpc.count", "method" => stringify!($method_name)).increment(1);
            match result {
                Ok(Pdu::$response_type(res)) => Ok(res),
                Ok(_) => bail!("unexpected response {:?}", result),
                Err(err) => Err(err),
            }
        }
    };

    // This variant allows omitting the request parameter; this is useful
    // in the case where the struct is empty and present only for the purpose
    // of typing the request.
    ($method_name:ident, $request_type:ident=(), $response_type:ident) => {
        #[allow(dead_code)]
        pub async fn $method_name(&self) -> anyhow::Result<$response_type> {
            let start = std::time::Instant::now();
            let result = self.send_pdu(Pdu::$request_type($request_type{})).await;
            let elapsed = start.elapsed();
            metrics::histogram!("rpc", "method" => stringify!($method_name)).record(elapsed);
            metrics::counter!("rpc.count", "method" => stringify!($method_name)).increment(1);
            match result {
                Ok(Pdu::$response_type(res)) => Ok(res),
                Ok(_) => bail!("unexpected response {:?}", result),
                Err(err) => Err(err),
            }
        }
    };
}

fn process_unilateral_inner(pane_id: PaneId, local_domain_id: DomainId, decoded: DecodedPdu) {
    promise::spawn::spawn(async move {
        process_unilateral_inner_async(pane_id, local_domain_id, decoded).await?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

async fn process_unilateral_inner_async(
    pane_id: PaneId,
    local_domain_id: DomainId,
    decoded: DecodedPdu,
) -> anyhow::Result<()> {
    let mux = match Mux::try_get() {
        Some(mux) => mux,
        None => {
            // This can happen for some client scenarios; it is ok to ignore it.
            return Ok(());
        }
    };

    let client_domain = mux
        .get_domain(local_domain_id)
        .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
    let client_domain = client_domain
        .downcast_ref::<ClientDomain>()
        .ok_or_else(|| anyhow!("domain {} is not a ClientDomain instance", local_domain_id))?;

    // If we get a push for a pane that we don't yet know about,
    // it means that some other client has manipulated the mux
    // topology; we need to re-sync.
    let local_pane_id = match client_domain.remote_to_local_pane_id(pane_id) {
        Some(p) => p,
        None => {
            log::debug!("got {decoded:?}, pane not found locally, resync");
            client_domain.resync().await?;
            client_domain
                .remote_to_local_pane_id(pane_id)
                .ok_or_else(|| {
                    anyhow!("remote pane id {} does not have a local pane id", pane_id)
                })?
        }
    };

    let pane = match mux.get_pane(local_pane_id) {
        Some(p) => p,
        None => {
            log::debug!("got {decoded:?}, but local pane {local_pane_id} no longer exists; resync");
            client_domain.resync().await?;

            let local_pane_id =
                client_domain
                    .remote_to_local_pane_id(pane_id)
                    .ok_or_else(|| {
                        anyhow!("remote pane id {} does not have a local pane id", pane_id)
                    })?;

            mux.get_pane(local_pane_id)
                .ok_or_else(|| anyhow!("local pane {local_pane_id} not found"))?
        }
    };
    let client_pane = pane.downcast_ref::<ClientPane>().ok_or_else(|| {
        log::error!(
            "received unilateral PDU for pane {} which is \
                     not an instance of ClientPane: {:?}",
            local_pane_id,
            decoded.pdu
        );
        anyhow!(
            "received unilateral PDU for pane {} which is \
                     not an instance of ClientPane: {:?}",
            local_pane_id,
            decoded.pdu
        )
    })?;
    client_pane.process_unilateral(decoded.pdu).await
}

pub(crate) fn process_unilateral(
    local_domain_id: Option<DomainId>,
    decoded: DecodedPdu,
) -> anyhow::Result<()> {
    let local_domain_id = match local_domain_id {
        Some(id) => id,
        None => {
            // FIXME: We currently get a bunch of these; we'll need
            // to do something to advise the server when we want them.
            // For now, we just ignore them.
            log::trace!(
                "client doesn't have a real local domain, \
                 so unilateral message cannot be processed by it"
            );
            return Ok(());
        }
    };
    match &decoded.pdu {
        Pdu::WindowWorkspaceChanged(WindowWorkspaceChanged {
            window_id,
            workspace,
        }) => {
            let window_id = *window_id;
            let workspace = workspace.to_string();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;

                if client_domain
                    .remote_to_local_window_id(window_id)
                    .map_or(false, |id| client_domain.window_has_another_owner(id))
                {
                    return Ok(());
                }

                let local_window_id = client_domain
                    .remote_to_local_window_id(window_id)
                    .ok_or_else(|| anyhow!("no local window for remote window id {}", window_id))?;
                mux.set_window_workspace(local_window_id, &workspace);

                anyhow::Result::<()>::Ok(())
            })
            .detach();

            return Ok(());
        }
        Pdu::WindowTitleChanged(WindowTitleChanged { window_id, title }) => {
            let title = title.to_string();
            let window_id = *window_id;
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;

                client_domain.process_remote_window_title_change(window_id, title);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::RenameWorkspace(RenameWorkspace {
            old_workspace,
            new_workspace,
        }) => {
            let old_workspace = old_workspace.to_string();
            let new_workspace = new_workspace.to_string();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                log::debug!("got a rename {old_workspace} -> {new_workspace}");
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                client_domain.process_remote_workspace_rename(&old_workspace, &new_workspace);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::TabTitleChanged(TabTitleChanged { tab_id, title }) => {
            let title = title.to_string();
            let tab_id = *tab_id;
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;

                client_domain.process_remote_tab_title_change(tab_id, title);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::TabResized(_) | Pdu::TabAddedToWindow(_) => {
            log::trace!("resync due to {:?}", decoded.pdu);
            metrics::counter!(match decoded.pdu {
                Pdu::TabResized(_) => "mux.client.recv.TabResized",
                _ => "mux.client.recv.TabAddedToWindow",
            })
            .increment(1);
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;

                client_domain.resync_coalesced().await
            })
            .detach();

            return Ok(());
        }
        _ => {}
    }

    if let Some(pane_id) = decoded.pdu.pane_id() {
        promise::spawn::spawn_into_main_thread(async move {
            process_unilateral_inner(pane_id, local_domain_id, decoded)
        })
        .detach();
    } else {
        bail!("don't know how to handle {:?}", decoded);
    }
    Ok(())
}

/// A keystroke and its echo pass through this connection's thread, and often
/// through the one on which async-io waits for sockets.  On macOS, give both the
/// user-interactive class, which the main thread has.  Without it, each waits
/// for a CPU on a busy machine while the window in front waits for the echo.
fn raise_connection_threads() {
    use promise::priority::{raise_reactor_thread, raise_this_thread};
    for (thread, raised) in [
        ("connection", raise_this_thread()),
        ("async-io", raise_reactor_thread()),
    ] {
        match raised {
            Ok(Some(priority)) => {
                log::debug!("mux client: {thread} thread has priority {priority}")
            }
            Ok(None) => {}
            Err(err) => log::warn!("mux client: could not raise the {thread} thread: {err:#}"),
        }
    }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
enum NotReconnectableError {
    #[error("Client was destroyed")]
    ClientWasDestroyed,
}

// Dropping just the receiver leaves queued promises alive inside the
// channel while the window still holds a client. Stop admission first,
// then release every request which the transport did not take.
fn finish_requests(receiver: Receiver<ReaderMessage>) {
    receiver.close();
    while receiver.try_recv().is_ok() {}
}

fn client_thread(
    reconnectable: &mut Reconnectable,
    local_domain_id: Option<DomainId>,
    rx: &mut Receiver<ReaderMessage>,
) -> anyhow::Result<()> {
    block_on(client_thread_async(reconnectable, local_domain_id, rx))
}

// Some servers deliver keys, mouse reports and pastes on a different
// thread from raw writes. Keep raw bytes behind the earlier receipts of
// that pane. A receipt alone cannot certify consumption by an older PTY.
#[derive(Default)]
struct PaneInput {
    outstanding: usize,
    queued: std::collections::VecDeque<ReaderMessage>,
}

#[derive(Default)]
struct Outstanding {
    serials: HashMap<u64, (PaneId, Option<InputCharge>)>,
    panes: HashMap<PaneId, PaneInput>,
    deferred: usize,
    barrier: Option<ReaderMessage>,
}

struct InputReceipts {
    state: std::cell::RefCell<Outstanding>,
    wake: Sender<PaneId>,
    ready: Receiver<PaneId>,
}

impl InputReceipts {
    fn new() -> Self {
        let (wake, ready) = unbounded();
        Self {
            state: Default::default(),
            wake,
            ready,
        }
    }

    fn target(pdu: &Pdu) -> Option<PaneId> {
        match pdu {
            Pdu::WriteToPane(WriteToPane { pane_id, .. })
            | Pdu::SendMouseEvent(SendMouseEvent { pane_id, .. })
            | Pdu::SendKeyDown(SendKeyDown { pane_id, .. })
            | Pdu::SendPaste(SendPaste { pane_id, .. }) => Some(*pane_id),
            _ => None,
        }
    }

    fn raw(message: &ReaderMessage) -> bool {
        matches!(
            message,
            ReaderMessage::SendPdu {
                pdu: Pdu::WriteToPane(_),
                ..
            }
        )
    }

    fn admit(&self, serial: u64, mut msg: ReaderMessage) -> Option<ReaderMessage> {
        let ReaderMessage::SendPdu { pdu, .. } = &msg;
        let mut state = self.state.borrow_mut();
        let Some(id) = Self::target(pdu) else {
            // A change of focus or topology must stay ordered. Background
            // queries read the current state and must not stop unrelated
            // panes behind a stalled writer.
            let read = matches!(
                pdu,
                Pdu::Ping(_)
                    | Pdu::GetLines(_)
                    | Pdu::GetImageCell(_)
                    | Pdu::GetPaneRenderableDimensions(_)
                    | Pdu::GetPanePasswordInput(_)
                    | Pdu::GetPaneRenderChanges(_)
                    | Pdu::GetPaneDirection(_)
                    | Pdu::ListPanes(_)
                    | Pdu::GetClientList(_)
                    | Pdu::GetCodecVersion(_)
                    | Pdu::SearchScrollbackRequest(_)
            );
            if state.deferred > 0 && !read {
                state.barrier = Some(msg);
                return None;
            }
            return Some(msg);
        };
        let pane = state.panes.entry(id).or_default();
        if !pane.queued.is_empty() || (pane.outstanding > 0 && Self::raw(&msg)) {
            pane.queued.push_back(msg);
            state.deferred += 1;
            return None;
        }
        pane.outstanding += 1;
        let ReaderMessage::SendPdu { charge, .. } = &mut msg;
        state.serials.insert(serial, (id, charge.take()));
        Some(msg)
    }

    fn resume(&self, serial: u64, id: PaneId) -> ReaderMessage {
        let mut state = self.state.borrow_mut();
        let pane = state.panes.get_mut(&id).unwrap();
        let mut msg = pane.queued.pop_front().unwrap();
        pane.outstanding += 1;
        // Only a raw head waits on receipts. Other heads resume immediately,
        // even if the preceding response arrives before the next poll.
        if pane.queued.front().is_some_and(|m| !Self::raw(m)) {
            self.wake.try_send(id).unwrap();
        }
        let ReaderMessage::SendPdu { charge, .. } = &mut msg;
        state.serials.insert(serial, (id, charge.take()));
        state.deferred -= 1;
        msg
    }

    async fn next(
        &self,
        serial: u64,
        rx: &Receiver<ReaderMessage>,
    ) -> anyhow::Result<ReaderMessage> {
        use futures::{future::Either, FutureExt};
        loop {
            let (waiting, barrier) = {
                let mut state = self.state.borrow_mut();
                if state.deferred == 0 {
                    if let Some(msg) = state.barrier.take() {
                        return Ok(msg);
                    }
                }
                (state.deferred > 0, state.barrier.is_some())
            };
            let request = if barrier {
                Either::Left(self.ready.recv().await)
            } else if waiting {
                smol::future::or(
                    self.ready.recv().map(Either::Left),
                    rx.recv().map(Either::Right),
                )
                .await
            } else {
                Either::Right(rx.recv().await)
            };
            match request {
                Either::Left(Ok(id)) => return Ok(self.resume(serial, id)),
                Either::Right(Ok(msg)) => {
                    if let Some(msg) = self.admit(serial, msg) {
                        return Ok(msg);
                    }
                }
                _ => return Err(NotReconnectableError::ClientWasDestroyed.into()),
            }
        }
    }

    fn received(&self, serial: u64) {
        let mut state = self.state.borrow_mut();
        let Some((id, _charge)) = state.serials.remove(&serial) else {
            return;
        };
        let pane = state.panes.get_mut(&id).unwrap();
        pane.outstanding -= 1;
        if pane.outstanding == 0 {
            match pane.queued.front() {
                None => {
                    state.panes.remove(&id);
                }
                Some(head) if Self::raw(head) => self.wake.try_send(id).unwrap(),
                Some(_) => {}
            }
        }
    }
}

async fn client_thread_async(
    reconnectable: &mut Reconnectable,
    local_domain_id: Option<DomainId>,
    rx: &mut Receiver<ReaderMessage>,
) -> anyhow::Result<()> {
    let stream = reconnectable.take_stream().unwrap();
    let (reader, writer) = futures::AsyncReadExt::split(stream);

    // Channel for writer to register promises with the reader task.
    // Writer sends (serial, promise_sender) before writing the PDU to the socket,
    // so the reader always has the promise registered before the response can arrive.
    let (promise_tx, promise_rx) = smol::channel::unbounded::<(u64, Sender<anyhow::Result<Pdu>>)>();

    let inputs = InputReceipts::new();
    let writer_fut = async {
        let mut writer = writer;
        let mut next_serial = 1u64;

        loop {
            let serial = next_serial;
            let ReaderMessage::SendPdu { pdu, promise, .. } = if cfg!(target_os = "macos") {
                inputs.next(serial, rx).await?
            } else {
                rx.recv()
                    .await
                    .map_err(|_| NotReconnectableError::ClientWasDestroyed)?
            };
            next_serial += 1;
            // Register before writing: the reader may see a reply immediately.
            promise_tx
                .send((serial, promise))
                .await
                .map_err(|_| anyhow!("reader task gone"))?;
            pdu.encode_async(&mut writer, serial)
                .await
                .context("encoding a PDU to send to the server")?;
            writer.flush().await.context("flushing PDU to server")?;
        }
    };

    let reader_fut = async {
        let mut reader = reader;
        let mut promises = PromiseMap::new();

        loop {
            // Pass None for max_serial: with split read/write, the reader cannot
            // track the writer's next_serial without a race condition, since new
            // serials may be assigned while decode_async is awaiting.
            match Pdu::decode_async(&mut reader, None).await {
                Ok(decoded) => {
                    log::debug!(
                        "decoded serial {} {}",
                        decoded.serial,
                        decoded.pdu.pdu_name()
                    );

                    // Drain any newly registered promises from the writer
                    while let Ok((serial, promise)) = promise_rx.try_recv() {
                        promises.map.insert(serial, promise);
                    }

                    if decoded.serial == 0 {
                        process_unilateral(local_domain_id, decoded)
                            .context("processing unilateral PDU from server")
                            .map_err(|e| {
                                log::error!("process_unilateral: {:?}", e);
                                e
                            })?;
                    } else if let Some(promise) = promises.map.remove(&decoded.serial) {
                        if cfg!(target_os = "macos") {
                            inputs.received(decoded.serial);
                        }
                        if promise.try_send(Ok(decoded.pdu)).is_err() {
                            return Err(NotReconnectableError::ClientWasDestroyed.into());
                        }
                    } else {
                        let reason =
                            format!("got serial {:?} without a corresponding promise", decoded);
                        promises.fail_all(&reason);
                        anyhow::bail!("{}", reason);
                    }
                }
                Err(err) => {
                    let reason = format!("Error while decoding response pdu: {:#}", err);
                    log::error!("{}", reason);
                    promises.fail_all(&reason);
                    return Err(err).context("Error while decoding response pdu");
                }
            }
        }
    };

    // Run both tasks concurrently; first error terminates both
    smol::future::race(writer_fut, reader_fut).await
}

struct PromiseMap {
    map: HashMap<u64, Sender<anyhow::Result<Pdu>>>,
}

impl PromiseMap {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
        }
    }

    fn fail_all(&mut self, reason: &str) {
        log::trace!("failing all promises: {}", reason);
        for (_, promise) in self.map.drain() {
            let _ = promise.try_send(Err(anyhow!("{}", reason)));
        }
    }
}

impl Drop for PromiseMap {
    fn drop(&mut self) {
        self.fail_all("Client was destroyed");
    }
}

pub fn unix_connect_with_retry(
    target: &UnixTarget,
    just_spawned: bool,
    max_attempts: Option<u64>,
) -> anyhow::Result<UnixStream> {
    let mut error = None;

    if just_spawned {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    let max_attempts = max_attempts.unwrap_or(10);

    for iter in 0..max_attempts {
        if iter > 0 {
            std::thread::sleep(std::time::Duration::from_millis(iter * 50));
        }
        match target {
            UnixTarget::Socket(path) => match UnixStream::connect(path) {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    error =
                        Some(Err(err).with_context(|| format!("connecting to {}", path.display())))
                }
            },
            UnixTarget::Proxy(argv) => {
                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);

                let (a, b) = filedescriptor::socketpair()?;

                cmd.stdin(b.as_stdio()?);
                cmd.stdout(b.as_stdio()?);
                cmd.stderr(std::process::Stdio::inherit());
                let mut child = cmd
                    .spawn()
                    .with_context(|| format!("spawning proxy command {:?}", cmd))?;

                error.take();

                // Grace period to detect whether connection failed
                for _ in 0..5 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            error = Some(Err(anyhow!(
                                "{:?} exited already with status {:?}",
                                cmd,
                                status
                            )));
                            continue;
                        }
                        Ok(None) => {
                            error.take();
                        }
                        Err(err) => {
                            error =
                                Some(Err(err).context(format!("spawning proxy command {:?}", cmd)));
                            continue;
                        }
                    }
                }

                if error.is_none() {
                    #[cfg(unix)]
                    unsafe {
                        use std::os::unix::io::{FromRawFd, IntoRawFd};
                        return Ok(UnixStream::from_raw_fd(a.into_raw_fd()));
                    }
                    #[cfg(windows)]
                    unsafe {
                        use std::os::windows::io::{FromRawSocket, IntoRawSocket};
                        return Ok(UnixStream::from_raw_socket(a.into_raw_socket()));
                    }
                }
            }
        }
    }

    error.expect("only get here after at least one unix fail")
}

#[async_trait(?Send)]
pub trait AsyncReadAndWrite: Unpin + AsyncRead + AsyncWrite + std::fmt::Debug + Send {
    async fn wait_for_readable(&self) -> anyhow::Result<()>;
}

#[async_trait(?Send)]
impl<T> AsyncReadAndWrite for Async<T>
where
    T: std::fmt::Debug,
    T: std::io::Write,
    T: std::io::Read,
    T: Send,
    T: async_io::IoSafe,
{
    async fn wait_for_readable(&self) -> anyhow::Result<()> {
        Ok(self.readable().await?)
    }
}

#[derive(Debug)]
struct Reconnectable {
    config: ClientDomainConfig,
    stream: Option<Box<dyn AsyncReadAndWrite>>,
    tls_creds: Option<GetTlsCredsResponse>,
}

struct SshStream {
    stdin: FileDescriptor,
    stdout: FileDescriptor,
}

unsafe impl async_io::IoSafe for SshStream {}

impl std::fmt::Debug for SshStream {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::result::Result<(), std::fmt::Error> {
        write!(fmt, "SshStream {{...}}")
    }
}

#[cfg(unix)]
impl AsFd for SshStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stdout.as_fd()
    }
}

#[cfg(unix)]
impl AsRawFd for SshStream {
    fn as_raw_fd(&self) -> RawFd {
        self.stdout.as_raw_fd()
    }
}

#[cfg(windows)]
impl AsRawSocket for SshStream {
    fn as_raw_socket(&self) -> RawSocket {
        self.stdout.as_raw_socket()
    }
}

#[cfg(windows)]
impl AsSocket for SshStream {
    fn as_socket(&self) -> BorrowedSocket<'_> {
        self.stdout.as_socket()
    }
}

impl Read for SshStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, std::io::Error> {
        self.stdout.read(buf)
    }
}

impl Write for SshStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize, std::io::Error> {
        self.stdin.write(buf)
    }
    fn flush(&mut self) -> Result<(), std::io::Error> {
        self.stdin.flush()
    }
}

impl Reconnectable {
    fn new(config: ClientDomainConfig, stream: Option<Box<dyn AsyncReadAndWrite>>) -> Self {
        Self {
            config,
            stream,
            tls_creds: None,
        }
    }

    fn tls_creds_path(&self) -> anyhow::Result<PathBuf> {
        let path = config::pki_dir()?.join(self.config.name());
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }

    fn tls_creds_ca_path(&self) -> anyhow::Result<PathBuf> {
        Ok(self.tls_creds_path()?.join("ca.pem"))
    }

    fn tls_creds_cert_path(&self) -> anyhow::Result<PathBuf> {
        Ok(self.tls_creds_path()?.join("cert.pem"))
    }

    fn take_stream(&mut self) -> Option<Box<dyn AsyncReadAndWrite>> {
        self.stream.take()
    }

    fn is_local(&mut self) -> bool {
        matches!(&self.config, ClientDomainConfig::Unix(_))
    }

    fn reconnectable(&mut self) -> bool {
        match &self.config {
            // It doesn't make sense to reconnect to a unix socket; we only
            // get disconnected it it dies, so respawning it would not preserve
            // the set of tabs and we'd have confusing and inconsistent state
            ClientDomainConfig::Unix(_) => false,
            ClientDomainConfig::Tls(_) => true,
            // It *does* make sense to reconnect with an ssh session, but we
            // need to grow some smarts about whether the disconnect was because
            // we sent CTRL-D to close the last session, or whether it was a network
            // level disconnect, because we will otherwise throw up authentication
            // dialogs that would be annoying
            ClientDomainConfig::Ssh(_) => false,
        }
    }

    fn connect(
        &mut self,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<()> {
        match self.config.clone() {
            ClientDomainConfig::Unix(unix_dom) => {
                self.unix_connect(unix_dom, initial, ui, no_auto_start)
            }
            ClientDomainConfig::Tls(tls) => self.tls_connect(tls, initial, ui),
            ClientDomainConfig::Ssh(ssh) => self.ssh_connect(ssh, initial, ui),
        }
    }

    /// Resolve the path to wezterm for the remote system.
    /// We can't simply derive this from the current executable because
    /// we are being asked to produce a path for the remote system and
    /// we don't really know anything about it.
    /// `path` comes from the SshDoman::remote_wezterm_path option; if set
    /// then the user has told us where to look.
    /// Otherwise, we have to rely on the `PATH` environment for the remote
    /// system, and we don't know if it is even running unix, or whether
    /// any given shell syntax will help us provide a more meaningful
    /// message to the user.
    fn wezterm_bin_path(path: &Option<String>) -> String {
        path.as_deref().unwrap_or("wezterm").to_string()
    }

    fn ssh_connect(
        &mut self,
        ssh_dom: SshDomain,
        initial: bool,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<()> {
        let ssh_config = mux::ssh::ssh_domain_to_ssh_config(&ssh_dom)?;

        let sess = ssh_connect_with_ui(ssh_config, ui)?;
        let proxy_bin = Self::wezterm_bin_path(&ssh_dom.remote_wezterm_path);

        let cmd = if let Some(cmd) = ssh_dom.override_proxy_command.clone() {
            cmd
        } else if initial {
            format!("{} cli --prefer-mux proxy", proxy_bin)
        } else {
            format!("{} cli --prefer-mux --no-auto-start proxy", proxy_bin)
        };
        ui.output_str(&format!("Running: {}\n", cmd));
        log::debug!("going to run {}", cmd);

        let exec = smol::block_on(sess.exec(&cmd, None))?;

        let mut stderr = exec.stderr;
        std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            while let Ok(len) = stderr.read(&mut buf) {
                if len == 0 {
                    break;
                } else {
                    let stderr = &buf[0..len];
                    log::error!("ssh stderr: {}", String::from_utf8_lossy(stderr));
                }
            }
        });

        // This is a bit gross, but it helps to surface errors in running
        // the proxy, and prevents us from hanging forever after the process
        // has died
        let mut child = exec.child;
        std::thread::spawn(move || match child.wait() {
            Err(err) => log::error!("waiting on {} failed: {:#}", cmd, err),
            Ok(status) if !status.success() => log::error!("{}: {}", cmd, status),
            _ => {}
        });

        let stream: Box<dyn AsyncReadAndWrite> = Box::new(Async::new(SshStream {
            stdin: exec.stdin,
            stdout: exec.stdout,
        })?);
        self.stream.replace(stream);
        Ok(())
    }

    fn unix_connect(
        &mut self,
        unix_dom: UnixDomain,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<()> {
        let target = unix_dom.target();
        ui.output_str(&format!("Connect to {:?}\n", target));
        log::trace!("connect to {:?}", target);

        let max_attempts = if no_auto_start { Some(1) } else { None };

        let stream = match unix_connect_with_retry(&target, false, max_attempts) {
            Ok(stream) => stream,
            Err(e) => {
                if no_auto_start || unix_dom.no_serve_automatically || !initial {
                    bail!("failed to connect to {:?}: {}", target, e);
                }
                log::warn!(
                    "While connecting to {:?}: {}.  Will try spawning the server.",
                    target,
                    e
                );
                ui.output_str(&format!("Error: {}.  Will try spawning server.\n", e));

                let argv = unix_dom.serve_command()?;

                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);

                #[cfg(unix)]
                if let Some(mask) = umask::UmaskSaver::saved_umask() {
                    unsafe {
                        cmd.pre_exec(move || {
                            libc::umask(mask);
                            Ok(())
                        });
                    }
                }

                log::warn!("Running: {:?}", cmd);
                ui.output_str(&format!("Running: {:?}\n", cmd));

                let child = cmd
                    .spawn()
                    .with_context(|| format!("while spawning {:?}", cmd))?;
                std::thread::spawn(move || match child.wait_with_output() {
                    Ok(out) => {
                        if let Ok(stdout) = std::str::from_utf8(&out.stdout) {
                            if !stdout.is_empty() {
                                log::warn!("stdout: {}", stdout);
                            }
                        }
                        if let Ok(stderr) = std::str::from_utf8(&out.stderr) {
                            if !stderr.is_empty() {
                                log::warn!("stderr: {}", stderr);
                            }
                        }
                    }
                    Err(err) => {
                        log::error!("spawn: {:#}", err);
                    }
                });

                unix_connect_with_retry(&target, true, None).with_context(|| {
                    format!("(after spawning server) failed to connect to {:?}", target)
                })?
            }
        };

        ui.output_str("Connected!\n");
        stream.set_read_timeout(Some(unix_dom.read_timeout))?;
        stream.set_write_timeout(Some(unix_dom.write_timeout))?;
        let stream: Box<dyn AsyncReadAndWrite> = Box::new(Async::new(stream)?);
        self.stream.replace(stream);
        Ok(())
    }

    pub fn tls_connect(
        &mut self,
        tls_client: TlsDomainClient,
        _initial: bool,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<()> {
        openssl::init();

        let remote_address = &tls_client.remote_address;

        let remote_host_name = remote_address.split(':').next().ok_or_else(|| {
            anyhow!(
                "expected mux_server_remote_address to have the form 'host:port', but have {}",
                remote_address
            )
        })?;

        // If we are reconnecting and already bootstrapped via SSH, let's see if
        // we can connect using those same credentials and avoid running through
        // the SSH authentication flow.
        if let Some(Ok(_)) = tls_client.ssh_parameters() {
            match self.try_connect(&tls_client, ui, &remote_address, remote_host_name) {
                Ok(stream) => {
                    self.stream.replace(stream);
                    return Ok(());
                }
                Err(err) => {
                    if let Some(ioerr) = err.root_cause().downcast_ref::<std::io::Error>() {
                        match ioerr.kind() {
                            std::io::ErrorKind::ConnectionRefused => {
                                // Server isn't up yet; let's proceed with bootstrap
                            }
                            _ => {
                                // If it is an IO error that implies that we had an issue
                                // reaching or otherwise talking to the remote host.
                                // Re-attempting the SSH bootstrap most likely will not
                                // succeed so we let this bubble up.
                                return Err(err);
                            }
                        }
                    }
                    ui.output_str(&format!(
                        "Failed to reuse creds: {:?}\nWill retry bootstrap via SSH\n",
                        err
                    ));
                }
            }
        }

        if let Some(Ok(ssh_params)) = tls_client.ssh_parameters() {
            if self.tls_creds.is_none() {
                // We need to bootstrap via an ssh session

                let mut ssh_config = wezterm_ssh::Config::new();
                ssh_config.add_default_config_files();

                let mut fields = ssh_params.host_and_port.split(':');
                let host = fields
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("no host component somehow"))?;
                let port = fields.next();

                let mut ssh_config = ssh_config.for_host(host);
                if let Some(username) = &ssh_params.username {
                    ssh_config.insert("user".to_string(), username.to_string());
                }
                if let Some(port) = port {
                    ssh_config.insert("port".to_string(), port.to_string());
                }

                let sess = ssh_connect_with_ui(ssh_config, ui)?;

                let creds = ui.run_and_log_error(|| {
                    // The `tlscreds` command will start the server if needed and then
                    // obtain client credentials that we can use for tls.
                    let cmd = format!(
                        "{} cli tlscreds",
                        Self::wezterm_bin_path(&tls_client.remote_wezterm_path)
                    );

                    ui.output_str(&format!("Running: {}\n", cmd));
                    let mut exec = smol::block_on(sess.exec(&cmd, None))
                        .with_context(|| format!("executing `{}` on remote host", cmd))?;

                    log::debug!("waiting for command to finish");
                    let status = exec.child.wait()?;
                    if !status.success() {
                        anyhow::bail!("{} failed", cmd);
                    }

                    drop(exec.stdin);

                    let mut stderr = exec.stderr;
                    thread::spawn(move || {
                        // stderr is ideally empty
                        let mut err = String::new();
                        let _ = stderr.read_to_string(&mut err);
                        if !err.is_empty() {
                            log::error!("remote: `{}` stderr -> `{}`", cmd, err);
                        }
                    });

                    let creds = match Pdu::decode(exec.stdout)
                        .context("reading tlscreds response")?
                        .pdu
                    {
                        Pdu::GetTlsCredsResponse(creds) => creds,
                        _ => bail!("unexpected response to tlscreds"),
                    };

                    // Save the credentials to disk, as that is currently the easiest
                    // way to get them into openssl.  Ideally we'd keep these entirely
                    // in memory.
                    std::fs::write(&self.tls_creds_ca_path()?, creds.ca_cert_pem.as_bytes())?;
                    std::fs::write(
                        &self.tls_creds_cert_path()?,
                        creds.client_cert_pem.as_bytes(),
                    )?;
                    log::info!("got TLS creds");
                    Ok(creds)
                })?;
                self.tls_creds.replace(creds);
            }
        }

        let cloned_ui = ui.clone();
        let stream = cloned_ui.run_and_log_error({
            || self.try_connect(&tls_client, ui, &remote_address, remote_host_name)
        })?;
        self.stream.replace(stream);
        Ok(())
    }

    fn try_connect(
        &mut self,
        tls_client: &TlsDomainClient,
        ui: &mut ConnectionUI,
        remote_address: &str,
        remote_host_name: &str,
    ) -> anyhow::Result<Box<dyn AsyncReadAndWrite>> {
        let mut connector = SslConnector::builder(SslMethod::tls())?;

        let cert_file = match tls_client.pem_cert.clone() {
            Some(cert) => cert,
            None => self.tls_creds_cert_path()?,
        };

        connector
            .set_certificate_file(&cert_file, SslFiletype::PEM)
            .context(format!(
                "set_certificate_file to {} for TLS client",
                cert_file.display()
            ))?;

        if let Some(chain_file) = tls_client.pem_ca.as_ref() {
            connector
                .set_certificate_chain_file(&chain_file)
                .context(format!(
                    "set_certificate_chain_file to {} for TLS client",
                    chain_file.display()
                ))?;
        }

        let key_file = match tls_client.pem_private_key.clone() {
            Some(key) => key,
            None => self.tls_creds_cert_path()?,
        };
        connector
            .set_private_key_file(&key_file, SslFiletype::PEM)
            .context(format!(
                "set_private_key_file to {} for TLS client",
                key_file.display()
            ))?;

        fn load_cert(name: &Path) -> anyhow::Result<X509> {
            let cert_bytes = std::fs::read(name)?;
            log::trace!("loaded {}", name.display());
            Ok(X509::from_pem(&cert_bytes)?)
        }
        for name in &tls_client.pem_root_certs {
            if name.is_dir() {
                for entry in std::fs::read_dir(name)? {
                    if let Ok(cert) = load_cert(&entry?.path()) {
                        connector.cert_store_mut().add_cert(cert).ok();
                    }
                }
            } else {
                connector.cert_store_mut().add_cert(load_cert(name)?)?;
            }
        }

        if let Ok(ca_path) = self.tls_creds_ca_path() {
            if ca_path.exists() {
                connector.cert_store_mut().add_cert(load_cert(&ca_path)?)?;
            }
        }

        let connector = connector.build();
        let connector = connector
            .configure()?
            .verify_hostname(!tls_client.accept_invalid_hostnames);

        ui.output_str(&format!("Connecting to {} using TLS\n", remote_address));
        let stream = TcpStream::connect(remote_address)
            .with_context(|| format!("connecting to {}", remote_address))?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(tls_client.write_timeout))?;
        stream.set_read_timeout(Some(tls_client.read_timeout))?;

        let stream = Box::new(Async::new(AsyncSslStream::new(
            connector
                .connect(
                    tls_client
                        .expected_cn
                        .as_deref()
                        .unwrap_or(remote_host_name),
                    stream,
                )
                .with_context(|| {
                    format!(
                        "SslConnector for {} with host name {}",
                        remote_address, remote_host_name,
                    )
                })?,
        ))?);
        ui.output_str("TLS Connected!\n");
        Ok(stream)
    }
}

/// The requests sent through a client made by `Client::dummy`.
#[cfg(test)]
pub(crate) struct SentRequests(Receiver<ReaderMessage>);

#[cfg(test)]
impl SentRequests {
    /// The requests sent since the last call, oldest first.
    pub(crate) fn take(&self) -> Vec<Pdu> {
        let mut pdus = vec![];
        while let Ok(message) = self.0.try_recv() {
            let ReaderMessage::SendPdu { pdu, .. } = message;
            pdus.push(pdu);
        }
        pdus
    }

    /// Answer each request sent since the last call with `respond`, and
    /// return the requests, oldest first.
    pub(crate) fn answer(&self, respond: impl Fn(&Pdu) -> anyhow::Result<Pdu>) -> Vec<Pdu> {
        let mut pdus = vec![];
        while let Ok(message) = self.0.try_recv() {
            let ReaderMessage::SendPdu {
                pdu,
                promise,
                charge: _charge,
            } = message;
            promise.try_send(respond(&pdu)).ok();
            pdus.push(pdu);
        }
        pdus
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn a_test_client_releases_input_when_answered_or_discarded() {
    use std::sync::atomic::Ordering::Relaxed;
    let (client, requests) = Client::dummy();
    let send = || {
        client
            .enqueue_write_to_pane(WriteToPane {
                pane_id: 7,
                data: b"input".to_vec(),
            })
            .unwrap()
    };

    let first = send();
    assert!(client.input_bytes.load(Relaxed) > 0);
    let answered = requests.answer(|_| {
        assert!(client.input_bytes.load(Relaxed) > 0);
        Ok(Pdu::UnitResponse(UnitResponse {}))
    });
    assert_eq!(answered.len(), 1);
    block_on(first).unwrap();
    assert_eq!(client.input_bytes.load(Relaxed), 0);

    let second = send();
    assert_eq!(requests.take().len(), 1);
    assert!(block_on(second).is_err());
    assert_eq!(client.input_bytes.load(Relaxed), 0);
}

impl Client {
    /// A client with no connection: no server answers its requests; the
    /// returned `SentRequests` reads each one back and can answer it.
    #[cfg(test)]
    pub(crate) fn dummy() -> (Self, SentRequests) {
        let (sender, receiver) = unbounded();
        let client = Self {
            connection_epoch: ConnectionEpoch::new(),
            sender,
            input_bytes: Default::default(),
            local_domain_id: None,
            client_id: ClientId::new(),
            client_domain_config: ClientDomainConfig::Unix(UnixDomain::default()),
            is_reconnectable: false,
            is_local: false,
        };
        (client, SentRequests(receiver))
    }

    /// A non-reused identifier, absent while the connection is down or
    /// resynchronizing. Scope it to this client process.
    pub fn connection_epoch(&self) -> Option<u64> {
        self.connection_epoch.current()
    }

    fn new(local_domain_id: Option<DomainId>, mut reconnectable: Reconnectable) -> Self {
        let client_domain_config = reconnectable.config.clone();
        let is_reconnectable = reconnectable.reconnectable();
        let is_local = reconnectable.is_local();
        let (sender, mut receiver) = unbounded();
        let client_id = ClientId::new();
        let this_client = client_id.clone();
        let connection_epoch = ConnectionEpoch::new();
        let epoch = connection_epoch.clone();

        thread::spawn(move || {
            // Only a domain's connection carries keys.  A command such as
            // `wezterm cli` has no domain, and should not wait for the raise.
            if local_domain_id.is_some() {
                raise_connection_threads();
            }

            const BASE_INTERVAL: Duration = Duration::from_secs(1);
            const MAX_INTERVAL: Duration = Duration::from_secs(10);

            let mut backoff = BASE_INTERVAL;
            loop {
                let result = client_thread(&mut reconnectable, local_domain_id, &mut receiver);
                let syncing = epoch.disconnected();
                if let Err(e) = result {
                    if !reconnectable.reconnectable() || local_domain_id.is_none() {
                        log::debug!("client thread ended: {}", e);
                        break;
                    }

                    let local_domain_id = local_domain_id.expect("checked above");

                    if let Some(ioerr) = e.root_cause().downcast_ref::<std::io::Error>() {
                        if let std::io::ErrorKind::UnexpectedEof = ioerr.kind() {
                            // Don't reconnect for a simple EOF
                            log::error!("server closed connection ({})", e);
                            break;
                        }
                    }

                    if let Some(err) = e.root_cause().downcast_ref::<NotReconnectableError>() {
                        log::error!("{}; won't try to reconnect", err);
                        break;
                    }

                    let mut ui = ConnectionUI::new();
                    ui.title("wezterm: Reconnecting...");

                    loop {
                        ui.sleep_with_reason(
                            &format!("client disconnected {}; will reconnect", e),
                            backoff,
                        )
                        .ok();
                        let initial = false;
                        let no_auto_start = true; // Don't auto-start on a reconnect
                        match reconnectable.connect(initial, &mut ui, no_auto_start) {
                            Ok(_) => {
                                backoff = BASE_INTERVAL;
                                log::error!("Reconnected!");
                                let epoch = epoch.clone();
                                promise::spawn::spawn_into_main_thread(async move {
                                    if ClientDomain::reattach(local_domain_id, ui).await.is_ok() {
                                        epoch.synchronized(syncing);
                                    }
                                })
                                .detach();
                                break;
                            }
                            Err(err) => {
                                backoff = (backoff + backoff).min(MAX_INTERVAL);
                                ui.output_str(&format!(
                                    "problem reconnecting: {}; will reconnect in {:?}\n",
                                    err, backoff
                                ));
                            }
                        }
                    }
                } else {
                    log::error!("client_thread returned without any error condition");
                    break;
                }
            }

            finish_requests(receiver);

            async fn detach(local_domain_id: DomainId, client: ClientId) -> anyhow::Result<()> {
                if let Some(mux) = Mux::try_get() {
                    let client_domain = mux
                        .get_domain(local_domain_id)
                        .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                    let client_domain =
                        client_domain
                            .downcast_ref::<ClientDomain>()
                            .ok_or_else(|| {
                                anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                            })?;
                    client_domain.client_ended(&client);
                }
                Ok(())
            }
            if let Some(domain_id) = local_domain_id {
                promise::spawn::spawn_into_main_thread(async move {
                    detach(domain_id, this_client).await.ok();
                })
                .detach();
            }
        });

        Self {
            connection_epoch,
            sender,
            input_bytes: Default::default(),
            local_domain_id,
            is_reconnectable,
            is_local,
            client_id,
            client_domain_config,
        }
    }

    pub fn into_client_domain_config(self) -> ClientDomainConfig {
        self.client_domain_config
    }

    pub async fn verify_version_compat(
        &self,
        ui: &ConnectionUI,
    ) -> anyhow::Result<GetCodecVersionResponse> {
        match self
            .get_codec_version(GetCodecVersion {})
            .or(async {
                smol::Timer::after(Duration::from_secs(60)).await;
                Err(Timeout).context("Timeout")
            })
            .await
        {
            Ok(info) if info.codec_vers == CODEC_VERSION => {
                log::trace!(
                    "Server version is {} (codec version {})",
                    info.version_string,
                    info.codec_vers
                );
                self.set_client_id(SetClientId {
                    client_id: self.client_id.clone(),
                    is_proxy: false,
                })
                .await?;
                Ok(info)
            }
            Ok(info) => {
                let err = IncompatibleVersionError {
                    version: info.version_string,
                    codec_vers: info.codec_vers,
                };
                ui.output_str(&err.to_string());
                log::error!("{:?}", err);
                return Err(err.into());
            }
            Err(err) => {
                log::trace!("{:?}", err);
                let msg = if err.root_cause().is::<Timeout>() {
                    "Timed out while parsing the response from the server. \
                    This may be due to network connectivity issues"
                        .to_string()
                } else if err.root_cause().is::<CorruptResponse>() {
                    "Received an implausible and likely corrupt response from \
                    the server. This can happen if the remote host outputs \
                    to stdout prior to running commands. \
                    Check your shell startup!"
                        .to_string()
                } else if err.root_cause().is::<ChannelSendError>() {
                    "Internal channel was closed prior to sending request. \
                    This may indicate that the remote host output invalid data \
                    to stdout prior to running the requested command. \
                    Check your shell startup!"
                        .to_string()
                } else {
                    format!(
                        "Please install the same version of wezterm on both \
                     the client and server! \
                     The server reported error '{err}' while being asked for its \
                     version.  This likely means that the server is older \
                     than the client, but it could also happen if the remote \
                     host outputs to stdout prior to running commands. \
                     Check your shell startup!",
                    )
                };
                ui.output_str(&msg);
                bail!("{}", msg);
            }
        }
    }

    #[allow(dead_code)]
    pub fn local_domain_id(&self) -> Option<DomainId> {
        self.local_domain_id
    }

    /// `declared` holds the domains that a config file which the caller named
    /// sets, or None if there is no such file or it sets none. The caller means
    /// one of those servers, so another one, found in the environment or by
    /// looking for a window, is refused; with an empty list, every one is.
    fn compute_unix_domain(
        prefer_mux: bool,
        class_name: &str,
        declared: Option<&[UnixDomain]>,
    ) -> anyhow::Result<config::UnixDomain> {
        match std::env::var_os("WEZTERM_UNIX_SOCKET") {
            Some(path) if !path.is_empty() => {
                let path = PathBuf::from(path);
                Self::check_declared(&path, declared)?;
                Ok(config::UnixDomain {
                    socket_path: Some(path),
                    ..Default::default()
                })
            }
            Some(_) | None => {
                if !prefer_mux {
                    if let Ok(gui) = crate::discovery::resolve_gui_sock_path(class_name) {
                        Self::check_declared(&gui, declared)?;
                        return Ok(config::UnixDomain {
                            socket_path: Some(gui),
                            no_serve_automatically: true,
                            ..Default::default()
                        });
                    }
                }

                let config = configuration();
                let domain = config
                    .unix_domains()
                    .first()
                    .ok_or_else(|| {
                        anyhow!(
                            "no default unix domain is configured and WEZTERM_UNIX_SOCKET \
                             is not set in the environment"
                        )
                    })?
                    .clone();
                // A command that changes something has to name the control socket.
                Ok(config::UnixDomain {
                    separate_control_socket: false,
                    ..domain
                })
            }
        }
    }

    fn check_declared(path: &Path, declared: Option<&[UnixDomain]>) -> anyhow::Result<()> {
        let Some(declared) = declared else {
            return Ok(());
        };
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let serves = |dom: &UnixDomain| {
            dom.proxy_command.is_none()
                && [dom.socket_path(), dom.full_access_socket_path()]
                    .iter()
                    .any(|socket| real(socket) == real(path))
        };
        if declared.iter().any(serves) {
            return Ok(());
        }
        let named = declared
            .iter()
            .map(|dom| match &dom.proxy_command {
                Some(command) => command.join(" "),
                None => dom.socket_path().display().to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let (named, advice) = if named.is_empty() {
            ("no server", "Use")
        } else {
            (
                named.as_str(),
                "Set WEZTERM_UNIX_SOCKET to the socket that you mean, or use",
            )
        };
        bail!(
            "refusing to connect to {}: the config file given with \
             --config-file declares {named}. {advice} --skip-config in place \
             of the file",
            path.display()
        );
    }

    pub fn new_default_unix_domain(
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
        prefer_mux: bool,
        class_name: &str,
        declared: Option<&[UnixDomain]>,
    ) -> anyhow::Result<Self> {
        let unix_dom = Self::compute_unix_domain(prefer_mux, class_name, declared)?;
        Self::new_unix_domain(None, &unix_dom, initial, ui, no_auto_start)
    }

    pub fn new_unix_domain(
        local_domain_id: Option<DomainId>,
        unix_dom: &UnixDomain,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<Self> {
        let mut reconnectable =
            Reconnectable::new(ClientDomainConfig::Unix(unix_dom.clone()), None);
        reconnectable.connect(initial, ui, no_auto_start)?;
        Ok(Self::new(local_domain_id, reconnectable))
    }

    pub fn new_tls(
        local_domain_id: DomainId,
        tls_client: &TlsDomainClient,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<Self> {
        let mut reconnectable =
            Reconnectable::new(ClientDomainConfig::Tls(tls_client.clone()), None);
        let no_auto_start = true;
        reconnectable.connect(true, ui, no_auto_start)?;
        Ok(Self::new(Some(local_domain_id), reconnectable))
    }

    pub fn new_ssh(
        local_domain_id: DomainId,
        ssh_dom: &SshDomain,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<Self> {
        let mut reconnectable = Reconnectable::new(ClientDomainConfig::Ssh(ssh_dom.clone()), None);
        let no_auto_start = true;
        reconnectable.connect(true, ui, no_auto_start)?;
        Ok(Self::new(Some(local_domain_id), reconnectable))
    }

    pub async fn send_pdu(&self, pdu: Pdu) -> anyhow::Result<Pdu> {
        Self::enqueue_pdu(&self.sender, &self.input_bytes, pdu)?.await
    }

    fn enqueue_pdu(
        sender: &Sender<ReaderMessage>,
        input_bytes: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
        pdu: Pdu,
    ) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<Pdu>> + 'static> {
        let charge = reserve_input(input_bytes, &pdu)?;
        Self::queue(sender, pdu, charge)
    }

    fn queue(
        sender: &Sender<ReaderMessage>,
        pdu: Pdu,
        charge: Option<InputCharge>,
    ) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<Pdu>> + 'static> {
        let (promise, rx) = bounded(1);
        sender
            .try_send(ReaderMessage::SendPdu {
                pdu,
                promise,
                charge,
            })
            .map_err(|_| ChannelSendError)
            .context("send_pdu send")?;
        Ok(async move { rx.recv().await.context("send_pdu recv")? })
    }

    pub async fn resolve_pane_id(&self, pane_id: Option<PaneId>) -> anyhow::Result<PaneId> {
        let pane_id: PaneId = match pane_id {
            Some(p) => p,
            None => {
                if let Ok(pane) = std::env::var("WEZTERM_PANE") {
                    pane.parse()?
                } else {
                    let mut clients = self.list_clients().await?.clients;
                    clients.retain(|client| client.focused_pane_id.is_some());
                    clients.sort_by(|a, b| b.last_input.cmp(&a.last_input));
                    if clients.is_empty() {
                        anyhow::bail!(
                            "--pane-id was not specified and $WEZTERM_PANE
                         is not set in the environment, and I couldn't
                         determine which pane was currently focused"
                        );
                    }

                    clients[0]
                        .focused_pane_id
                        .expect("to have filtered out above")
                }
            }
        };
        Ok(pane_id)
    }

    rpc!(ping, Ping = (), Pong);
    rpc!(list_panes, ListPanes = (), ListPanesResponse);
    rpc!(spawn_v2, SpawnV2, SpawnResponse);
    rpc!(split_pane, SplitPane, SpawnResponse);
    rpc!(
        move_pane_to_new_tab,
        MovePaneToNewTab,
        MovePaneToNewTabResponse
    );
    rpc!(
        write_to_pane,
        WriteToPane,
        UnitResponse,
        enqueue_write_to_pane
    );
    rpc!(send_paste, SendPaste, UnitResponse, enqueue_send_paste);
    rpc!(key_down, SendKeyDown, UnitResponse, enqueue_key_down);
    pub(crate) fn enqueue_gui_write(
        &self,
        write: WriteToPane,
        relay: Option<&std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    ) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<UnitResponse>> + 'static>
    {
        let pdu = Pdu::WriteToPane(write);
        let charge = reserve_input(relay.unwrap_or(&self.input_bytes), &pdu)?;
        self.send_input(pdu, charge, "write_to_pane")
    }

    fn send_input(
        &self,
        pdu: Pdu,
        charge: Option<InputCharge>,
        method: &'static str,
    ) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<UnitResponse>> + 'static>
    {
        let start = std::time::Instant::now();
        let reply = Self::queue(&self.sender, pdu, charge)?;
        Ok(async move {
            let result = reply.await;
            metrics::histogram!("rpc", "method" => method).record(start.elapsed());
            metrics::counter!("rpc.count", "method" => method).increment(1);
            match result? {
                Pdu::UnitResponse(response) => Ok(response),
                Pdu::ErrorResponse(ErrorResponse { reason }) => bail!("{}", reason),
                _ => bail!("unexpected input response"),
            }
        })
    }

    pub(crate) fn reserve_mouse(&self) -> anyhow::Result<Option<InputCharge>> {
        if cfg!(target_os = "macos") {
            Ok(Some(InputCharge::reserve::<ReaderMessage>(
                &self.input_bytes,
                0,
            )?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn enqueue_mouse_event(
        &self,
        event: SendMouseEvent,
        charge: Option<InputCharge>,
    ) -> anyhow::Result<impl std::future::Future<Output = anyhow::Result<UnitResponse>> + 'static>
    {
        self.send_input(Pdu::SendMouseEvent(event), charge, "mouse_event")
    }

    pub async fn mouse_event(&self, event: SendMouseEvent) -> anyhow::Result<UnitResponse> {
        self.enqueue_mouse_event(event, self.reserve_mouse()?)?
            .await
    }

    rpc!(resize, Resize, UnitResponse);
    rpc!(set_zoomed, SetPaneZoomed, UnitResponse);
    rpc!(activate_pane_direction, ActivatePaneDirection, UnitResponse);
    rpc!(
        get_pane_render_changes,
        GetPaneRenderChanges,
        LivenessResponse
    );
    rpc!(get_lines, GetLines, GetLinesResponse);
    rpc!(
        get_dimensions,
        GetPaneRenderableDimensions,
        GetPaneRenderableDimensionsResponse
    );
    rpc!(get_codec_version, GetCodecVersion, GetCodecVersionResponse);
    rpc!(get_tls_creds, GetTlsCreds = (), GetTlsCredsResponse);
    rpc!(
        search_scrollback,
        SearchScrollbackRequest,
        SearchScrollbackResponse
    );
    rpc!(kill_pane, KillPane, UnitResponse);
    rpc!(set_client_id, SetClientId, UnitResponse);
    rpc!(list_clients, GetClientList = (), GetClientListResponse);
    rpc!(set_window_workspace, SetWindowWorkspace, UnitResponse);
    rpc!(set_window_tab_order, SetWindowTabOrder, UnitResponse);
    rpc!(set_focused_pane_id, SetFocusedPane, UnitResponse);
    rpc!(get_image_cell, GetImageCell, GetImageCellResponse);
    rpc!(set_configured_palette_for_pane, SetPalette, UnitResponse);
    rpc!(set_tab_title, TabTitleChanged, UnitResponse);
    rpc!(set_window_title, WindowTitleChanged, UnitResponse);
    rpc!(set_window_name, SetWindowName, UnitResponse);
    rpc!(
        list_window_names,
        ListWindowNames = (),
        ListWindowNamesResponse
    );
    rpc!(rename_workspace, RenameWorkspace, UnitResponse);
    rpc!(erase_scrollback, EraseScrollbackRequest, UnitResponse);
    rpc!(
        get_pane_direction,
        GetPaneDirection,
        GetPaneDirectionResponse
    );
    rpc!(adjust_pane_size, AdjustPaneSize, UnitResponse);
}

#[test]
fn reads_and_sibling_input_can_pass_a_stalled_write() {
    use futures::FutureExt;
    let (tx, rx) = unbounded();
    let inputs = InputReceipts::new();
    let raw = |pane_id| {
        Pdu::WriteToPane(WriteToPane {
            pane_id,
            data: vec![65],
        })
    };
    let poll = || Pdu::GetPaneRenderChanges(GetPaneRenderChanges { pane_id: 2 });
    let lines = || {
        Pdu::GetLines(GetLines {
            pane_id: 2,
            lines: vec![1..4],
        })
    };
    let password = || Pdu::GetPanePasswordInput(GetPanePasswordInput { pane_id: 2 });
    let focus = || Pdu::SetFocusedPane(SetFocusedPane { pane_id: 2 });
    for pdu in [
        raw(1),
        raw(1),
        poll(),
        lines(),
        raw(2),
        Pdu::Ping(Ping {}),
        password(),
        focus(),
    ] {
        let (promise, _) = bounded(1);
        tx.try_send(ReaderMessage::SendPdu {
            pdu,
            promise,
            charge: None,
        })
        .unwrap();
    }
    let next = |serial| {
        inputs.next(serial, &rx).now_or_never().map(|r| {
            let ReaderMessage::SendPdu { pdu, .. } = r.unwrap();
            pdu
        })
    };
    assert_eq!(next(1), Some(raw(1)));
    assert_eq!(next(2), Some(poll()));
    assert_eq!(next(3), Some(lines()));
    assert_eq!(next(4), Some(raw(2)));
    assert_eq!(next(5), Some(Pdu::Ping(Ping {})));
    assert_eq!(next(6), Some(password()));
    assert!(next(7).is_none());
    inputs.received(1);
    assert_eq!(next(7), Some(raw(1)));
    assert_eq!(next(8), Some(focus()));
}

#[test]
fn a_raw_command_preserves_the_server_write_error() {
    let (sender, rx) = unbounded();
    let client = Client {
        connection_epoch: ConnectionEpoch::new(),
        sender,
        input_bytes: Default::default(),
        local_domain_id: None,
        client_id: ClientId::new(),
        client_domain_config: ClientDomainConfig::Unix(UnixDomain::default()),
        is_reconnectable: false,
        is_local: false,
    };
    let reply = client
        .enqueue_write_to_pane(WriteToPane {
            pane_id: 2,
            data: vec![1],
        })
        .unwrap();
    let ReaderMessage::SendPdu { promise, .. } = rx.try_recv().unwrap();
    let reason = "terminal closed during write";
    promise
        .try_send(Ok(Pdu::ErrorResponse(ErrorResponse {
            reason: reason.into(),
        })))
        .unwrap();
    assert_eq!(block_on(reply).unwrap_err().to_string(), reason);

    #[cfg(target_os = "macos")]
    {
        let relay = Default::default();
        let _busy = InputCharge::reserve::<ReaderMessage>(&relay, InputCharge::LIMIT).unwrap();
        let input = || WriteToPane {
            pane_id: 2,
            data: "你好".as_bytes().to_vec(),
        };
        assert!(client.enqueue_gui_write(input(), Some(&relay)).is_err());
        let typed = client.enqueue_gui_write(input(), None).unwrap();
        let ReaderMessage::SendPdu { pdu, promise, .. } = rx.try_recv().unwrap();
        assert!(matches!(pdu, Pdu::WriteToPane(p) if p.data == "你好".as_bytes()));
        promise
            .try_send(Ok(Pdu::UnitResponse(UnitResponse {})))
            .unwrap();
        block_on(typed).unwrap();
    }
}

#[test]
fn raw_writes_follow_all_input_receipts_for_the_same_pane() {
    use futures::FutureExt;
    let receipts = InputReceipts::new();
    let paste = |pane_id| {
        Pdu::SendPaste(SendPaste {
            pane_id,
            data: String::new(),
        })
    };
    let raw = |pane_id| {
        Pdu::WriteToPane(WriteToPane {
            pane_id,
            data: vec![0xff],
        })
    };
    let (tx, rx) = unbounded();
    let send = |pdu| {
        let (promise, _) = bounded(1);
        tx.try_send(ReaderMessage::SendPdu {
            pdu,
            promise,
            charge: None,
        })
        .unwrap();
    };
    let take = |serial| {
        receipts.next(serial, &rx).now_or_never().map(|item| {
            let ReaderMessage::SendPdu { pdu, .. } = item.unwrap();
            pdu
        })
    };

    for (serial, pane) in [(1, 3), (2, 5), (3, 3)] {
        send(paste(pane));
        assert_eq!(take(serial), Some(paste(pane)));
    }
    send(raw(3));
    assert_eq!(take(4), None);
    receipts.received(3);
    receipts.received(9);
    assert_eq!(take(4), None);
    receipts.received(1);
    assert_eq!(take(4), Some(raw(3)));
    send(raw(5));
    assert_eq!(take(5), None);
    receipts.received(2);
    assert_eq!(take(5), Some(raw(5)));
    receipts.received(4);
    receipts.received(5);
    assert!(receipts.state.borrow().panes.is_empty());

    // A withheld response must not block a sibling or a ping. The next
    // paste in the same pane still belongs after the raw bytes. Even an
    // immediate receipt cannot schedule that paste twice.
    for pdu in [
        paste(3),
        raw(3),
        paste(3),
        raw(3),
        raw(5),
        Pdu::Ping(Ping {}),
    ] {
        send(pdu);
    }
    assert_eq!(take(6), Some(paste(3)));
    assert_eq!(take(7), Some(raw(5)));
    assert_eq!(take(8), Some(Pdu::Ping(Ping {})));
    assert_eq!(take(9), None);
    receipts.received(6);
    assert_eq!(take(9), Some(raw(3)));
    receipts.received(9);
    assert_eq!(take(10), Some(paste(3)));
    assert_eq!(take(11), None);
    receipts.received(10);
    assert_eq!(take(11), Some(raw(3)));
    assert_eq!(take(12), None);
    receipts.received(11);
    receipts.received(7);
    assert!(receipts.state.borrow().panes.is_empty());
    assert!(receipts.ready.is_empty());

    send(paste(3));
    send(raw(3));
    send(Pdu::SetFocusedPane(SetFocusedPane { pane_id: 5 }));
    send(paste(5));
    assert_eq!(take(12), Some(paste(3)));
    assert_eq!(take(13), None);
    receipts.received(12);
    assert_eq!(take(13), Some(raw(3)));
    assert_eq!(
        take(14),
        Some(Pdu::SetFocusedPane(SetFocusedPane { pane_id: 5 }))
    );
    assert_eq!(take(15), Some(paste(5)));
}

#[cfg(target_os = "macos")]
#[test]
fn a_queued_input_holds_its_budget_until_the_reply_or_disconnect() {
    use futures::FutureExt;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::sync::Arc;
    let bytes = Arc::new(AtomicUsize::new(0));
    let (tx, rx) = unbounded();
    let receipts = InputReceipts::new();
    let raw = |size| {
        Pdu::WriteToPane(WriteToPane {
            pane_id: 7,
            data: vec![0; size],
        })
    };
    let first = Client::enqueue_pdu(&tx, &bytes, raw(133)).unwrap();
    let charge = bytes.load(Relaxed);
    assert!(charge >= 133);
    drop(first);
    let message = receipts.next(1, &rx).now_or_never().unwrap().unwrap();
    drop(message);
    assert_eq!(bytes.load(Relaxed), charge);
    let next = Client::enqueue_pdu(&tx, &bytes, raw(133)).unwrap();
    assert!(receipts.next(2, &rx).now_or_never().is_none());
    assert_eq!(bytes.load(Relaxed), 2 * charge);
    receipts.received(1);
    assert_eq!(bytes.load(Relaxed), charge);
    drop(receipts);
    assert_eq!(bytes.load(Relaxed), 0);
    assert!(block_on(next).is_err());

    bytes.store(InputCharge::LIMIT - charge, Relaxed);
    let last = Client::enqueue_pdu(&tx, &bytes, raw(133)).unwrap();
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT);
    assert!(Client::enqueue_pdu(&tx, &bytes, raw(1)).is_err());
    assert_eq!(rx.len(), 1);
    finish_requests(rx);
    assert!(tx.is_closed() && tx.is_empty());
    assert!(block_on(last).is_err());
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT - charge);
}

#[cfg(target_os = "macos")]
#[test]
fn a_button_cannot_take_the_last_slot_without_its_release() {
    use std::sync::atomic::Ordering::Relaxed;
    use wezterm_term::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let (sender, _rx) = unbounded();
    let client = Client {
        connection_epoch: ConnectionEpoch::new(),
        sender,
        input_bytes: Default::default(),
        local_domain_id: None,
        client_id: ClientId::new(),
        client_domain_config: ClientDomainConfig::Unix(UnixDomain::default()),
        is_reconnectable: false,
        is_local: false,
    };
    let charge = std::mem::size_of::<ReaderMessage>();
    let bytes = client.input_bytes.clone();
    let event = |kind| MouseEvent {
        kind,
        button: MouseButton::Left,
        x: 9,
        y: 3,
        x_pixel_offset: 0,
        y_pixel_offset: 0,
        modifiers: KeyModifiers::NONE,
    };
    let mut mouse = crate::pane::mousestate::MouseState::new(1, client.clone());
    let right = |kind| MouseEvent {
        button: MouseButton::Right,
        ..event(kind)
    };
    // The right button owns two records. The rejected left press must
    // not turn into a drag or an extra release when capacity returns.
    bytes.store(InputCharge::LIMIT - 3 * charge, Relaxed);
    mouse.append(right(MouseEventKind::Press)).unwrap();
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT - charge);
    assert!(mouse.append(event(MouseEventKind::Press)).is_err());
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT - charge);
    bytes.store(2 * charge, Relaxed);
    let motion = mouse.append(event(MouseEventKind::Move));
    let release = mouse.append(event(MouseEventKind::Release));
    mouse.append(right(MouseEventKind::Release)).unwrap();
    assert_eq!(
        (motion.is_err(), release.is_err(), bytes.load(Relaxed)),
        (true, true, 2 * charge)
    );
    drop(mouse);
    assert_eq!(bytes.load(Relaxed), 0);

    let mut mouse = crate::pane::mousestate::MouseState::new(1, client);
    bytes.store(InputCharge::LIMIT - charge, Relaxed);
    assert!(mouse.append(event(MouseEventKind::Press)).is_err());
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT - charge);
    bytes.store(InputCharge::LIMIT - 2 * charge, Relaxed);
    mouse.append(event(MouseEventKind::Press)).unwrap();
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT);
    assert!(mouse.append(event(MouseEventKind::Move)).is_err());
    mouse.append(event(MouseEventKind::Release)).unwrap();
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT);
    drop(mouse);
    assert_eq!(bytes.load(Relaxed), InputCharge::LIMIT - 2 * charge);
}

#[test]
fn a_backlog_releases_one_wakeup_per_pane() {
    use futures::FutureExt;
    let receipts = InputReceipts::new();
    let (tx, rx) = unbounded();
    let send = |pdu| {
        let (promise, _) = bounded(1);
        tx.try_send(ReaderMessage::SendPdu {
            pdu,
            promise,
            charge: None,
        })
        .unwrap();
    };
    for serial in 1..=1024 {
        send(Pdu::SendPaste(SendPaste {
            pane_id: 3,
            data: String::new(),
        }));
        assert!(receipts.next(serial, &rx).now_or_never().unwrap().is_ok());
    }
    for pane_id in 4..=1027 {
        send(Pdu::WriteToPane(WriteToPane {
            pane_id,
            data: vec![1],
        }));
        assert!(receipts
            .next(pane_id as u64 + 1021, &rx)
            .now_or_never()
            .unwrap()
            .is_ok());
    }
    send(Pdu::WriteToPane(WriteToPane {
        pane_id: 3,
        data: vec![2],
    }));
    assert!(receipts.next(2049, &rx).now_or_never().is_none());
    for serial in (2..=2048).rev() {
        receipts.received(serial);
        assert!(receipts.ready.is_empty());
    }
    receipts.received(1);
    assert_eq!(receipts.ready.len(), 1);
    assert!(receipts.next(2049, &rx).now_or_never().unwrap().is_ok());
    receipts.received(2049);
    assert!(receipts.state.borrow().panes.is_empty());
}

#[test]
fn pointer_and_key_enter_the_transport_before_polling_any_reply() {
    use wezterm_term::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let (writer, reader) = unbounded();
    let button = |kind| {
        Pdu::SendMouseEvent(SendMouseEvent {
            pane_id: 3,
            event: MouseEvent {
                kind,
                x: 4,
                y: 7,
                x_pixel_offset: 0,
                y_pixel_offset: 0,
                modifiers: KeyModifiers::NONE,
                button: MouseButton::Left,
            },
        })
    };
    let key = || {
        Pdu::SendKeyDown(SendKeyDown {
            pane_id: 3,
            input_serial: InputSerial::empty(),
            event: termwiz::input::KeyEvent {
                key: KeyCode::Char('x'),
                modifiers: KeyModifiers::NONE,
            },
        })
    };
    let mut replies = Vec::new();
    let mut promises = Vec::new();
    for event in [
        button(MouseEventKind::Press),
        button(MouseEventKind::Release),
        key(),
    ] {
        replies.push(Client::enqueue_pdu(&writer, &Default::default(), event).unwrap());
    }
    for expected in [
        button(MouseEventKind::Press),
        button(MouseEventKind::Release),
        key(),
    ] {
        let ReaderMessage::SendPdu { pdu, promise, .. } = reader.try_recv().unwrap();
        assert_eq!(pdu, expected);
        promises.push(promise);
    }
    assert!(reader.try_recv().is_err());
    // The last request can finish first. This must never change input order.
    for (n, promise) in promises.into_iter().enumerate().rev() {
        promise
            .try_send(Ok(Pdu::SendPaste(SendPaste {
                pane_id: n,
                data: String::new(),
            })))
            .unwrap();
    }
    for (n, reply) in replies.into_iter().enumerate() {
        assert!(matches!(block_on(reply).unwrap(),Pdu::SendPaste(r) if r.pane_id==n));
    }
}

#[cfg(all(test, target_os = "macos"))]
mod priority_tests {
    use super::*;
    use libc::qos_class_t::*;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::task::{Context, Wake};

    fn this_thread_class() -> u32 {
        let mut class = QOS_CLASS_UNSPECIFIED;
        let mut relative = 0;
        let err = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
        };
        assert_eq!(err, 0);
        class as u32
    }

    /// The client's end of a connection.  It reports the class of the thread
    /// that reads from it.
    #[derive(Debug)]
    struct Watched(std::os::unix::net::UnixStream, Sender<u32>);
    unsafe impl async_io::IoSafe for Watched {}

    impl AsFd for Watched {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }

    impl Read for Watched {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.1.try_send(this_thread_class()).ok();
            self.0.read(buf)
        }
    }

    impl Write for Watched {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.0.flush()
        }
    }

    fn connection_thread_class(local_domain_id: Option<DomainId>) -> u32 {
        let (tx, rx) = unbounded();
        let (near, mut far) = std::os::unix::net::UnixStream::pair().unwrap();
        let stream = Async::new(Watched(near, tx)).unwrap();
        let config = ClientDomainConfig::Unix(UnixDomain::default());
        let client = Client::new(
            local_domain_id,
            Reconnectable::new(config, Some(Box::new(stream))),
        );
        // The first byte of a length, with more to follow, so the client reads
        // it and then waits for the rest.
        far.write_all(&[0x80]).unwrap();
        let class = rx.recv_blocking().unwrap();
        // Leave the connection open: closing it queues work for a main thread,
        // which this test does not have.
        std::mem::forget((client, far));
        class
    }

    /// The class of the thread that async-io starts for itself.
    fn reactor_thread_class() -> u32 {
        struct Report(Sender<Option<u32>>);
        impl Wake for Report {
            fn wake(self: Arc<Self>) {
                let reactor = thread::current().name() == Some("async-io");
                self.0.try_send(reactor.then(this_thread_class)).ok();
            }
        }
        for _ in 0..100 {
            let (tx, rx) = unbounded();
            let waker = Arc::new(Report(tx)).into();
            let mut timer = smol::Timer::after(Duration::from_millis(1));
            // A timer that was due before the poll calls no waker.
            if Pin::new(&mut timer)
                .poll(&mut Context::from_waker(&waker))
                .is_pending()
            {
                if let Some(class) = rx.recv_blocking().unwrap() {
                    return class;
                }
            }
        }
        panic!("no timer fired on the thread of async-io");
    }

    #[test]
    fn a_domain_raises_the_threads_of_its_connection() {
        assert_eq!(connection_thread_class(None), QOS_CLASS_DEFAULT as u32);
        assert_eq!(reactor_thread_class(), QOS_CLASS_DEFAULT as u32);

        let raised = QOS_CLASS_USER_INTERACTIVE as u32;
        assert_eq!(connection_thread_class(Some(0)), raised);
        assert_eq!(reactor_thread_class(), raised);
        assert_eq!(connection_thread_class(Some(1)), raised);
    }
}
