//! Monotonic total-budget accounting.
//!
//! Every deadline in this protocol is a *total* budget for a whole operation, not
//! a per-syscall timeout. One `Deadline` object is threaded through every hop of
//! an operation so budgets never multiply across retries or hops.

use std::time::{Duration, Instant};

/// A total budget for one operation, shared by every I/O hop inside it.
#[derive(Clone, Copy)]
pub struct Deadline {
    expires_at: Option<Instant>,
}

impl Deadline {
    /// A budget of `budget` starting now, on the process monotonic clock.
    pub fn after(budget: Duration) -> Self {
        Self {
            expires_at: Instant::now().checked_add(budget),
        }
    }

    /// Budget left, saturating at zero. Never negative, never panics on overflow.
    pub fn remaining(&self) -> Duration {
        match self.expires_at {
            Some(expires_at) => expires_at.saturating_duration_since(Instant::now()),
            None => Duration::MAX,
        }
    }

    /// `ask` capped by what is left. Callers pass their own per-hop timeout
    /// (the control channel's 2 seconds) and get whichever is smaller.
    pub fn clamp(&self, ask: Duration) -> Duration {
        let remaining = self.remaining();
        if ask < remaining { ask } else { remaining }
    }

    /// True when no budget remains, i.e. no further I/O may start.
    pub fn is_expired(&self) -> bool {
        self.remaining().is_zero()
    }
}

impl std::fmt::Debug for Deadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deadline")
            .field("remaining", &self.remaining())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_budget_is_immediately_expired() {
        let deadline = Deadline::after(Duration::ZERO);
        assert!(deadline.is_expired());
        assert_eq!(deadline.remaining(), Duration::ZERO);
        assert_eq!(deadline.clamp(Duration::from_secs(2)), Duration::ZERO);
    }

    #[test]
    fn clamp_caps_request_to_remaining_budget() {
        let deadline = Deadline::after(Duration::from_secs(10));
        assert!(!deadline.is_expired());
        assert_eq!(
            deadline.clamp(Duration::from_millis(50)),
            Duration::from_millis(50)
        );
        assert!(deadline.clamp(Duration::from_secs(60)) <= Duration::from_secs(10));
    }

    #[test]
    fn huge_budget_does_not_panic_on_overflow() {
        let deadline = Deadline::after(Duration::MAX);
        assert!(!deadline.is_expired());
        assert_eq!(
            deadline.clamp(Duration::from_secs(2)),
            Duration::from_secs(2)
        );
    }
}
