//! What a pane does while its program is still being started.
//!
//! These tests hold the start in the new process itself, right after the fork,
//! which is where that process waits for a CPU on a busy system.  They have a
//! test binary of their own because every fork of this process is affected.
#![cfg(unix)]

use config::keyassignment::SpawnTabDomain;
use mux::domain::{Domain, LocalDomain, SplitSource};
use mux::pane::{CachePolicy, CloseReason, Pane};
use mux::tab::{SplitRequest, Tab};
use mux::window::WindowId;
use mux::{Mux, MuxNotification};
use portable_pty::CommandBuilder;
use promise::spawn::SimpleExecutor;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, Instant};
use wezterm_term::TerminalSize;

/// Only a test that has already failed waits this long
const GIVE_UP: Duration = Duration::from_secs(60);

/// A new process waits this long at most, so that a test can fail when the
/// main thread waits for it
const LONGEST_HOLD: Duration = Duration::from_secs(30);

const SIZE: TerminalSize = TerminalSize {
    rows: 24,
    cols: 80,
    pixel_width: 800,
    pixel_height: 480,
    dpi: 96,
};

/// The two ends of the socket through which a new process says that it exists,
/// and then waits.  -1 while processes start freely.
static CHILD_END: AtomicI32 = AtomicI32::new(-1);
static TEST_END: AtomicI32 = AtomicI32::new(-1);

/// Runs in the new process before `fork` returns there, so it can call only
/// functions that are safe in a signal handler.
extern "C" fn hold_new_process() {
    let fd = CHILD_END.load(Ordering::SeqCst);
    if fd == -1 {
        return;
    }
    unsafe {
        // The wait ends when the test does
        libc::close(TEST_END.load(Ordering::SeqCst));
        let pid = libc::getpid().to_ne_bytes();
        libc::write(fd, pid.as_ptr().cast(), pid.len());
        let mut byte = 0u8;
        libc::read(fd, (&mut byte as *mut u8).cast(), 1);
    }
}

/// While this exists, no new process gets beyond its fork
struct Hold {
    test_end: UnixStream,
    _child_end: UnixStream,
}

impl Hold {
    fn new() -> Self {
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| unsafe {
            assert_eq!(libc::pthread_atfork(None, None, Some(hold_new_process)), 0);
        });
        let (test_end, child_end) = UnixStream::pair().unwrap();
        test_end.set_read_timeout(Some(GIVE_UP)).unwrap();
        child_end.set_read_timeout(Some(LONGEST_HOLD)).unwrap();
        TEST_END.store(test_end.as_raw_fd(), Ordering::SeqCst);
        CHILD_END.store(child_end.as_raw_fd(), Ordering::SeqCst);
        Self {
            test_end,
            _child_end: child_end,
        }
    }

    /// Waits for one new process, and lets later ones start freely
    fn caught(&mut self) -> i32 {
        let mut pid = [0; 4];
        self.test_end.read_exact(&mut pid).unwrap();
        CHILD_END.store(-1, Ordering::SeqCst);
        i32::from_ne_bytes(pid)
    }

    fn release(mut self) {
        self.test_end.write_all(b"x").unwrap();
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        CHILD_END.store(-1, Ordering::SeqCst);
    }
}

struct Session {
    mux: Arc<Mux>,
    main_thread: SimpleExecutor,
    tick: Arc<AtomicBool>,
    notifications: Arc<Mutex<Vec<MuxNotification>>>,
    _only_one: MutexGuard<'static, ()>,
}

impl Session {
    fn new() -> Self {
        static ONLY_ONE: Mutex<()> = Mutex::new(());
        let only_one = ONLY_ONE.lock().unwrap_or_else(PoisonError::into_inner);

        config::use_this_configuration(config::Config {
            // Do not touch the runtime folder of the person who runs the test
            mux_enable_ssh_agent: false,
            ..config::Config::default_config()
        });
        let main_thread = SimpleExecutor::new();
        let domain: Arc<dyn Domain> = Arc::new(LocalDomain::new("local").unwrap());
        let mux = Arc::new(Mux::new(Some(domain)));
        Mux::set_mux(&mux);

        let notifications = Arc::new(Mutex::new(vec![]));
        let seen = Arc::clone(&notifications);
        mux.subscribe(move |notification| {
            seen.lock().unwrap().push(notification);
            true
        });

        // `SimpleExecutor::tick` waits for the next task, so keep them coming
        let tick = Arc::new(AtomicBool::new(true));
        let go_on = Arc::clone(&tick);
        std::thread::spawn(move || {
            while go_on.load(Ordering::SeqCst) {
                promise::spawn::spawn_into_main_thread(async {}).detach();
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        Self {
            mux,
            main_thread,
            tick,
            notifications,
            _only_one: only_one,
        }
    }

    fn open(&self, window: Option<WindowId>, script: &str) -> Opened {
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", script]);
        self.open_command(window, command)
    }

    /// Does not run the main thread's other tasks, as nothing here may need them
    fn open_command(&self, window: Option<WindowId>, command: CommandBuilder) -> Opened {
        let begun = Instant::now();
        let (tab, pane, window) = smol::block_on(self.mux.spawn_tab_or_window(
            window,
            SpawnTabDomain::DefaultDomain,
            Some(command),
            None,
            SIZE,
            None,
            "default".to_string(),
            None,
        ))
        .unwrap();
        assert!(begun.elapsed() < LONGEST_HOLD, "waited for the program");
        Opened { tab, pane, window }
    }

    fn run_until(&self, what: &str, mut is_so: impl FnMut() -> bool) {
        let begun = Instant::now();
        while !is_so() {
            assert!(begun.elapsed() < GIVE_UP, "never saw that {what}");
            self.main_thread.tick().unwrap();
        }
    }

    fn run_until_shown(&self, pane: &Arc<dyn Pane>, text: &str) {
        self.run_until(&format!("the pane shows {text:?}"), || {
            screen(pane).contains(text)
        });
    }

    fn run_until_ended(&self, pid: i32) {
        self.run_until("the program ended", || !exists(pid));
    }

    /// The threads that read the output refer to the pane until it ends
    fn run_until_output_ended(&self, pane: &Arc<dyn Pane>) {
        self.run_until("the output ended", || Arc::weak_count(pane) == 0);
    }

    fn saw(&self, is_it: impl Fn(&MuxNotification) -> bool) -> bool {
        self.notifications.lock().unwrap().iter().any(is_it)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.tick.store(false, Ordering::SeqCst);
        for pane in self.mux.iter_panes() {
            pane.kill();
        }
    }
}

struct Opened {
    tab: Arc<Tab>,
    pane: Arc<dyn Pane>,
    window: WindowId,
}

fn screen(pane: &Arc<dyn Pane>) -> String {
    let top = pane.get_dimensions().physical_top;
    let (_, lines) = pane.get_lines(top..top + SIZE.rows as isize);
    let lines: Vec<_> = lines.iter().map(|line| line.as_str().to_string()).collect();
    lines.join("\n")
}

/// False once the program has ended and its exit status was collected
fn exists(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[test]
fn other_panes_work_while_a_program_starts() {
    let session = Session::new();
    let other = session.open(None, "while read line; do echo \"got $line\"; done");

    let mut hold = Hold::new();
    let opened = session.open(
        None,
        "echo running; read line; echo \"heard $line\"; read line",
    );
    hold.caught();
    other.pane.send_paste("one\n").unwrap();
    session.run_until_shown(&other.pane, "got one");
    opened.pane.send_paste("early\n").unwrap();
    assert!(!screen(&opened.pane).contains("running"));

    hold.release();
    session.run_until_shown(&opened.pane, "running");
    session.run_until_shown(&opened.pane, "heard early");
}

#[test]
fn a_program_that_is_starting_has_not_ended() {
    let session = Session::new();
    let mut hold = Hold::new();
    let opened = session.open(None, "echo running; read line");
    hold.caught();

    session.mux.prune_dead_windows();
    assert!(!opened.pane.is_dead());
    assert!(session.mux.get_pane(opened.pane.pane_id()).is_some());
    assert!(session.mux.get_window(opened.window).is_some());
    assert!(opened.pane.exit_behavior().is_none());
    // Nothing would be lost
    assert!(opened.pane.can_close_without_prompting(CloseReason::Pane));

    hold.release();
    session.run_until_shown(&opened.pane, "running");
    assert!(!opened.pane.is_dead());
    assert!(!session.saw(|seen| matches!(seen, MuxNotification::Empty)));
}

#[test]
fn a_pane_closed_while_its_program_starts_leaves_no_program() {
    let session = Session::new();
    let other = session.open(None, "echo running; read line");

    for keep in [false, true] {
        let close: [&dyn Fn(&Opened); 3] = [
            &|opened| session.mux.remove_pane(opened.pane.pane_id()),
            &|opened| drop(session.mux.remove_tab(opened.tab.tab_id())),
            &|opened| session.mux.kill_window(opened.window),
        ];
        for close in close {
            let mut hold = Hold::new();
            let opened = session.open(None, "exec sleep 1000");
            let pid = hold.caught();
            close(&opened);
            // Someone can still hold the pane when its program comes up
            let kept = keep.then_some(opened);
            hold.release();
            session.run_until_ended(pid);
            if let Some(opened) = kept {
                session.run_until("the pane is dead", || opened.pane.is_dead());
            }
        }
    }

    session.run_until_shown(&other.pane, "running");
    assert!(!other.pane.is_dead());
    assert_eq!(session.mux.iter_panes().len(), 1);
}

#[test]
fn a_pane_closed_just_as_its_program_appears_leaves_no_program() {
    let session = Session::new();
    for turn in 0..60 {
        let mut hold = Hold::new();
        let opened = session.open(None, "exec sleep 1000");
        let pid = hold.caught();
        hold.release();
        std::thread::sleep(Duration::from_micros(turn * 100));
        session.mux.remove_pane(opened.pane.pane_id());
        drop(opened);
        session.run_until_ended(pid);
    }
}

#[test]
fn a_split_of_a_closed_window_is_refused_while_programs_start() {
    let session = Session::new();
    let mut hold = Hold::new();
    let opened = session.open(None, "exec sleep 1000");
    let pid = hold.caught();
    let mut second_hold = Hold::new();
    let split = |pane: &Arc<dyn Pane>| {
        let mut command = CommandBuilder::new("sleep");
        command.arg("1000");
        smol::block_on(session.mux.split_pane(
            pane.pane_id(),
            SplitRequest::default(),
            SplitSource::Spawn {
                command: Some(command),
                command_dir: None,
            },
            SpawnTabDomain::CurrentPaneDomain,
        ))
    };
    split(&opened.pane).unwrap();
    let second_pid = second_hold.caught();
    assert_eq!(opened.tab.count_panes(), Some(2));

    session.mux.kill_window(opened.window);
    assert!(split(&opened.pane).is_err());
    hold.release();
    second_hold.release();
    session.run_until_ended(pid);
    session.run_until_ended(second_pid);
    assert!(session.mux.is_empty());
}

#[test]
fn tabs_keep_the_order_in_which_they_were_opened() {
    let session = Session::new();
    let mut hold = Hold::new();
    let first = session.open(None, "echo running; read line");
    hold.caught();
    let second = session.open(Some(first.window), "echo running; read line");
    session.run_until_shown(&second.pane, "running");

    let check = || {
        let window = session.mux.get_window(first.window).unwrap();
        let tabs: Vec<_> = window.iter_tabs().map(|tab| tab.tab_id()).collect();
        assert_eq!(tabs, [first.tab.tab_id(), second.tab.tab_id()]);
        assert_eq!(window.get_active_idx(), 1);
    };
    check();
    hold.release();
    session.run_until_shown(&first.pane, "running");
    check();
}

#[test]
fn a_program_gets_the_size_that_its_pane_has_when_it_starts() {
    let session = Session::new();
    let mut hold = Hold::new();
    let opened = session.open(None, "stty size; read line");
    hold.caught();
    opened.tab.resize(TerminalSize {
        rows: 11,
        cols: 44,
        pixel_width: 440,
        pixel_height: 220,
        dpi: 96,
    });
    hold.release();
    session.run_until_shown(&opened.pane, "11 44");
}

#[test]
fn a_program_that_cannot_start_says_so_in_its_pane() {
    let session = Session::new();
    let opened = session.open_command(None, CommandBuilder::new("/no/such/program"));
    session.run_until_shown(&opened.pane, "Unable to spawn /no/such/program");
    session.run_until_shown(&opened.pane, "didn't exit cleanly");

    // Also after the end of the output, where a pane closes by default
    session.run_until_output_ended(&opened.pane);
    promise::spawn::spawn_into_main_thread(async {
        Mux::get().notify(MuxNotification::Empty);
    })
    .detach();
    session.run_until("the main thread did what they asked", || {
        session.saw(|seen| matches!(seen, MuxNotification::Empty))
    });
    assert!(session.mux.get_pane(opened.pane.pane_id()).is_some());
}

#[test]
fn the_output_ends_with_the_program() {
    let session = Session::new();
    let opened = session.open(None, "echo running; read line");
    session.run_until_shown(&opened.pane, "running");
    opened.pane.send_paste("\n").unwrap();
    session.run_until_output_ended(&opened.pane);
    session.run_until("the pane closed", || session.mux.is_empty());
}

#[test]
fn a_program_is_named_once_it_runs() {
    let session = Session::new();
    let folder = std::env::temp_dir().canonicalize().unwrap();
    let mut command = CommandBuilder::new("sleep");
    command.arg("1000");
    command.cwd(&folder);

    let mut hold = Hold::new();
    let opened = session.open_command(None, command);
    hold.caught();
    let pane = &opened.pane;
    for policy in [CachePolicy::AllowStale, CachePolicy::FetchImmediate] {
        assert_eq!(pane.get_foreground_process_name(policy), None);
        // A split of this pane opens there too
        let cwd = pane.get_current_working_dir(policy).unwrap();
        assert_eq!(cwd.to_file_path().unwrap(), folder);
    }
    let pane_id = pane.pane_id();
    let is_output =
        |seen: &MuxNotification| matches!(seen, MuxNotification::PaneOutput(id) if *id == pane_id);
    assert!(!session.saw(is_output));

    // This program prints nothing, so only its start tells anyone to look again
    hold.release();
    session.run_until("the pane announces its program", || session.saw(is_output));
    assert!(pane
        .get_foreground_process_name(CachePolicy::AllowStale)
        .is_some());
    session.run_until("the program has its name", || {
        let name = pane.get_foreground_process_name(CachePolicy::FetchImmediate);
        name.map_or(false, |name| name.ends_with("/sleep"))
    });
}
