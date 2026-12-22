//! The set of threads this process is actively driving, for background tasks to
//! reach.
//!
//! A probe runs in its own `tokio` task: it learns a new image-count limit
//! without owning `AppState`, and the thread table itself is a `&mut
//! HashMap<..>` borrowed by the main RPC loop — it cannot be moved into a
//! `'static` task. So threads register a shadow entry here, and the probe only
//! ever sees this read-only view.
//!
//! Three things must happen together, or they drift apart:
//!
//! 1. **Publish** — a session must be reachable the moment it exists, so a probe
//!    that lands right after `thread/start` still finds it.
//! 2. **Retarget** — a model switch changes which catalogue entry the session
//!    belongs to. A stale `model_ref` would send a probe result to a session no
//!    longer running that entry.
//! 3. **Unpublish on exit** — compare-and-swap removal, so an exiting driver
//!    cannot delete the entry a newer one installed.
//!
//! Removal is by pointer for the same reason [`crate::side_conversation::
//! LiveSideParents`] does it: a session can be replaced while an older handle is
//! still alive, and the older handle must not take the newer one down with it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::protocol::ThreadStatus;
use crate::session::SessionCommand;

/// What a probe needs to know about one live session.
///
/// `model_ref` is the catalogue entry the user *selected* — not the resolved
/// model string. Attribution to a probe result must use the selection: two
/// entries can point at the same gateway and resolve to the same string, yet
/// have different limits.
pub(crate) struct LiveSession {
    /// Mutated in place by [`LiveSessions::set_model_ref`].
    ///
    /// In place, *not* by swapping in a new `Arc`: the registration guard holds
    /// one `Arc` for the session's whole life, and removal is a pointer compare.
    /// Swapping the map's `Arc` on every model switch would leave the guard
    /// pointing at an entry that is no longer in the map, so its drop could
    /// never remove the real one — every switched-then-closed session would
    /// leak an entry that `snapshot()` keeps reporting.
    model_ref: Mutex<Option<String>>,
    tx: tokio::sync::mpsc::Sender<SessionCommand>,
    /// The live turn status shared with the thread session, when available.
    status: Option<Arc<Mutex<ThreadStatus>>>,
}

impl LiveSession {
    fn new(
        model_ref: Option<String>,
        tx: tokio::sync::mpsc::Sender<SessionCommand>,
        status: Option<Arc<Mutex<ThreadStatus>>>,
    ) -> Self {
        Self {
            model_ref: Mutex::new(model_ref),
            tx,
            status,
        }
    }

    fn model_ref(&self) -> Option<String> {
        self.model_ref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_model_ref(&self, model_ref: Option<String>) {
        *self
            .model_ref
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = model_ref;
    }

    fn deliver(&self, command: SessionCommand) -> bool {
        // `try_send`, never `send`: a background probe must not stall on a full
        // channel, and a dropped result is harmless — the next probe or the next
        // session build picks the limit up.
        self.tx.try_send(command).is_ok()
    }
}

/// Registry of the sessions this process is driving.
#[derive(Default)]
pub struct LiveSessions {
    inner: Mutex<HashMap<String, Arc<LiveSession>>>,
}

impl LiveSessions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Read-only status view: `"cold"` when not live, `"running"` for a live
    /// session whose turn is running or awaiting approval, `"idle"` when live
    /// with an idle (or unknown) turn status.
    pub fn status_of(&self, thread_id: &str) -> &'static str {
        let session = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(thread_id)
            .cloned();
        let Some(session) = session else {
            return "cold";
        };
        let Some(status) = &session.status else {
            // Live but with no shared status handle: treat as idle rather than running.
            return "idle";
        };
        match *status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
        {
            ThreadStatus::Running | ThreadStatus::AwaitingApproval => "running",
            ThreadStatus::Idle => "idle",
        }
    }

    /// Register (or replace) `thread`'s entry.
    fn publish(&self, thread: String, session: Arc<LiveSession>) {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(thread, session);
    }

    /// Point `thread` at a different catalogue entry after a model switch.
    ///
    /// Mutates the existing entry in place, keeping the same `Arc`: the map and
    /// the registration guard must keep pointing at the *same* allocation, or
    /// the guard's drop-time pointer compare can never remove it (see
    /// [`LiveSession::model_ref`]). Readers take the inner lock, so they never
    /// observe a half-updated entry either.
    ///
    /// A no-op for a thread that is not registered: cold threads have no live
    /// session to retarget, and their next build reads the new selection from
    /// meta anyway.
    pub(crate) fn set_model_ref(&self, thread: &str, model_ref: Option<String>) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = inner.get(thread) {
            current.set_model_ref(model_ref);
        }
    }

    /// Remove `thread`'s entry only if it is still `session`.
    fn remove_if(&self, thread: &str, session: &Arc<LiveSession>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let matches = inner
            .get(thread)
            .map(|current| Arc::ptr_eq(current, session))
            .unwrap_or(false);
        if matches {
            inner.remove(thread);
        }
    }
}

/// One live session's registration, owned by the code that created the thread.
///
/// Holding it for the session's whole life is what makes (3) impossible to
/// forget: every exit path drops it, and the drop unpublishes.
pub(crate) struct LiveSessionRegistration {
    thread: String,
    sessions: Arc<LiveSessions>,
    session: Arc<LiveSession>,
}

impl LiveSessionRegistration {
    /// Build and publish the entry for `thread`.
    ///
    /// 生产路径一律带真实状态句柄（[`Self::install_with_status`]）；不共享状态
    /// 的 `None` 变体只留给测试构造「只读视图」用例。
    #[cfg(test)]
    pub(crate) fn install(
        sessions: Arc<LiveSessions>,
        thread: impl Into<String>,
        model_ref: Option<String>,
        tx: tokio::sync::mpsc::Sender<SessionCommand>,
    ) -> Arc<Self> {
        Self::install_with_status(sessions, thread, model_ref, tx, None)
    }

    /// Build and publish the entry for `thread`, sharing its live status handle.
    pub(crate) fn install_with_status(
        sessions: Arc<LiveSessions>,
        thread: impl Into<String>,
        model_ref: Option<String>,
        tx: tokio::sync::mpsc::Sender<SessionCommand>,
        status: Option<Arc<Mutex<ThreadStatus>>>,
    ) -> Arc<Self> {
        let thread = thread.into();
        let session = Arc::new(LiveSession::new(model_ref, tx, status));
        sessions.publish(thread.clone(), Arc::clone(&session));
        Arc::new(Self {
            thread,
            sessions,
            session,
        })
    }
}

impl Drop for LiveSessionRegistration {
    fn drop(&mut self) {
        self.sessions.remove_if(&self.thread, &self.session);
    }
}

impl std::fmt::Debug for LiveSessionRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSessionRegistration")
            .field("thread", &self.thread)
            .field("model_ref", &self.session.model_ref())
            .finish()
    }
}

/// The read-only view a background probe gets.
///
/// Deliberately narrow: a probe must not be able to reach the thread table,
/// mutate a session, or wait on anything. It can ask who is live, and hand each
/// of them a command.
pub(crate) trait LiveSessionIndex: Send + Sync {
    /// Currently live sessions: `(thread_id, the catalogue entry it selected)`.
    fn snapshot(&self) -> Vec<(String, Option<String>)>;

    /// Hand `command` to `thread`. `false` when the session is gone or its
    /// channel is full — callers ignore it.
    fn deliver(&self, thread: &str, command: SessionCommand) -> bool;
}

impl LiveSessionIndex for LiveSessions {
    fn snapshot(&self) -> Vec<(String, Option<String>)> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(thread, session)| (thread.clone(), session.model_ref()))
            .collect()
    }

    fn deliver(&self, thread: &str, command: SessionCommand) -> bool {
        // Clone the `Arc` out of the map before sending: the lock must not be
        // held across anything that can block, and `deliver` touches the sender.
        let session = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(thread)
            .cloned();
        session.is_some_and(|session| session.deliver(command))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel() -> (
        tokio::sync::mpsc::Sender<SessionCommand>,
        tokio::sync::mpsc::Receiver<SessionCommand>,
    ) {
        tokio::sync::mpsc::channel(8)
    }

    fn registration(
        sessions: &Arc<LiveSessions>,
        thread: &str,
        model_ref: Option<&str>,
    ) -> (
        Arc<LiveSessionRegistration>,
        tokio::sync::mpsc::Receiver<SessionCommand>,
    ) {
        let (tx, rx) = channel();
        let registration = LiveSessionRegistration::install(
            Arc::clone(sessions),
            thread,
            model_ref.map(str::to_string),
            tx,
        );
        (registration, rx)
    }

    /// A registered session is visible to a probe, with the entry it selected.
    #[test]
    fn a_registered_session_is_in_the_snapshot() {
        let sessions = Arc::new(LiveSessions::new());
        let (_guard, _rx) = registration(&sessions, "t1", Some("Neon"));

        let snapshot = sessions.snapshot();

        assert_eq!(snapshot, vec![("t1".to_string(), Some("Neon".to_string()))]);
    }

    /// Dropping the registration unpublishes it — every exit path cleans up.
    #[test]
    fn dropping_the_registration_unpublishes() {
        let sessions = Arc::new(LiveSessions::new());
        let (guard, _rx) = registration(&sessions, "t1", Some("Neon"));
        assert_eq!(sessions.snapshot().len(), 1);

        drop(guard);

        assert!(sessions.snapshot().is_empty());
    }

    /// A rebuild installs a *new* registration for the same thread; the old
    /// guard dropping must not take the newer entry down with it. This is the
    /// pointer compare, and it is the whole point of owning the registration
    /// through a `Drop`.
    #[test]
    fn an_old_registration_cannot_remove_a_newer_one() {
        let sessions = Arc::new(LiveSessions::new());
        let (old, _old_rx) = registration(&sessions, "t1", Some("Neon"));

        // A rebuild publishes a replacement (a second `install`, i.e. a second
        // guard) for the same thread…
        let (_new, _new_rx) = registration(&sessions, "t1", Some("Sol"));

        // …and the old handle dropping must leave the new entry alone.
        drop(old);

        assert_eq!(
            sessions.snapshot(),
            vec![("t1".to_string(), Some("Sol".to_string()))]
        );
    }

    /// A model switch must not orphan the entry: the guard still owns the same
    /// allocation, so its drop has to remove it.
    ///
    /// Swapping in a new `Arc` on every switch would break exactly this — the
    /// guard would point at a stale entry, `Arc::ptr_eq` would fail, and the
    /// table would keep reporting a session that no longer exists.
    #[test]
    fn a_session_that_switched_models_is_still_removed_on_exit() {
        let sessions = Arc::new(LiveSessions::new());
        let (guard, _rx) = registration(&sessions, "t1", Some("Neon"));

        sessions.set_model_ref("t1", Some("Sol".to_string()));
        assert_eq!(
            sessions.snapshot(),
            vec![("t1".to_string(), Some("Sol".to_string()))]
        );

        drop(guard);

        assert!(
            sessions.snapshot().is_empty(),
            "a switched-then-closed session must not leak an entry"
        );
    }

    /// A model switch retargets rather than duplicates.
    #[test]
    fn setting_the_model_ref_replaces_the_selection() {
        let sessions = Arc::new(LiveSessions::new());
        let (_guard, _rx) = registration(&sessions, "t1", Some("Neon"));

        sessions.set_model_ref("t1", Some("Sol".to_string()));

        assert_eq!(
            sessions.snapshot(),
            vec![("t1".to_string(), Some("Sol".to_string()))]
        );
    }

    /// Retargeting an unknown thread must not conjure an entry: cold threads are
    /// not driven here, and their next build reads the selection from meta.
    #[test]
    fn setting_the_model_ref_for_an_unknown_thread_does_nothing() {
        let sessions = Arc::new(LiveSessions::new());

        sessions.set_model_ref("ghost", Some("Neon".to_string()));

        assert!(sessions.snapshot().is_empty());
    }

    /// Delivery reaches the thread's own channel.
    #[tokio::test]
    async fn deliver_reaches_the_registered_channel() {
        let sessions = Arc::new(LiveSessions::new());
        let (_guard, mut rx) = registration(&sessions, "t1", None);

        assert!(sessions.deliver("t1", SessionCommand::HotApplyImageLimit { max_images: 7 }));

        match rx.recv().await.expect("the command must arrive") {
            SessionCommand::HotApplyImageLimit { max_images } => assert_eq!(max_images, 7),
            _ => panic!("expected HotApplyImageLimit"),
        }
    }

    /// Delivering to a thread that is gone reports failure instead of blocking or
    /// panicking — a probe must never be the reason a turn hangs.
    #[test]
    fn deliver_to_an_unknown_thread_reports_failure() {
        let sessions = Arc::new(LiveSessions::new());

        assert!(!sessions.deliver(
            "ghost",
            SessionCommand::HotApplyImageLimit { max_images: 7 }
        ));
    }

    /// A full channel is reported as a failure, not awaited: the probe task must
    /// not stall behind a busy session.
    #[tokio::test]
    async fn deliver_to_a_full_channel_reports_failure_without_blocking() {
        let sessions = Arc::new(LiveSessions::new());
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let _guard = LiveSessionRegistration::install(Arc::clone(&sessions), "t1", None, tx);

        // First one fills the single slot.
        assert!(sessions.deliver("t1", SessionCommand::HotApplyImageLimit { max_images: 7 }));
        // Second one cannot land, and returns immediately.
        assert!(!sessions.deliver("t1", SessionCommand::HotApplyImageLimit { max_images: 8 }));
    }
}
