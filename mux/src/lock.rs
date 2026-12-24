//! A lock for data that a thread of high priority shares with threads of
//! normal priority.
//!
//! On macOS, a thread that waits for a [`LendingMutex`] lends its priority to the
//! thread that holds it: the kernel raises the holder's base priority to that of
//! the thread that waits. It can only do that for a lock that tells it which
//! thread the holder is, and `parking_lot::Mutex` does not. On a machine that is
//! short of CPU, a holder of normal priority can then stay off the CPU for many
//! milliseconds while a thread that should run at once, such as the main thread
//! of a GUI, waits for it. The loan makes such waits rarer; it does not end them.
//!
//! Apple's archived Energy Efficiency Guide for Mac Apps says that
//! `pthread_mutex_lock` raises the holder to the QoS of the caller. The standard
//! library's mutex uses that function on macOS. Rust does not promise to keep
//! using it, so the tests below ask the kernel for the holder's priority.
//! Checked with Rust 1.94.1 on macOS 26.7.1.

#[cfg(not(target_os = "macos"))]
pub(crate) use parking_lot::Mutex as LendingMutex;

/// Like `parking_lot::Mutex`, this can be locked again after a thread panicked
/// with it held.
#[cfg(target_os = "macos")]
pub(crate) struct LendingMutex<T>(std::sync::Mutex<T>);

#[cfg(target_os = "macos")]
impl<T> LendingMutex<T> {
    pub fn new(value: T) -> Self {
        Self(std::sync::Mutex::new(value))
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod test {
    use super::LendingMutex;
    use crate::localpane::LocalPane;
    use crate::pane::{CachePolicy, Pane, WithPaneLines};
    use crate::{Mux, MuxNotification, MUX};
    use portable_pty::{Child, ChildKiller, ExitStatus, MasterPty, PtySize};
    use std::cell::Cell;
    use std::sync::{mpsc, Arc, Weak};
    use std::time::{Duration, Instant};
    use wezterm_term::{Line, StableRowIndex, Terminal, TerminalSize};

    /// Only a test that has already failed waits this long
    const GIVE_UP: Duration = Duration::from_secs(60);

    /// The base priority of this thread, any priority lent to it included
    fn priority() -> i32 {
        unsafe {
            let mut info: libc::thread_extended_info = std::mem::zeroed();
            let mut count = libc::THREAD_EXTENDED_INFO_COUNT;
            let result = libc::thread_info(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_EXTENDED_INFO as _,
                &mut info as *mut _ as _,
                &mut count,
            );
            assert_eq!(result, libc::KERN_SUCCESS);
            info.pth_priority
        }
    }

    fn raise_this_thread() {
        unsafe {
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = libc::sched_get_priority_max(libc::SCHED_OTHER);
            let result =
                libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_OTHER, &param);
            assert_eq!(result, 0);
        }
    }

    /// Call this on a thread that holds a lock which `take` waits for. Returns
    /// once the kernel gives this thread the priority of the one that waits.
    fn wait_until_lent(take: impl FnOnce() + Send + 'static) {
        let own = priority();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            raise_this_thread();
            tx.send(priority()).unwrap();
            take();
        });
        let raised = rx.recv().unwrap();
        assert!(
            raised > own,
            "{} is not above {}: run this test at normal priority",
            raised,
            own
        );

        let start = Instant::now();
        while priority() != raised {
            assert!(
                start.elapsed() < GIVE_UP,
                "the holder has priority {} while a thread of priority {} waits",
                priority(),
                raised
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A program that does not exit
    #[derive(Debug)]
    struct FakeChild;

    impl Child for FakeChild {
        fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
            unimplemented!()
        }
        fn wait(&mut self) -> std::io::Result<ExitStatus> {
            loop {
                std::thread::park();
            }
        }
        fn process_id(&self) -> Option<u32> {
            None
        }
    }

    impl ChildKiller for FakeChild {
        fn kill(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(FakeChild)
        }
    }

    struct FakePty<F> {
        on_as_raw_fd: F,
    }

    impl<F: Fn() + Send + 'static> MasterPty for FakePty<F> {
        fn resize(&self, _: PtySize) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn get_size(&self) -> anyhow::Result<PtySize> {
            unimplemented!()
        }
        fn try_clone_reader(&self) -> anyhow::Result<Box<dyn std::io::Read + Send>> {
            unimplemented!()
        }
        fn take_writer(&self) -> anyhow::Result<Box<dyn std::io::Write + Send>> {
            unimplemented!()
        }
        fn process_group_leader(&self) -> Option<libc::pid_t> {
            unimplemented!()
        }
        fn as_raw_fd(&self) -> Option<std::os::fd::RawFd> {
            (self.on_as_raw_fd)();
            None
        }
        fn tty_name(&self) -> Option<std::path::PathBuf> {
            unimplemented!()
        }
    }

    fn new_pane(on_as_raw_fd: impl Fn() + Send + 'static) -> LocalPane {
        let terminal = Terminal::new(
            TerminalSize::default(),
            Arc::new(config::TermConfig::new()),
            "WezTerm",
            "test",
            Box::new(std::io::sink()),
        );
        LocalPane::new(
            0,
            terminal,
            Box::new(FakeChild),
            Box::new(FakePty { on_as_raw_fd }),
            Box::new(std::io::sink()),
            0,
            "test".to_string(),
        )
    }

    #[test]
    fn can_be_locked_after_a_panic_with_it_held() {
        let mutex = Arc::new(LendingMutex::new(1));
        let held = Arc::clone(&mutex);
        let holder = std::thread::spawn(move || {
            let mut value = held.lock();
            *value = 2;
            panic!("this panic is part of the test");
        });
        assert!(holder.join().is_err());
        assert_eq!(*mutex.lock(), 2);
    }

    #[test]
    fn the_holder_of_a_panes_terminal_is_lent_priority() {
        struct HoldTerminal(Arc<LocalPane>);

        impl WithPaneLines for HoldTerminal {
            fn with_lines_mut(&mut self, _: StableRowIndex, _: &mut [&mut Line]) {
                let pane = Arc::clone(&self.0);
                wait_until_lent(move || {
                    pane.get_current_seqno();
                });
            }
        }

        let pane = Arc::new(new_pane(|| {}));
        pane.with_lines_mut(0..1, &mut HoldTerminal(Arc::clone(&pane)));
    }

    #[test]
    fn the_holder_of_a_panes_foreground_program_is_lent_priority() {
        let get = |pane: &LocalPane| pane.get_foreground_process_name(CachePolicy::AllowStale);

        // The first `get` asks the pty for its descriptor with the cached answer
        // locked
        let pane = Arc::new_cyclic(|pane: &Weak<LocalPane>| {
            let pane = Weak::clone(pane);
            let asked = Cell::new(false);
            new_pane(move || {
                // If the test fails, the thread that waited asks as well
                if asked.replace(true) {
                    return;
                }
                let pane = pane.upgrade().unwrap();
                wait_until_lent(move || drop(get(&pane)));
            })
        });
        get(&pane);
    }

    #[test]
    fn the_holder_of_the_mux_is_lent_priority() {
        let _held = MUX.lock();
        wait_until_lent(|| drop(Mux::try_get()));
    }

    #[test]
    fn the_holders_of_the_clients_and_the_subscribers_are_lent_priority() {
        // Do not let this mux make a link for an ssh agent in the runtime folder of
        // the person who runs the test
        config::use_this_configuration(config::Config {
            mux_enable_ssh_agent: false,
            ..config::Config::default_config()
        });
        let mux = Arc::new(Mux::new(None));

        let held = mux.clients.lock();
        let waits = Arc::clone(&mux);
        wait_until_lent(move || drop(waits.iter_clients()));
        drop(held);

        let _held = mux.subscribers.lock();
        let waits = Arc::clone(&mux);
        wait_until_lent(move || waits.notify(MuxNotification::Empty));
    }
}
