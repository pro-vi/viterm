//! Starts the real mux server and compares what it logs about its priority with
//! what the kernel reports for it.
#![cfg(target_os = "macos")]

use std::ffi::CStr;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const PRIO_DARWIN_ROLE: i32 = 6; // XNU's sys/resource_private.h
const REPORT: &str = "WEZTERM_TEST_REPORT";
const TEST_PID: &str = "WEZTERM_TEST_PID";

const A_LINE: &str = "a line about the priority in the log";

/// Only a test that has already failed waits this long.
const GIVE_UP: Duration = Duration::from_secs(120);

fn wait_for<T>(what: &str, mut get: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = get() {
            return value;
        }
        assert!(start.elapsed() < GIVE_UP, "gave up waiting for {}", what);
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn role(pid: i32) -> i32 {
    unsafe { libc::getpriority(PRIO_DARWIN_ROLE, pid as _) }
}

struct Thread {
    handle: u64,
    name: String,
    /// Its base priority
    priority: i32,
}

/// The threads of a process, the main thread first
fn threads(pid: i32) -> Vec<Thread> {
    const PROC_PIDLISTTHREADS: i32 = 6; // sys/proc_info.h
    let mut handles = [0u64; 256];
    let size = std::mem::size_of_val(&handles) as i32;
    let len =
        unsafe { libc::proc_pidinfo(pid, PROC_PIDLISTTHREADS, 0, handles.as_mut_ptr() as _, size) };
    let count = len as usize / std::mem::size_of::<u64>();
    let mut threads = vec![];
    for (index, &handle) in handles[..count].iter().enumerate() {
        let mut info: libc::proc_threadinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        let len = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTHREADINFO,
                handle,
                &mut info as *mut _ as _,
                size,
            )
        };
        if len == size {
            // Whether Rust names the main thread depends on its version.
            let name = match index {
                0 => "main".into(),
                _ => unsafe { CStr::from_ptr(info.pth_name.as_ptr()) }.to_string_lossy(),
            };
            threads.push(Thread {
                handle,
                name: name.into_owned(),
                priority: info.pth_priority,
            });
        }
    }
    threads
}

/// A mux server with a home folder of its own.  Its one pane runs
/// `program_in_a_pane`.
struct Server {
    dir: TempDir,
}

impl Server {
    fn start(launcher: &[&str], args: &[&str], interactive_priority: bool) -> Self {
        let server = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        // The server reloads at every change in this folder, so keep other files out.
        fs::create_dir(server.path("config")).unwrap();
        server.configure(interactive_priority, 0);

        let mut argv = launcher.to_vec();
        argv.push(env!("CARGO_BIN_EXE_wezterm-mux-server"));
        argv.extend(args);
        let log = fs::File::create(server.path("log")).unwrap();
        let mut child = Command::new(argv[0])
            .args(&argv[1..])
            .arg("--config-file")
            .arg(server.path("config/wezterm.lua"))
            .env_clear()
            .env("HOME", server.dir.path())
            .env("PATH", "/usr/bin:/bin")
            .env(REPORT, server.path("report"))
            .env(TEST_PID, std::process::id().to_string())
            .stderr(log)
            .spawn()
            .unwrap();
        if args.contains(&"--daemonize") {
            child.wait().unwrap();
        } else {
            fs::write(server.path("pid"), child.id().to_string()).unwrap();
        }
        server
    }

    fn path(&self, name: &str) -> std::path::PathBuf {
        self.dir.path().join(name)
    }

    fn configure(&self, interactive_priority: bool, scrollback_lines: usize) {
        let config = format!(
            r#"
            local dir = {dir:?}
            local loaded = io.open(dir .. '/loaded', 'a')
            loaded:write('x')
            loaded:close()
            return {{
              mux_server_interactive_priority = {interactive_priority},
              scrollback_lines = {scrollback_lines},
              default_prog = {{ {test:?}, '--exact', 'program_in_a_pane', '--nocapture' }},
              unix_domains = {{ {{ name = 'test', socket_path = dir .. '/socket' }} }},
              daemon_options = {{
                pid_file = dir .. '/pid',
                stdout = dir .. '/log',
                stderr = dir .. '/log',
              }},
            }}"#,
            dir = self.dir.path(),
            test = std::env::current_exe().unwrap(),
        );
        // In one step, so that the server never reads half a file.
        fs::write(self.path("new.lua"), config).unwrap();
        fs::rename(self.path("new.lua"), self.path("config/wezterm.lua")).unwrap();
    }

    /// Saves the config until `get` has a value.  Once is not enough: after each
    /// reload the server starts to watch the folder again, and misses a save that
    /// comes just before that (notify 5.2.0).
    fn configure_until<T>(
        &self,
        interactive_priority: bool,
        scrollback_lines: usize,
        what: &str,
        mut get: impl FnMut() -> Option<T>,
    ) -> T {
        let mut saved: Option<Instant> = None;
        wait_for(what, || {
            if saved.map_or(true, |at| at.elapsed() > Duration::from_secs(2)) {
                self.configure(interactive_priority, scrollback_lines);
                saved = Some(Instant::now());
            }
            get()
        })
    }

    fn times_loaded(&self) -> usize {
        fs::read(self.path("loaded")).map_or(0, |marks| marks.len())
    }

    fn try_pid(&self) -> Option<i32> {
        fs::read_to_string(self.path("pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn pid(&self) -> i32 {
        wait_for("the pid of the server", || self.try_pid())
    }

    /// The numbers in each line that the server logged about its priority: its
    /// role, and the priorities of its main thread and of async-io's.
    fn logged(&self) -> Vec<[i32; 3]> {
        let log = fs::read_to_string(self.path("log")).unwrap_or_default();
        log.lines()
            .filter_map(|line| {
                let rest = line.split_once("scheduling: role ")?.1;
                let (role, rest) = rest.split_once(", main thread priority ")?;
                let (main, reactor) = rest.split_once(", async-io ")?;
                Some([role, main, reactor].map(|n| n.trim().parse().unwrap()))
            })
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let log = fs::read_to_string(self.path("log"));
            eprintln!("the log of the server:\n{}", log.unwrap_or_default());
        }
        if let Some(pid) = self.try_pid() {
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// Not a test: the server runs this in its pane.  It reports its priority.  When the
/// test creates the file "ask", it asks the terminal where the cursor is, so that the
/// server has to write an answer to the pty.
#[test]
fn program_in_a_pane() {
    let report = match std::env::var_os(REPORT) {
        Some(report) => report,
        None => return,
    };
    let report = Path::new(&report);

    let pid = std::process::id() as i32;
    // The threads of this program: the main one, and the one that runs this test
    let priorities: Vec<_> = threads(pid)
        .iter()
        .filter(|thread| ["main", "program_in_a_pane"].contains(&thread.name.as_str()))
        .map(|thread| thread.priority.to_string())
        .collect();
    let text = format!("{} {}\n", role(pid), priorities.join(" "));
    let unfinished = report.with_extension("unfinished");
    fs::write(&unfinished, text).unwrap();
    fs::rename(&unfinished, report).unwrap();

    let test: i32 = std::env::var(TEST_PID).unwrap().parse().unwrap();
    let mut asked = false;
    while unsafe { libc::kill(test, 0) } == 0 {
        if !asked && report.with_file_name("ask").exists() {
            println!("\x1b[6n");
            asked = true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // If the test was killed, nothing else ends the server.
    unsafe { libc::kill(libc::getppid(), libc::SIGKILL) };
}

/// The base priority of a thread that nobody raised
fn ordinary_priority() -> i32 {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let _waits = std::thread::Builder::new()
        .name("ordinary".to_string())
        .spawn(move || rx.recv())
        .unwrap();
    let thread = wait_for("a thread of this process", || {
        let threads = threads(std::process::id() as i32);
        threads.into_iter().find(|thread| thread.name == "ordinary")
    });
    drop(tx);
    thread.priority
}

#[test]
fn a_daemon_raises_the_threads_that_a_key_passes_through() {
    let ordinary = ordinary_priority();
    let server = Server::start(&[], &["--daemonize"], true);
    let [logged_role, main, reactor] = wait_for(A_LINE, || server.logged().pop());
    let pid = server.pid();
    assert_eq!((logged_role, role(pid)), (2, 2));
    assert!(
        main > ordinary,
        "{} is not above {}: run this test at normal priority",
        main,
        ordinary
    );
    assert_eq!(reactor, main);

    let report = wait_for("the program in the pane", || {
        fs::read_to_string(server.path("report")).ok()
    });
    assert_eq!(
        report,
        format!("0 {ordinary} {ordinary}\n", ordinary = ordinary)
    );

    // The writer of the pane has no name.  macOS can have raised threads of its own in
    // the server, without a name as well, so leave out those that are raised already.
    let raised_before: Vec<_> = threads(pid)
        .into_iter()
        .filter(|thread| thread.name.is_empty() && thread.priority > ordinary)
        .map(|thread| thread.handle)
        .collect();
    let raised = || {
        let mut names: Vec<_> = threads(pid)
            .into_iter()
            .filter(|thread| ["", "async-io", "main"].contains(&thread.name.as_str()))
            .filter(|thread| thread.priority > ordinary && !raised_before.contains(&thread.handle))
            .map(|thread| thread.name)
            .collect();
        names.sort();
        names.dedup();
        names
    };
    assert_eq!(raised(), ["async-io", "main"]);
    // The writer raises itself before it writes the answer.
    fs::write(server.path("ask"), "").unwrap();
    wait_for("the writer to be raised", || {
        (raised() == ["", "async-io", "main"]).then_some(())
    });

    // A reload that changes something else leaves the role alone, also when another
    // process has changed it.  macOS takes a role away only from an app, which this is
    // not if launchd or sshd started the test.
    let set_role = |role| unsafe { libc::setpriority(PRIO_DARWIN_ROLE, pid as _, role) } == 0;
    let is_app = set_role(0);
    let role_when_off = if is_app { 0 } else { 2 };
    let loaded = server.times_loaded();
    server.configure_until(true, 1, "a reload", || {
        (server.times_loaded() > loaded).then_some(())
    });
    assert_eq!(role(pid), role_when_off);
    if is_app {
        assert!(set_role(2));
    }
    assert_eq!(role(pid), 2);

    let off = server.configure_until(false, 1, A_LINE, || server.logged().get(1).copied());
    assert_eq!(off, [role_when_off, ordinary, ordinary]);
    assert_eq!(role(pid), role_when_off);
    // Where a role has no effect, the idle writer of the pane has not lowered itself
    // yet: it does that before it writes again.
    let expected = if is_app { &[][..] } else { &[""][..] };
    wait_for("the threads to be lowered", || {
        (raised() == expected).then_some(())
    });

    let on = server.configure_until(true, 1, A_LINE, || server.logged().get(2).copied());
    assert_eq!(on, [2, main, main]);
    assert_eq!(role(pid), 2);
    assert_eq!(server.logged().len(), 3);
}

#[test]
fn a_server_that_starts_with_the_option_off_raises_nothing() {
    let server = Server::start(&[], &[], false);
    let logged = wait_for(A_LINE, || server.logged().pop());
    let ordinary = ordinary_priority();
    assert_eq!(logged, [0, ordinary, ordinary]);
}

#[test]
fn the_log_tells_the_priority_that_the_kernel_gives() {
    // This limit holds the threads of the server below the class they ask for.
    let limit = ["/usr/sbin/taskpolicy", "-c", "utility"];
    let server = Server::start(&limit, &[], true);
    let [_, main, reactor] = wait_for(A_LINE, || server.logged().pop());
    assert!(main < ordinary_priority(), "the limit has no effect");

    let threads = threads(server.pid());
    assert_eq!(threads[0].priority, main);
    let found = threads.iter().find(|thread| thread.name == "async-io");
    assert_eq!(found.unwrap().priority, reactor);
}
