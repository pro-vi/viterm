use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;

/// Holds a value that is read all the time and seldom changed, such as the
/// current configuration.
///
/// `get` waits for nobody: not for another reader and not for a change.  The
/// thread that applies a pane's output reads the configuration several times
/// for each line, while it holds the lock of that pane's terminal.  If it had
/// to wait there for a thread that has lost its CPU, so would whoever needs
/// that terminal.
///
/// One `RwLock` is not enough for that: while a change waits for a reader to
/// finish, the lock can keep other readers out.  So there are two slots, and
/// `active` names the one to read.  A new value goes into the other one, and
/// then `active` moves there.  A slot is only locked for writing while readers
/// are sent to the other one.
#[derive(Debug)]
pub(crate) struct Current<T> {
    slots: [RwLock<T>; 2],
    active: AtomicUsize,
}

impl<T: Clone> Current<T> {
    pub fn new(value: T) -> Self {
        Self {
            slots: [RwLock::new(value.clone()), RwLock::new(value)],
            active: AtomicUsize::new(0),
        }
    }

    pub fn get(&self) -> T {
        loop {
            if let Some(value) = self.read(self.active.load(Ordering::Acquire)) {
                return value;
            }
        }
    }

    /// Returns `None` if `slot` is not the active one, or no longer is
    fn read(&self, slot: usize) -> Option<T> {
        let value = self.slots[slot].try_read().ok()?;
        // Nothing can be written to the slot while we hold it, so it has the
        // latest value if it is the active one now.
        (self.active.load(Ordering::Acquire) == slot).then(|| value.clone())
    }

    /// Every `get` that starts after this returns sees `value`.
    /// Only one thread at a time may call this: two could pick the same slot,
    /// and the second would lock it while readers are sent there.  This waits
    /// for a reader only if that one has been in the middle of `get` since
    /// before the previous `set` returned.
    pub fn set(&self, value: T) {
        let next = 1 - self.active.load(Ordering::Acquire);
        // Dropped at the end, when the slot is no longer locked
        let _older = std::mem::replace(&mut *self.slots[next].write().unwrap(), value);
        self.active.store(next, Ordering::Release);
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{
        designate_this_as_the_main_thread, Config, Configuration, TermConfig, CONFIG, CONFIG_SKIP,
    };
    use std::cell::RefCell;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Arc;
    use std::thread::{spawn, JoinHandle};
    use std::time::Duration;
    use wezterm_term::TerminalConfiguration;

    /// Only reached when something waits that must not, so this can be long
    /// enough for a machine that is very busy.
    const TOO_LONG: Duration = Duration::from_secs(60);

    fn without_waiting<T: Send + 'static>(func: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = channel();
        spawn(move || tx.send(func()));
        rx.recv_timeout(TOO_LONG).expect("func to not have to wait")
    }

    thread_local! {
        static STOP: RefCell<Option<(Sender<()>, Receiver<()>)>> = RefCell::new(None);
    }

    #[derive(Debug, PartialEq)]
    struct Number(usize);

    impl Clone for Number {
        fn clone(&self) -> Self {
            if let Some((stopped, resume)) = STOP.with(|stop| stop.borrow_mut().take()) {
                stopped.send(()).unwrap();
                resume.recv().ok();
            }
            Self(self.0)
        }
    }

    /// A thread that is in the middle of `get`, as if it had lost its CPU there
    struct StoppedReader {
        resume: Sender<()>,
        thread: JoinHandle<Number>,
    }

    impl StoppedReader {
        fn new(current: &Arc<Current<Number>>) -> Self {
            let (stopped, is_stopped) = channel();
            let (resume, resumed) = channel();
            let current = Arc::clone(current);
            let thread = spawn(move || {
                STOP.with(|stop| stop.replace(Some((stopped, resumed))));
                current.get()
            });
            is_stopped
                .recv_timeout(TOO_LONG)
                .expect("a reader to not have to wait");
            Self { resume, thread }
        }

        fn resume(self) -> Number {
            self.resume.send(()).unwrap();
            self.thread.join().unwrap()
        }
    }

    #[test]
    fn a_stopped_reader_holds_up_no_other_reader() {
        let current = Arc::new(Current::new(Number(1)));
        let set = |number| {
            let current = Arc::clone(&current);
            move || current.set(Number(number))
        };
        let get = || {
            let current = Arc::clone(&current);
            without_waiting(move || current.get())
        };
        // What a reader does that found the first slot active before the change
        let get_late = || {
            let current = Arc::clone(&current);
            without_waiting(move || current.read(0))
        };

        let stopped = StoppedReader::new(&current);
        assert_eq!(get(), Number(1));
        without_waiting(set(2));
        assert_eq!(get(), Number(2));
        assert_eq!(get_late(), None);

        // This one has to wait for the slot that the reader is in, but
        // that is no concern of the other readers.
        let waiting = spawn(set(3));
        for _ in 0..100 {
            assert_eq!(get(), Number(2));
            assert_eq!(get_late(), None);
            std::thread::sleep(Duration::from_millis(1));
        }

        assert_eq!(stopped.resume(), Number(1));
        waiting.join().unwrap();
        assert_eq!(get(), Number(3));
    }

    #[test]
    fn a_reader_never_sees_an_older_value_again() {
        let current = Arc::new(Current::new(0));
        const LAST: usize = 20_000;
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let current = Arc::clone(&current);
                spawn(move || {
                    let mut seen = 0;
                    while seen < LAST {
                        let number = current.get();
                        assert!(number >= seen, "{} came after {}", number, seen);
                        seen = number;
                    }
                })
            })
            .collect();
        for number in 1..=LAST {
            current.set(number);
            assert_eq!(current.get(), number);
        }
        for reader in readers {
            reader.join().unwrap();
        }
    }

    fn numbered(number: usize) -> Config {
        let mut config = Config::default_config();
        config.scrollback_lines = number;
        config
    }

    /// Without this a reload reads the config file of whoever runs the tests
    fn without_a_config_file() {
        CONFIG_SKIP.store(true, Ordering::Relaxed);
    }

    #[test]
    fn each_change_is_there_for_the_next_read() {
        without_a_config_file();
        let configuration = Configuration::new();
        let default = configuration.get();
        assert_eq!(default.generation(), 0);

        configuration.use_this_config(numbered(42));
        assert_eq!(configuration.get().generation(), 1);
        assert_eq!(configuration.get().scrollback_lines, 42);

        configuration.use_test();
        assert_eq!(configuration.get().generation(), 2);
        assert_eq!(configuration.get().dpi, Some(96.0));

        configuration.use_defaults();
        assert_eq!(configuration.get().generation(), 3);
        assert_eq!(configuration.get().dpi, default.dpi);

        configuration.use_this_config(numbered(42));
        configuration.reload();
        assert_eq!(configuration.get().generation(), 5);
        assert_eq!(
            configuration.get().scrollback_lines,
            default.scrollback_lines
        );
    }

    #[test]
    fn a_configuration_comes_with_its_own_generation() {
        let configuration = Arc::new(Configuration::new());
        let mut config = numbered(1);
        configuration.use_this_config(config.clone());
        const LAST: usize = 2_000;
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let configuration = Arc::clone(&configuration);
                spawn(move || loop {
                    let config = configuration.get();
                    assert_eq!(config.scrollback_lines, config.generation());
                    if config.generation() == LAST {
                        break;
                    }
                })
            })
            .collect();
        for number in 2..=LAST {
            config.scrollback_lines = number;
            configuration.use_this_config(config.clone());
        }
        for reader in readers {
            reader.join().unwrap();
        }
    }

    #[test]
    fn a_reload_does_not_hold_up_other_threads() {
        let configuration = Arc::new(Configuration::new());
        let _reload = configuration.inner.lock().unwrap();
        let reader = Arc::clone(&configuration);
        assert_eq!(without_waiting(move || reader.get().generation()), 0);
    }

    #[test]
    fn the_main_thread_waits_for_a_reload() {
        let configuration = Arc::new(Configuration::new());
        let (started, has_started) = channel();
        let (tx, rx) = channel();
        let reader = Arc::clone(&configuration);
        let mut reload = configuration.inner.lock().unwrap();
        spawn(move || {
            designate_this_as_the_main_thread();
            started.send(()).unwrap();
            tx.send(reader.get().generation())
        });
        has_started.recv_timeout(TOO_LONG).unwrap();
        // Time enough for a read that doesn't wait to answer
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        reload.use_this_config(numbered(42));
        drop(reload);
        assert_eq!(rx.recv_timeout(TOO_LONG), Ok(1));
    }

    #[test]
    fn panes_that_share_a_term_config_do_not_wait_for_each_other() {
        let calls: [fn(&TermConfig); 2] = [
            |config| {
                config.scrollback_size();
            },
            |config| {
                config.color_palette();
            },
        ];
        let config = Arc::new(TermConfig::new());
        // The main thread waits for a reload.  So a thread that passes for it
        // stops in the middle of its call, until this is dropped.
        let reload = CONFIG.inner.lock().unwrap();
        let mut stopped = vec![];
        for call in calls {
            let config = Arc::clone(&config);
            stopped.push(spawn(move || {
                designate_this_as_the_main_thread();
                call(&config);
            }));
        }
        for _ in 0..100 {
            for call in calls {
                let config = Arc::clone(&config);
                without_waiting(move || call(&config));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        drop(reload);
        for thread in stopped {
            thread.join().unwrap();
        }
    }

    #[test]
    fn a_subscriber_sees_the_change_it_is_told_about() {
        without_a_config_file();
        let configuration = Arc::new(Configuration::new());
        let (tx, rx) = channel();
        let reader = Arc::clone(&configuration);
        configuration.subscribe(move || tx.send(reader.get().generation()).is_ok());
        without_waiting(move || configuration.reload());
        assert_eq!(rx.try_recv(), Ok(1));
    }
}
