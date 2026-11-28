//! The daemon's private, verified root-authority table.
//!
//! Authority to bind a foreground root reaches the daemon over a descriptor the
//! guardian handed it at bring-up, never over the business socket. That asymmetry is
//! the security property: a tool process (which holds a *spawn* channel, and whose
//! requests the guardian refuses to treat as authority) cannot install authority for
//! itself, and a client cannot set a "verified" flag in JSON because no JSON reader
//! can produce the installed entry.
//!
//! Three things are enforced here rather than at the call sites that use them:
//!
//! * **Liveness is a lease, not a message.** An authorization is only as good as the
//!   remaining part of the lease the guardian validated. The install carries
//!   `remaining_lease_ms`, measured from the daemon's own receipt instant, so a frame
//!   that sat in a queue cannot extend its own deadline by arriving late.
//! * **Install is idempotent per owner.** The same owner may re-install the same root
//!   as often as it likes; each install refreshes the capability and the lease. Only a
//!   *different* live owner is refused, which is what stops "guess the thread key"
//!   from becoming "steal the session" without turning a legitimate retry into an
//!   error.
//! * **Nothing here is derivable from a thread key.** The table is keyed by root, and
//!   the capability it hands out is generated, not computed.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use yi_agent_lifecycle::foreground::{AuthorityMessage, AuthorityStamp, RootAuthorityScope};
use yi_agent_lifecycle::types::RootAuthorization;

use crate::foreground::ForegroundError;

/// Authority the daemon will accept for one root.
#[derive(Clone, Debug)]
struct InstalledAuthority {
    client_run_id: String,
    /// The scope key the guardian validated this root under.
    ///
    /// Kept so the install's commit can be checked against the workspace the intent
    /// named: without it, an install could be honoured for a root whose capability was
    /// minted for a different project, and the two sides would disagree about which
    /// project the authority belongs to.
    scope_key: String,
    binding_epoch: u64,
    scope: RootAuthorityScope,
    /// The project the intent that produced this authority named.
    ///
    /// Carried past the install because the attach that follows still has to answer
    /// "was this capability issued for *this* project", and the root id (a digest)
    /// cannot answer it. `None` only when the install named no workspace (test-only).
    workspace: Option<std::path::PathBuf>,
    /// SHA-256 of the capability the guardian issued for this root.
    ///
    /// Only the digest is kept: the table has to *recognise* the capability a caller
    /// presents, never be able to reproduce it. Without this, any process that could
    /// guess a root id and an owner name could ask the daemon to bind a driver for a
    /// root it does not own.
    capability_digest: [u8; 32],
    /// The last moment this authority may be used, on the daemon's monotonic clock.
    expires_at: Instant,
}

/// The daemon's view of installed foreground authority.
///
/// Plain state, mutated through the coordinator's existing serialized entry point. It
/// deliberately owns no lock of its own: two locks around "check the authority, then
/// commit the binding" is how such a check stops being atomic.
#[derive(Debug, Default)]
pub struct AuthorityTable {
    /// The daemon generation these entries are valid in.
    generation: String,
    authorities: HashMap<String, InstalledAuthority>,
}

impl AuthorityTable {
    pub fn new(generation: impl Into<String>) -> Self {
        Self {
            generation: generation.into(),
            ..Self::default()
        }
    }

    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// Validates one authority message, then installs, re-installs or revokes.
    ///
    /// The order is fixed: generation, then agreement between stamp and authorization,
    /// then the lease, then ownership. Checking the lease before ownership is what
    /// makes an expired entry reclaimable by a new owner instead of pinned forever.
    pub fn apply(
        &mut self,
        message: &AuthorityMessage,
        now: Instant,
    ) -> Result<(), ForegroundError> {
        match message {
            AuthorityMessage::Install {
                stamp,
                authorization,
            } => {
                self.check_generation(stamp)?;
                self.check_authorization_matches_stamp(stamp, authorization)?;
                if stamp.remaining_lease_ms == 0 {
                    // A zero-lease install proves nothing: accepting it would install an
                    // authority that is already expired and make every later check fail
                    // somewhere less obvious.
                    return Err(ForegroundError::ConfirmationExpired);
                }
                if self
                    .authorities
                    .get(&stamp.root_id)
                    .is_some_and(|existing| {
                        // Only a *live* owner blocks another client. An expired entry is
                        // reclaimable, which is what lets a crashed frontend's root be
                        // taken over instead of being pinned to a dead owner.
                        existing.expires_at > now && existing.client_run_id != stamp.owner
                    })
                {
                    return Err(ForegroundError::AuthorityDenied);
                }
                let workspace = if stamp.workspace.as_os_str().is_empty() {
                    // Preserve whatever a previous install recorded rather than erasing
                    // the project just because this frame did not restate it.
                    self.authorities
                        .get(&stamp.root_id)
                        .and_then(|authority| authority.workspace.clone())
                } else {
                    Some(stamp.workspace.clone())
                };
                self.authorities.insert(
                    stamp.root_id.clone(),
                    InstalledAuthority {
                        client_run_id: stamp.owner.clone(),
                        scope_key: authorization.scope_key.clone(),
                        binding_epoch: stamp.binding_epoch,
                        scope: stamp.authority_scope,
                        workspace,
                        capability_digest: digest_of_capability(&authorization.capability),
                        expires_at: now + Duration::from_millis(stamp.remaining_lease_ms),
                    },
                );
                Ok(())
            }
            AuthorityMessage::RevokeOwner { owner, generation } => {
                if generation != &self.generation {
                    // A revocation from another generation names roots this daemon
                    // never authorized; applying it would revoke nothing and hide that
                    // fact behind an `Ok`.
                    return Err(ForegroundError::StaleAttempt);
                }
                self.authorities
                    .retain(|_, authority| &authority.client_run_id != owner);
                Ok(())
            }
            AuthorityMessage::Drain { generation } => {
                if generation != &self.generation {
                    return Err(ForegroundError::StaleAttempt);
                }
                self.authorities.clear();
                Ok(())
            }
        }
    }

    fn check_generation(&self, stamp: &AuthorityStamp) -> Result<(), ForegroundError> {
        if stamp.generation != self.generation {
            return Err(ForegroundError::StaleAttempt);
        }
        Ok(())
    }

    fn check_authorization_matches_stamp(
        &self,
        stamp: &AuthorityStamp,
        authorization: &RootAuthorization,
    ) -> Result<(), ForegroundError> {
        // Every field that decides *whose* root this is must agree. A stamp and an
        // authorization that disagree would install one owner's authority under
        // another's root.
        if authorization.root_id != stamp.root_id
            || authorization.client_run_id != stamp.owner
            || authorization.scope_key != stamp.scope_key
        {
            return Err(ForegroundError::AuthorityDenied);
        }
        Ok(())
    }

    /// The installed authority for one root, if it is still live.
    pub fn live_authority(&self, root: &str, now: Instant) -> Option<RootAuthorityScope> {
        self.authorities
            .get(root)
            .filter(|authority| authority.expires_at > now)
            .map(|authority| authority.scope)
    }

    /// Whether the given client currently owns this root with live business authority.
    pub fn owns_business(&self, root: &str, client_run_id: &str, now: Instant) -> bool {
        self.live_authority(root, now) == Some(RootAuthorityScope::Business)
            && self
                .authorities
                .get(root)
                .is_some_and(|authority| authority.client_run_id == client_run_id)
    }

    /// The owner, scope key and binding epoch of an install.
    ///
    /// One accessor rather than three so a caller that has to agree with the table
    /// checks a single snapshot of it, not three reads that a concurrent install could
    /// straddle.
    pub fn installed_identity(&self, root: &str) -> Option<(String, String, u64)> {
        self.authorities.get(root).map(|authority| {
            (
                authority.client_run_id.clone(),
                authority.scope_key.clone(),
                authority.binding_epoch,
            )
        })
    }

    pub fn binding_epoch(&self, root: &str) -> Option<u64> {
        self.authorities
            .get(root)
            .map(|authority| authority.binding_epoch)
    }

    /// Whether `capability` is the one the guardian issued for this root and owner.
    ///
    /// This is the daemon's half of "a client cannot set a verified flag": knowing the
    /// root id and the owner name is not authority, so the presented secret has to
    /// match the digest of the one that arrived over the private bridge.
    pub fn presents_capability(
        &self,
        root: &str,
        client_run_id: &str,
        capability: &str,
        now: Instant,
    ) -> bool {
        self.presents_capability_in(
            root,
            client_run_id,
            capability,
            now,
            RootAuthorityScope::Business,
        )
    }

    /// The same check, narrowed to an explicit scope.
    ///
    /// Recovery needs to prove the same secret without holding business authority:
    /// a `RecoveryOnly` install can inspect, freeze, stop and prepare, but this
    /// accessor is the only door it opens. Binding, spawning and activity writes keep
    /// going through [`Self::presents_capability`], so accepting a recovery scope here
    /// cannot grant ownership by accident.
    pub fn presents_capability_in(
        &self,
        root: &str,
        client_run_id: &str,
        capability: &str,
        now: Instant,
        scope: RootAuthorityScope,
    ) -> bool {
        self.authorities.get(root).is_some_and(|authority| {
            authority.expires_at > now
                && authority.scope == scope
                && authority.client_run_id == client_run_id
                && constant_time_eq(
                    &authority.capability_digest,
                    &digest_of_capability(capability),
                )
        })
    }

    /// The workspace the install named for `root`, if this table still holds it.
    ///
    /// This is the answer to "does this capability belong to this project?" -- the
    /// root id itself cannot answer it, because a root id is a daemon identity (a
    /// digest the guardian derived), not a directory. Comparing it with a path would
    /// refuse every managed attach once the id stopped looking like the path the
    /// earlier code happened to mint it from.
    pub fn reservation_workspace_for(&self, root: &str) -> Option<&std::path::Path> {
        self.authorities
            .get(root)
            .and_then(|authority| authority.workspace.as_deref())
    }

    /// Every root this table currently authorizes, for the shutdown/drain report.
    pub fn authorized_roots(&self) -> Vec<String> {
        self.authorities.keys().cloned().collect()
    }

    /// Closes admission for every root.
    ///
    /// Used when the bridge reaches EOF: the guardian is gone, so no new business may
    /// start. The durable classification rows are left alone, so reclamation can still
    /// explain each root; a crashed guardian is not a decision to revoke, and inventing
    /// one here would let it permanently bar a user's conversation.
    pub fn close_all_admission(&mut self) {
        self.authorities.clear();
    }

    /// Snapshot of one root's installed entry, for rollback when a persistence step
    /// fails after `apply` succeeded.
    pub(super) fn snapshot_entry(&self, root: &str) -> Option<InstalledAuthoritySnapshot> {
        self.authorities
            .get(root)
            .cloned()
            .map(InstalledAuthoritySnapshot)
    }

    /// Restores a root's installed entry to a previously captured snapshot.
    pub(super) fn restore_entry(
        &mut self,
        root: &str,
        snapshot: Option<InstalledAuthoritySnapshot>,
    ) {
        match snapshot {
            Some(InstalledAuthoritySnapshot(entry)) => {
                self.authorities.insert(root.to_string(), entry);
            }
            None => {
                self.authorities.remove(root);
            }
        }
    }
}

/// Opaque snapshot of one `AuthorityTable` entry, used only by `ForegroundBridge` to
/// roll back an in-memory install if the accompanying repository write is refused.
#[derive(Clone, Debug)]
pub(super) struct InstalledAuthoritySnapshot(InstalledAuthority);

/// SHA-256 of a capability, as the table stores it.
fn digest_of_capability(capability: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(capability.as_bytes());
    hasher.finalize().into()
}

/// Compares two digests without an early exit on the first differing byte.
///
/// The digests are not secrets, but the comparison decides an admission, and a
/// timing signal that reveals how many leading bytes matched would let a caller
/// search for a capability digest byte by byte.
fn constant_time_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use yi_agent_lifecycle::foreground::AuthorityStamp;

    const GENERATION: &str = "gen-1";
    const ROOT: &str = "root-1";
    const OWNER: &str = "run-1";

    fn table() -> AuthorityTable {
        AuthorityTable::new(GENERATION)
    }

    fn stamp(owner: &str, remaining_ms: u64) -> AuthorityStamp {
        AuthorityStamp {
            scope_key: "scope".into(),
            generation: GENERATION.into(),
            owner: owner.into(),
            root_id: ROOT.into(),
            binding_epoch: 1,
            nonce: "nonce-1".into(),
            remaining_lease_ms: remaining_ms,
            authority_scope: RootAuthorityScope::Business,
            workspace: std::path::PathBuf::from("/tmp/project"),
        }
    }

    fn authorization(owner: &str, capability: &str) -> RootAuthorization {
        RootAuthorization {
            scope_key: "scope".into(),
            daemon_instance_id: GENERATION.into(),
            client_run_id: owner.into(),
            root_id: ROOT.into(),
            capability: capability.into(),
        }
    }

    fn install(owner: &str, capability: &str, remaining_ms: u64) -> AuthorityMessage {
        AuthorityMessage::Install {
            stamp: stamp(owner, remaining_ms),
            authorization: Box::new(authorization(owner, capability)),
        }
    }

    #[test]
    fn foreground_root_lifecycle_install_authenticates_the_capability() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        assert!(table.presents_capability(ROOT, OWNER, "cap-1", now));
        assert!(!table.presents_capability(ROOT, OWNER, "cap-2", now));
        assert!(!table.presents_capability(ROOT, "someone-else", "cap-1", now));
        assert_eq!(table.binding_epoch(ROOT), Some(1));
    }

    /// The defect this whole refactor exists for: the same client asking twice must
    /// succeed, not be refused as a stale attempt.
    #[test]
    fn foreground_root_lifecycle_the_same_owner_reinstalls_idempotently() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        table
            .apply(&install(OWNER, "cap-2", 30_000), now)
            .expect("a retry by the same owner is not a takeover");
        // The newest capability is the live one, and the older one no longer works.
        assert!(table.presents_capability(ROOT, OWNER, "cap-2", now));
        assert!(!table.presents_capability(ROOT, OWNER, "cap-1", now));
    }

    /// A re-install whose epoch moved is still the same owner, so it commits.
    ///
    /// The daemon used to compare the epoch it had installed against the one it was
    /// sent and refuse a mismatch as `StaleAttempt`. That check could not tell a
    /// takeover from a retry, and it is what turned the same client authorizing its own
    /// live thread twice into the reported failure. An epoch is now bookkeeping the
    /// guardian keeps for its own bookkeeping only; ownership is the thing that decides.
    #[test]
    fn foreground_root_lifecycle_a_moved_epoch_from_the_same_owner_still_commits() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        let mut message = install(OWNER, "cap-2", 30_000);
        if let AuthorityMessage::Install { stamp, .. } = &mut message {
            stamp.binding_epoch = 2;
        }
        table
            .apply(&message, now)
            .expect("a different epoch does not make this client somebody else");
        assert!(table.presents_capability(ROOT, OWNER, "cap-2", now));
        assert_eq!(
            table.installed_identity(ROOT),
            Some((OWNER.to_string(), "scope".to_string(), 2))
        );
    }

    #[test]
    fn foreground_root_lifecycle_another_client_cannot_take_over_a_live_root() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        let error = table
            .apply(&install("run-2", "cap-2", 30_000), now)
            .expect_err("a live root must not be stolen");
        assert_eq!(error, ForegroundError::AuthorityDenied);
        assert!(table.presents_capability(ROOT, OWNER, "cap-1", now));
    }

    #[test]
    fn foreground_root_lifecycle_an_expired_root_can_be_reclaimed() {
        let mut table = table();
        let issued = Instant::now();
        table.apply(&install(OWNER, "cap-1", 10), issued).unwrap();
        let later = issued + Duration::from_millis(50);
        assert!(!table.presents_capability(ROOT, OWNER, "cap-1", later));
        table
            .apply(&install("run-2", "cap-2", 30_000), later)
            .expect("an expired entry is reclaimable, not pinned to a dead owner");
        assert!(table.presents_capability(ROOT, "run-2", "cap-2", later));
    }

    #[test]
    fn foreground_root_lifecycle_a_zero_lease_install_is_refused() {
        let mut table = table();
        let now = Instant::now();
        let error = table
            .apply(&install(OWNER, "cap-1", 0), now)
            .expect_err("a zero-lease install proves nothing");
        assert_eq!(error, ForegroundError::ConfirmationExpired);
        assert!(table.installed_identity(ROOT).is_none());
    }

    #[test]
    fn foreground_root_lifecycle_a_stale_generation_is_refused() {
        let mut table = table();
        let now = Instant::now();
        let mut message = install(OWNER, "cap-1", 30_000);
        if let AuthorityMessage::Install { stamp, .. } = &mut message {
            stamp.generation = "gen-2".into();
        }
        let error = table
            .apply(&message, now)
            .expect_err("another generation's install is stale");
        assert_eq!(error, ForegroundError::StaleAttempt);
    }

    #[test]
    fn foreground_root_lifecycle_mismatched_identity_is_denied() {
        let mut table = table();
        let now = Instant::now();
        let message = AuthorityMessage::Install {
            stamp: stamp(OWNER, 30_000),
            authorization: Box::new(authorization("run-2", "cap-1")),
        };
        let error = table
            .apply(&message, now)
            .expect_err("a stamp and an authorization that disagree are denied");
        assert_eq!(error, ForegroundError::AuthorityDenied);
    }

    #[test]
    fn foreground_root_lifecycle_revoke_owner_clears_only_that_client() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        table
            .apply(
                &AuthorityMessage::RevokeOwner {
                    owner: "someone-else".into(),
                    generation: GENERATION.into(),
                },
                now,
            )
            .unwrap();
        assert!(table.presents_capability(ROOT, OWNER, "cap-1", now));
        table
            .apply(
                &AuthorityMessage::RevokeOwner {
                    owner: OWNER.into(),
                    generation: GENERATION.into(),
                },
                now,
            )
            .unwrap();
        assert!(!table.presents_capability(ROOT, OWNER, "cap-1", now));
    }

    #[test]
    fn foreground_root_lifecycle_revoke_from_another_generation_is_stale() {
        let mut table = table();
        let now = Instant::now();
        let error = table
            .apply(
                &AuthorityMessage::RevokeOwner {
                    owner: OWNER.into(),
                    generation: "gen-2".into(),
                },
                now,
            )
            .expect_err("a revocation from another generation names roots this daemon never had");
        assert_eq!(error, ForegroundError::StaleAttempt);
    }

    #[test]
    fn foreground_root_lifecycle_drain_from_another_generation_is_stale() {
        let mut table = table();
        let now = Instant::now();
        let error = table
            .apply(
                &AuthorityMessage::Drain {
                    generation: "gen-2".into(),
                },
                now,
            )
            .expect_err("a drain from another generation must not touch this daemon");
        assert_eq!(error, ForegroundError::StaleAttempt);
    }

    #[test]
    fn foreground_root_lifecycle_drain_clears_every_root() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        table
            .apply(
                &AuthorityMessage::Drain {
                    generation: GENERATION.into(),
                },
                now,
            )
            .unwrap();
        assert!(table.authorized_roots().is_empty());
        assert!(!table.presents_capability(ROOT, OWNER, "cap-1", now));
    }

    #[test]
    fn foreground_root_lifecycle_the_workspace_survives_a_reinstall() {
        let mut table = table();
        let now = Instant::now();
        table.apply(&install(OWNER, "cap-1", 30_000), now).unwrap();
        assert_eq!(
            table.reservation_workspace_for(ROOT),
            Some(std::path::Path::new("/tmp/project"))
        );
        table.apply(&install(OWNER, "cap-2", 30_000), now).unwrap();
        assert_eq!(
            table.reservation_workspace_for(ROOT),
            Some(std::path::Path::new("/tmp/project"))
        );
    }

    #[test]
    fn foreground_root_lifecycle_a_recovery_scope_does_not_grant_business() {
        let mut table = table();
        let now = Instant::now();
        let mut message = install(OWNER, "cap-1", 30_000);
        if let AuthorityMessage::Install { stamp, .. } = &mut message {
            stamp.authority_scope = RootAuthorityScope::RecoveryOnly;
        }
        table.apply(&message, now).unwrap();
        assert!(table.presents_capability_in(
            ROOT,
            OWNER,
            "cap-1",
            now,
            RootAuthorityScope::RecoveryOnly
        ));
        assert!(!table.presents_capability(ROOT, OWNER, "cap-1", now));
        assert!(!table.owns_business(ROOT, OWNER, now));
    }
}
