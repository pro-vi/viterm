//! Lets a thread that a keystroke waits for run ahead of ordinary threads, also one
//! of another program.
//!
//! macOS derives a thread's priority from its quality-of-service class and from
//! the role of its process.  A thread in the user-interactive class runs at
//! priority 47 in the app in front, and at 46 or below in an app behind it.  In
//! a process with no app role it runs at 31, as an ordinary thread does (macOS
//! 26.7.1).  An app starts with only its main thread in that class, and a new
//! thread does not inherit it.  A program that it starts does not inherit the role,
//! but its main thread is in that class too.
//!
//! That holds for an app and for what it starts.  A daemon or agent of launchd, a
//! process that sshd started, and whatever these start are no apps to macOS: a
//! role has no effect there, and a thread in the user-interactive class runs at 37
//! (macOS 26.7.1).
//!
//! Below, a thread in the user-interactive class is called raised, and one in the
//! default class ordinary.  A program is called raised when we gave it a role.
//!
//! On other systems nothing is raised: these functions do nothing and return
//! `Ok(None)`, `Ok(())` or `false`, and [`RaisedProgram::raise`] fails.

#[cfg(target_os = "macos")]
pub use macos::{
    has_app_role, lower_reactor_thread, lower_this_thread, raise_reactor_thread, raise_this_thread,
    set_app_role, BoundedRaise, RaisedProgram,
};

#[cfg(not(target_os = "macos"))]
pub fn raise_this_thread() -> anyhow::Result<Option<i32>> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub fn raise_reactor_thread() -> anyhow::Result<Option<i32>> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub fn lower_this_thread() -> anyhow::Result<Option<i32>> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub fn lower_reactor_thread() -> anyhow::Result<Option<i32>> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub fn set_app_role(_on: bool) -> anyhow::Result<Option<i32>> {
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
pub fn has_app_role() -> bool {
    false
}

#[cfg(not(target_os = "macos"))]
#[derive(Default)]
pub struct BoundedRaise {}

#[cfg(not(target_os = "macos"))]
impl BoundedRaise {
    pub fn before_work(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
pub enum RaisedProgram {}

#[cfg(not(target_os = "macos"))]
impl RaisedProgram {
    pub fn raise(_pid: u32) -> anyhow::Result<Self> {
        anyhow::bail!("a program can only be raised on macOS")
    }

    pub fn pid(&self) -> u32 {
        match *self {}
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use anyhow::Context as _;
    use async_io::Timer;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Wake, Waker};
    use std::time::{Duration, Instant};

    /// Puts the calling thread in the user-interactive class, and returns the
    /// priority that the kernel then reports for it.
    pub fn raise_this_thread() -> anyhow::Result<Option<i32>> {
        set_this_thread_class(USER_INTERACTIVE)?;
        Ok(Some(this_thread_priority()?))
    }

    /// Puts the calling thread in the class of an ordinary thread, and returns the
    /// priority that the kernel then reports for it.
    pub fn lower_this_thread() -> anyhow::Result<Option<i32>> {
        set_this_thread_class(libc::qos_class_t::QOS_CLASS_DEFAULT)?;
        Ok(Some(this_thread_priority()?))
    }

    const USER_INTERACTIVE: libc::qos_class_t = libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE;

    fn set_this_thread_class(class: libc::qos_class_t) -> anyhow::Result<()> {
        let err = unsafe { libc::pthread_set_qos_class_self_np(class, 0) };
        if err != 0 {
            return Err(std::io::Error::from_raw_os_error(err))
                .context("setting the class of a thread");
        }
        Ok(())
    }

    pub(super) fn this_thread_priority() -> anyhow::Result<i32> {
        let mut info: libc::thread_extended_info = unsafe { std::mem::zeroed() };
        let mut count = libc::THREAD_EXTENDED_INFO_COUNT;
        let err = unsafe {
            libc::thread_info(
                libc::pthread_mach_thread_np(libc::pthread_self()),
                libc::THREAD_EXTENDED_INFO as _,
                &mut info as *mut _ as _,
                &mut count,
            )
        };
        anyhow::ensure!(err == libc::KERN_SUCCESS, "thread_info returned {err}");
        Ok(info.pth_priority)
    }

    /// Does what [`raise_this_thread`] does, for the thread on which async-io
    /// waits for sockets and timers.  It blocks until that thread has run, for
    /// at most 5 seconds, so call it outside `block_on`.  Never call it from a
    /// waker: async-io calls wakers with its reactor locked (2.6.0), so no timer
    /// can fire.
    pub fn raise_reactor_thread() -> anyhow::Result<Option<i32>> {
        on_the_reactor_thread(raise_this_thread)
    }

    /// Does what [`lower_this_thread`] does, for the thread that
    /// [`raise_reactor_thread`] raises, and waits for it in the same way.
    pub fn lower_reactor_thread() -> anyhow::Result<Option<i32>> {
        on_the_reactor_thread(lower_this_thread)
    }

    type Change = fn() -> anyhow::Result<Option<i32>>;

    fn on_the_reactor_thread(change: Change) -> anyhow::Result<Option<i32>> {
        // async-io starts that thread itself and offers no handle to it, but
        // it is one of the threads that call wakers.
        const NAME: &str = "async-io"; // as of async-io 2.6.0

        struct Run(Change, flume::Sender<Option<anyhow::Result<Option<i32>>>>);
        impl Wake for Run {
            fn wake(self: Arc<Self>) {
                let right_thread = std::thread::current().name() == Some(NAME);
                self.1.try_send(right_thread.then(self.0)).ok();
            }
        }

        // A thread in `block_on` also waits for sockets and timers, and can fire
        // this timer instead.  If it has waited for more than 0.5 ms, it then
        // leaves the waiting to async-io's thread, but only until its own next
        // wake (async-io 2.6.0).  A delay longer than the time between those
        // wakes can miss every time.
        const DELAY: Duration = Duration::from_millis(1);

        // async-io drops the wakes it has collected if it then fails to
        // register a socket again (2.6.0).  Count a wake this late as dropped.
        const LATE: Duration = Duration::from_secs(1);

        // The caller can do its work without the raise, so do not hold it up.
        const LIMIT: Duration = Duration::from_secs(5);

        let deadline = Instant::now() + LIMIT;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let (tx, rx) = flume::bounded(1);
            let waker = Waker::from(Arc::new(Run(change, tx)));
            let mut timer = Timer::after(DELAY);
            let fired = Pin::new(&mut timer).poll(&mut Context::from_waker(&waker));
            // A timer that was due before the poll calls no waker.
            if fired.is_pending() {
                if let Ok(Some(raised)) = rx.recv_timeout(left.min(LATE)) {
                    return raised;
                }
            }
        }
        anyhow::bail!("no timer fired on the thread {NAME} within {LIMIT:?}")
    }

    static APP_ROLE: AtomicBool = AtomicBool::new(false);

    /// Whether `set_app_role(true)` is in effect
    pub fn has_app_role() -> bool {
        APP_ROLE.load(Ordering::Relaxed)
    }

    // The roles of XNU's sys/resource_private.h, which Apple does not document
    const PRIO_DARWIN_ROLE: i32 = 6;
    pub(super) const NO_ROLE: i32 = 0;
    pub(super) const ON_SCREEN: i32 = 2;

    /// `pid` 0 stands for this process.
    pub(super) fn role_of(pid: u32) -> anyhow::Result<i32> {
        let role = unsafe { libc::getpriority(PRIO_DARWIN_ROLE, pid) };
        if role < 0 {
            return Err(std::io::Error::last_os_error()).context("reading a role");
        }
        Ok(role)
    }

    pub(super) fn set_role_of(pid: u32, role: i32) -> std::io::Result<()> {
        match unsafe { libc::setpriority(PRIO_DARWIN_ROLE, pid, role) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    /// Gives this process the role of an app that is on screen, so that its
    /// threads in the user-interactive class run ahead of ordinary ones, or
    /// takes the role away.  Returns the role that the kernel then reports: 2
    /// for such an app, 0 for none.  Where a role has no effect, a role once given
    /// stays.
    pub fn set_app_role(on: bool) -> anyhow::Result<Option<i32>> {
        if on {
            // mach/task_policy.h
            const TASK_CATEGORY_POLICY: u32 = 1;
            const TASK_DEFAULT_APPLICATION: i32 = 7;
            extern "C" {
                fn task_policy_set(
                    task: libc::task_t,
                    flavor: u32,
                    policy: *const i32,
                    count: libc::mach_msg_type_number_t,
                ) -> libc::kern_return_t;
            }
            let err = unsafe {
                #[allow(deprecated)] // in favor of a crate that we do not use
                let task = libc::mach_task_self();
                task_policy_set(task, TASK_CATEGORY_POLICY, &TASK_DEFAULT_APPLICATION, 1)
            };
            anyhow::ensure!(err == libc::KERN_SUCCESS, "task_policy_set returned {err}");
            APP_ROLE.store(true, Ordering::Relaxed);
        } else {
            APP_ROLE.store(false, Ordering::Relaxed);

            // `task_policy_set` cannot take a role away (macOS 26.7.1).
            if let Err(err) = set_role_of(0, NO_ROLE) {
                // This is the answer where a role has no effect.
                if err.raw_os_error() != Some(libc::ENOTSUP) {
                    return Err(err)
                        .context("taking the app role away; restart the process instead");
                }
            }
        }
        Ok(Some(role_of(0)?))
    }

    /// Another program that has the role of an app on screen until this is dropped.
    /// Its threads in the user-interactive class then run ahead of ordinary ones.  At
    /// first that is only its main thread.  The programs that it starts stay ordinary.
    /// If it becomes a program of another user through `exec`, nobody but root can
    /// take the role away, and it keeps it.  A role that is given or taken away while
    /// the program is in `exec` can change back (all on macOS 26.7.1).
    pub struct RaisedProgram {
        pub(super) pid: u32,
        started: StartTime,
    }

    impl RaisedProgram {
        /// Changes nothing and fails if the program has a role already, belongs to
        /// another user, or is no app to macOS.
        pub fn raise(pid: u32) -> anyhow::Result<Self> {
            let started = start_time(pid)?;
            let role = role_of(pid)?;
            anyhow::ensure!(role == NO_ROLE, "process {pid} has role {role} already");
            set_role_of(pid, ON_SCREEN).with_context(|| format!("raising process {pid}"))?;
            Ok(Self { pid, started })
        }

        pub fn pid(&self) -> u32 {
            self.pid
        }

        fn lower(&self) -> anyhow::Result<()> {
            // The program can have ended, and another one can have its pid by now.
            let started = start_time(self.pid)?;
            anyhow::ensure!(started == self.started, "it is another program now");
            let role = role_of(self.pid)?;
            anyhow::ensure!(role == ON_SCREEN, "someone else gave it role {role}");
            set_role_of(self.pid, NO_ROLE).context("taking the role away")
        }
    }

    impl Drop for RaisedProgram {
        fn drop(&mut self) {
            if let Err(err) = self.lower() {
                log::debug!("leaving process {} as it is: {err:#}", self.pid);
            }
        }
    }

    /// Seconds and microseconds.  Together with the pid, this names one process.
    /// `exec` keeps both (macOS 26.7.1).
    type StartTime = (u64, u64);

    fn start_time(pid: u32) -> anyhow::Result<StartTime> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        let len = unsafe {
            let info = &mut info as *mut _ as _;
            libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, info, size)
        };
        if len != size {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("reading when process {pid} started"));
        }
        Ok((info.pbi_start_tvsec, info.pbi_start_tvusec))
    }

    /// Raises the thread that uses it, and leaves it raised between pieces of work,
    /// so that it starts on the next one at once.  When the thread has used 5 ms of
    /// CPU time in a period of 100 ms, the next [`before_work`](Self::before_work)
    /// lowers it, until one that comes after that period.  The kernel sets no such
    /// limit (macOS 26.7.1).  The thread is raised only while `set_app_role(true)` is in
    /// effect and its CPU time can be read.
    #[derive(Default)]
    pub struct BoundedRaise {
        raised: bool,
        /// When this period began, and the CPU time of the thread at that point
        period: Option<(Instant, Duration)>,
    }

    impl BoundedRaise {
        /// Call this on the thread before each piece of work.  It must not panic: that
        /// would end the thread, and with it all later work.
        pub fn before_work(&mut self) -> anyhow::Result<()> {
            let raise = has_app_role() && self.is_within_bounds(Instant::now(), this_thread_cpu());
            if self.raised != raise {
                self.raised = raise;
                if raise {
                    raise_this_thread()?;
                } else {
                    lower_this_thread()?;
                }
            }
            Ok(())
        }

        /// `cpu` is the CPU time of the thread, or `None` if it could not be read.
        pub(super) fn is_within_bounds(&mut self, now: Instant, cpu: Option<Duration>) -> bool {
            const PERIOD: Duration = Duration::from_millis(100);
            const CPU_TIME: Duration = Duration::from_millis(5);
            let Some(cpu) = cpu else {
                return false;
            };
            match self.period {
                Some((began, cpu_then)) if now.saturating_duration_since(began) < PERIOD => cpu
                    .checked_sub(cpu_then)
                    .map_or(false, |used| used < CPU_TIME),
                _ => {
                    self.period = Some((now, cpu));
                    true
                }
            }
        }
    }

    fn this_thread_cpu() -> Option<Duration> {
        let mut time: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) } != 0 {
            return None;
        }
        Some(Duration::new(time.tv_sec as u64, time.tv_nsec as u32))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::macos::{role_of, set_role_of, this_thread_priority, NO_ROLE, ON_SCREEN};
    use super::*;
    use async_io::{block_on, Async, Timer};
    use std::ffi::CString;
    use std::future::Future;
    use std::io::{Read, Write};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixStream;
    use std::pin::Pin;
    use std::process::{Child, Command};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::task::{Context, Wake, Waker};
    use std::time::{Duration, Instant};

    const DEFAULT: i32 = 4;
    const USER_INTERACTIVE: i32 = 6;

    fn this_thread() -> libc::mach_port_t {
        unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) }
    }

    /// The class the kernel holds for a thread, in the kernel's own numbers.
    /// `pthread_get_qos_class_np` returns the pthread library's copy instead
    /// (libpthread-539).  A test process has no app role, so its priority does
    /// not show the class either.  The flavor is THREAD_QOS_POLICY of XNU's
    /// thread_policy_private.h, checked on macOS 26.7.1.
    fn kernel_class(thread: libc::mach_port_t) -> i32 {
        let mut policy = [0i32; 2]; // class, relative priority
        let mut count = policy.len() as _;
        let mut is_default = 0;
        let err = unsafe {
            libc::thread_policy_get(thread, 9, policy.as_mut_ptr(), &mut count, &mut is_default)
        };
        assert_eq!((err, is_default), (libc::KERN_SUCCESS, 0));
        policy[0]
    }

    #[test]
    fn raises_the_calling_thread() {
        std::thread::spawn(|| {
            assert_eq!(kernel_class(this_thread()), DEFAULT);
            let priority = raise_this_thread().unwrap();
            assert_eq!(kernel_class(this_thread()), USER_INTERACTIVE);
            assert!(priority > Some(0), "priority {:?}", priority);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn reports_a_refusal() {
        std::thread::spawn(|| unsafe {
            // After this call macOS refuses the thread any class (pthread/qos.h).
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = 31;
            let err = libc::pthread_setschedparam(libc::pthread_self(), libc::SCHED_OTHER, &param);
            assert_eq!(err, 0);
            raise_this_thread().unwrap_err();
        })
        .join()
        .unwrap();
    }

    extern "C" {
        fn posix_spawnattr_setprocesstype_np(
            attr: *mut libc::posix_spawnattr_t,
            process_type: libc::c_int,
        ) -> libc::c_int;
    }

    /// Runs `test` in two processes of its own, because the role belongs to
    /// the whole process: one that macOS counts as an app, and one of the
    /// kind that launchd starts.  `test` is told whether it runs in the app.
    /// `name` is the path of the calling test.
    fn in_own_processes(name: &str, test: impl FnOnce(bool)) {
        const KIND: &str = "PRIORITY_TEST_PROCESS_KIND";
        const PASSED: i32 = 77; // not what a run without any test ends with
        if let Some(kind) = std::env::var_os(KIND) {
            test(kind == "app");
            std::process::exit(PASSED);
        }

        // POSIX_SPAWN_PROC_TYPE_APP_DEFAULT and _DAEMON_STANDARD of XNU's
        // spawn_private.h, checked on macOS 26.7.1
        for (kind, process_type) in [("app", 0x100), ("daemon", 0x300)] {
            let c = |s: &std::ffi::OsStr| CString::new(s.as_bytes()).unwrap();
            let pointers = |strings: &[CString]| -> Vec<*mut libc::c_char> {
                let strings = strings.iter().map(|s| s.as_ptr() as *mut _);
                strings.chain([std::ptr::null_mut()]).collect()
            };
            let exe = std::env::current_exe().unwrap();
            let args = [exe.as_os_str(), "--exact".as_ref(), name.as_ref()].map(c);
            let mut env: Vec<_> = std::env::vars_os()
                .map(|(mut var, value)| {
                    var.push("=");
                    var.push(value);
                    c(&var)
                })
                .collect();
            env.push(CString::new(format!("{KIND}={kind}")).unwrap());

            let mut status = 0;
            unsafe {
                let mut attr = std::mem::zeroed();
                assert_eq!(libc::posix_spawnattr_init(&mut attr), 0);
                let err = posix_spawnattr_setprocesstype_np(&mut attr, process_type);
                assert_eq!(err, 0);
                let mut pid = 0;
                let err = libc::posix_spawn(
                    &mut pid,
                    args[0].as_ptr(),
                    std::ptr::null(),
                    &attr,
                    pointers(&args).as_ptr(),
                    pointers(&env).as_ptr(),
                );
                assert_eq!(err, 0);
                libc::posix_spawnattr_destroy(&mut attr);
                assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
            }
            let passed = libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == PASSED;
            assert!(passed, "failed in the process of type {}", kind);
        }
    }

    #[test]
    fn the_role_and_the_class_lift_a_thread() {
        in_own_processes(
            "priority::tests::the_role_and_the_class_lift_a_thread",
            |is_app| {
                let new_thread = || {
                    // Not with `join`: it lends the priority of the thread that waits.
                    let (tx, rx) = flume::bounded(1);
                    std::thread::spawn(move || tx.send(this_thread_priority().unwrap()));
                    rx.recv().unwrap()
                };
                let ordinary = new_thread();

                assert_eq!(set_app_role(true).unwrap(), Some(2));
                let raised = raise_this_thread().unwrap().unwrap();
                assert!(raised > ordinary, "{} is not above {}", raised, ordinary);
                assert_eq!(this_thread_priority().unwrap(), raised);
                assert_eq!(new_thread(), ordinary);

                let role = set_app_role(false).unwrap();
                if is_app {
                    // Every raised thread is an ordinary one now.
                    assert_eq!(role, Some(0));
                    assert_eq!(this_thread_priority().unwrap(), ordinary);
                }
                assert_eq!(lower_this_thread().unwrap(), Some(ordinary));
                assert_eq!(kernel_class(this_thread()), DEFAULT);
            },
        );
    }

    /// A program that does nothing, and ends with this value
    struct Program(Child);

    impl Program {
        fn start() -> Self {
            Self(Command::new("/bin/sleep").arg("600").spawn().unwrap())
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }

        fn role(&self) -> i32 {
            role_of(self.pid()).unwrap()
        }
    }

    impl Drop for Program {
        fn drop(&mut self) {
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }

    #[test]
    fn a_program_is_raised_until_dropped() {
        in_own_processes(
            "priority::tests::a_program_is_raised_until_dropped",
            |is_app| {
                let program = Program::start();
                assert_eq!(program.role(), NO_ROLE);
                let raised = RaisedProgram::raise(program.pid());
                if is_app {
                    let raised = raised.unwrap();
                    assert_eq!(raised.pid(), program.pid());
                    assert_eq!(program.role(), ON_SCREEN);
                    drop(raised);
                } else {
                    // The kernel gives it no role (macOS 26.7.1).
                    assert!(raised.is_err());
                }
                assert_eq!(program.role(), NO_ROLE);
            },
        );
    }

    #[test]
    fn a_role_that_someone_else_gave_is_left_alone() {
        const OTHER: i32 = 4; // PRIO_DARWIN_ROLE_UI_NON_FOCAL
        in_own_processes(
            "priority::tests::a_role_that_someone_else_gave_is_left_alone",
            |is_app| {
                if !is_app {
                    return;
                }
                let program = Program::start();
                for role in [OTHER, ON_SCREEN] {
                    set_role_of(program.pid(), role).unwrap();
                    assert!(RaisedProgram::raise(program.pid()).is_err());
                    assert_eq!(program.role(), role);
                }

                set_role_of(program.pid(), NO_ROLE).unwrap();
                let raised = RaisedProgram::raise(program.pid()).unwrap();
                set_role_of(program.pid(), OTHER).unwrap();
                drop(raised);
                assert_eq!(program.role(), OTHER);
            },
        );
    }

    #[test]
    fn only_the_program_that_was_raised_is_lowered() {
        in_own_processes(
            "priority::tests::only_the_program_that_was_raised_is_lowered",
            |is_app| {
                if !is_app {
                    return;
                }
                let program = Program::start();
                let mut raised = RaisedProgram::raise(program.pid()).unwrap();
                // As if the program had ended, and this one had got its pid
                let other = Program::start();
                set_role_of(other.pid(), ON_SCREEN).unwrap();
                raised.pid = other.pid();
                drop(raised);
                assert_eq!(other.role(), ON_SCREEN);
            },
        );
    }

    #[test]
    fn a_program_that_cannot_be_raised_is_refused() {
        in_own_processes(
            "priority::tests::a_program_that_cannot_be_raised_is_refused",
            |_| {
                let ended = Program::start().pid();
                let of_another_user = 1; // launchd
                let this_process = 0; // what the kernel takes 0 for
                for pid in [ended, of_another_user, this_process] {
                    assert!(RaisedProgram::raise(pid).is_err(), "raised {}", pid);
                }
                assert_eq!(role_of(0).unwrap(), NO_ROLE);
            },
        );
    }

    #[test]
    fn a_bounded_raise_ends_when_the_thread_has_used_its_time() {
        let ms = Duration::from_millis;
        let start = Instant::now();
        let mut raise = BoundedRaise::default();
        for (at, cpu, within) in [
            (0, 500, true),
            (20, 504, true),
            (30, 505, false),
            (99, 505, false),
            (100, 506, true),
            (150, 510, true),
            (199, 511, false),
        ] {
            let found = raise.is_within_bounds(start + ms(at), Some(ms(cpu)));
            assert_eq!(found, within, "at {} ms", at);
        }

        in_own_processes(
            "priority::tests::a_bounded_raise_ends_when_the_thread_has_used_its_time",
            |_| {
                let mut raise = BoundedRaise::default();
                for (role, class) in [(false, DEFAULT), (true, USER_INTERACTIVE), (false, DEFAULT)]
                {
                    set_app_role(role).unwrap();
                    raise.before_work().unwrap();
                    assert_eq!(kernel_class(this_thread()), class);
                }

                set_app_role(true).unwrap();
                let start = Instant::now();
                loop {
                    raise.before_work().unwrap();
                    if kernel_class(this_thread()) == DEFAULT {
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(60), "still raised");
                    let work = Instant::now();
                    while work.elapsed() < ms(1) {}
                }
                std::thread::sleep(ms(100));
                raise.before_work().unwrap();
                assert_eq!(kernel_class(this_thread()), USER_INTERACTIVE);
            },
        );
    }

    #[test]
    fn a_thread_with_an_unknown_cpu_time_is_not_raised() {
        let now = Instant::now();
        let ms = |n| Some(Duration::from_millis(n));
        let mut raise = BoundedRaise::default();
        assert!(!raise.is_within_bounds(now, None));
        assert!(raise.is_within_bounds(now, ms(500)));
        assert!(!raise.is_within_bounds(now, ms(499)), "lower than before");
        assert!(!raise.is_within_bounds(now, None));
        assert!(raise.is_within_bounds(now, ms(504)));
        assert!(!raise.is_within_bounds(now, ms(505)), "5 ms used in all");
    }

    /// Calls `f` on the thread that takes the wake of a timer.  Keep the timer
    /// until then: dropping it cancels the call.
    fn on_a_wake(f: impl Fn() + Send + Sync + 'static) -> Timer {
        struct Call<F>(F);
        impl<F: Fn() + Send + Sync + 'static> Wake for Call<F> {
            fn wake(self: Arc<Self>) {
                (self.0)()
            }
        }
        let waker = Waker::from(Arc::new(Call(f)));
        loop {
            let mut timer = Timer::after(Duration::from_millis(1));
            let fired = Pin::new(&mut timer).poll(&mut Context::from_waker(&waker));
            // A timer that was due before the poll calls no waker.
            if fired.is_pending() {
                return timer;
            }
        }
    }

    fn thread_taking_a_wake() -> (Option<String>, libc::mach_port_t) {
        let (tx, rx) = flume::bounded(1);
        let _timer = on_a_wake(move || {
            let name = std::thread::current().name().map(str::to_string);
            tx.send((name, this_thread())).ok();
        });
        rx.recv().unwrap()
    }

    #[test]
    fn raises_the_reactor_thread_while_another_competes() {
        let (_, reactor) = (0..100)
            .map(|_| thread_taking_a_wake())
            .find(|(name, _)| name.as_deref() == Some("async-io"))
            .expect("a wake on the thread of async-io");
        let caller = this_thread();
        let caller_class = kernel_class(caller);
        assert_eq!(kernel_class(reactor), DEFAULT);

        // Like the thread of a mux connection, this one waits for a socket in
        // `block_on`.
        let (near, mut far) = UnixStream::pair().unwrap();
        let (tx, rx) = flume::bounded(1);
        let answering = std::thread::spawn(move || {
            tx.send(this_thread()).unwrap();
            block_on(async {
                let near = Async::new(near).unwrap();
                let mut byte = [0];
                while near.read_with(|mut s| s.read(&mut byte)).await.unwrap() > 0 {
                    near.write_with(|mut s| s.write(&byte)).await.unwrap();
                }
            })
        });
        let competitor = rx.recv().unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let asking = std::thread::spawn({
            let done = done.clone();
            move || {
                while !done.load(Ordering::Relaxed) {
                    far.write_all(b"?").unwrap();
                    far.read_exact(&mut [0]).unwrap();
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        });

        let mut lost_wakes = 0;
        let mut rounds = 0;
        while rounds < 50 || lost_wakes < 5 {
            raise_reactor_thread().unwrap();
            lost_wakes += (thread_taking_a_wake().1 == competitor) as usize;
            rounds += 1;
            assert!(rounds < 10_000, "the competitor took {} wakes", lost_wakes);
        }

        assert_eq!(kernel_class(reactor), USER_INTERACTIVE);
        assert_eq!(kernel_class(competitor), DEFAULT);
        assert_eq!(kernel_class(caller), caller_class);
        lower_reactor_thread().unwrap();
        assert_eq!(kernel_class(reactor), DEFAULT);
        done.store(true, Ordering::Relaxed);
        asking.join().unwrap();
        answering.join().unwrap();

        // A reactor that does not answer must not hold the caller for ever.
        let (tx, rx) = flume::bounded(0);
        let _timer = on_a_wake(move || {
            tx.send(()).ok(); // now it is held
            tx.send(()).ok(); // until `rx` is gone
        });
        rx.recv().unwrap();
        let (tx, gave_up) = flume::bounded(1);
        std::thread::spawn(move || tx.send(raise_reactor_thread().is_err()));
        assert_eq!(gave_up.recv_timeout(Duration::from_secs(60)), Ok(true));
        drop(rx);
    }
}
