//! Capture the peer on the listener thread, select ids on the main thread,
//! and leave formatting and file I/O to a single writer for this process.
use chrono::{DateTime, Local, SecondsFormat};
use codec::{Pdu, RequestLogPolicy};
use mux::pane::PaneId;
use mux::tab::TabId;
use mux::window::WindowId;
use serde::{Serialize, Serializer};
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;
use wezterm_uds::UnixStream;

// A non-UTF-8 executable or socket name must not cost us the entire record.
struct LogPath(PathBuf);

impl Serialize for LogPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0.display())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Endpoint {
    Socket(LogPath),
    TlsPeer(SocketAddr),
}

#[derive(Serialize)]
struct Process {
    pid: u32,
    #[cfg_attr(target_os = "macos", serde(rename = "start_unix_us"))]
    #[cfg_attr(target_os = "linux", serde(rename = "start_ticks_since_boot"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    executable: Option<LogPath>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pane_id: Option<PaneId>,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn peer_pid(stream: &UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;

    #[cfg(target_os = "macos")]
    let (level, option, mut cred) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID, 0 as libc::pid_t);
    #[cfg(target_os = "linux")]
    let (level, option, mut cred) = (
        libc::SOL_SOCKET,
        libc::SO_PEERCRED,
        libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        },
    );

    let size = std::mem::size_of_val(&cred) as libc::socklen_t;
    let mut len = size;
    // The option determines the type of the output buffer on each platform.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            level,
            option,
            &mut cred as *mut _ as *mut _,
            &mut len,
        )
    };
    if result != 0 || len != size {
        return None;
    }
    #[cfg(target_os = "macos")]
    let pid = cred;
    #[cfg(target_os = "linux")]
    let pid = cred.pid;
    (pid > 0).then_some(pid as u32)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn processes(stream: &UnixStream) -> Vec<Process> {
    use mux::localpane::LocalPane;
    use procinfo::LocalProcessInfo;

    let mut chain = vec![];
    let mut next = peer_pid(stream);
    // Keep the kernel's pid even if a short-lived client has already exited.
    while let Some(pid) = next {
        let info = LocalProcessInfo::parent_and_start_time(pid);
        chain.push(Process {
            pid,
            start: info.map(|(_, start)| start),
            executable: LocalProcessInfo::executable_path(pid).map(LogPath),
            pane_id: None,
        });
        if pid == 1 || pid == std::process::id() || chain.len() == 12 {
            break;
        }
        next = info.map(|(parent, _)| parent).filter(|&parent| parent != 0);
    }

    if let Some(mux) = mux::Mux::try_get() {
        for pane in mux.iter_panes() {
            if let Some(pid) = pane
                .downcast_ref::<LocalPane>()
                .and_then(LocalPane::root_pid)
            {
                if let Some(process) = chain.iter_mut().find(|p| p.pid == pid) {
                    process.pane_id = Some(pane.pane_id());
                }
            }
        }
    }
    chain
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn processes(_stream: &UnixStream) -> Vec<Process> {
    vec![]
}

#[derive(Serialize)]
struct Source {
    connection: usize,
    #[serde(flatten)]
    endpoint: Endpoint,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    processes: Vec<Process>,
}

// The only projection from a request. The name is a static protocol name.
// In particular there is nowhere to put text, input sizes or client ids.
#[derive(Clone, Copy, Serialize)]
struct Request {
    request: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pane_id: Option<PaneId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_pane_id: Option<PaneId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tab_id: Option<TabId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    window_id: Option<WindowId>,
}

impl Request {
    fn from_pdu(pdu: &Pdu) -> Self {
        use codec::*;
        let mut request = Self {
            request: pdu.pdu_name(),
            pane_id: None,
            move_pane_id: None,
            tab_id: None,
            window_id: None,
        };
        match pdu {
            Pdu::KillPane(KillPane { pane_id })
            | Pdu::WriteToPane(WriteToPane { pane_id, .. })
            | Pdu::SendKeyDown(SendKeyDown { pane_id, .. })
            | Pdu::SendMouseEvent(SendMouseEvent { pane_id, .. })
            | Pdu::SendPaste(SendPaste { pane_id, .. })
            | Pdu::SetPalette(SetPalette { pane_id, .. })
            | Pdu::SetFocusedPane(SetFocusedPane { pane_id })
            | Pdu::AdjustPaneSize(AdjustPaneSize { pane_id, .. })
            | Pdu::ActivatePaneDirection(ActivatePaneDirection { pane_id, .. })
            | Pdu::EraseScrollbackRequest(EraseScrollbackRequest { pane_id, .. }) => {
                request.pane_id = Some(*pane_id);
            }
            Pdu::Resize(Resize {
                pane_id,
                containing_tab_id,
                ..
            })
            | Pdu::SetPaneZoomed(SetPaneZoomed {
                pane_id,
                containing_tab_id,
                ..
            }) => {
                request.pane_id = Some(*pane_id);
                request.tab_id = Some(*containing_tab_id);
            }
            Pdu::SplitPane(split) => {
                request.pane_id = Some(split.pane_id);
                request.move_pane_id = split.move_pane_id;
            }
            Pdu::MovePaneToNewTab(moved) => {
                request.pane_id = Some(moved.pane_id);
                request.window_id = moved.window_id;
            }
            Pdu::SpawnV2(spawn) => request.window_id = spawn.window_id,
            Pdu::TabTitleChanged(title) => request.tab_id = Some(title.tab_id),
            Pdu::WindowTitleChanged(WindowTitleChanged { window_id, .. })
            | Pdu::SetWindowName(SetWindowName { window_id, .. })
            | Pdu::SetWindowWorkspace(SetWindowWorkspace { window_id, .. })
            | Pdu::SetWindowTabOrder(SetWindowTabOrder { window_id, .. }) => {
                request.window_id = Some(*window_id);
            }
            _ => {}
        }
        request
    }
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
enum Status {
    Taken,
    Refused,
    Failed,
    Opened { new_pane_id: PaneId },
}

pub struct RequestLog {
    source: Arc<Source>,
    queue: Queue,
    input: HashSet<PaneId>,
}

impl RequestLog {
    pub(crate) fn local(stream: &UnixStream, path: &Path) -> Option<Self> {
        if !config::configuration().log_mux_requests {
            return None;
        }
        Self::new(
            Endpoint::Socket(LogPath(path.to_owned())),
            processes(stream),
        )
    }

    pub fn tls(stream: &TcpStream) -> Option<Self> {
        if !config::configuration().log_mux_requests {
            return None;
        }
        Self::new(Endpoint::TlsPeer(stream.peer_addr().ok()?), vec![])
    }

    fn new(endpoint: Endpoint, processes: Vec<Process>) -> Option<Self> {
        static OUTPUT: OnceLock<Option<Queue>> = OnceLock::new();
        let queue = OUTPUT.get_or_init(Queue::start).as_ref()?.clone();
        Some(Self::with_queue(endpoint, processes, queue))
    }

    fn with_queue(endpoint: Endpoint, processes: Vec<Process>, queue: Queue) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        Self {
            source: Arc::new(Source {
                connection: NEXT.fetch_add(1, Ordering::Relaxed),
                endpoint,
                processes,
            }),
            queue,
            input: HashSet::new(),
        }
    }

    pub(crate) fn begin(&mut self, pdu: &Pdu, refused: bool) -> Option<Pending> {
        let policy = pdu.request_log_policy();
        if !refused && policy == RequestLogPolicy::Never {
            return None;
        }
        let request = Request::from_pdu(pdu);
        if !refused
            && policy == RequestLogPolicy::FirstInput
            && !self.input.insert(request.pane_id?)
        {
            return None;
        }

        let pending = Pending {
            queue: self.queue.clone(),
            source: Arc::clone(&self.source),
            request,
        };
        if refused {
            pending.record(Status::Refused);
            None
        } else {
            pending.record(Status::Taken);
            Some(pending)
        }
    }
}

pub(crate) struct Pending {
    queue: Queue,
    source: Arc<Source>,
    request: Request,
}

impl Pending {
    fn record(&self, status: Status) {
        let entry = Entry {
            time: SystemTime::now(),
            source: Arc::clone(&self.source),
            request: self.request,
            status,
            dropped: None,
        };
        if self.queue.tx.try_send(entry).is_err() {
            self.queue.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn finish(&self, result: &anyhow::Result<Pdu>) {
        match result {
            Err(_) | Ok(Pdu::ErrorResponse(_)) => self.record(Status::Failed),
            // A split can also move an existing pane.
            Ok(Pdu::SpawnResponse(opened)) if self.request.move_pane_id.is_none() => {
                self.record(Status::Opened {
                    new_pane_id: opened.pane_id,
                });
            }
            _ => {}
        }
    }
}

#[derive(Serialize)]
struct Entry {
    #[serde(serialize_with = "timestamp")]
    time: SystemTime,
    #[serde(flatten)]
    source: Arc<Source>,
    #[serde(flatten)]
    request: Request,
    #[serde(flatten)]
    status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    dropped: Option<usize>,
}

fn timestamp<S: Serializer>(time: &SystemTime, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(
        &DateTime::<Local>::from(*time).to_rfc3339_opts(SecondsFormat::Millis, false),
    )
}

#[derive(Clone)]
struct Queue {
    tx: SyncSender<Entry>,
    lost: Arc<AtomicUsize>,
}

impl Queue {
    fn start() -> Option<Self> {
        // Leave room for a burst of closes even if every one fails.
        let (tx, rx) = sync_channel(1024);
        let lost = Arc::new(AtomicUsize::new(0));
        let queue = Self {
            tx,
            lost: Arc::clone(&lost),
        };
        if std::thread::Builder::new()
            .name("mux request log".into())
            .spawn(move || {
                // The GUI prunes files with "-log-" in this directory after a week.
                let path = config::RUNTIME_DIR
                    .join(format!("mux-request-log-{}.jsonl", std::process::id()));
                write_entries(rx, &lost, &path);
            })
            .is_err()
        {
            log::error!("Cannot start the mux request log writer");
            return None;
        }
        Some(queue)
    }
}

fn write_entries(rx: Receiver<Entry>, lost: &AtomicUsize, path: &Path) {
    let mut warned = false;
    for mut entry in rx {
        let count = lost.swap(0, Ordering::Relaxed);
        entry.dropped = (count > 0).then_some(count);
        let failed = append(path, &entry).is_err();
        if failed {
            lost.fetch_add(count + 1, Ordering::Relaxed);
        }
        if !warned && (failed || count > 0) {
            log::error!("Dropping mux request log entries");
            warned = true;
        }
    }
}

fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        // If all sockets live elsewhere, nothing has created the runtime
        // directory yet. Do this on the writer thread, on first use.
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            config::create_user_owned_dirs(path.parent().ok_or(err)?).map_err(io::Error::other)?;
            options.open(path)?
        }
        result => result?,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if meta.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
    }
    Ok(file)
}

fn append(path: &Path, entry: &Entry) -> io::Result<()> {
    const LIMIT: u64 = 5_000_000;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut file = open(path)?;
    let mut len = file.metadata()?.len();
    if len + line.len() as u64 > LIMIT {
        drop(file);
        std::fs::rename(path, path.with_extension("jsonl.1"))?;
        file = open(path)?;
        len = 0;
    }
    if let Err(err) = file.write_all(&line) {
        // A short write (e.g. disk full) must not prefix the next JSON object.
        let _ = file.set_len(len);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
