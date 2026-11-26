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

use crate::session::SessionCommand;

/// What a probe needs to know about one live session.
///
/// `model_ref` is the catalogue entry the user *selected* — not the resolved
/// model string. Attribution to a probe result must use the selection: two
/// entries can point at the same gateway and resolve to the same string, yet
/// have different limits.
pub(crate) struct LiveSession {
    pub(crate) model_ref: Option<String>,
    tx: tokio::sync::mpsc::Sender<SessionCommand>,
}

impl LiveSession {
    fn deliver(&self, command: SessionCommand) -> bool {
        // `try_send`, never `send`: a background probe must not stall on a full
        // channel, and a dropped result is harmless — the next probe or the next
        // session build picks the limit up.
        self.tx.try_send(command).is_ok()
    }
}

/// Registry of the sessions this process is driving.
#[derive(Default)]
pub(crate) struct LiveSessions {
    inner: Mutex<HashMap<String, Arc<LiveSession>>>,
}

impl LiveSessions {
    pub(crate) fn new() -> Self {
        Self::default()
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
    /// A no-op for a thread that is not registered: cold threads have no live
    /// session to retarget, and their next build reads the new selection from
    /// meta anyway.
    pub(crate) fn set_model_ref(&self, thread: &str, model_ref: Option<String>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Replace rather than mutate, so a snapshot taken concurrently cannot see
        // a half-updated entry.
        if let Some(current) = inner.get(thread) {
            let next = Arc::new(LiveSession {
                model_ref,
                tx: current.tx.clone(),
            });
            inner.insert(thread.to_string(), next);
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
    pub(crate) fn install(
        sessions: Arc<LiveSessions>,
        thread: impl Into<String>,
        model_ref: Option<String>,
        tx: tokio::sync::mpsc::Sender<SessionCommand>,
    ) -> Arc<Self> {
        let thread = thread.into();
        let session = Arc::new(LiveSession { model_ref, tx });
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
            .field("model_ref", &self.session.model_ref)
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
            .map(|(thread, session)| (thread.clone(), session.model_ref.clone()))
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

    /// An exiting session must not take a newer registration for the same thread
    /// down with it. This is the pointer compare, and it is the whole point of
    /// owning the registration through a `Drop`.
    #[test]
    fn an_old_registration_cannot_remove_a_newer_one() {
        let sessions = Arc::new(LiveSessions::new());
        let (old, _old_rx) = registration(&sessions, "t1", Some("Neon"));

        // A rebuild installs a replacement for the same thread…
        sessions.set_model_ref("t1", Some("Sol".to_string()));

        // …and the old handle dropping must leave it alone.
        drop(old);

        assert_eq!(
            sessions.snapshot(),
            vec![("t1".to_string(), Some("Sol".to_string()))]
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
