//! The leader of the foreground process group of a pane's terminal: the path of
//! its program, and its working directory.
//!
//! It can take 700us to tcgetpgrp, so if we have 10 tabs open and run the
//! mouse over them, hovering them each in turn, we can spend 7ms per
//! evaluation of the tab bar state on fetching those pids alone, which can
//! easily lead to stuttering when moving the mouse over all of the tabs.
//!
//! So each pane caches its answer. A read that allows a stale answer gets the
//! cached one at once and, if that has expired, asks a thread shared by all
//! panes to replace it. This module holds no lock while it asks the system, so
//! a read that can use the cached answer never waits for a lookup.

use crate::localpane::PROC_INFO_CACHE_TTL;
use crate::pane::CachePolicy;
use crossbeam::channel::{unbounded, Receiver, Sender};
use parking_lot::Mutex;
use portable_pty::MasterPty;
use procinfo::LocalProcessInfo;
use std::os::fd::RawFd;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, MutexGuard, PoisonError, Weak};
use std::time::Instant;

lazy_static::lazy_static! {
    static ref REFRESHER: Refresher = Refresher::new(Instant::now, start_thread);
}

#[derive(Default)]
pub(crate) struct Leader {
    pub path: Option<PathBuf>,
    pub current_working_dir: Option<PathBuf>,
}

fn look_up(terminal: RawFd) -> Leader {
    let pid = unsafe { libc::tcgetpgrp(terminal) };
    if pid <= 0 {
        return Leader::default();
    }
    // On macOS both of these can wait for a file server: the kernel looks the
    // program's path up again by name, and reads the attributes of the folder
    // (bsd/kern/proc_info.c in xnu-12377.121.6). Neither call takes a time
    // limit, so `Refresher` works around the wait.
    Leader {
        path: LocalProcessInfo::executable_path(pid as u32),
        current_working_dir: LocalProcessInfo::current_working_dir(pid as u32),
    }
}

#[derive(Clone)]
struct Entry {
    leader: Arc<Leader>,
    /// When the lookup began. Of two answers, the one whose lookup began later
    /// is kept.
    began: Instant,
    /// The answer expires `PROC_INFO_CACHE_TTL` after this
    updated: Instant,
}

type LookUp = dyn Fn() -> Leader + Send + Sync;

/// The cached answer for one pane.
pub(crate) struct LeaderCache {
    look_up: Box<LookUp>,
    /// The main thread takes this lock for every read, and the refresher's
    /// thread to store an answer. Most locks in this crate are
    /// `parking_lot::Mutex`, which does not tell the macOS kernel who holds
    /// it, so on a busy machine a holder of normal priority could stay off the
    /// CPU for many milliseconds while the main thread waits. The standard
    /// library's mutex tells the kernel, which then lends the priority of the
    /// thread that waits to the one that holds it. Rust does not promise this,
    /// so a test asks the kernel. Checked with Rust 1.94.1 and parking_lot
    /// 0.12.5 on macOS 26.7.1.
    entry: std::sync::Mutex<Option<Entry>>,
    /// Set from the moment a refresh is queued until it is done, so that a
    /// pane has at most one.
    refreshing: AtomicBool,
    refresher: &'static Refresher,
}

impl LeaderCache {
    /// None if the pane has no local pseudoterminal, and so no local process to
    /// look up.
    pub fn new(pty: &Arc<Mutex<Box<dyn MasterPty>>>) -> Option<Arc<Self>> {
        let fd = pty.lock().as_raw_fd()?;
        // `fd` names this terminal only while the terminal is open; after that
        // the number can be given to another file. So a lookup keeps the
        // terminal open, but it must not lock it: others wait for that lock.
        let terminal = Arc::clone(pty);
        Some(Self::with_look_up(&REFRESHER, move || {
            let _open = &terminal;
            look_up(fd)
        }))
    }

    fn with_look_up(
        refresher: &'static Refresher,
        look_up: impl Fn() -> Leader + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            look_up: Box::new(look_up),
            entry: std::sync::Mutex::new(None),
            refreshing: AtomicBool::new(false),
            refresher,
        })
    }

    /// A panic with the lock held does not keep others from taking it.
    fn lock_entry(&self) -> MutexGuard<'_, Option<Entry>> {
        self.entry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// With `AllowStale`, this asks the system before it returns only if the
    /// pane has no answer yet.
    pub fn get(self: &Arc<Self>, policy: CachePolicy) -> Arc<Leader> {
        if policy == CachePolicy::AllowStale {
            let entry = self.lock_entry().clone();
            if let Some(entry) = entry {
                let now = (self.refresher.now)();
                if now.saturating_duration_since(entry.updated) > PROC_INFO_CACHE_TTL {
                    self.refresher.request(self, now);
                }
                return entry.leader;
            }
        }
        self.fetch()
    }

    fn fetch(&self) -> Arc<Leader> {
        let began = (self.refresher.now)();
        let leader = Arc::new((self.look_up)());
        let updated = (self.refresher.now)();

        let mut entry = self.lock_entry();
        if entry.as_ref().map_or(true, |entry| entry.began <= began) {
            let old = entry.replace(Entry {
                leader: Arc::clone(&leader),
                began,
                updated,
            });
            // The main thread takes this lock to read, so free the old answer
            // after releasing it
            drop(entry);
            drop(old);
        }
        leader
    }

    fn refresh(&self) {
        if catch_unwind(AssertUnwindSafe(|| self.fetch())).is_err() {
            // Keep the answer we have, and let it expire again before the
            // next attempt.
            if let Some(entry) = self.lock_entry().as_mut() {
                entry.updated = (self.refresher.now)();
            }
        }
        self.refreshing.store(false, Ordering::Release);
    }
}

type StartThread = dyn Fn(&'static Refresher, usize) -> std::io::Result<()> + Send + Sync;

/// Replaces expired answers, one after the other, on a thread that is started
/// on first use and then kept.
///
/// A lookup can wait for a file server for as long as that takes to answer. If
/// one is still going after the time an answer stays fresh, the next read that
/// finds an expired answer, for any pane, starts another thread for the rest of
/// the queue. Until that read, the panes behind the lookup keep their old
/// answers. The thread that was held up ends once its lookup returns. Until then
/// its pane is not queued again, so each pane can hold up one thread at most.
struct Refresher {
    due: (Sender<Weak<LeaderCache>>, Receiver<Weak<LeaderCache>>),
    worker: Mutex<Worker>,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    start: Box<StartThread>,
}

struct Worker {
    /// How many threads were started. The latest one takes from the queue.
    started: usize,
    /// When that thread began the lookup it is making, or when the last
    /// attempt to start one failed.
    busy_since: Option<Instant>,
}

impl Refresher {
    fn new(
        now: impl Fn() -> Instant + Send + Sync + 'static,
        start: impl Fn(&'static Refresher, usize) -> std::io::Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            due: unbounded(),
            worker: Mutex::new(Worker {
                started: 0,
                busy_since: None,
            }),
            now: Box::new(now),
            start: Box::new(start),
        }
    }

    fn request(&'static self, cache: &Arc<LeaderCache>, now: Instant) {
        if !cache.refreshing.swap(true, Ordering::AcqRel) {
            self.due.0.send(Arc::downgrade(cache)).ok();
        }

        // Never wait here, because this can be the main thread. If the
        // refresher's thread or another read has this lock, the next read of an
        // expired answer checks again.
        let Some(mut worker) = self.worker.try_lock() else {
            return;
        };
        let need_thread = match worker.busy_since {
            Some(since) => now.saturating_duration_since(since) > PROC_INFO_CACHE_TTL,
            None => worker.started == 0,
        };
        if need_thread {
            match (self.start)(self, worker.started + 1) {
                Ok(()) => {
                    worker.started += 1;
                    worker.busy_since = None;
                }
                Err(err) => {
                    log::error!("cannot start a thread to look up foreground processes: {err:#}");
                    worker.busy_since = Some(now);
                }
            }
        }
    }

    fn run(&self, id: usize) {
        for cache in &self.due.1 {
            if !self.refresh(cache, id) {
                return;
            }
        }
    }

    /// Returns false if another thread has taken over from this one.
    fn refresh(&self, cache: Weak<LeaderCache>, id: usize) -> bool {
        // The pane may have closed while it was in the queue
        if let Some(cache) = cache.upgrade() {
            let began = (self.now)();
            self.worker.lock().busy_since = Some(began);
            cache.refresh();
            // If the pane closed during the lookup, this closes its terminal. Do
            // it while this thread still counts as busy, so that another can
            // take over if closing is slow.
            drop(cache);

            let mut worker = self.worker.lock();
            if worker.started != id {
                return false;
            }
            worker.busy_since = None;
        }
        true
    }
}

fn start_thread(refresher: &'static Refresher, id: usize) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("pane-leader".to_string())
        .spawn(move || refresher.run(id))
        .map(drop)
}

#[cfg(test)]
mod test {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicUsize;
    use std::thread::ThreadId;
    use std::time::Duration;

    const MS: Duration = Duration::from_millis(1);

    /// Only a test that has already failed waits this long
    const GIVE_UP: Duration = Duration::from_secs(120);

    #[derive(Clone)]
    struct Clock(Arc<Mutex<Instant>>);

    impl Clock {
        fn new() -> Self {
            Self(Arc::new(Mutex::new(Instant::now())))
        }

        fn now(&self) -> Instant {
            *self.0.lock()
        }

        fn advance(&self, by: Duration) {
            *self.0.lock() += by;
        }

        fn expire(&self) {
            self.advance(PROC_INFO_CACHE_TTL + MS);
        }
    }

    fn pane(
        refresher: &'static Refresher,
        look_up: impl Fn() -> &'static str + Send + Sync + 'static,
    ) -> Arc<LeaderCache> {
        LeaderCache::with_look_up(refresher, move || Leader {
            path: Some(look_up().into()),
            current_working_dir: None,
        })
    }

    fn read(pane: &Arc<LeaderCache>, policy: CachePolicy) -> String {
        let leader = pane.get(policy);
        leader.path.as_ref().unwrap().display().to_string()
    }

    fn read_stale(pane: &Arc<LeaderCache>) -> String {
        read(pane, CachePolicy::AllowStale)
    }

    fn read_all_stale(panes: &[Arc<LeaderCache>]) {
        for pane in panes {
            read_stale(pane);
        }
    }

    fn refresher(
        clock: &Clock,
        start: impl Fn(&'static Refresher, usize) -> std::io::Result<()> + Send + Sync + 'static,
    ) -> &'static Refresher {
        let clock = clock.clone();
        Box::leak(Box::new(Refresher::new(move || clock.now(), start)))
    }

    /// The test makes the lookups itself, with `refresh_next`
    fn without_thread(clock: &Clock) -> &'static Refresher {
        refresher(clock, |_, _| Ok(()))
    }

    fn refresh_next(refresher: &'static Refresher) -> bool {
        match refresher.due.1.try_recv() {
            Ok(cache) => refresher.refresh(cache, 1),
            Err(_) => false,
        }
    }

    /// Returns once everything that is in the queue now has been refreshed
    fn finish_queue(refresher: &'static Refresher) {
        let (reached, wait) = unbounded();
        let last = pane(refresher, move || {
            reached.send(()).unwrap();
            ""
        });
        refresher.due.0.send(Arc::downgrade(&last)).unwrap();
        wait.recv_timeout(GIVE_UP).unwrap();

        // Its own refresh has to end too, or a clock that moves on now would
        // make it look held up
        let asked = Instant::now();
        while refresher.worker.lock().busy_since.is_some() {
            assert!(asked.elapsed() < GIVE_UP);
            std::thread::sleep(MS);
        }
    }

    /// A program that can change, and whose lookup can be stopped half way
    #[derive(Clone)]
    struct Program {
        name: Arc<Mutex<&'static str>>,
        hold: Arc<AtomicBool>,
        held: (Sender<()>, Receiver<()>),
        release: (Sender<()>, Receiver<()>),
    }

    impl Program {
        fn new(name: &'static str) -> Self {
            Self {
                name: Arc::new(Mutex::new(name)),
                hold: Arc::new(AtomicBool::new(false)),
                held: unbounded(),
                release: unbounded(),
            }
        }

        fn set(&self, name: &'static str) {
            *self.name.lock() = name;
        }

        fn look_up(&self) -> &'static str {
            let name = *self.name.lock();
            if self.hold.swap(false, Ordering::SeqCst) {
                self.held.0.send(()).unwrap();
                self.release.1.recv_timeout(GIVE_UP).unwrap();
            }
            name
        }

        fn hold_next(&self) {
            self.hold.store(true, Ordering::SeqCst);
        }

        fn wait_until_held(&self) {
            self.held.1.recv_timeout(GIVE_UP).unwrap();
        }

        fn release(&self) {
            self.release.0.send(()).unwrap();
        }

        fn pane(&self, refresher: &'static Refresher) -> Arc<LeaderCache> {
            let program = self.clone();
            pane(refresher, move || program.look_up())
        }
    }

    #[test]
    fn a_thousand_refreshes_share_one_thread() {
        let clock = Clock::new();
        let refresher = refresher(&clock, start_thread);
        let threads: Arc<Mutex<Vec<ThreadId>>> = Arc::default();
        let panes: Vec<_> = (0..10)
            .map(|_| {
                let threads = Arc::clone(&threads);
                pane(refresher, move || {
                    threads.lock().push(std::thread::current().id());
                    "sh"
                })
            })
            .collect();
        read_all_stale(&panes);
        threads.lock().clear();

        for _ in 0..100 {
            clock.expire();
            read_all_stale(&panes);
            finish_queue(refresher);
        }

        let threads = threads.lock();
        assert_eq!(threads.len(), 1000);
        assert_eq!(threads.iter().collect::<HashSet<_>>().len(), 1);
        assert_eq!(refresher.worker.lock().started, 1);
    }

    #[test]
    fn a_stale_read_does_not_wait_for_a_lookup() {
        let clock = Clock::new();
        let refresher = refresher(&clock, start_thread);
        let program = Program::new("sh");
        let pane = program.pane(refresher);
        assert_eq!(read_stale(&pane), "sh");

        program.set("vim");
        program.hold_next();
        clock.expire();
        assert_eq!(read_stale(&pane), "sh");
        program.wait_until_held();

        // If the lookup held this lock, the read below would wait for it
        assert!(pane.entry.try_lock().is_ok());
        // If it held this one, no read could start another thread
        assert!(refresher.worker.try_lock().is_some());
        assert_eq!(read_stale(&pane), "sh");

        program.release();
        finish_queue(refresher);
        assert_eq!(read_stale(&pane), "vim");
    }

    #[test]
    fn a_read_does_not_wait_for_the_lock_of_the_refresher() {
        let clock = Clock::new();
        let refresher = without_thread(&clock);
        let pane = pane(refresher, || "sh");
        read_stale(&pane);
        clock.expire();

        let worker = refresher.worker.lock();
        let (answer, wait) = unbounded();
        let reader = Arc::clone(&pane);
        std::thread::spawn(move || answer.send(read_stale(&reader)));
        assert_eq!(wait.recv_timeout(GIVE_UP).unwrap(), "sh");
        assert_eq!(worker.started, 0);
        drop(worker);

        // That read has queued the pane, and the next one starts the thread
        assert_eq!(refresher.due.1.len(), 1);
        read_stale(&pane);
        assert_eq!(refresher.due.1.len(), 1);
        assert_eq!(refresher.worker.lock().started, 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_read_that_waits_lends_its_priority_to_the_thread_that_stores() {
        /// The base priority of this thread, which includes any priority lent
        /// to it (checked on macOS 26.7.1)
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

        let pane = pane(without_thread(&Clock::new()), || "sh");
        read_stale(&pane);
        let own = priority();
        let _held = pane.lock_entry();

        let (raised, wait) = unbounded();
        let reader = Arc::clone(&pane);
        std::thread::spawn(move || {
            raise_this_thread();
            raised.send(priority()).unwrap();
            read_stale(&reader);
        });
        let raised = wait.recv_timeout(GIVE_UP).unwrap();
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
            std::thread::sleep(MS);
        }
    }

    #[test]
    fn a_change_shows_after_one_interval_and_the_queue() {
        const PANES: u32 = 20;
        let clock = Clock::new();
        let refresher = without_thread(&clock);
        let program = Program::new("sh");
        let mut panes: Vec<_> = (1..PANES)
            .map(|_| {
                let clock_in_lookup = clock.clone();
                pane(refresher, move || {
                    clock_in_lookup.advance(MS);
                    "sh"
                })
            })
            .collect();
        panes.push(program.pane(refresher));
        read_all_stale(&panes);

        let changed = clock.now();
        program.set("vim");
        clock.expire();
        read_all_stale(&panes);
        assert_eq!(read_stale(&panes[PANES as usize - 1]), "sh");
        while refresh_next(refresher) {}

        assert_eq!(read_stale(&panes[PANES as usize - 1]), "vim");
        assert!(clock.now() - changed <= PROC_INFO_CACHE_TTL + MS * PANES);
    }

    #[test]
    fn of_200_panes_95_percent_have_an_answer_under_a_second_old() {
        // About twice the higher 99th percentile of two runs on macOS 26.7.1,
        // at a load average of about twelve per core
        const LOOKUP: Duration = Duration::from_micros(700);
        let clock = Clock::new();
        let refresher = without_thread(&clock);
        let looked_up_at: Vec<Arc<Mutex<Instant>>> = (0..200)
            .map(|_| Arc::new(Mutex::new(clock.now())))
            .collect();
        let panes: Vec<_> = looked_up_at
            .iter()
            .map(|at| {
                let at = Arc::clone(at);
                let clock_in_lookup = clock.clone();
                pane(refresher, move || {
                    *at.lock() = clock_in_lookup.now();
                    clock_in_lookup.advance(LOOKUP);
                    "sh"
                })
            })
            .collect();

        let start = clock.now();
        let mut ages = vec![];
        while clock.now() - start < Duration::from_secs(2) {
            for (pane, at) in panes.iter().zip(&looked_up_at) {
                read_stale(pane);
                ages.push(clock.now() - *at.lock());
            }
            if !refresh_next(refresher) {
                clock.advance(MS);
            }
        }

        ages.sort();
        let p95 = ages[ages.len() * 95 / 100];
        let oldest = ages[ages.len() - 1];
        assert!(oldest > PROC_INFO_CACHE_TTL, "none expired: {:?}", oldest);
        assert!(p95 <= Duration::from_secs(1), "{:?}", p95);
    }

    #[test]
    fn a_pane_is_queued_once() {
        let clock = Clock::new();
        let refresher = without_thread(&clock);
        let panes: Vec<_> = (0..200).map(|_| pane(refresher, || "sh")).collect();
        read_all_stale(&panes);

        // The first read has nothing to return, so it looks for itself
        assert!(refresher.due.1.is_empty());
        assert_eq!(refresher.worker.lock().started, 0);

        clock.expire();
        for _ in 0..5 {
            read_all_stale(&panes);
        }
        assert_eq!(refresher.due.1.len(), 200);

        while refresh_next(refresher) {}
        clock.expire();
        read_stale(&panes[0]);
        assert_eq!(refresher.due.1.len(), 1);
    }

    #[test]
    fn a_lookup_that_hangs_holds_the_others_up_for_one_interval() {
        let clock = Clock::new();
        let (ended, end) = unbounded();
        let refresher = refresher(&clock, move |refresher, id| {
            let ended = ended.clone();
            std::thread::Builder::new()
                .spawn(move || {
                    refresher.run(id);
                    ended.send(id).unwrap();
                })
                .map(drop)
        });
        let started = || refresher.worker.lock().started;
        let (hung, other) = (Program::new("sh"), Program::new("sh"));
        let hung_pane = hung.pane(refresher);
        let other_pane = other.pane(refresher);
        read_stale(&hung_pane);
        read_stale(&other_pane);

        hung.set("vim");
        other.set("top");
        hung.hold_next();
        clock.expire();
        read_stale(&hung_pane);
        hung.wait_until_held();
        read_stale(&other_pane);
        assert_eq!(started(), 1);

        clock.expire();
        assert_eq!(read_stale(&other_pane), "sh");
        assert_eq!(started(), 2);
        finish_queue(refresher);
        assert_eq!(read_stale(&other_pane), "top");

        // The pane that hangs does not take the new thread as well
        clock.expire();
        assert_eq!(read_stale(&hung_pane), "sh");
        finish_queue(refresher);
        assert_eq!(started(), 2);

        hung.release();
        assert_eq!(end.recv_timeout(GIVE_UP).unwrap(), 1);
        assert_eq!(read_stale(&hung_pane), "vim");
        hung.set("sh");
        clock.expire();
        read_stale(&hung_pane);
        finish_queue(refresher);
        assert_eq!(read_stale(&hung_pane), "sh");
        assert_eq!(started(), 2);
        assert!(end.is_empty());
    }

    #[test]
    fn a_lookup_that_hangs_starts_one_thread_however_often_panes_are_read() {
        let clock = Clock::new();
        let refresher = without_thread(&clock);
        let panes = [pane(refresher, || "sh"), pane(refresher, || "sh")];
        read_all_stale(&panes);
        clock.expire();
        read_all_stale(&panes);
        assert_eq!(refresher.worker.lock().started, 1);

        // The first thread notes this when it begins a lookup. The reads below
        // start a second one, which never begins any in this test.
        refresher.worker.lock().busy_since = Some(clock.now());
        clock.expire();
        read_all_stale(&panes);
        assert_eq!(refresher.worker.lock().started, 2);
    }

    #[test]
    fn each_lookup_that_hangs_costs_the_others_one_interval() {
        let clock = Clock::new();
        let refresher = refresher(&clock, start_thread);
        let hung = [Program::new("sh"), Program::new("sh"), Program::new("sh")];
        let other = Program::new("sh");
        let hung_panes: Vec<_> = hung.iter().map(|hung| hung.pane(refresher)).collect();
        let other_pane = other.pane(refresher);
        read_all_stale(&hung_panes);
        read_stale(&other_pane);

        other.set("top");
        hung.iter().for_each(Program::hold_next);
        clock.expire();
        read_all_stale(&hung_panes);
        for (i, hung) in hung.iter().enumerate() {
            assert_eq!(read_stale(&other_pane), "sh");
            hung.wait_until_held();
            assert_eq!(refresher.worker.lock().started, i + 1);
            clock.expire();
        }
        assert_eq!(read_stale(&other_pane), "sh");
        finish_queue(refresher);
        assert_eq!(read_stale(&other_pane), "top");
        hung.iter().for_each(Program::release);
    }

    #[test]
    fn a_thread_that_is_held_up_stays_if_no_other_can_start() {
        let clock = Clock::new();
        let refresher = refresher(&clock, |refresher, id| {
            if id > 1 {
                return Err(std::io::ErrorKind::WouldBlock.into());
            }
            start_thread(refresher, id)
        });
        let (hung, other) = (Program::new("sh"), Program::new("sh"));
        let hung_pane = hung.pane(refresher);
        let other_pane = other.pane(refresher);
        read_stale(&hung_pane);
        read_stale(&other_pane);

        other.set("top");
        hung.hold_next();
        clock.expire();
        read_stale(&hung_pane);
        hung.wait_until_held();
        clock.expire();
        read_stale(&other_pane);
        assert_eq!(refresher.worker.lock().started, 1);

        hung.release();
        finish_queue(refresher);
        assert_eq!(read_stale(&other_pane), "top");
    }

    #[test]
    fn a_panic_in_a_lookup_does_not_end_the_refreshes() {
        let clock = Clock::new();
        let refresher = refresher(&clock, start_thread);
        let answer = Arc::new(Mutex::new(Some("sh")));
        let pane = {
            let answer = Arc::clone(&answer);
            pane(refresher, move || {
                let answer = *answer.lock();
                answer.expect("this test makes one lookup panic")
            })
        };
        read_stale(&pane);

        *answer.lock() = None;
        clock.expire();
        read_stale(&pane);
        finish_queue(refresher);

        // Another try has to wait, or a lookup that always panics would run
        // as often as the pane is read
        *answer.lock() = Some("vim");
        assert_eq!(read_stale(&pane), "sh");
        finish_queue(refresher);
        assert_eq!(read_stale(&pane), "sh");

        clock.expire();
        read_stale(&pane);
        finish_queue(refresher);
        assert_eq!(read_stale(&pane), "vim");
        assert_eq!(refresher.worker.lock().started, 1);
    }

    #[test]
    fn a_pane_that_closes_in_the_queue_is_skipped() {
        let clock = Clock::new();
        let refresher = without_thread(&clock);
        let lookups = Arc::new(Mutex::new(0));
        let pane = {
            let lookups = Arc::clone(&lookups);
            pane(refresher, move || {
                *lookups.lock() += 1;
                "sh"
            })
        };
        read_stale(&pane);
        clock.expire();
        read_stale(&pane);
        assert_eq!(refresher.due.1.len(), 1);

        drop(pane);
        // The queue does not keep what the lookup needs
        assert_eq!(Arc::strong_count(&lookups), 1);
        assert!(refresh_next(refresher));
        assert_eq!(*lookups.lock(), 1);
    }

    #[test]
    fn a_lookup_keeps_the_terminal_open() {
        let size = portable_pty::PtySize::default();
        let pair = portable_pty::native_pty_system().openpty(size).unwrap();
        let master: Box<dyn MasterPty> = pair.master;
        let pty = Arc::new(Mutex::new(master));
        let terminal = Arc::downgrade(&pty);
        let pane = LeaderCache::new(&pty).unwrap();

        // What the refresher holds while it looks
        let looking = Arc::clone(&pane);
        drop((pane, pty));
        assert!(terminal.upgrade().is_some());

        drop(looking);
        assert!(terminal.upgrade().is_none());
    }

    #[test]
    fn fetch_immediate_is_fresh_and_is_not_undone_by_an_older_lookup() {
        let clock = Clock::new();
        let refresher = refresher(&clock, start_thread);
        let program = Program::new("sh");
        let pane = program.pane(refresher);
        read_stale(&pane);
        program.set("top");
        assert_eq!(read(&pane, CachePolicy::FetchImmediate), "top");

        program.hold_next();
        clock.expire();
        read_stale(&pane);
        program.wait_until_held();

        clock.advance(MS);
        program.set("vim");
        assert_eq!(read(&pane, CachePolicy::FetchImmediate), "vim");

        program.release();
        finish_queue(refresher);
        assert_eq!(read_stale(&pane), "vim");
    }

    #[test]
    fn fetch_immediate_outlives_an_older_lookup_that_ends_before_it() {
        let clock = Clock::new();
        let refresher = refresher(&clock, start_thread);
        let program = Program::new("sh");
        let refresh_ends = Arc::new(AtomicBool::new(false));
        let pane = {
            let (clock, program) = (clock.clone(), program.clone());
            let refresh_ends = Arc::clone(&refresh_ends);
            pane(refresher, move || {
                if refresh_ends.swap(false, Ordering::SeqCst) {
                    clock.advance(MS);
                    program.release();
                    finish_queue(refresher);
                }
                program.look_up()
            })
        };
        read_stale(&pane);
        program.hold_next();
        clock.expire();
        read_stale(&pane);
        program.wait_until_held();

        clock.advance(MS);
        program.set("vim");
        refresh_ends.store(true, Ordering::SeqCst);
        assert_eq!(read(&pane, CachePolicy::FetchImmediate), "vim");
        assert_eq!(read_stale(&pane), "vim");
    }

    #[test]
    fn a_thread_that_cannot_start_is_tried_again_later() {
        let clock = Clock::new();
        let attempts = Arc::new(AtomicUsize::new(0));
        let refresher = {
            let attempts = Arc::clone(&attempts);
            refresher(&clock, move |refresher, id| {
                if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                start_thread(refresher, id)
            })
        };
        let program = Program::new("sh");
        let pane = program.pane(refresher);
        read_stale(&pane);
        program.set("vim");

        clock.expire();
        read_stale(&pane);
        read_stale(&pane);
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        clock.expire();
        assert_eq!(read_stale(&pane), "sh");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        finish_queue(refresher);
        assert_eq!(read_stale(&pane), "vim");
    }
}
