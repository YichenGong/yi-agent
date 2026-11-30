//! Pure in-memory quota for active side conversations.
//!
//! A side owns no directory, no file lock and no cleanup receipt: it answers from
//! an in-memory snapshot and is destroyed on exit. The only accounting that
//! remains is how many sides may be *active at once*, enforced with a bounded
//! semaphore. A held permit is released automatically when its owner drops, so
//! cycling open/close can never leak a slot.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::{SideError, SideErrorReason, SideResult};

/// Maximum number of side conversations active at once per host.
pub const SIDE_MAX_ACTIVE: usize = 8;

/// A semaphore-backed allowance of active sides.
///
/// `try_acquire` never blocks: an exhausted quota is a user-visible `side_limit`,
/// not a wait. A permit returns to the quota when it is dropped, i.e. only once
/// the owning side has been drained and removed.
pub struct SideQuota {
    semaphore: Arc<Semaphore>,
}

impl SideQuota {
    pub fn new(limit: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(limit)),
        }
    }

    /// The host-wide default quota.
    pub fn host_default() -> Self {
        Self::new(SIDE_MAX_ACTIVE)
    }

    /// Take one slot, or fail immediately with `side_limit`.
    pub fn try_acquire(&self) -> SideResult<OwnedSemaphorePermit> {
        self.semaphore.clone().try_acquire_owned().map_err(|_| {
            SideError::new(
                SideErrorReason::SideLimit,
                format!("每个宿主最多 {SIDE_MAX_ACTIVE} 个同时活跃的旁支"),
            )
        })
    }

    /// How many slots are free right now.
    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_enforces_limit_and_releases_on_drop() {
        let quota = SideQuota::new(2);
        let first = quota.try_acquire().expect("slot 1");
        let second = quota.try_acquire().expect("slot 2");
        assert_eq!(quota.available(), 0);
        assert_eq!(
            quota.try_acquire().unwrap_err().reason,
            SideErrorReason::SideLimit
        );
        drop(first);
        let third = quota.try_acquire().expect("slot released on drop");
        assert_eq!(quota.available(), 0);
        drop(second);
        drop(third);
        assert_eq!(quota.available(), 2);
    }
}
