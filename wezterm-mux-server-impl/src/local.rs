use crate::sessionhandler::Access;
use crate::RequestLog;
use anyhow::{anyhow, Context as _};
use config::{create_user_owned_dirs, UnixDomain};
use promise::spawn::spawn_into_main_thread;
use std::path::{Path, PathBuf};
use wezterm_uds::UnixListener;

pub struct LocalListener {
    listener: UnixListener,
    access: Access,
    path: PathBuf,
}

impl LocalListener {
    fn new(listener: UnixListener, access: Access, path: PathBuf) -> Self {
        Self {
            listener,
            access,
            path,
        }
    }

    /// The listener that takes every request.
    pub fn with_domain(unix_dom: &UnixDomain) -> anyhow::Result<Self> {
        let path = unix_dom.full_access_socket_path();
        let listener = safely_create_sock_path(&path, unix_dom.skip_permissions_check)?;
        Ok(Self::new(listener, Access::Full, path))
    }

    /// The listeners of a server for `unix_dom`. The one that takes every
    /// request is made first, so whoever finds `socket_path` finds both.
    pub fn for_server(unix_dom: &UnixDomain) -> anyhow::Result<Vec<Self>> {
        let mut listeners = vec![Self::with_domain(unix_dom)?];
        if unix_dom.separate_control_socket {
            let path = unix_dom.socket_path();
            let listener = match safely_create_sock_path(&path, unix_dom.skip_permissions_check) {
                Ok(listener) => listener,
                Err(err) => {
                    // Left behind, the control socket's file would say that the
                    // server that has `path` listens on it.
                    let control = unix_dom.control_socket_path();
                    if let Err(err) = std::fs::remove_file(&control) {
                        log::warn!("cannot remove {}: {err:#}", control.display());
                    }
                    return Err(err);
                }
            };
            listeners.push(Self::new(listener, Access::ReadOnly, path));
        } else {
            #[cfg(unix)]
            {
                let left = unix_dom.control_socket_path();
                if let Err(err) = remove_stale_socket(&left) {
                    log::warn!("cannot remove {}: {err:#}", left.display());
                }
            }
        }
        Ok(listeners)
    }

    pub fn run(&mut self) {
        let access = self.access;
        for stream in self.listener.incoming() {
            match stream {
                Ok(stream) => {
                    // The peer may already be gone when the main thread runs.
                    let log = RequestLog::local(&stream, &self.path);
                    spawn_into_main_thread(async move {
                        crate::dispatch::process(stream, access, log)
                            .await
                            .map_err(|e| {
                                log::error!("{:#}", e);
                                e
                            })
                    })
                    .detach();
                }
                Err(err) => {
                    log::error!("accept failed: {}", err);
                    return;
                }
            }
        }
    }
}

/// Take care when setting up the listener socket;
/// we need to be sure that the directory that we create it in
/// is owned by the user and has appropriate file permissions
/// that prevent other users from manipulating its contents.
fn safely_create_sock_path(
    sock_path: &Path,
    skip_permissions_check: bool,
) -> anyhow::Result<UnixListener> {
    log::trace!("setting up {}", sock_path.display());

    let sock_dir = sock_path
        .parent()
        .ok_or_else(|| anyhow!("sock_path {} has no parent dir", sock_path.display()))?;

    create_user_owned_dirs(sock_dir)?;

    #[cfg(unix)]
    {
        use config::running_under_wsl;
        use std::os::unix::fs::PermissionsExt;

        if !running_under_wsl() && !skip_permissions_check {
            // Let's be sure that the ownership looks sane
            let meta = sock_dir.symlink_metadata()?;

            let permissions = meta.permissions();
            if (permissions.mode() & 0o22) != 0 {
                anyhow::bail!(
                    "The permissions for {} are insecure and currently \
                     allow other users to write to it (permissions={:?})",
                    sock_dir.display(),
                    permissions
                );
            }
        }
    }

    // Removing the socket of a server that is still running would leave
    // it running, with all of its panes, where no new client can reach it.
    #[cfg(unix)]
    if is_listening(sock_path)
        .with_context(|| format!("checking whether {} is in use", sock_path.display()))?
    {
        anyhow::bail!(
            "{} is in use by another server; not replacing it",
            sock_path.display()
        );
    }

    // We want to remove the socket if it exists.
    // However, on windows, we can't tell if the unix domain socket
    // exists using the methods on Path, so instead we just unconditionally
    // remove it and see what error occurs.
    match std::fs::remove_file(sock_path) {
        Ok(_) => {}
        Err(err) => match err.kind() {
            std::io::ErrorKind::NotFound => {}
            _ => return Err(err).context(format!("Unable to remove {}", sock_path.display())),
        },
    }

    let listener = UnixListener::bind(sock_path)
        .with_context(|| format!("Failed to bind to {}", sock_path.display()))?;

    config::set_sticky_bit(&sock_path);

    Ok(listener)
}

/// Removes a control socket that nothing listens on. A script takes that socket
/// if its file is there, so a server without one must not leave the file of an
/// earlier server in place.
#[cfg(unix)]
fn remove_stale_socket(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::FileTypeExt;

    match path.symlink_metadata() {
        Ok(meta) if meta.file_type().is_socket() && !is_listening(path)? => {
            std::fs::remove_file(path)?
        }
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    Ok(())
}

/// Whether something accepts connections on the socket at `path`.
/// An error means the probe could not be made at all, in which case
/// binding the path would fail too.
/// The connect does not block, so a server whose backlog is full cannot
/// stall the caller. A connection the system has not refused counts as
/// listening: Linux reports a full backlog as `EAGAIN` (connect(2)).
/// macOS (checked on 26.7) refuses it as it does for a socket file nobody
/// listens on, so there a server with a full backlog is taken for a stale
/// socket and replaced.
#[cfg(unix)]
fn is_listening(path: &Path) -> std::io::Result<bool> {
    use socket2::{Domain, SockAddr, Socket, Type};

    let addr = SockAddr::unix(path)?;
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)?;
    socket.set_nonblocking(true)?;
    Ok(match socket.connect(&addr) {
        Ok(()) => true,
        Err(err) => matches!(
            err.raw_os_error(),
            Some(libc::EAGAIN) | Some(libc::EINPROGRESS)
        ),
    })
}

#[cfg(all(test, unix))]
mod test {
    use super::*;

    #[test]
    fn a_second_server_leaves_a_live_socket_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");

        let first = safely_create_sock_path(&path, false).unwrap();
        let err = safely_create_sock_path(&path, false)
            .err()
            .expect("a second server took the path");
        assert!(err.to_string().contains("in use"), "{err:#}");

        // The path still reaches the first listener.
        let _client = wezterm_uds::UnixStream::connect(&path).unwrap();
        first.accept().unwrap();

        // Once nothing listens, the file left behind is stale and is
        // replaced.
        drop(first);
        assert!(path.exists());
        let _second = safely_create_sock_path(&path, false).unwrap();
    }

    #[test]
    fn a_control_socket_file_means_that_the_server_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let shared = UnixDomain {
            socket_path: Some(dir.path().join("sock")),
            ..UnixDomain::default()
        };
        let separate = UnixDomain {
            separate_control_socket: true,
            ..shared.clone()
        };
        let control = shared.control_socket_path();

        let listeners = LocalListener::for_server(&separate).unwrap();
        let access: Vec<_> = listeners.iter().map(|l| l.access).collect();
        assert_eq!(access, [Access::Full, Access::ReadOnly]);
        assert!(control.exists() && shared.socket_path().exists());

        // The server ends, and the next one has no control socket.
        drop(listeners);
        assert!(control.exists());
        let listeners = LocalListener::for_server(&shared).unwrap();
        let access: Vec<_> = listeners.iter().map(|l| l.access).collect();
        assert_eq!(access, [Access::Full]);
        assert!(shared.socket_path().exists() && !control.exists());

        // One that cannot have the socket of that server leaves no control
        // socket beside it.
        assert!(LocalListener::for_server(&separate).is_err());
        assert!(shared.socket_path().exists() && !control.exists());
        assert!(wezterm_uds::UnixStream::connect(shared.socket_path()).is_ok());
        drop(listeners);

        // A socket that something listens on stays, and so does another file.
        let other = UnixListener::bind(&control).unwrap();
        drop(LocalListener::for_server(&shared).unwrap());
        assert!(control.exists());
        drop(other);
        std::fs::remove_file(&control).unwrap();
        std::fs::write(&control, "").unwrap();
        drop(LocalListener::for_server(&shared).unwrap());
        assert!(control.exists());
    }
}
