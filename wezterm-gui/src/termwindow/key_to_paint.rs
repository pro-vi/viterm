//! How long a key sent to a pane waits for the next finished paint.

use std::time::{Duration, Instant};

/// The earliest key sent to a pane since the last finished paint. Only keys
/// that reach a pane are marked, so a key a binding consumes does not charge
/// its wait to a later, unrelated paint.
#[derive(Default)]
pub struct KeyToPaint {
    pending: Option<Instant>,
}

impl KeyToPaint {
    /// A key was sent to a pane at `at`; an earlier unpainted key stays the
    /// one measured.
    pub fn key_sent(&mut self, at: Instant) {
        self.pending.get_or_insert(at);
    }

    /// A paint finished at `at`: how long the earliest unpainted key waited,
    /// if any key did.
    pub fn painted(&mut self, at: Instant) -> Option<Duration> {
        self.pending
            .take()
            .map(|sent| at.saturating_duration_since(sent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_waits_until_the_next_paint() {
        let t0 = Instant::now();
        let mut tracker = KeyToPaint::default();
        tracker.key_sent(t0);
        assert_eq!(
            tracker.painted(t0 + Duration::from_millis(5)),
            Some(Duration::from_millis(5))
        );
        assert_eq!(tracker.painted(t0 + Duration::from_millis(9)), None);
    }

    #[test]
    fn two_keys_before_a_paint_count_once_from_the_earlier() {
        let t0 = Instant::now();
        let mut tracker = KeyToPaint::default();
        tracker.key_sent(t0);
        tracker.key_sent(t0 + Duration::from_millis(3));
        assert_eq!(
            tracker.painted(t0 + Duration::from_millis(7)),
            Some(Duration::from_millis(7))
        );
    }

    #[test]
    fn a_paint_with_no_key_records_nothing() {
        let mut tracker = KeyToPaint::default();
        assert_eq!(tracker.painted(Instant::now()), None);
    }
}
