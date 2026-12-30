use anyhow::{anyhow, Result};
use async_executor::Executor;
use flume::{bounded, unbounded, Receiver, Sender, TryRecvError};
use metrics::Histogram;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};
use std::time::Instant;

pub use async_task::{Runnable, Task};
pub type SpawnFunc = Box<dyn FnOnce() + Send>;
pub type ScheduleFunc = Box<dyn Fn(Runnable) + Send + Sync + 'static>;

fn no_scheduler_configured(_: Runnable) {
    panic!("no scheduler has been configured");
}

lazy_static::lazy_static! {
    static ref ON_MAIN_THREAD: Mutex<ScheduleFunc> = Mutex::new(Box::new(no_scheduler_configured));
    static ref ON_MAIN_THREAD_LOW_PRI: Mutex<ScheduleFunc> = Mutex::new(Box::new(no_scheduler_configured));
    static ref SCOPED_EXECUTOR: Mutex<Option<Arc<Executor<'static>>>> = Mutex::new(None);
}

static SCHEDULER_CONFIGURED: AtomicBool = AtomicBool::new(false);

fn schedule_runnable(runnable: Runnable, high_pri: bool) {
    let func = if high_pri {
        ON_MAIN_THREAD.lock()
    } else {
        ON_MAIN_THREAD_LOW_PRI.lock()
    }
    .unwrap();
    func(runnable);
}

pub fn is_scheduler_configured() -> bool {
    SCHEDULER_CONFIGURED.load(Ordering::Relaxed)
}

/// Set callbacks for scheduling normal and low priority futures.
/// Why this and not "just tokio"?  In a GUI application there is typically
/// a special GUI processing loop that may need to run on the "main thread",
/// so we can't just run a tokio/mio loop in that context.
/// This particular crate has no real knowledge of how that plumbing works,
/// it just provides the abstraction for scheduling the work.
/// This function allows the embedding application to set that up.
pub fn set_schedulers(main: ScheduleFunc, low_pri: ScheduleFunc) {
    *ON_MAIN_THREAD.lock().unwrap() = Box::new(main);
    *ON_MAIN_THREAD_LOW_PRI.lock().unwrap() = Box::new(low_pri);
    SCHEDULER_CONFIGURED.store(true, Ordering::Relaxed);
}

/// Spawn a new thread to execute the provided function.
/// Returns a JoinHandle that implements the Future trait
/// and that can be used to await and yield the return value
/// from the thread.
/// Can be called from any thread.
pub fn spawn_into_new_thread<F, T>(f: F) -> Task<Result<T>>
where
    F: FnOnce() -> Result<T>,
    F: Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = bounded(1);

    // Holds the waker that may later observe
    // during the Future::poll call.
    struct WakerHolder {
        waker: Mutex<Option<Waker>>,
    }

    let holder = Arc::new(WakerHolder {
        waker: Mutex::new(None),
    });

    let thread_waker = Arc::clone(&holder);
    std::thread::spawn(move || {
        // Run the thread
        let res = f();
        // Pass the result back, unless the task was dropped meanwhile
        if tx.send(res).is_err() {
            return;
        }
        // If someone polled the thread before we got here,
        // they will have populated the waker; extract it
        // and wake up the scheduler so that it will poll
        // the result again.
        let mut waker = thread_waker.waker.lock().unwrap();
        if let Some(waker) = waker.take() {
            waker.wake();
        }
    });

    struct PendingResult<T> {
        rx: Receiver<Result<T>>,
        holder: Arc<WakerHolder>,
    }

    impl<T> std::future::Future for PendingResult<T> {
        type Output = Result<T>;

        fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context) -> Poll<Self::Output> {
            match self.rx.try_recv() {
                Ok(res) => Poll::Ready(res),
                Err(TryRecvError::Empty) => {
                    let mut waker = self.holder.waker.lock().unwrap();
                    waker.replace(cx.waker().clone());
                    Poll::Pending
                }
                Err(TryRecvError::Disconnected) => {
                    Poll::Ready(Err(anyhow!("thread terminated without providing a result")))
                }
            }
        }
    }

    spawn_into_main_thread(PendingResult { rx, holder })
}

fn get_scoped() -> Option<Arc<Executor<'static>>> {
    SCOPED_EXECUTOR.lock().unwrap().as_ref().map(Arc::clone)
}

/// Spawn a future into the main thread; it will be polled in the
/// main thread.
/// This function can be called from any thread.
/// If you are on the main thread already, consider using
/// spawn() instead to lift the `Send` requirement.
pub fn spawn_into_main_thread<F, R>(future: F) -> Task<R>
where
    F: Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    if let Some(executor) = get_scoped() {
        return executor.spawn(future);
    }
    let (runnable, task) = async_task::spawn(future, |runnable| schedule_runnable(runnable, true));
    runnable.schedule();
    task
}

/// Spawn a future into the main thread; it will be polled in
/// the main thread in the low priority queue--all other normal
/// priority items will be drained before considering low priority
/// spawns.
/// If you are on the main thread already, consider using `spawn_with_low_priority`
/// instead to lift the `Send` requirement.
pub fn spawn_into_main_thread_with_low_priority<F, R>(future: F) -> Task<R>
where
    F: Future<Output = R> + Send + 'static,
    R: Send + 'static,
{
    if let Some(executor) = get_scoped() {
        return executor.spawn(future);
    }
    let (runnable, task) = async_task::spawn(future, |runnable| schedule_runnable(runnable, false));
    runnable.schedule();
    task
}

/// Spawn a future with normal priority.
pub fn spawn<F, R>(future: F) -> Task<R>
where
    F: Future<Output = R> + 'static,
    R: 'static,
{
    let (runnable, task) =
        async_task::spawn_local(future, |runnable| schedule_runnable(runnable, true));
    runnable.schedule();
    task
}

/// Spawn a future with low priority; it will be polled only after
/// all other normal priority items are processed.
pub fn spawn_with_low_priority<F, R>(future: F) -> Task<R>
where
    F: Future<Output = R> + 'static,
    R: 'static,
{
    let (runnable, task) =
        async_task::spawn_local(future, |runnable| schedule_runnable(runnable, false));
    runnable.schedule();
    task
}

/// Block the current thread until the passed future completes.
pub use async_io::block_on;

struct QueuedRunnable {
    runnable: Runnable,
    at: Instant,
}

/// Runs normal and low priority tasks from one queue, in the order that they
/// are scheduled.
///
/// Each time a task is taken from the queue, it adds one value to each of two
/// histograms: `simple_executor.spawn_delay`, how long it waited there, and
/// `simple_executor.run`, how long it then ran. The runs add up to the time that
/// the thread spent running tasks. Both are elapsed time, not CPU time.
///
/// The wait is recorded before the task runs, so while one is running, or
/// stuck, `simple_executor.spawn_delay` holds one value more than
/// `simple_executor.run`.
pub struct SimpleExecutor {
    rx: Receiver<QueuedRunnable>,
    spawn_delay: Histogram,
    run: Histogram,
}

impl SimpleExecutor {
    /// The timings go to the metrics recorder that is installed when this is
    /// called; with none installed by then, they are dropped. The histograms are
    /// looked up only here, because each lookup can take a lock that every
    /// thread's metrics share.
    pub fn new() -> Self {
        let (tx, rx) = unbounded();

        let scheduler = |tx: Sender<QueuedRunnable>| -> ScheduleFunc {
            Box::new(move |runnable| {
                let at = Instant::now();
                tx.send(QueuedRunnable { runnable, at }).ok();
            })
        };
        set_schedulers(scheduler(tx.clone()), scheduler(tx));
        Self {
            rx,
            spawn_delay: metrics::histogram!("simple_executor.spawn_delay"),
            run: metrics::histogram!("simple_executor.run"),
        }
    }

    pub fn tick(&self) -> anyhow::Result<()> {
        match self.rx.recv() {
            Ok(QueuedRunnable { runnable, at }) => {
                let start = Instant::now();
                self.spawn_delay.record(start.duration_since(at));
                runnable.run();
                self.run.record(start.elapsed());
            }
            Err(err) => anyhow::bail!("while waiting for events: {:?}", err),
        };
        Ok(())
    }
}

pub struct ScopedExecutor {}

impl ScopedExecutor {
    pub fn new() -> Self {
        SCOPED_EXECUTOR
            .lock()
            .unwrap()
            .replace(Arc::new(Executor::new()));

        Self {}
    }

    pub async fn run<T>(&self, future: impl Future<Output = T>) -> T {
        get_scoped()
            .expect("SCOPED_EXECUTOR to be alive as long as ScopedExecutor")
            .run(future)
            .await
    }
}

impl Drop for ScopedExecutor {
    fn drop(&mut self) {
        SCOPED_EXECUTOR.lock().unwrap().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics::{
        Counter, Gauge, HistogramFn, Key, KeyName, Metadata, Recorder, SharedString, Unit,
    };
    use std::collections::HashMap;
    use std::thread::sleep;
    use std::time::Duration;

    const PLANTED: Duration = Duration::from_millis(20);
    const SPAWN_DELAY: &str = "simple_executor.spawn_delay";
    const RUN: &str = "simple_executor.run";

    /// The values recorded into one histogram, in seconds, oldest first.
    #[derive(Default)]
    struct Values(Mutex<Vec<f64>>);

    impl HistogramFn for Values {
        fn record(&self, value: f64) {
            self.0.lock().unwrap().push(value);
        }
    }

    #[derive(Default)]
    struct TestRecorder(Mutex<HashMap<String, Arc<Values>>>);

    impl TestRecorder {
        fn values(&self, name: &str) -> Vec<f64> {
            self.0.lock().unwrap()[name].0.lock().unwrap().clone()
        }
    }

    impl Recorder for TestRecorder {
        fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}
        fn register_counter(&self, _: &Key, _: &Metadata) -> Counter {
            Counter::noop()
        }
        fn register_gauge(&self, _: &Key, _: &Metadata) -> Gauge {
            Gauge::noop()
        }
        fn register_histogram(&self, key: &Key, _: &Metadata) -> Histogram {
            let mut histograms = self.0.lock().unwrap();
            Histogram::from_arc(
                histograms
                    .entry(key.name().to_string())
                    .or_default()
                    .clone(),
            )
        }
    }

    /// Runs `test` with a new executor, and returns its result with the spawn
    /// delays and the runs that the executor recorded.
    fn record<T>(
        test: impl FnOnce(&SimpleExecutor, &Arc<TestRecorder>) -> T,
    ) -> (T, Vec<f64>, Vec<f64>) {
        // The schedulers that an executor installs are shared by the process
        static ONE_EXECUTOR: Mutex<()> = Mutex::new(());
        let _guard = ONE_EXECUTOR.lock().unwrap_or_else(|err| err.into_inner());

        let recorder = Arc::new(TestRecorder::default());
        let executor = metrics::with_local_recorder(&*recorder, SimpleExecutor::new);
        let result = test(&executor, &recorder);
        (result, recorder.values(SPAWN_DELAY), recorder.values(RUN))
    }

    /// Runs one queued task, and returns how long that took in all. The task's
    /// own time is part of it, so it is an upper limit for that time however
    /// busy the machine is.
    fn timed_tick(executor: &SimpleExecutor) -> f64 {
        let start = Instant::now();
        executor.tick().unwrap();
        start.elapsed().as_secs_f64()
    }

    #[test]
    fn a_wait_before_a_job_is_spawn_delay_only() {
        let (tick, spawn_delay, run) = record(|executor, _| {
            spawn_into_main_thread(async {}).detach();
            sleep(PLANTED);
            timed_tick(executor)
        });

        assert_eq!((spawn_delay.len(), run.len()), (1, 1));
        assert!(spawn_delay[0] >= PLANTED.as_secs_f64(), "{:?}", spawn_delay);
        assert!(run[0] <= tick, "{:?} is over {}", run, tick);
    }

    #[test]
    fn a_slow_job_is_its_own_run_and_the_next_jobs_spawn_delay() {
        let ((before_slow, second_tick), spawn_delay, run) = record(|executor, _| {
            let spawned = Instant::now();
            let slow = spawn_into_main_thread(async move {
                let before_slow = spawned.elapsed().as_secs_f64();
                sleep(PLANTED);
                before_slow
            });
            spawn_into_main_thread(async {}).detach();
            executor.tick().unwrap();
            let second_tick = timed_tick(executor);
            (block_on(slow), second_tick)
        });

        assert_eq!((spawn_delay.len(), run.len()), (2, 2));
        assert!(
            spawn_delay[0] <= before_slow,
            "{:?} is over {}",
            spawn_delay,
            before_slow
        );
        assert!(run[0] >= PLANTED.as_secs_f64(), "{:?}", run);
        assert!(
            spawn_delay[1] >= run[0],
            "{:?} is under {:?}",
            spawn_delay,
            run
        );
        assert!(run[1] <= second_tick, "{:?} is over {}", run, second_tick);
    }

    #[test]
    fn waiting_for_a_job_is_not_a_run() {
        let (since_spawned, spawn_delay, run) = record(|executor, _| {
            let spawner = std::thread::spawn(|| {
                sleep(PLANTED);
                let spawned = Instant::now();
                spawn_into_main_thread(async {}).detach();
                spawned
            });
            executor.tick().unwrap();
            let ticked = Instant::now();
            (ticked - spawner.join().unwrap()).as_secs_f64()
        });

        assert_eq!((spawn_delay.len(), run.len()), (1, 1));
        assert!(
            run[0] <= since_spawned,
            "{:?} is over {}",
            run,
            since_spawned
        );
    }

    #[test]
    fn a_running_job_has_recorded_only_its_wait() {
        let (during, spawn_delay, run) = record(|executor, recorder| {
            let recorder = Arc::clone(recorder);
            let job = spawn_into_main_thread(async move {
                (
                    recorder.values(SPAWN_DELAY).len(),
                    recorder.values(RUN).len(),
                )
            });
            executor.tick().unwrap();
            block_on(job)
        });

        assert_eq!(during, (1, 0));
        assert_eq!((spawn_delay.len(), run.len()), (1, 1));
    }

    #[test]
    fn every_poll_counts_once_at_either_priority() {
        let ((), spawn_delay, run) = record(|executor, _| {
            let (tx, rx) = bounded(1);
            // Pending until the next job sends, so it is polled twice
            spawn_into_main_thread(rx.into_recv_async()).detach();
            spawn_into_main_thread_with_low_priority(async move { tx.send(()) }).detach();
            for _ in 0..3 {
                executor.tick().unwrap();
            }
        });

        assert_eq!((spawn_delay.len(), run.len()), (3, 3));
    }
}
