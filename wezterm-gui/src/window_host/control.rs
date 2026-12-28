//! Local control messages never transport pane content, commands or file
//! paths. The one path is the terminal device of a command that keeps a window
//! from being replaced.
//! Each call is a bounded request and response, including repeated polls.
use super::{operate, ClientInner};
use filedescriptor::{poll, pollfd, POLLIN};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::os::unix::{
    fs::{FileTypeExt, MetadataExt, PermissionsExt},
    io::AsRawFd,
    net::{UnixListener, UnixStream},
};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, Weak};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Inspect {
        #[serde(default)]
        retirement: bool,
    },
    Update {
        instance: u64,
        request: u64,
        epoch: u64,
        timeout_ms: u64,
        // A supervisor can pin the inspected installation. Direct callers
        // may request the signed image currently installed at dispatch.
        #[serde(default)]
        expected: Option<[u8; 32]>,
        #[serde(default)]
        leave_fullscreen: bool,
    },
    Query {
        instance: u64,
        request: u64,
        #[serde(default)]
        confirm_unused: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Serving,
    Waiting,
    Staging,
    Submitted,
    Committed,
    AbortedOldRetained,
    ReopenRequired,
    CommitIncomplete,
    OutcomeUnknown,
    NotSubmitted,
    Busy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(super) struct Outcome {
    pub request: u64,
    pub status: Status,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Fullscreen {
    Pending,
    Unchanged,
    Exited,
    Failed,
}

/// Why the window's process cannot be ended without losing something.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(super) struct Blocker {
    pub reason: &'static str,
    /// The terminal device of the command that would end. It tells a caller
    /// which one to look for without naming it here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tty: Option<String>,
}

impl Blocker {
    pub fn of(reason: &'static str) -> Self {
        Self { reason, tty: None }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct Report {
    pub host_pid: u32,
    pub instance: u64,
    pub epoch: Option<u64>,
    pub next_request: u64,
    pub domain: String,
    pub host_build: &'static str,
    pub engine_build: String,
    pub installation: String,
    pub host_fingerprint: &'static str,
    pub engine_fingerprint: String,
    pub generation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fullscreen: Option<Fullscreen>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activated_at_ms: Option<u64>,
    pub renderer_pid: Option<u32>,
    pub views: usize,
    // A normal inspection or a cached decision cannot authorize retirement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retirement_safe: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retirement_blocker: Option<Blocker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retirement_held: Option<bool>,
    #[serde(flatten)]
    pub result: Outcome,
}

impl Report {
    pub fn new(instance: u64, domain: &str, installation: String) -> Self {
        Self {
            host_pid: std::process::id(),
            instance,
            epoch: None,
            next_request: 1,
            domain: domain.to_owned(),
            host_build: wezterm_version::wezterm_version(),
            engine_build: wezterm_version::wezterm_version().to_owned(),
            installation,
            host_fingerprint: super::host_fingerprint(),
            engine_fingerprint: super::ENGINE_FINGERPRINT.to_owned(),
            generation: 0,
            fullscreen: None,
            activated_at_ms: None,
            renderer_pid: None,
            views: 0,
            retirement_safe: None,
            retirement_blocker: None,
            retirement_held: None,
            result: Outcome::SERVING,
        }
    }
}

impl Outcome {
    pub const SERVING: Self = Self {
        request: 0,
        status: Status::Serving,
        reason: "active window host",
    };

    pub fn unknown(request: u64) -> Self {
        Self {
            request,
            status: Status::OutcomeUnknown,
            reason: "no matching host decision",
        }
    }
}

// A caller may need to recover a lost reply while a synchronous callback
// occupies AppKit. Inspect follows the live worker and transport, while
// retries of the latest completed request describe its original decision.
struct Published {
    report: Report,
    decision: Option<Report>,
    client: Weak<ClientInner>,
    // The transport can return before AppKit dispatches an update.
    // During that interval the published next number is still in use.
    queued: bool,
}

impl Published {
    fn read(&self, action: Action) -> Report {
        let mut reply = self.report.clone();
        reply.epoch = self
            .client
            .upgrade()
            .and_then(|v| v.client.connection_epoch());
        match action {
            Action::Inspect { .. } => {
                reply.result = Outcome::SERVING;
                reply.retirement_safe = None;
                reply.retirement_blocker = None;
                reply.retirement_held = None;
            }
            Action::Query {
                instance,
                request,
                confirm_unused: true,
            } if !self.queued
                && instance == reply.instance
                && request != 0
                && request == reply.next_request =>
            {
                reply.result = Outcome {
                    request,
                    status: Status::NotSubmitted,
                    reason: "no update admitted for this request",
                };
            }
            Action::Query {
                instance, request, ..
            }
            | Action::Update {
                instance, request, ..
            } => {
                if instance != reply.instance || request == 0 || request != reply.result.request {
                    reply.result = Outcome::unknown(request);
                } else if let Some(decision) = &self.decision {
                    reply = decision.clone();
                    // An explicit exit completes independently of presentation.
                    reply.fullscreen = self.report.fullscreen;
                }
            }
        }
        if reply.result != self.report.result {
            reply.fullscreen = None;
        }
        reply
    }
}

pub(super) struct Endpoint {
    published: Arc<Mutex<Published>>,
    path: PathBuf,
    inode: u64,
}

fn bind_control(path: &std::path::Path) -> std::io::Result<UnixListener> {
    use std::io::ErrorKind::{AddrInUse, ConnectionRefused};
    let error = match UnixListener::bind(path) {
        Err(e) if e.kind() == AddrInUse => e,
        result => return result,
    };
    // A force-quit can strand the old PID's socket. Do not displace a
    // listener or follow a link, even in our private runtime directory.
    let old = std::fs::symlink_metadata(path)?;
    if !old.file_type().is_socket()
        || old.uid() != unsafe { libc::geteuid() }
        || old.nlink() != 1
        || old.mode() & 0o777 != 0o600
        || !matches!(UnixStream::connect(path),Err(e) if e.kind()==ConnectionRefused)
    {
        return Err(error);
    }
    let current = std::fs::symlink_metadata(path)?;
    if current.dev() != old.dev() || current.ino() != old.ino() {
        return Err(error);
    }
    std::fs::remove_file(path)?;
    UnixListener::bind(path)
}

impl Endpoint {
    pub fn publish(&self, report: Report, client: Weak<ClientInner>) {
        let mut current = self.published.lock().unwrap();
        if current.report.result.request != report.result.request {
            current.decision = None;
        }
        if current.decision.is_none()
            && matches!(
                report.result.status,
                Status::Committed
                    | Status::AbortedOldRetained
                    | Status::ReopenRequired
                    | Status::CommitIncomplete
            )
        {
            current.decision = Some(report.clone());
        }
        current.report = report;
        current.client = client;
    }

    pub fn open(report: Report) -> anyhow::Result<Self> {
        let path = config::RUNTIME_DIR.join(format!("engine-control-{}", std::process::id()));
        let listener = bind_control(&path)?;
        let published = Arc::new(Mutex::new(Published {
            report,
            client: Weak::new(),
            decision: None,
            queued: false,
        }));
        let owner = Self {
            published: Arc::clone(&published),
            inode: std::fs::symlink_metadata(&path)?.ino(),
            path,
        };
        std::fs::set_permissions(&owner.path, std::fs::Permissions::from_mode(0o600))?;
        std::thread::Builder::new()
            .name("gui-update".into())
            .spawn(move || {
                let mut retirement = Retirement::default();
                for socket in listener.incoming().flatten() {
                    let _ = handle(socket, &published, &mut retirement);
                }
            })?;
        Ok(owner)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn read_action(mut stream: &UnixStream, limit: Duration) -> anyhow::Result<Action> {
    // Read a complete request even after the caller exits. One deadline
    // bounds all fragments, including a peer that sends one byte at a time.
    let deadline = std::time::Instant::now() + limit;
    let mut buffer = [0u8; 4096];
    let mut used = 0;
    let mut fd = [pollfd {
        fd: stream.as_raw_fd(),
        events: POLLIN,
        revents: 0,
    }];
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        anyhow::ensure!(
            !left.is_zero() && poll(&mut fd, Some(left))? != 0 && fd[0].revents & POLLIN != 0,
            "control request timed out"
        );
        let count = stream.read(&mut buffer[used..])?;
        anyhow::ensure!(count > 0, "incomplete control request");
        let end = used + count;
        if buffer[used..end].contains(&b'\n') {
            anyhow::ensure!(
                buffer[end - 1] == b'\n' && !buffer[..end - 1].contains(&b'\n'),
                "extra request"
            );
            return Ok(serde_json::from_slice(&buffer[..end])?);
        }
        anyhow::ensure!(end < buffer.len(), "oversize control request");
        used = end;
    }
}

type SpawnGuard = smol::lock::RwLockWriteGuard<'static, ()>;

// The supervisor may need a fresh inspection before a second signal.
// Keep the same reservation across both checks. The control thread keeps
// only a weak reference, so disconnection still releases the last guard.
#[derive(Default)]
struct Retirement {
    requester: libc::pid_t,
    held: Weak<SpawnGuard>,
}

impl Retirement {
    fn reserve(&mut self, requester: libc::pid_t) -> Option<Arc<SpawnGuard>> {
        if let Some(guard) = self.held.upgrade() {
            return (self.requester == requester).then_some(guard);
        }
        let guard = Arc::new(mux::domain::reserve_local_spawns()?);
        self.requester = requester;
        self.held = Arc::downgrade(&guard);
        Some(guard)
    }
}

fn peer_pid(stream: &UnixStream) -> anyhow::Result<libc::pid_t> {
    let mut pid: libc::pid_t = 0;
    let size = std::mem::size_of_val(&pid) as libc::socklen_t;
    let mut len = size;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    anyhow::ensure!(
        result == 0 && len == size && pid > 0,
        "unknown retirement requester"
    );
    Ok(pid)
}

fn handle(
    mut stream: UnixStream,
    published: &Arc<Mutex<Published>>,
    retirement: &mut Retirement,
) -> anyhow::Result<()> {
    let mut uid = 0;
    let mut gid = 0;
    anyhow::ensure!(
        unsafe {
            libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == libc::geteuid()
        },
        "unknown client"
    );
    let limit = Duration::from_secs(2);
    let action = read_action(&stream, limit)?;
    let action = match action {
        Action::Update {
            instance, request, ..
        } => {
            let mut snapshot = published.lock().unwrap();
            if snapshot.queued
                || (instance == snapshot.report.instance
                    && request != 0
                    && request == snapshot.report.result.request)
            {
                Action::Query {
                    instance,
                    request,
                    confirm_unused: false,
                }
            } else {
                snapshot.queued = true;
                action
            }
        }
        _ => action,
    };
    let reservation = if matches!(action, Action::Inspect { retirement: true }) {
        retirement.reserve(peer_pid(&stream)?)
    } else {
        None
    };
    let read = || published.lock().unwrap().read(action);
    let mut response = if matches!(
        action,
        Action::Update { .. } | Action::Inspect { retirement: true }
    ) {
        let received = std::time::Instant::now();
        let (tx, rx) = mpsc::sync_channel(1);
        let state = Arc::clone(published);
        promise::spawn::spawn_into_main_thread(async move {
            let mut reply = None;
            operate(|host| {
                reply = match action {
                    Action::Update {
                        instance,
                        request,
                        epoch,
                        timeout_ms,
                        expected,
                        leave_fullscreen,
                    } => Some(host.update(
                        instance,
                        request,
                        epoch,
                        received,
                        Duration::from_millis(timeout_ms),
                        expected,
                        leave_fullscreen,
                    )),
                    Action::Inspect { retirement: true } if host.leaving.is_none() => {
                        Some(host.inspect_for_retirement())
                    }
                    _ => None,
                };
            });
            // Clear admission only after publishing the result. A delayed
            // acknowledgement cannot make an accepted ticket reusable.
            if matches!(action, Action::Update { .. }) {
                state.lock().unwrap().queued = false;
            }
            if let Some(reply) = reply {
                let _ = tx.send(reply);
            }
        })
        .detach();
        rx.recv_timeout(limit).unwrap_or_else(|_| read())
    } else {
        read()
    };
    if response.retirement_safe == Some(true) {
        if let Some(reservation) = reservation {
            hold_until_disconnect(&stream, reservation)?;
            response.retirement_held = Some(true);
        } else {
            response.retirement_safe = Some(false);
            response.retirement_blocker = Some(Blocker::of("local commands reserved or starting"));
        }
    }
    stream.set_write_timeout(Some(limit))?;
    let mut bytes = serde_json::to_vec(&response)?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    Ok(())
}

fn hold_until_disconnect(stream: &UnixStream, reservation: Arc<SpawnGuard>) -> anyhow::Result<()> {
    // A failed inspection or a client crash closes this connection.
    // A successful retry may still hold another reference.
    let peer = smol::Async::new(stream.try_clone()?)?;
    smol::spawn(async move {
        // Readiness can be spurious. Only EOF, a disconnected peer
        // or a protocol violation ends the single inspection.
        let _ = peer.read_with(|mut fd| fd.read(&mut [0u8; 1])).await;
        drop(reservation);
    })
    .detach();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_live_requester_can_recheck_while_holding_the_spawn_guard() {
        static SPAWN: smol::lock::RwLock<()> = smol::lock::RwLock::new(());
        let first = Arc::new(SPAWN.try_write().unwrap());
        let mut held = Retirement {
            requester: 42,
            held: Arc::downgrade(&first),
        };
        assert!(held.reserve(55).is_none());
        let next = held.reserve(42).unwrap();
        assert!(Arc::ptr_eq(&first, &next));
        drop(first);
        assert!(SPAWN.try_read().is_none());
        drop(next);
        assert!(SPAWN.try_read().is_some());
    }

    #[test]
    fn the_retirement_guard_ends_with_the_requesting_connection() {
        let (peer, client) = UnixStream::pair().unwrap();
        let guard = Arc::new(mux::domain::reserve_local_spawns().unwrap());
        hold_until_disconnect(&peer, guard).unwrap();
        drop(peer);
        assert!(mux::domain::reserve_local_spawns().is_none());
        drop(client);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while mux::domain::reserve_local_spawns().is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_mode_change_is_explicit_and_cannot_be_requested_by_polling() {
        let request = |s: &str| serde_json::from_str::<Action>(s);
        let update = r#"{"op":"update","request":1,"epoch":2,"instance":1,"timeout_ms":30}"#;
        assert!(matches!(
            request(update).unwrap(),
            Action::Update {
                leave_fullscreen: false,
                ..
            }
        ));
        let explicit = update.replace('}', r#","leave_fullscreen":true}"#);
        assert!(matches!(
            request(&explicit).unwrap(),
            Action::Update {
                leave_fullscreen: true,
                ..
            }
        ));
        assert!(
            request(r#"{"op":"query","request":1,"instance":1,"leave_fullscreen":true}"#).is_err()
        );
    }

    #[test]
    fn renderer_recovery_does_not_rewrite_a_receipt() {
        let admitted = Report::new(42, "test", String::new());
        let endpoint = Endpoint {
            published: Arc::new(Mutex::new(Published {
                report: admitted.clone(),
                client: Weak::new(),
                decision: None,
                queued: false,
            })),
            inode: 0,
            path: PathBuf::new(),
        };
        let mut result = Report {
            result: Outcome {
                request: 1,
                status: Status::Committed,
                reason: "presented",
            },
            next_request: 2,
            generation: 5,
            fullscreen: Some(Fullscreen::Pending),
            renderer_pid: Some(33),
            epoch: Some(3),
            ..admitted
        };
        endpoint.publish(result.clone(), Weak::new());
        result.generation = 0;
        result.fullscreen = Some(Fullscreen::Failed);
        result.renderer_pid = None;
        result.epoch = None;
        endpoint.publish(result.clone(), Weak::new());
        let read = |action| endpoint.published.lock().unwrap().read(action);
        let query = Action::Query {
            instance: 42,
            request: 1,
            confirm_unused: false,
        };
        for action in [
            query,
            Action::Update {
                instance: 42,
                request: 1,
                epoch: 3,
                timeout_ms: 500,
                expected: None,
                leave_fullscreen: false,
            },
        ] {
            let receipt = read(action);
            assert_eq!(receipt.result, result.result);
            assert_eq!(receipt.fullscreen, Some(Fullscreen::Failed));
            assert_eq!(
                (receipt.generation, receipt.renderer_pid, receipt.epoch),
                (5, Some(33), Some(3))
            );
        }
        let serving = read(Action::Inspect { retirement: false });
        assert_eq!(
            (serving.generation, serving.renderer_pid, serving.epoch),
            (0, None, None)
        );
        result.next_request = 3;
        result.result.request = 2;
        result.result.status = Status::Waiting;
        endpoint.publish(result, Weak::new());
        assert_eq!(read(query).result, Outcome::unknown(1));
    }

    #[test]
    fn only_the_matching_ticket_recovers_a_decision() {
        let result = Outcome {
            request: 7,
            status: Status::Committed,
            reason: "presented",
        };
        let published = Published {
            report: Report {
                result,
                epoch: Some(3),
                ..Report::new(42, "test", String::new())
            },
            client: Weak::new(),
            decision: None,
            queued: false,
        };
        let read = |instance, request| {
            published.read(Action::Query {
                instance,
                request,
                confirm_unused: false,
            })
        };
        assert_eq!(read(42, 7).result, result);
        assert_eq!(read(42, 7).epoch, None);
        assert_eq!(read(42, 6).result, Outcome::unknown(6));
        assert_eq!(read(43, 7).result, Outcome::unknown(7));
        assert_eq!(
            published.read(Action::Inspect { retirement: false }).result,
            Outcome::SERVING
        );
        assert_eq!(
            published
                .read(Action::Inspect { retirement: true })
                .retirement_safe,
            None
        );
        assert_eq!(read(42, 7).result, result);
    }

    #[test]
    fn a_reply_says_what_is_in_the_way_only_when_it_was_looked_for() {
        let blocked = |blocker| Report {
            retirement_safe: Some(false),
            retirement_blocker: Some(blocker),
            ..Report::new(42, "test", String::new())
        };
        let sent = |report: &Report| serde_json::to_value(report).unwrap();
        let command = blocked(Blocker {
            tty: Some("/dev/ttys001".into()),
            ..Blocker::of("command overlay")
        });
        assert_eq!(
            sent(&command)["retirement_blocker"],
            serde_json::json!({"reason": "command overlay", "tty": "/dev/ttys001"})
        );
        assert_eq!(
            sent(&blocked(Blocker::of("window closed")))["retirement_blocker"],
            serde_json::json!({"reason": "window closed"})
        );
        let published = Published {
            report: command,
            client: Weak::new(),
            decision: None,
            queued: false,
        };
        let cached = published.read(Action::Inspect { retirement: true });
        assert_eq!(cached.retirement_blocker, None);
        assert!(sent(&cached).get("retirement_blocker").is_none());
    }

    #[test]
    fn only_an_explicit_live_inspection_can_check_retirement() {
        let normal = serde_json::from_str::<Action>(r#"{"op":"inspect"}"#).unwrap();
        assert!(matches!(normal, Action::Inspect { retirement: false }));
        let check =
            serde_json::from_str::<Action>(r#"{"op":"inspect","retirement":true}"#).unwrap();
        assert!(matches!(check, Action::Inspect { retirement: true }));
        assert!(
            serde_json::from_str::<Action>(r#"{"op":"inspect","retirement_safe":true}"#).is_err()
        );
    }

    #[test]
    fn a_request_can_be_unused_only_before_dispatch_to_the_main_loop() {
        let mut current = Published {
            report: Report::new(4, "term", String::new()),
            client: Weak::new(),
            decision: None,
            queued: false,
        };
        let request = Action::Query {
            instance: 4,
            request: 1,
            confirm_unused: true,
        };
        assert_eq!(current.read(request).result.status, Status::NotSubmitted);
        current.queued = true;
        assert_eq!(current.read(request).result.status, Status::OutcomeUnknown);
        current.report.next_request = 2;
        current.queued = false;
        assert_eq!(current.read(request).result.status, Status::OutcomeUnknown);
        for (instance, id) in [(4, 3), (5, 2)] {
            let q = Action::Query {
                instance,
                request: id,
                confirm_unused: true,
            };
            assert_eq!(current.read(q).result.status, Status::OutcomeUnknown);
        }
    }

    #[test]
    fn only_an_abandoned_private_socket_can_be_replaced() {
        let directory = tempfile::tempdir_in("/tmp").unwrap();
        let address = directory.path().join("socket");
        let old = bind_control(&address).unwrap();
        std::fs::set_permissions(&address, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(bind_control(&address).is_err());
        assert!(UnixStream::connect(&address).is_ok());
        drop(old);
        let new =
            bind_control(&address).expect("stale control socket prevented startup after pid reuse");
        assert!(UnixStream::connect(&address).is_ok());
        drop(new);
        std::fs::set_permissions(&address, std::fs::Permissions::from_mode(0o660)).unwrap();
        assert!(bind_control(&address).is_err());
        let alias = directory.path().join("alias");
        std::os::unix::fs::symlink(&address, &alias).unwrap();
        assert!(bind_control(&alias).is_err());
        assert!(alias.is_symlink());
        let other = directory.path().join("other");
        std::fs::write(&other, b"untouched").unwrap();
        assert!(bind_control(&other).is_err());
        assert_eq!(std::fs::read(&other).unwrap(), b"untouched");
    }

    #[test]
    fn complete_request_survives_caller_exit() {
        let (mut caller, server) = UnixStream::pair().unwrap();
        caller.write_all(b"{\"op\":\"update\",\"instance\":1,\"epoch\":1,\"request\":12,\"timeout_ms\":2000}\n").unwrap();
        drop(caller);
        assert!(matches!(
            read_action(&server, Duration::from_secs(2)).unwrap(),
            Action::Update { request: 12, .. }
        ));
    }

    #[test]
    fn rejects_truncated_or_batched_requests() {
        for data in [
            b"{\"op\":\"inspect\"}".as_slice(),
            b"{\"op\":\"inspect\"}\n{}\n",
            &[b' '; 4096],
        ] {
            let (mut caller, server) = UnixStream::pair().unwrap();
            caller.write_all(data).unwrap();
            drop(caller);
            assert!(read_action(&server, Duration::from_secs(2)).is_err());
        }
        let (_idle, server) = UnixStream::pair().unwrap();
        assert!(read_action(&server, Duration::from_millis(10)).is_err());
    }

    #[test]
    fn cannot_supply_an_image_path_or_claim_success() {
        let valid = br#"{"op":"update","instance":123,"request":1,"epoch":42,"timeout_ms":400}"#;
        assert!(serde_json::from_slice::<Action>(valid).is_ok());
        for bad in [
            r#"{"op":"update","instance":123,"request":1,"epoch":42,"timeout_ms":400,"path":"untrusted"}"#,
            r#"{"op":"update","instance":123,"request":1,"epoch":42,"timeout_ms":400,"status":"committed"}"#,
            r#"{"op":"update","request":1,"epoch":42,"timeout_ms":400}"#,
            r#"{"op":"update","instance":123,"request":1,"timeout_ms":400}"#,
            r#"{"op":"launch"}"#,
        ] {
            assert!(serde_json::from_str::<Action>(bad).is_err());
        }
    }
}
