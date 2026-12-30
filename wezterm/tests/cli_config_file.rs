//! `wezterm --config-file FILE cli` reaches a server that FILE declares, or
//! none. Sockets of the test's own stand in for the servers.
#![cfg(unix)]

use std::io::ErrorKind;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Server {
    path: PathBuf,
    listener: UnixListener,
}

impl Server {
    fn new(dir: &Path, name: &str) -> Self {
        let path = dir.join(name);
        let listener = UnixListener::bind(&path).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { path, listener }
    }

    fn was_reached(&self) -> bool {
        match self.listener.accept() {
            Ok(_) => true,
            Err(err) if err.kind() == ErrorKind::WouldBlock => false,
            Err(err) => panic!("{err}"),
        }
    }
}

/// Runs `wezterm FLAGS cli list` in a pane of `inherited`, as it were. Returns
/// its error output once it refused, or None as soon as it reached a server.
fn list(flags: &[&str], home: &Path, inherited: &Server, others: &[&Server]) -> Option<String> {
    let log = home.join("stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_wezterm"));
    command
        .args(flags)
        .args(["cli", "--no-auto-start", "--prefer-mux", "list"])
        .env("HOME", home)
        .env("WEZTERM_UNIX_SOCKET", &inherited.path)
        .env_remove("WEZTERM_CONFIG_FILE")
        .stdout(std::process::Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap());
    let mut child = command.spawn().unwrap();
    let limit = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(!others.iter().any(|other| other.was_reached()));
        // Look for the exit first: a connection made before it is then seen.
        let status = child.try_wait().unwrap();
        if inherited.was_reached() {
            let _ = child.kill();
            child.wait().unwrap();
            return None;
        }
        if let Some(status) = status {
            assert_eq!(status.code(), Some(1));
            return Some(std::fs::read_to_string(&log).unwrap());
        }
        assert!(Instant::now() < limit, "neither refused nor connected");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_config_file_never_reaches_a_server_that_it_does_not_declare() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let home = dir.path();
    let (own, second, live) = (
        Server::new(home, "own"),
        Server::new(home, "second"),
        Server::new(home, "live"),
    );
    let config = |name: &str, text: String| {
        let file = home.join(name);
        std::fs::write(&file, text).unwrap();
        file.to_str().unwrap().to_string()
    };
    let domains = config(
        "domains.lua",
        format!(
            "return {{ unix_domains = {{ {{ name = 'a', socket_path = {:?} }}, \
             {{ name = 'b', socket_path = {:?} }} }} }}",
            own.path, second.path
        ),
    );
    let with_file = ["--config-file", domains.as_str()];

    let said = list(&with_file, home, &live, &[&own, &second]).expect("a refusal");
    for path in [&own.path, &second.path, &live.path] {
        assert!(said.contains(path.to_str().unwrap()), "{said}");
    }
    assert_eq!(list(&with_file, home, &own, &[&live]), None);
    assert_eq!(list(&with_file, home, &second, &[&live]), None);

    // Without the option, a domain has no control socket.
    let control = Server::new(home, "own.control");
    assert!(list(&with_file, home, &control, &[&own, &live]).is_some());
    // With it, that socket is as much the domain's own as the other one.
    let separate = config(
        "separate.lua",
        format!(
            "return {{ unix_domains = {{ {{ name = 'a', socket_path = {:?}, \
             separate_control_socket = true }} }} }}",
            own.path
        ),
    );
    let with_file = ["--config-file", separate.as_str()];
    assert_eq!(list(&with_file, home, &control, &[&own, &live]), None);
    assert_eq!(list(&with_file, home, &own, &[&control, &live]), None);
    assert!(list(&with_file, home, &live, &[&own, &control]).is_some());

    // The home folder of the test has no server at the default path.
    let default = config(
        "default.lua",
        "return { unix_domains = { { name = 'unix' } } }".to_string(),
    );
    assert!(list(&["--config-file", &default], home, &live, &[]).is_some());

    // A file that says that there is no server means none, unlike one that says
    // nothing about servers.
    let empty = config("empty.lua", "return { unix_domains = {} }".to_string());
    let said = list(&["--config-file", &empty], home, &live, &[]).expect("a refusal");
    assert!(said.contains("declares no server"), "{said}");

    let broken = config("broken.lua", "return {".to_string());
    let said = list(&["--config-file", &broken], home, &live, &[]).expect("a refusal");
    assert!(said.contains(&broken), "{said}");

    let silent = config("silent.lua", "return {}".to_string());
    assert_eq!(list(&["--config-file", &silent], home, &live, &[]), None);
    assert_eq!(list(&["--skip-config"], home, &live, &[]), None);
    assert_eq!(list(&[], home, &live, &[]), None);
}
