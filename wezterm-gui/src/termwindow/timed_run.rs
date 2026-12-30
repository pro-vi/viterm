//! A future's wall time and the time spent inside its polls.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

/// Runs `inner`, and when it completes hands `on_done` the wall time since its
/// first poll and the time spent inside its polls. For a task on the main
/// thread the second is how long it kept that thread busy; the gap between
/// the two is time spent waiting, such as on a reply from the mux.
pub struct TimedRun<F, D> {
    inner: Pin<Box<F>>,
    on_done: Option<D>,
    started: Option<Instant>,
    busy: Duration,
}

impl<F: Future, D: FnOnce(Duration, Duration) + Unpin> TimedRun<F, D> {
    pub fn new(inner: F, on_done: D) -> Self {
        Self {
            inner: Box::pin(inner),
            on_done: Some(on_done),
            started: None,
            busy: Duration::ZERO,
        }
    }
}

impl<F: Future, D: FnOnce(Duration, Duration) + Unpin> Future for TimedRun<F, D> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        let poll_started = Instant::now();
        let started = *this.started.get_or_insert(poll_started);
        let result = this.inner.as_mut().poll(cx);
        this.busy += poll_started.elapsed();
        if result.is_ready() {
            if let Some(on_done) = this.on_done.take() {
                on_done(started.elapsed(), this.busy);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::task::Waker;

    /// Sleeps `per_poll` inside each poll and completes on poll `polls`.
    struct Busy {
        polls: u32,
        seen: u32,
        per_poll: Duration,
    }

    impl Future for Busy {
        type Output = ();
        fn poll(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
            std::thread::sleep(self.per_poll);
            self.seen += 1;
            if self.seen == self.polls {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }
    }

    fn timed(polls: u32, gap: Duration) -> (Duration, Duration) {
        let result = Rc::new(Cell::new(None));
        let sink = Rc::clone(&result);
        let mut run = TimedRun::new(
            Busy {
                polls,
                seen: 0,
                per_poll: Duration::from_millis(2),
            },
            move |wall, busy| sink.set(Some((wall, busy))),
        );
        let mut cx = Context::from_waker(Waker::noop());
        while Pin::new(&mut run).poll(&mut cx).is_pending() {
            std::thread::sleep(gap);
        }
        result.get().expect("on_done ran")
    }

    #[test]
    fn busy_counts_only_the_polls_and_wall_covers_the_wait() {
        let (wall, busy) = timed(2, Duration::from_millis(10));
        assert!(busy >= Duration::from_millis(4), "busy {:?}", busy);
        assert!(busy < Duration::from_millis(10), "busy {:?}", busy);
        assert!(wall >= Duration::from_millis(14), "wall {:?}", wall);
    }

    #[test]
    fn one_poll_is_busy_for_its_whole_wall_time() {
        let (wall, busy) = timed(1, Duration::ZERO);
        assert!(busy >= Duration::from_millis(2), "busy {:?}", busy);
        assert!(
            wall - busy < Duration::from_millis(1),
            "wall {:?} busy {:?}",
            wall,
            busy
        );
    }
}
