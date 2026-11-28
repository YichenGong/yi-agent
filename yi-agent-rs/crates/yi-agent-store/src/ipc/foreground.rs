//! The daemon's half of the private root-authority bridge.
//!
//! The wire is a pair of [`BridgeFrame`]s over a descriptor the guardian handed to the
//! daemon at bring-up. Everything here is deliberately daemon-side policy:
//!
//! * the daemon **commits the binding itself**, in the same step that validates the
//!   install, so "authorized" and "managed on disk" cannot disagree;
//! * installs are **idempotent per owner**, so a frontend that asks twice gets a
//!   refreshed lease instead of a refusal;
//! * one-way notifications are never answered, so they cannot leave an unread frame on
//!   the stream and desynchronize the next exchange.
//!
//! What this module deliberately does *not* do: accept a "verified" flag from any
//! public request. [`super::authority::AuthorityTable`] can only be driven by a frame
//! that arrived on the private descriptor, and that is enforced by the type
//! ([`BridgeFrame`] is never reachable from `IpcRequest`).

use std::time::Instant;

use yi_agent_core::subagent::task::TaskId;

use yi_agent_lifecycle::foreground::{
    AuthorityMessage, BridgeFrame, BridgeRecoveryAnswer, BridgeRecoveryOutcome,
    ForegroundErrorCode, RootAuthorityScope,
};

use crate::foreground::ForegroundError;
use crate::repository::RuntimeRepository;
use crate::repository::foreground::{ForegroundClassification, PersistedForegroundRoot};

use super::authority::AuthorityTable;

/// The daemon's bridge state: the authority table plus whether admission is open.
#[derive(Debug)]
pub struct ForegroundBridge {
    authority: AuthorityTable,
    /// Set once the bridge descriptor reaches EOF.
    ///
    /// Admission closes on EOF and stays closed: the guardian is the only thing that
    /// can vouch for a root, so without it no authorization can be validated. Roots
    /// keep their identity so reclamation can still explain them.
    closed: bool,
}

impl ForegroundBridge {
    pub fn new(generation: impl Into<String>) -> Self {
        Self {
            authority: AuthorityTable::new(generation),
            closed: false,
        }
    }

    pub fn authority(&self) -> &AuthorityTable {
        &self.authority
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Whether a client may currently bind or write activity for `root`.
    ///
    /// The single read side every other component uses, so "closed because the bridge
    /// died" cannot be forgotten by one caller.
    pub fn admits(&self, root: &str, client_run_id: &str, now: Instant) -> bool {
        !self.closed && self.authority.owns_business(root, client_run_id, now)
    }

    /// Whether a caller presents the capability the bridge installed for this root.
    ///
    /// This is the bridge's single answer to "may this caller act for that root?", so a
    /// bind, an activity write and a read cannot disagree about what counts as
    /// authority. A closed bridge refuses everything: the guardian is the only thing
    /// that can vouch for a root, so without it nothing is vouched for.
    pub fn presents_capability(
        &self,
        root: &str,
        client_run_id: &str,
        capability: &str,
        now: Instant,
    ) -> bool {
        !self.closed
            && self
                .authority
                .presents_capability(root, client_run_id, capability, now)
    }

    /// The recovery-scoped variant: the same secret, a narrower scope.
    ///
    /// A closed bridge still refuses everything. Only the scope of the installed
    /// authority differs, which is what lets a stopped conversation be repaired by a
    /// party that may not own it.
    pub fn presents_recovery_capability(
        &self,
        root: &str,
        client_run_id: &str,
        capability: &str,
        now: Instant,
    ) -> bool {
        !self.closed
            && self.authority.presents_capability_in(
                root,
                client_run_id,
                capability,
                now,
                yi_agent_lifecycle::foreground::RootAuthorityScope::RecoveryOnly,
            )
    }

    /// The workspace the guardian reserved `root` for.
    ///
    /// Exposed so the attach gate can check "this capability was issued for the
    /// project being attached" without inventing a second notion of root identity: the
    /// root id is the daemon's, and the workspace is what the intent named.
    pub fn reservation_workspace_for(&self, root: &str) -> Option<&std::path::Path> {
        self.authority.reservation_workspace_for(root)
    }

    /// Writes the classification an install deferred because the root did not exist.
    ///
    /// The guardian authorizes a root during prepare/commit, which is *before* the
    /// host attaches and the daemon creates the task. The install therefore cannot
    /// write `foreground_root_state` (it references `tasks(id)`), and this is the
    /// other half: called by an attach that is about to create exactly that root.
    ///
    /// Refuses a root the bridge installed no `Business` authority for, so this is
    /// not a way to classify a root by asking. An existing row is left alone: the
    /// durable decision already there was authenticated, and re-deriving it from
    /// memory would let a second install rewrite history.
    pub fn classify_installed_root(
        &mut self,
        repository: &mut RuntimeRepository,
        root: &str,
    ) -> Result<(), ForegroundError> {
        if self.closed {
            return Err(ForegroundError::AuthorityDenied);
        }
        // No installed authority means this root was not authorized through the bridge:
        // it is not a bridge-managed foreground root, so there is nothing to classify.
        // Answering here rather than refusing keeps the ledger-only path (an attach
        // authenticated by the guardian's authorization but with no foreground exchange)
        // working instead of turning an absent feature into an error.
        let Some((owner, _scope_key, binding_epoch)) = self.authority.installed_identity(root)
        else {
            return Ok(());
        };
        let task: TaskId = root.parse().map_err(|_| ForegroundError::CorruptBinding)?;
        if !repository
            .task_exists(&task)
            .map_err(|_| ForegroundError::CorruptBinding)?
        {
            return Err(ForegroundError::CorruptBinding);
        }
        if repository
            .persisted_foreground_root(&task)
            .map_err(|_| ForegroundError::CorruptBinding)?
            .is_some()
        {
            return Ok(());
        }
        repository
            .record_foreground_root(&PersistedForegroundRoot {
                root: task,
                classification: ForegroundClassification::Managed,
                binding_epoch,
                driver_epoch: 0,
                owner_client_id: Some(owner),
                admission: crate::repository::foreground::AdmissionState::Closed,
                driver_bind_operation_id: None,
            })
            .map_err(|_| ForegroundError::CorruptBinding)
    }

    /// Handles one frame from the guardian.
    ///
    /// Returns the frame to send back, if any. Only an `Authority(Install)` frame is
    /// answered; the one-way notifications yield `None` rather than a guessed reply.
    ///
    /// `repository` is written here rather than by the caller because the classification
    /// must happen between "the install validated" and "the guardian is told it
    /// committed". Splitting those across two calls would create exactly the window
    /// where the guardian believes a root is managed and the daemon's rows disagree.
    pub fn handle(
        &mut self,
        frame: BridgeFrame,
        repository: &mut RuntimeRepository,
        now: Instant,
    ) -> Option<BridgeFrame> {
        if self.closed {
            // A frame after EOF is a message from a guardian that is gone. Refusing it
            // keeps "the bridge died" from being undone by one late write.
            return deny(frame, ForegroundErrorCode::AuthorityDenied);
        }
        match frame {
            BridgeFrame::Authority(AuthorityMessage::Install {
                stamp,
                authorization,
            }) => {
                // Capture the previous in-memory entry before mutating the table so a
                // denied classification step (for example `RecoveryOnly` on an unknown
                // root) cannot leave a phantom or overwritten authority behind.
                let previous = self.authority.snapshot_entry(&stamp.root_id);
                let result = self
                    .authority
                    .apply(
                        &AuthorityMessage::Install {
                            stamp: stamp.clone(),
                            authorization: authorization.clone(),
                        },
                        now,
                    )
                    .and_then(|()| {
                        let classified = self.record_classification(
                            repository,
                            &stamp.root_id,
                            stamp.authority_scope,
                        );
                        if classified.is_err() {
                            self.authority.restore_entry(&stamp.root_id, previous);
                        }
                        classified
                    });
                Some(match result {
                    Ok(()) => BridgeFrame::Committed {
                        nonce: stamp.nonce.clone(),
                        root_id: stamp.root_id.clone(),
                        binding_epoch: stamp.binding_epoch,
                    },
                    Err(error) => BridgeFrame::Denied {
                        nonce: stamp.nonce.clone(),
                        root_id: stamp.root_id.clone(),
                        code: code_of(&error),
                    },
                })
            }
            // One-way notifications: the guardian does not read a reply for these
            // frames. Answering a rejection would leave an unread frame on the stream
            // and desynchronize the next install round trip, so the refusal is logged
            // instead. A revoked root also keeps its persisted classification so the
            // next start can still explain it.
            BridgeFrame::Authority(message @ AuthorityMessage::RevokeOwner { .. })
            | BridgeFrame::Authority(message @ AuthorityMessage::Drain { .. }) => {
                if let Err(error) = self.authority.apply(&message, now) {
                    tracing::warn!(
                        owner = owner_of(&message).unwrap_or(""),
                        ?error,
                        "daemon rejected a one-way authority notification; suppressing reply frame"
                    );
                }
                None
            }
            // The daemon sends these; a guardian echoing one is confused, and silence
            // is the honest reply.
            BridgeFrame::Committed { .. } | BridgeFrame::Denied { .. } => None,
            // A recovery is answered by the coordinator, not here: the prepare half
            // needs the in-memory confirmation table, which only the coordinator owns,
            // and reaching it from inside this lock would re-enter the repository.
            // `RuntimeCoordinator::serve_bridge_frame` peels these frames off before
            // calling this method, so a frame that arrives here is one the caller
            // bypassed that seam with.
            BridgeFrame::Recovery(recovery) => Some(BridgeFrame::RecoveryAnswer(Box::new(
                BridgeRecoveryAnswer {
                    nonce: recovery.nonce().to_string(),
                    outcome: BridgeRecoveryOutcome::Failed(ForegroundErrorCode::Unsupported),
                },
            ))),
            BridgeFrame::RecoveryAnswer(_) => None,
        }
    }

    /// Writes the managed classification for a root whose authority just installed.
    ///
    /// The row is what makes the exemption outlive the process: the next daemon starts
    /// from "this root is a managed container", not from a request it cannot verify.
    ///
    /// A ledger-only install (no task row yet) is not an error: the guardian authorizes
    /// a root *before* the host attaches and the daemon creates the task, and the attach
    /// that creates exactly that root writes the row through
    /// [`Self::classify_installed_root`]. A recovery-scope install classifies nothing:
    /// it is issued for a root that already has a row, and rewriting it would be the
    /// ownership it is defined not to have.
    fn record_classification(
        &self,
        repository: &mut RuntimeRepository,
        root_id: &str,
        scope: RootAuthorityScope,
    ) -> Result<(), ForegroundError> {
        if scope != RootAuthorityScope::Business {
            if repository
                .persisted_foreground_root(
                    &root_id
                        .parse()
                        .map_err(|_| ForegroundError::CorruptBinding)?,
                )
                .map_err(|_| ForegroundError::CorruptBinding)?
                .is_none()
            {
                return Err(ForegroundError::RecoveryAuthorityMissing);
            }
            return Ok(());
        }
        let Some((owner, _scope_key, binding_epoch)) = self.authority.installed_identity(root_id)
        else {
            return Ok(());
        };
        let root: TaskId = root_id
            .parse()
            .map_err(|_| ForegroundError::CorruptBinding)?;
        if !repository
            .task_exists(&root)
            .map_err(|_| ForegroundError::CorruptBinding)?
        {
            // The root is merely early, not wrong: the attach will create the task and
            // call `classify_installed_root`, which reads the same in-memory identity.
            return Ok(());
        }
        if repository
            .persisted_foreground_root(&root)
            .map_err(|_| ForegroundError::CorruptBinding)?
            .is_some()
        {
            // A re-install by the same owner must not reset a live conversation's driver
            // epoch or admission: those describe a running driver, not the authority.
            return Ok(());
        }
        repository
            .record_foreground_root(&PersistedForegroundRoot {
                root,
                classification: ForegroundClassification::Managed,
                binding_epoch,
                // No driver exists yet: the install authorized the *owner*, and a
                // driver epoch belongs to the `ForegroundDriver::bind` that will
                // present it. Recording 1 here would make the first real bind look
                // like an unproven takeover of a driver that never existed.
                driver_epoch: 0,
                owner_client_id: Some(owner),
                // The install authorizes the owner but admits no work yet: the driver
                // bind is what opens admission for an attempt.
                admission: crate::repository::foreground::AdmissionState::Closed,
                driver_bind_operation_id: None,
            })
            .map_err(|_| ForegroundError::CorruptBinding)
    }

    /// The bridge descriptor reached EOF: close admission for every root.
    ///
    /// Returns the roots whose admission closed so the caller can report them. Nothing
    /// is revoked: a crashed guardian is not a decision to revoke, and inventing one
    /// would permanently bar the user's conversation. A reconnect re-installs whatever
    /// the guardian still vouches for, which the install is idempotent about.
    pub fn bridge_eof(&mut self) -> Vec<String> {
        let closed = self.authority.authorized_roots();
        self.closed = true;
        self.authority.close_all_admission();
        closed
    }

    /// A newly accepted bridge reopens admission; authorities are re-installed by the
    /// guardian rather than inherited, so nothing else changes here.
    pub fn bridge_reconnected(&mut self) {
        self.closed = false;
    }
}

fn owner_of(message: &AuthorityMessage) -> Option<&str> {
    match message {
        AuthorityMessage::RevokeOwner { owner, .. } => Some(owner.as_str()),
        AuthorityMessage::Install { .. } | AuthorityMessage::Drain { .. } => None,
    }
}

/// Turns an internal failure into the structured wire rejection.
///
/// The code comes from [`code_of`] so a new variant cannot be reported as a different
/// code in one place than in another. `reason` is a fixed phrase: the wire contract is
/// a code plus entities, not a message a client would have to parse.
pub fn failure_of(error: &ForegroundError) -> yi_agent_lifecycle::foreground::ForegroundFailure {
    use yi_agent_lifecycle::foreground::ForegroundFailure;
    let reason = match error {
        ForegroundError::Unsupported => "foreground roots are not supported by this daemon",
        ForegroundError::AuthorityDenied => "the caller does not hold authority for this root",
        ForegroundError::AdmissionClosed => "this root is not admitting work",
        ForegroundError::StaleAttempt => "the root has moved on to a newer attempt",
        ForegroundError::StaleDriver => "a newer driver holds this root",
        ForegroundError::InvalidActivity => "the reported activity is not a legal transition",
        ForegroundError::SequenceConflict => "another report already used this sequence",
        ForegroundError::RecoveryRequired => "this root needs recovery before it can proceed",
        ForegroundError::RecoveryAuthorityMissing => {
            "no authenticated authority exists for this root"
        }
        ForegroundError::StopUnproven(_) => "an execution is not yet proven stopped",
        ForegroundError::ConfirmationRequired => "the user must confirm this recovery",
        ForegroundError::ConfirmationExpired => "the confirmation has expired",
        ForegroundError::OperationConflict => "another operation is in flight for this root",
        ForegroundError::CorruptBinding => "the persisted binding contradicts itself",
    };
    let mut failure = ForegroundFailure::new(code_of(error), reason);
    if let ForegroundError::StopUnproven(blocked) = error {
        failure.blocked_execution_ids = blocked.clone();
    }
    failure
}

/// Turns an internal failure into the wire discriminant.
///
/// One function so a new [`ForegroundError`] cannot be reported as the wrong code in
/// one place and the right one in another.
pub fn code_of(error: &ForegroundError) -> ForegroundErrorCode {
    match error {
        ForegroundError::Unsupported => ForegroundErrorCode::Unsupported,
        ForegroundError::AuthorityDenied => ForegroundErrorCode::AuthorityDenied,
        ForegroundError::AdmissionClosed => ForegroundErrorCode::AdmissionClosed,
        ForegroundError::StaleAttempt => ForegroundErrorCode::StaleAttempt,
        ForegroundError::StaleDriver => ForegroundErrorCode::StaleDriver,
        ForegroundError::InvalidActivity => ForegroundErrorCode::InvalidActivity,
        ForegroundError::SequenceConflict => ForegroundErrorCode::SequenceConflict,
        ForegroundError::RecoveryRequired => ForegroundErrorCode::RecoveryRequired,
        ForegroundError::RecoveryAuthorityMissing => ForegroundErrorCode::RecoveryAuthorityMissing,
        ForegroundError::StopUnproven(_) => ForegroundErrorCode::StopUnproven,
        ForegroundError::ConfirmationRequired => ForegroundErrorCode::ConfirmationRequired,
        ForegroundError::ConfirmationExpired => ForegroundErrorCode::ConfirmationExpired,
        ForegroundError::OperationConflict => ForegroundErrorCode::OperationConflict,
        ForegroundError::CorruptBinding => ForegroundErrorCode::CorruptBinding,
    }
}

/// Denies a frame that cannot be answered, preserving its nonce when it has one.
fn deny(frame: BridgeFrame, code: ForegroundErrorCode) -> Option<BridgeFrame> {
    match frame {
        BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) => {
            Some(BridgeFrame::Denied {
                nonce: stamp.nonce.clone(),
                root_id: stamp.root_id.clone(),
                code,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use yi_agent_lifecycle::foreground::{AuthorityStamp, SecretCapability};
    use yi_agent_lifecycle::types::RootAuthorization;

    /// Fixed UUIDs: ids cross the bridge as strings but they are task ids, so a test
    /// that invented a readable name would not exercise the same parsing path.
    const ROOT: &str = "3f1d9c2e-5b7a-4c81-9d6e-2a4f7c0b8e11";
    const SESSION: &str = "8c2b6d1f-4a3e-4f57-8b90-6d2e1c5a7f33";

    fn stamp(nonce: &str, root: &str, owner: &str, epoch: u64) -> AuthorityStamp {
        AuthorityStamp {
            scope_key: "scope".into(),
            generation: "gen-1".into(),
            owner: owner.into(),
            root_id: root.into(),
            binding_epoch: epoch,
            nonce: nonce.into(),
            remaining_lease_ms: 30_000,
            authority_scope: RootAuthorityScope::Business,
            workspace: std::path::PathBuf::from("/tmp/ws"),
        }
    }

    fn authorization(root: &str, owner: &str, capability: &str) -> RootAuthorization {
        RootAuthorization {
            scope_key: "scope".into(),
            daemon_instance_id: "gen-1".into(),
            client_run_id: owner.into(),
            root_id: root.into(),
            capability: capability.into(),
        }
    }

    /// The one frame the guardian now sends to authorize a root.
    fn install_frame(nonce: &str, root: &str, owner: &str) -> BridgeFrame {
        BridgeFrame::Authority(AuthorityMessage::Install {
            stamp: stamp(nonce, root, owner, 1),
            authorization: Box::new(authorization(root, owner, "cap-1")),
        })
    }

    fn repository() -> (tempfile::TempDir, RuntimeRepository) {
        let dir = tempfile::tempdir().unwrap();
        let mut repository = RuntimeRepository::open(dir.path().join("runtime.sqlite")).unwrap();
        // `foreground_root_state` references `tasks`, so a root the bridge classifies
        // has to be a root the daemon actually created. Seeding one here keeps the
        // test honest about that foreign key instead of disabling it.
        let task: TaskId = ROOT.parse().unwrap();
        repository
            .create_task(&task, &SESSION.parse().unwrap(), r#"{"state":"running"}"#)
            .unwrap();
        (dir, repository)
    }

    #[test]
    fn foreground_root_lifecycle_an_install_commits_the_managed_row_and_answers_committed() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        let answer = bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        match answer {
            BridgeFrame::Committed {
                nonce,
                root_id,
                binding_epoch,
            } => {
                assert_eq!((nonce.as_str(), root_id.as_str()), ("n1", ROOT));
                assert_eq!(binding_epoch, 1);
            }
            other => panic!("unexpected answer: {other:?}"),
        }
        assert!(bridge.admits(ROOT, "run-1", now + Duration::from_secs(1)));
        // The commit is what a restart reads back, not a request.
        let row = repo
            .persisted_foreground_root(&ROOT.parse().unwrap())
            .unwrap()
            .expect("the install must persist the root");
        assert_eq!(row.classification, ForegroundClassification::Managed);
        assert_eq!(row.owner_client_id.as_deref(), Some("run-1"));
        // The install authorizes the owner but admits no work: the driver bind does.
        assert_eq!(row.driver_epoch, 0);
    }

    /// The defect this refactor exists for: the same client authorizing twice must be
    /// answered `Committed`, not `StaleAttempt`.
    #[test]
    fn foreground_root_lifecycle_the_same_owner_reinstalls_without_a_refusal() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        for _ in 0..2 {
            match bridge
                .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
                .unwrap()
            {
                BridgeFrame::Committed { binding_epoch, .. } => assert_eq!(binding_epoch, 1),
                other => panic!("a retry by the same owner must commit, got {other:?}"),
            }
        }
    }

    /// A re-install must not reset a live driver's epoch or admission: those describe a
    /// running driver, not the authority that admitted it.
    #[test]
    fn foreground_root_lifecycle_a_reinstall_preserves_the_persisted_binding() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        let root: TaskId = ROOT.parse().unwrap();
        let bound = repo
            .bind_foreground_driver(&root, "run-1", 1, "bind-1")
            .unwrap();
        assert_eq!(bound.driver_epoch, 1);
        bridge
            .handle(install_frame("n2", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        let row = repo.persisted_foreground_root(&root).unwrap().unwrap();
        assert_eq!(row.driver_epoch, 1, "the live driver keeps its epoch");
        assert_eq!(row.driver_bind_operation_id.as_deref(), Some("bind-1"));
    }

    #[test]
    fn foreground_root_lifecycle_a_second_owner_is_denied_while_the_first_is_live() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        match bridge
            .handle(install_frame("n2", ROOT, "run-2"), &mut repo, now)
            .unwrap()
        {
            BridgeFrame::Denied {
                nonce,
                root_id,
                code,
            } => {
                assert_eq!((nonce.as_str(), root_id.as_str()), ("n2", ROOT));
                assert_eq!(code, ForegroundErrorCode::AuthorityDenied);
            }
            other => panic!("unexpected answer: {other:?}"),
        }
        assert!(bridge.admits(ROOT, "run-1", now));
        assert!(!bridge.admits(ROOT, "run-2", now));
    }

    #[test]
    fn foreground_root_lifecycle_an_install_from_another_generation_is_stale() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let mut frame = install_frame("n1", ROOT, "run-1");
        if let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = &mut frame {
            stamp.generation = "gen-2".into();
        }
        match bridge.handle(frame, &mut repo, Instant::now()).unwrap() {
            BridgeFrame::Denied { code, .. } => {
                assert_eq!(code, ForegroundErrorCode::StaleAttempt)
            }
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    #[test]
    fn foreground_root_lifecycle_an_install_past_its_lease_is_refused() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let mut frame = install_frame("n1", ROOT, "run-1");
        if let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = &mut frame {
            stamp.remaining_lease_ms = 0;
        }
        match bridge.handle(frame, &mut repo, Instant::now()).unwrap() {
            BridgeFrame::Denied { code, .. } => {
                assert_eq!(code, ForegroundErrorCode::ConfirmationExpired)
            }
            other => panic!("unexpected answer: {other:?}"),
        }
        assert!(bridge.authority().installed_identity(ROOT).is_none());
    }

    /// A recovery-scope install may only touch a root that already has a row: it is
    /// issued for a conversation being repaired, and inventing one would be ownership.
    #[test]
    fn foreground_root_lifecycle_a_recovery_install_for_an_unknown_root_is_refused() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let mut frame = install_frame("n1", ROOT, "run-1");
        if let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = &mut frame {
            stamp.authority_scope = RootAuthorityScope::RecoveryOnly;
        }
        match bridge.handle(frame, &mut repo, Instant::now()).unwrap() {
            BridgeFrame::Denied { code, .. } => {
                assert_eq!(code, ForegroundErrorCode::RecoveryAuthorityMissing)
            }
            other => panic!("unexpected answer: {other:?}"),
        }
        // A denied install must roll back its in-memory entry rather than leaving a
        // phantom authority behind for a root the daemon refused to admit.
        assert!(
            bridge.authority().installed_identity(ROOT).is_none(),
            "refused recovery install must not leave an authority entry in memory"
        );
    }

    #[test]
    fn foreground_root_lifecycle_a_recovery_install_leaves_the_row_alone() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        let root: TaskId = ROOT.parse().unwrap();
        let before = repo.persisted_foreground_root(&root).unwrap().unwrap();

        let mut frame = install_frame("n2", ROOT, "run-1");
        if let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = &mut frame {
            stamp.authority_scope = RootAuthorityScope::RecoveryOnly;
        }
        assert!(matches!(
            bridge.handle(frame, &mut repo, now),
            Some(BridgeFrame::Committed { .. })
        ));
        let after = repo.persisted_foreground_root(&root).unwrap().unwrap();
        assert_eq!(
            before, after,
            "a recovery install rewrites no classification"
        );
    }

    #[test]
    fn foreground_root_lifecycle_an_install_for_a_root_without_a_task_defers_classification() {
        // The guardian authorizes a root *before* the attach creates the task, so the
        // install must commit without a row rather than failing the foreign key.
        let dir = tempfile::tempdir().unwrap();
        let mut repo = RuntimeRepository::open(dir.path().join("runtime.sqlite")).unwrap();
        let mut bridge = ForegroundBridge::new("gen-1");
        assert!(matches!(
            bridge.handle(
                install_frame("n1", ROOT, "run-1"),
                &mut repo,
                Instant::now()
            ),
            Some(BridgeFrame::Committed { .. })
        ));
        assert!(
            repo.persisted_foreground_root(&ROOT.parse().unwrap())
                .unwrap()
                .is_none()
        );
    }

    /// `classify_installed_root` is the other half: the attach that creates exactly the
    /// authorized root writes the row the install deferred.
    #[test]
    fn foreground_root_lifecycle_the_attach_classifies_a_deferred_install() {
        let dir = tempfile::tempdir().unwrap();
        let mut repo = RuntimeRepository::open(dir.path().join("runtime.sqlite")).unwrap();
        let mut bridge = ForegroundBridge::new("gen-1");
        assert!(matches!(
            bridge.handle(
                install_frame("n1", ROOT, "run-1"),
                &mut repo,
                Instant::now()
            ),
            Some(BridgeFrame::Committed { .. })
        ));
        let root: TaskId = ROOT.parse().unwrap();
        repo.create_task(&root, &SESSION.parse().unwrap(), r#"{"state":"running"}"#)
            .unwrap();
        bridge.classify_installed_root(&mut repo, ROOT).unwrap();
        let row = repo.persisted_foreground_root(&root).unwrap().unwrap();
        assert_eq!(row.classification, ForegroundClassification::Managed);
        assert_eq!(row.owner_client_id.as_deref(), Some("run-1"));
    }

    #[test]
    fn foreground_root_lifecycle_an_install_carries_the_workspace_for_the_attach_gate() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        bridge
            .handle(
                install_frame("n1", ROOT, "run-1"),
                &mut repo,
                Instant::now(),
            )
            .unwrap();
        assert_eq!(
            bridge.reservation_workspace_for(ROOT),
            Some(std::path::Path::new("/tmp/ws"))
        );
        assert_eq!(bridge.reservation_workspace_for("unknown"), None);
    }

    #[test]
    fn foreground_root_lifecycle_revoke_owner_drops_the_authority_silently() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        assert!(bridge.admits(ROOT, "run-1", now));
        // One-way: the guardian reads no reply, so a reply here would sit on the stream
        // and desynchronize the next exchange.
        let reply = bridge.handle(
            BridgeFrame::Authority(AuthorityMessage::RevokeOwner {
                owner: "run-1".into(),
                generation: "gen-1".into(),
            }),
            &mut repo,
            now,
        );
        assert!(reply.is_none());
        assert!(!bridge.admits(ROOT, "run-1", now));
        // The durable classification survives: a revocation is not a reason to stop
        // explaining the root on the next start.
        assert!(
            repo.persisted_foreground_root(&ROOT.parse().unwrap())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn foreground_root_lifecycle_an_unknown_owner_revoke_changes_nothing() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        assert!(
            bridge
                .handle(
                    BridgeFrame::Authority(AuthorityMessage::RevokeOwner {
                        owner: "someone-else".into(),
                        generation: "gen-1".into(),
                    }),
                    &mut repo,
                    now,
                )
                .is_none()
        );
        assert!(bridge.admits(ROOT, "run-1", now));
    }

    #[test]
    fn foreground_root_lifecycle_drain_drops_every_authority_silently() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        let reply = bridge.handle(
            BridgeFrame::Authority(AuthorityMessage::Drain {
                generation: "gen-1".into(),
            }),
            &mut repo,
            now,
        );
        assert!(reply.is_none());
        assert!(bridge.authority().authorized_roots().is_empty());
    }

    #[test]
    fn foreground_root_lifecycle_bridge_eof_closes_admission_and_a_reinstall_reopens_it() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        assert!(bridge.admits(ROOT, "run-1", now));
        let closed = bridge.bridge_eof();
        assert_eq!(closed, vec![ROOT.to_string()]);
        assert!(bridge.is_closed());
        assert!(!bridge.admits(ROOT, "run-1", now));
        // A frame from a guardian that is gone is refused, not applied.
        assert!(matches!(
            bridge.handle(install_frame("n2", ROOT, "run-1"), &mut repo, now),
            Some(BridgeFrame::Denied {
                code: ForegroundErrorCode::AuthorityDenied,
                ..
            })
        ));
        // Closing admission did not revoke the root: reconnecting re-installs at the same epoch.
        bridge.bridge_reconnected();
        assert!(matches!(
            bridge.handle(install_frame("n3", ROOT, "run-1"), &mut repo, now),
            Some(BridgeFrame::Committed {
                binding_epoch: 1,
                ..
            })
        ));
        assert!(bridge.admits(ROOT, "run-1", now));
    }

    #[test]
    fn foreground_root_lifecycle_a_capability_must_match_the_installed_digest() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(install_frame("n1", ROOT, "run-1"), &mut repo, now)
            .unwrap();
        assert!(bridge.presents_capability(ROOT, "run-1", "cap-1", now));
        assert!(!bridge.presents_capability(ROOT, "run-1", "cap-2", now));
        assert!(!bridge.presents_capability(ROOT, "run-2", "cap-1", now));
        // A recovery-scope read must not be satisfied by a business capability.
        assert!(!bridge.presents_recovery_capability(ROOT, "run-1", "cap-1", now));
    }

    #[test]
    fn foreground_root_lifecycle_the_daemon_sent_frames_are_never_answered() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        for frame in [
            BridgeFrame::Committed {
                nonce: "n1".into(),
                root_id: ROOT.into(),
                binding_epoch: 1,
            },
            BridgeFrame::Denied {
                nonce: "n2".into(),
                root_id: ROOT.into(),
                code: ForegroundErrorCode::AuthorityDenied,
            },
        ] {
            assert!(bridge.handle(frame, &mut repo, now).is_none());
        }
    }

    /// The secret is only ever a digest here: the table must recognise a capability,
    /// never be able to reproduce one.
    #[test]
    fn foreground_root_lifecycle_the_table_keeps_no_capability_it_could_replay() {
        let (_dir, mut repo) = repository();
        let mut bridge = ForegroundBridge::new("gen-1");
        let now = Instant::now();
        bridge
            .handle(
                BridgeFrame::Authority(AuthorityMessage::Install {
                    stamp: stamp("n1", ROOT, "run-1", 1),
                    authorization: Box::new(authorization(
                        ROOT,
                        "run-1",
                        SecretCapability::new("cap-1").expose(),
                    )),
                }),
                &mut repo,
                now,
            )
            .unwrap();
        let debug = format!("{:?}", bridge.authority());
        assert!(
            !debug.contains("cap-1"),
            "debug output leaked the capability"
        );
    }
}
