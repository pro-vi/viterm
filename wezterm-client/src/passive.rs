//! Process-level passive attachment lifecycle for mux clients.
//!
//! When `WEZTERM_CLIENT_PASSIVE_ATTACH=1` is set at startup, a connecting GUI
//! client attaches and renders panes while withholding outgoing layout, focus,
//! and tab-order mutations until explicitly promoted. An optional
//! `WEZTERM_CLIENT_PASSIVE_DEADLINE` (Unix epoch seconds) arms a dedicated OS
//! thread that terminates the process while it is still in `Preparing`; once
//! commit is armed or promotion begins, that deadline can no longer exit the
//! process.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PassivePhase {
    Active = 0,
    Preparing = 1,
    CommitArmed = 2,
    Promoting = 3,
    Aborted = 4,
}

impl PassivePhase {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Active,
            1 => Self::Preparing,
            2 => Self::CommitArmed,
            3 => Self::Promoting,
            _ => Self::Aborted,
        }
    }
}

/// Atomic state machine governing a single passive-attach lifecycle.
///
/// The transition between `Preparing -> CommitArmed` and `Preparing -> Aborted`
/// competes via `compare_exchange`, so at most one side wins. Once promoted to
/// `Active`, subsequent client connections in the same process never re-enter
/// passive mode.
pub struct PassiveController {
    phase: AtomicU8,
    deadline_epoch_secs: Option<u64>,
}

impl PassiveController {
    pub fn new(passive: bool, deadline_epoch_secs: Option<u64>) -> Self {
        let initial = if passive {
            PassivePhase::Preparing
        } else {
            PassivePhase::Active
        };
        Self {
            phase: AtomicU8::new(initial as u8),
            deadline_epoch_secs: if passive { deadline_epoch_secs } else { None },
        }
    }

    pub fn from_env() -> Self {
        let passive = std::env::var_os("WEZTERM_CLIENT_PASSIVE_ATTACH")
            .map(|v| v == "1")
            .unwrap_or(false);
        let deadline = std::env::var("WEZTERM_CLIENT_PASSIVE_DEADLINE")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok());
        Self::new(passive, deadline)
    }

    pub fn phase(&self) -> PassivePhase {
        PassivePhase::from_u8(self.phase.load(Ordering::Acquire))
    }

    /// True while outgoing server mutations (Resize, SetFocusedPane,
    /// SetTabOrder) must be withheld.
    pub fn is_passive(&self) -> bool {
        self.phase() != PassivePhase::Active
    }

    pub fn deadline_epoch_secs(&self) -> Option<u64> {
        self.deadline_epoch_secs
    }

    /// Atomically move `Preparing -> CommitArmed` so the preparation deadline
    /// watchdog can no longer terminate the process. Idempotent when already
    /// `CommitArmed`; returns `false` if already `Aborted`, `Promoting`, or
    /// `Active`.
    pub fn arm_commit(&self) -> bool {
        match self.phase.compare_exchange(
            PassivePhase::Preparing as u8,
            PassivePhase::CommitArmed as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => true,
            Err(cur) => cur == PassivePhase::CommitArmed as u8,
        }
    }

    /// Atomically claim the single promotion pass (`CommitArmed` or `Preparing`
    /// -> `Promoting`). Returns `true` only to the caller that won the
    /// transition; repeated calls return `false`.
    pub fn begin_promote(&self) -> bool {
        if self
            .phase
            .compare_exchange(
                PassivePhase::CommitArmed as u8,
                PassivePhase::Promoting as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            return true;
        }
        self.phase
            .compare_exchange(
                PassivePhase::Preparing as u8,
                PassivePhase::Promoting as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Complete promotion (`Promoting -> Active`).
    pub fn finish_promote(&self) {
        let _ = self.phase.compare_exchange(
            PassivePhase::Promoting as u8,
            PassivePhase::Active as u8,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Invoked by the preparation watchdog when the deadline elapses. Returns
    /// `true` only if the process was still in `Preparing` and transitioned to
    /// `Aborted`.
    pub fn try_expire_deadline(&self) -> bool {
        self.phase
            .compare_exchange(
                PassivePhase::Preparing as u8,
                PassivePhase::Aborted as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

static SESSION: OnceLock<PassiveController> = OnceLock::new();
static WATCHDOG_STARTED: OnceLock<()> = OnceLock::new();

fn session() -> &'static PassiveController {
    SESSION.get_or_init(PassiveController::from_env)
}

pub fn phase() -> PassivePhase {
    session().phase()
}

pub fn is_passive() -> bool {
    session().is_passive()
}

pub fn arm_commit() -> bool {
    session().arm_commit()
}

pub fn begin_promote() -> bool {
    session().begin_promote()
}

pub fn finish_promote() {
    session().finish_promote()
}

pub fn deadline_epoch_secs() -> Option<u64> {
    session().deadline_epoch_secs()
}

/// Start a dedicated OS-thread watchdog independent of the GUI/Lua executor.
/// If the process is still in `Preparing` at `deadline_epoch_secs`, it exits
/// with status 2. Once `arm_commit` or `begin_promote` succeeds, the watchdog
/// thread exits cleanly without terminating the process.
pub fn spawn_deadline_watchdog() {
    let ctrl = session();
    let deadline = match ctrl.deadline_epoch_secs() {
        Some(ts) if ctrl.phase() == PassivePhase::Preparing => ts,
        _ => return,
    };
    WATCHDOG_STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("passive-attach-watchdog".to_string())
            .spawn(move || loop {
                if ctrl.phase() != PassivePhase::Preparing {
                    return;
                }
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if now >= deadline {
                    if ctrl.try_expire_deadline() {
                        log::error!(
                            "passive attach preparation deadline ({}) expired without commit arming; exiting",
                            deadline
                        );
                        std::process::exit(2);
                    }
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_startup_is_immediately_active() {
        let ctrl = PassiveController::new(false, Some(10));
        assert_eq!(ctrl.phase(), PassivePhase::Active);
        assert!(!ctrl.is_passive());
        assert_eq!(ctrl.deadline_epoch_secs(), None);
        assert!(!ctrl.arm_commit());
        assert!(!ctrl.begin_promote());
        assert!(!ctrl.try_expire_deadline());
    }

    #[test]
    fn commit_armed_disarms_deadline_and_promotion_runs_once() {
        let ctrl = PassiveController::new(true, Some(100));
        assert_eq!(ctrl.phase(), PassivePhase::Preparing);
        assert!(ctrl.is_passive());

        assert!(ctrl.arm_commit());
        assert_eq!(ctrl.phase(), PassivePhase::CommitArmed);
        assert!(ctrl.is_passive(), "still passive while CommitArmed");
        assert!(ctrl.arm_commit(), "arm_commit is idempotent");
        assert!(
            !ctrl.try_expire_deadline(),
            "deadline must never expire once CommitArmed"
        );

        assert!(ctrl.begin_promote());
        assert_eq!(ctrl.phase(), PassivePhase::Promoting);
        assert!(ctrl.is_passive(), "still passive while Promoting");
        assert!(!ctrl.begin_promote(), "second promotion must be a no-op");
        assert!(!ctrl.try_expire_deadline());

        ctrl.finish_promote();
        assert_eq!(ctrl.phase(), PassivePhase::Active);
        assert!(!ctrl.is_passive());
        assert!(!ctrl.arm_commit());
        assert!(!ctrl.begin_promote());
        assert!(!ctrl.try_expire_deadline());
    }

    #[test]
    fn deadline_expiry_blocks_late_arm_and_promote() {
        let ctrl = PassiveController::new(true, Some(100));
        assert!(ctrl.try_expire_deadline());
        assert_eq!(ctrl.phase(), PassivePhase::Aborted);
        assert!(ctrl.is_passive());
        assert!(!ctrl.arm_commit());
        assert!(!ctrl.begin_promote());
        assert!(!ctrl.try_expire_deadline());
    }
}
