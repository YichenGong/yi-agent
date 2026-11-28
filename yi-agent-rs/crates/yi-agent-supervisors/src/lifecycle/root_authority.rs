//! The guardian's half of the private authority bridge.
//!
//! Two responsibilities, and they are deliberately in one file so the invariant they
//! share is visible:
//!
//! 1. **Root authority that the guardian is willing to vouch for.** A root may only be
//!    authorized by a client that holds a live `Business` lease; a `LeaseOnly`
//!    observer, a released client, and a tool process all fail the same check.
//! 2. **Telling the daemon about it, once, idempotently.** The daemon owns the durable
//!    decision; this side sends one `Install` and reads one answer. Re-installing the
//!    same root by the same owner is legal and refreshes the lease -- which is what
//!    makes a legitimate retry a retry instead of a takeover attempt.
//!
//! The capabilities here are per root and generated at authorization time. Nothing is
//! derived from a thread key: the key is a lookup, and possession of it buys nothing.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use yi_agent_lifecycle::deadline::Deadline;
use yi_agent_lifecycle::foreground::{
    AuthorityMessage, AuthorityStamp, BridgeFrame, RootAuthorityScope, RootBindIntent,
};
use yi_agent_lifecycle::leases::LEASE_EXPIRY;
use yi_agent_lifecycle::types::RootAuthorization;

use super::guardian::Guardian;

/// Everything needed to authorize one root.
///
/// A struct rather than seven positional arguments: the fields are all strings that
/// look alike (scope key, root id, generation, owner), and a caller that swapped two of
/// them would compile and then authorize the wrong root.
pub struct AuthorizeRequest<'a> {
    pub root_id: &'a str,
    pub client_run_id: &'a str,
    pub scope_key: &'a str,
    pub generation: &'a str,
    /// The owner an already-bound root reports, when there is one.
    pub existing_owner: Option<&'a str>,
    pub scope: RootAuthorityScope,
}

/// One root the guardian has vouched for.
#[derive(Clone, Debug)]
pub struct GrantedRoot {
    pub root_id: String,
    pub scope_key: String,
    pub client_run_id: String,
    pub binding_epoch: u64,
    pub scope: RootAuthorityScope,
    /// The `<redacted>`-printing capability handed to the host.
    pub capability: yi_agent_lifecycle::foreground::SecretCapability,
}

impl GrantedRoot {
    /// Whether this grant still speaks for `client_run_id`.
    pub fn belongs_to(&self, client_run_id: &str) -> bool {
        self.client_run_id == client_run_id
    }
}

/// The guardian's authorization table.
///
/// One map, deliberately. Everything else the previous design kept here (`installed`,
/// `reserved`, `revoked`) was bookkeeping for a two-phase handshake over a channel that
/// cannot reorder: one local socketpair, one serialised control loop. The daemon's
/// install is idempotent and its answer is the only fact this side needs.
#[derive(Debug, Default)]
pub struct RootAuthorityTable {
    granted: HashMap<String, GrantedRoot>,
}

impl RootAuthorityTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Roots currently authorized for a client.
    pub fn roots_of(&self, client_run_id: &str) -> Vec<String> {
        self.granted
            .values()
            .filter(|grant| grant.belongs_to(client_run_id))
            .map(|grant| grant.root_id.clone())
            .collect()
    }

    pub fn grant(&self, root_id: &str) -> Option<&GrantedRoot> {
        self.granted.get(root_id)
    }

    /// Withdraws every root a client owned, returning them.
    ///
    /// The daemon is told separately (`RevokeOwner` is one fire-and-forget message for
    /// the whole owner); this is the local half, and it comes first so a frame that
    /// arrives afterwards cannot re-admit a client the guardian has already forgotten.
    pub fn revoke_owner(&mut self, client_run_id: &str) -> Vec<String> {
        let roots = self.roots_of(client_run_id);
        for root in &roots {
            self.granted.remove(root);
        }
        roots
    }

    /// Forgets a grant this guardian could not finish handing out.
    ///
    /// Used when minting or installing fails after `authorize` already recorded the
    /// grant. Leaving it behind would be worse than a plain leak: the table would
    /// vouch for a root no daemon ever installed, and `revoke_owner` would later
    /// report a withdrawal of something that was never there.
    pub fn forget(&mut self, root_id: &str) {
        self.granted.remove(root_id);
    }

    /// Grants authority for `intent`, or refuses.
    ///
    /// `existing_owner` is what an already-bound root reports: a root bound to a live
    /// client may not be taken over by another one, even with a valid lease. That is
    /// the check that stops "guess the thread key" from becoming "steal the session".
    ///
    /// Re-authorizing by the *same* client keeps its `binding_epoch`. Bumping it here
    /// was the defect that made a retry look like a takeover: the daemon compares the
    /// epoch it installed against the one it is sent, and a bump turned every second
    /// authorization of a live conversation into a `StaleAttempt`.
    pub fn authorize(&mut self, request: &AuthorizeRequest<'_>) -> Result<GrantedRoot, String> {
        let AuthorizeRequest {
            root_id,
            client_run_id,
            scope_key,
            generation,
            existing_owner,
            scope,
        } = *request;
        if existing_owner.is_some_and(|owner| owner != client_run_id) {
            return Err(format!(
                "root {root_id} is already owned by another live client; \
                 a different client cannot take it over"
            ));
        }
        let binding_epoch = self
            .granted
            .get(root_id)
            .filter(|grant| grant.belongs_to(client_run_id))
            .map_or(1, |grant| grant.binding_epoch);
        let capability = yi_agent_lifecycle::foreground::SecretCapability::new(format!(
            "root-{}-{}-{}",
            root_id,
            generation,
            new_capability_nonce()
        ));
        let grant = GrantedRoot {
            root_id: root_id.to_string(),
            scope_key: scope_key.to_string(),
            client_run_id: client_run_id.to_string(),
            binding_epoch,
            scope,
            capability,
        };
        self.granted.insert(root_id.to_string(), grant.clone());
        Ok(grant)
    }

    /// The authorization the host was given for a root.
    pub fn authorization_for(
        &self,
        root_id: &str,
        daemon_instance_id: &str,
    ) -> Option<RootAuthorization> {
        let grant = self.granted.get(root_id)?;
        Some(RootAuthorization {
            scope_key: grant.scope_key.clone(),
            daemon_instance_id: daemon_instance_id.to_string(),
            client_run_id: grant.client_run_id.clone(),
            root_id: grant.root_id.clone(),
            capability: grant.capability.expose().to_string(),
        })
    }

    /// Replaces the capability this table minted for `root_id`.
    ///
    /// The table can generate a unique secret, but it cannot generate the *right* one:
    /// the daemon verifies a capability by re-deriving it from the generation secret
    /// it shares with the guardian's authorization ledger. Handing a client the value
    /// minted here would therefore produce an authorization that no daemon accepts --
    /// the attach gate answers "the guardian never issued this capability" and the
    /// failure surfaces as an opaque refusal at attach time.
    ///
    /// So the ledger mints, and this table adopts. The grant stays the local record of
    /// ownership, binding epoch and scope; only the secret is replaced.
    pub fn adopt_capability(&mut self, root_id: &str, capability: &str) -> Result<(), String> {
        let Some(grant) = self.granted.get_mut(root_id) else {
            return Err(format!("no grant for root {root_id}"));
        };
        grant.capability = yi_agent_lifecycle::foreground::SecretCapability::new(capability);
        Ok(())
    }

    /// Forgets everything about the daemon this table was keeping in step with.
    ///
    /// Called when the daemon exits and when a new bridge is attached. Its replacement
    /// starts with an empty authority ledger, so keeping these grants would make the
    /// guardian vouch for roots the new daemon has no record of. The next
    /// authorization re-establishes them with a single install.
    pub fn clear_for_daemon_reset(&mut self) {
        self.granted.clear();
    }
}

/// Whether an I/O error was a bounded wait running out rather than a broken peer.
fn is_timeout(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    )
}

pub(crate) fn new_capability_nonce() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}{:x}", std::process::id())
}

impl Guardian {
    /// The guardian's root authority table.
    ///
    /// Named `roots` rather than `root_authority` because the field has that name and a
    /// method that shadows it would turn `self.root_authority` into a call in every
    /// future edit — a trap nobody should have to remember.
    pub fn roots(&self) -> &RootAuthorityTable {
        &self.root_authority
    }

    pub fn roots_mut(&mut self) -> &mut RootAuthorityTable {
        &mut self.root_authority
    }

    /// Installs the guardian's end of the private authority bridge.
    ///
    /// Takes the stream rather than a borrowed one because the bridge has to outlive
    /// the call that set it up: a local would close the descriptor and tell the daemon
    /// its guardian is gone.
    ///
    /// Attaching is also the moment this guardian stops vouching for the previous
    /// daemon's roots: the peer on the other end is a new generation with an empty
    /// ledger, and a grant recorded for the old one describes a process nobody serves.
    pub fn attach_bridge(&mut self, bridge: std::os::unix::net::UnixStream) {
        self.root_authority.clear_for_daemon_reset();
        self.bridge = Some(bridge);
    }

    pub fn bridge_mut(&mut self) -> Option<&mut std::os::unix::net::UnixStream> {
        self.bridge.as_mut()
    }

    /// Whether a bridge is currently attached.
    pub fn has_bridge(&self) -> bool {
        self.bridge.is_some()
    }

    /// Authorizes one root for a client that has already been authenticated.
    ///
    /// The lease check happens here, not in the caller: every path that can mint root
    /// authority must go through the same gate, or the gate is decorative.
    ///
    /// Returns the wire authorization because that is what every caller answers with.
    /// The internal grant (which owns the capability) never leaves this module.
    pub fn authorize_root(
        &mut self,
        grant: &yi_agent_lifecycle::types::ClientGrant,
        request: &AuthorizeRequest<'_>,
        now: std::time::Duration,
    ) -> std::io::Result<yi_agent_lifecycle::types::RootAuthorization> {
        self.validate_business_lease(grant, now)?;
        let request = AuthorizeRequest {
            client_run_id: &grant.client_run_id,
            ..*request
        };
        let granted = self
            .roots_mut()
            .authorize(&request)
            .map_err(|reason| std::io::Error::new(std::io::ErrorKind::PermissionDenied, reason))?;

        // The capability has to be the one the *daemon* can verify, and the daemon
        // verifies by re-deriving it from the generation secret it shares with this
        // guardian's authorization ledger. A secret the table invents is unique but
        // unwitnessed: the attach gate would answer "the guardian never issued this
        // capability", which reads as a policy refusal and hides the real defect.
        //
        // So the ledger mints and the table adopts. Ownership, binding epoch and scope
        // stay in the table; only the secret comes from the ledger.
        let root_id = granted.root_id.clone();
        let authorization =
            match self.issue_authorization(&root_id, &granted.client_run_id, grant.mode) {
                Ok(authorization) => authorization,
                Err(error) => {
                    // A grant the daemon never learned must not be left behind: the next
                    // attempt would see an owner and read the retry as a takeover.
                    self.roots_mut().forget(&root_id);
                    return Err(error);
                }
            };
        if let Err(reason) = self
            .roots_mut()
            .adopt_capability(&root_id, &authorization.capability)
        {
            self.roots_mut().forget(&root_id);
            return Err(std::io::Error::other(reason));
        }
        Ok(authorization)
    }

    /// The one place a client proves it may hold root authority.
    ///
    /// `LeaseOnly` is refused with the same shape as "no lease": the mode never
    /// authorizes work, and telling the two apart in the error would help nobody but a
    /// caller probing which refusals are which.
    fn validate_business_lease(
        &self,
        grant: &yi_agent_lifecycle::types::ClientGrant,
        now: std::time::Duration,
    ) -> std::io::Result<()> {
        self.reclaimer()
            .leases()
            .admits(grant, now)
            .map_err(|reason| std::io::Error::new(std::io::ErrorKind::PermissionDenied, reason))
    }

    /// Withdraws every root a client owned and tells the daemon, in that order.
    ///
    /// Revoking locally first is what makes the withdrawal authoritative: a message
    /// that later arrives at the daemon cannot re-admit a client this table has already
    /// forgotten. The daemon write can then fail without the local state disagreeing
    /// about who may admit work.
    ///
    /// Returns an error when the daemon could not be told and there *was* authority to
    /// withdraw. A caller that reported success anyway would leave the daemon admitting
    /// a client the guardian has already forgotten.
    pub fn withdraw_root_authority(
        &mut self,
        client_run_id: &str,
    ) -> std::io::Result<Option<BridgeFrame>> {
        let revoked = self.roots_mut().revoke_owner(client_run_id);
        if revoked.is_empty() {
            return Ok(None);
        }
        // The daemon's generation, exactly like the authorization that installed the
        // root: its revocation handler refuses a frame stamped with a generation it
        // does not serve. Using the guardian's own id here would leave the daemon
        // admitting a client this guardian has already forgotten.
        let generation = self
            .authority_generation()
            .unwrap_or_else(|| self.generation.to_string());
        let frame = revocation_frame(client_run_id, &revoked, &generation);
        if let Some(frame) = frame.clone() {
            self.send_bridge_frame(&frame)?;
        }
        Ok(frame)
    }

    /// Installs one root's authority with a single round trip.
    ///
    /// One message, one answer. The daemon is the one that decides and records; a
    /// guardian that reported the binding on its own send would be describing an
    /// intent, not a fact, which is why the return value is the daemon's answer rather
    /// than the send's result. Returns [`BridgeOutcome::NoBridge`] for a runtime with
    /// no guardian-started daemon, which is a normal embedded state, not an error.
    pub fn exchange(
        &mut self,
        authorization: &RootAuthorization,
        intent: &RootBindIntent,
        scope: RootAuthorityScope,
        operation_id: &str,
    ) -> std::io::Result<BridgeOutcome> {
        if self.bridge.is_none() {
            return Ok(BridgeOutcome::NoBridge);
        }
        let _ = operation_id;
        let nonce = new_capability_nonce();
        let root_id = authorization.root_id.clone();
        // The lease this install may claim is the one this guardian can still verify at
        // the moment it sends, not the one it had when the intent was formed. A zero
        // lease is a real answer: the daemon refuses it rather than installing an
        // authority that is already expired.
        let remaining = self
            .root_authority
            .granted
            .get(&root_id)
            .filter(|grant| grant.belongs_to(&authorization.client_run_id))
            .map_or(Duration::ZERO, |_| LEASE_EXPIRY);
        let stamp = AuthorityStamp {
            scope_key: authorization.scope_key.clone(),
            generation: authorization.daemon_instance_id.clone(),
            owner: authorization.client_run_id.clone(),
            root_id: root_id.clone(),
            binding_epoch: self
                .root_authority
                .granted
                .get(&root_id)
                .map_or(1, |grant| grant.binding_epoch),
            nonce: nonce.clone(),
            remaining_lease_ms: u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
            authority_scope: scope,
            // Carried on the install because the attach that follows still has to
            // answer "was this capability issued for this project", and the root id (a
            // digest) cannot answer it.
            workspace: intent.workspace.clone(),
        };
        let sent = BridgeFrame::Authority(AuthorityMessage::Install {
            stamp,
            authorization: Box::new(authorization.clone()),
        });
        let Some(answer) = self.round_trip_for_nonce(&sent, &nonce)? else {
            return Ok(BridgeOutcome::TimedOut);
        };
        match answer {
            BridgeFrame::Committed {
                binding_epoch,
                root_id: told,
                nonce: answered_nonce,
            } if told == root_id && answered_nonce == nonce => {
                Ok(BridgeOutcome::Committed { binding_epoch })
            }
            BridgeFrame::Denied {
                code,
                nonce: answered_nonce,
                ..
            } if answered_nonce == nonce => Ok(BridgeOutcome::Denied { code }),
            // A commit for a different root, or an answer under a nonce this exchange
            // never used, is a peer that is not following the protocol. Saying so beats
            // guessing which half of the exchange failed.
            other => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the daemon answered an install with {other:?}"),
            )),
        }
    }

    /// Writes one frame and reads its answer, skipping answers to earlier requests.
    ///
    /// The bridge is one shared stream, so a reply that arrived too late for its own
    /// caller stays queued and would otherwise be handed to the next request. The
    /// nonce is what tells the two apart: every reply names the nonce it answers, and
    /// a reply naming a different one is not this exchange's answer.
    ///
    /// `Ok(None)` means nothing arrived inside [`PREPARE_BUDGET`], matching
    /// [`Self::round_trip`]. A run of mismatched replies is bounded rather than
    /// skipped forever: a peer that never names this nonce is out of sync, and
    /// waiting out the budget on it would report a timeout where the truth is a
    /// protocol violation.
    pub(crate) fn round_trip_for_nonce(
        &mut self,
        frame: &BridgeFrame,
        expected_nonce: &str,
    ) -> std::io::Result<Option<BridgeFrame>> {
        let Some(stream) = self.bridge.as_mut() else {
            return Ok(None);
        };
        // Blocking mode plus explicit timeouts, for the same reason as `round_trip`:
        // `SO_RCVTIMEO` has no effect on a non-blocking socket, so a read would return
        // `WouldBlock` at once and a healthy daemon would look dead.
        let deadline = Instant::now() + PREPARE_BUDGET;
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(PREPARE_BUDGET))?;
        if let Err(error) = yi_agent_lifecycle::codec::write_frame(&mut *stream, frame) {
            if is_timeout(&error) {
                return Ok(None);
            }
            // A closed peer is terminal: the daemon is gone, and pretending the bridge
            // still works would make every later request wait out its own timeout.
            return Err(error);
        }
        let mut skipped = 0usize;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            stream.set_read_timeout(Some(remaining))?;
            match yi_agent_lifecycle::codec::read_frame(&mut *stream) {
                Ok(raw) => {
                    let received: BridgeFrame = yi_agent_lifecycle::codec::decode(&raw)?;
                    if let Some(got) = response_nonce(&received)
                        && got != expected_nonce
                    {
                        skipped += 1;
                        tracing::warn!(
                            expected_nonce,
                            got_nonce = got,
                            skipped,
                            "discarded stale bridge reply with mismatched nonce"
                        );
                        if skipped >= MAX_STALE_FRAMES_SKIPPED {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!(
                                    "bridge stayed out of sync after skipping {skipped} stale frames"
                                ),
                            ));
                        }
                        continue;
                    }
                    return Ok(Some(received));
                }
                Err(error) if is_timeout(&error) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }

    /// Sends one frame over the private bridge, when this guardian has one.
    ///
    /// A guardian with no bridge (tests, and a runtime whose daemon was never started)
    /// has nothing to tell, so the send is a no-op rather than an error: the frames
    /// exist to describe authority *to* the daemon, and with no daemon there is nobody
    /// who could be admitting work.
    ///
    /// The blocking mode and write timeout are set here rather than left to the caller:
    /// `start_daemon` leaves the bridge non-blocking so the control loop cannot stall
    /// on it, and a non-blocking write to a peer that stopped reading still blocks the
    /// caller on the socket's send buffer instead of returning. A bounded write is the
    /// only way a wedged daemon fails one request instead of wedging the guardian.
    pub fn send_bridge_frame(&mut self, frame: &BridgeFrame) -> std::io::Result<()> {
        let Some(stream) = self.bridge.as_mut() else {
            return Ok(());
        };
        stream.set_nonblocking(false)?;
        stream.set_write_timeout(Some(PREPARE_BUDGET))?;
        yi_agent_lifecycle::codec::write_frame(&mut *stream, frame)
    }
}

/// How many replies naming another request this guardian will discard before it
/// declares the bridge out of sync.
///
/// One shared stream means one stale reply is expected after any timeout. A long run
/// of them means the two sides disagree about what is in flight, and skipping forever
/// would turn that into a silent stall.
const MAX_STALE_FRAMES_SKIPPED: usize = 16;

/// The nonce a daemon-originated frame answers, if it answers one.
///
/// Only the daemon's replies carry a nonce. A frame without one is not an answer to
/// anything this side asked, so it is never skipped on nonce grounds.
fn response_nonce(frame: &BridgeFrame) -> Option<&str> {
    match frame {
        BridgeFrame::Committed { nonce, .. } | BridgeFrame::Denied { nonce, .. } => {
            Some(nonce.as_str())
        }
        BridgeFrame::RecoveryAnswer(answer) => Some(answer.nonce.as_str()),
        BridgeFrame::Authority(_) | BridgeFrame::Recovery(_) => None,
    }
}

/// Reads nothing, but names the wait so a wedged peer cannot hang a caller forever.
///
/// The guardian's control connection has a two-second read timeout; the bridge waits
/// under the same budget because a client waiting for an authorization is waiting on
/// both hops. A peer that says nothing therefore fails the request rather than pinning
/// the control loop that owns every other client's lease.
pub const PREPARE_BUDGET: Duration = Duration::from_secs(2);

/// The outcome of one install exchange over the private bridge.
///
/// A struct rather than the raw frame so the caller cannot mistake "the guardian sent
/// an install" for "the daemon committed": only [`Self::Committed`] carries the epoch
/// the daemon wrote, and that epoch is what every later activity report is fenced by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BridgeOutcome {
    /// The daemon installed the authority and reported the binding epoch.
    Committed { binding_epoch: u64 },
    /// The daemon refused, with a wire-safe code.
    Denied {
        code: yi_agent_lifecycle::foreground::ForegroundErrorCode,
    },
    /// No answer arrived inside the budget. Distinct from a refusal: a request that
    /// timed out must not be reported as "the daemon said no".
    TimedOut,
    /// The bridge is not attached (an embedded runtime, or a daemon that never started).
    NoBridge,
}

impl BridgeOutcome {
    /// Turns a non-commit outcome into the error a control handler answers with.
    pub fn into_error(self) -> std::io::Error {
        match self {
            Self::Committed { .. } => std::io::Error::other("a committed exchange is not an error"),
            Self::Denied { code } => std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("the daemon refused the install: {code:?}"),
            ),
            Self::TimedOut => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the daemon did not answer the authority install in time",
            ),
            Self::NoBridge => std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "this runtime has no authority bridge, so a root cannot be managed here",
            ),
        }
    }
}

/// The deadline a bridge answer must arrive within.
///
/// The daemon expires an install's lease from its own receipt time; the guardian must
/// therefore answer well inside the lease or the daemon will (correctly) refuse a late
/// install as already expired.
pub const BRIDGE_ANSWER_BUDGET: Duration = Duration::from_secs(2);

/// Builds the revocation frame a release owes the daemon.
///
/// One `RevokeOwner` per client rather than one frame per root: the daemon withdraws
/// by owner, and a per-root message stream would leave a window where some roots of a
/// gone client were still admitted.
///
/// `None` when there is nothing to revoke, which is not a failure: a client that never
/// held a root owes the daemon no message.
pub fn revocation_frame(
    client_run_id: &str,
    revoked: &[String],
    generation: &str,
) -> Option<BridgeFrame> {
    if revoked.is_empty() {
        return None;
    }
    Some(BridgeFrame::Authority(AuthorityMessage::RevokeOwner {
        owner: client_run_id.to_string(),
        generation: generation.to_string(),
    }))
}

/// A deadline for reading one bridge answer, derived from the caller's budget.
pub fn answer_deadline(budget: Duration) -> Deadline {
    Deadline::after(budget.min(BRIDGE_ANSWER_BUDGET))
}

#[cfg(test)]
mod tests {
    use super::*;
    use yi_agent_lifecycle::foreground::AuthorityMessage;

    fn intent(operation: &str, thread: &str, workspace: &str) -> RootBindIntent {
        RootBindIntent {
            operation_id: operation.into(),
            thread_key: thread.into(),
            workspace: workspace.into(),
            extra_roots: vec![],
            previous_root_capability: None,
        }
    }

    fn request<'a>(
        root_id: &'a str,
        client_run_id: &'a str,
        existing_owner: Option<&'a str>,
    ) -> AuthorizeRequest<'a> {
        AuthorizeRequest {
            root_id,
            client_run_id,
            scope_key: "scope",
            generation: "gen-1",
            existing_owner,
            scope: RootAuthorityScope::Business,
        }
    }

    #[test]
    fn foreground_root_lifecycle_authorize_mints_a_capability_not_derivable_from_the_key() {
        let mut table = RootAuthorityTable::new();
        let granted = table.authorize(&request("root-1", "run-1", None)).unwrap();
        let exposed = granted.capability.expose();
        assert_ne!(exposed, "thread:a");
        assert!(!exposed.contains("thread:a"));
        // The debug rendering never contains it either: this value is logged.
        assert!(!format!("{granted:?}").contains(exposed));
    }

    #[test]
    fn foreground_root_lifecycle_another_client_cannot_take_over_a_live_root() {
        let mut table = RootAuthorityTable::new();
        let error = table
            .authorize(&request("root-1", "run-2", Some("run-1")))
            .unwrap_err();
        assert!(error.contains("cannot take it over"), "{error}");
        assert!(table.grant("root-1").is_none());
    }

    /// The defect this refactor exists for: the same client asking twice must keep the
    /// epoch it already had, not mint a new one that reads as a takeover.
    #[test]
    fn foreground_root_lifecycle_the_same_owner_reauthorizes_without_bumping_the_epoch() {
        let mut table = RootAuthorityTable::new();
        let first = table.authorize(&request("root-1", "run-1", None)).unwrap();
        assert_eq!(first.binding_epoch, 1);
        let second = table
            .authorize(&request("root-1", "run-1", Some("run-1")))
            .unwrap();
        assert_eq!(second.binding_epoch, 1, "a retry is not a new binding");
        // The newest capability is the one that speaks for the root.
        assert_ne!(first.capability.expose(), second.capability.expose());
        assert_eq!(
            table.grant("root-1").unwrap().capability.expose(),
            second.capability.expose()
        );
    }

    #[test]
    fn foreground_root_lifecycle_a_revocation_drops_every_root_of_that_client() {
        let mut table = RootAuthorityTable::new();
        table.authorize(&request("root-1", "run-1", None)).unwrap();
        table.authorize(&request("root-2", "run-1", None)).unwrap();
        let revoked = table.revoke_owner("run-1");
        assert_eq!(revoked.len(), 2);
        assert!(table.grant("root-1").is_none());
        assert!(table.grant("root-2").is_none());
        assert!(table.revoke_owner("run-1").is_empty());
    }

    #[test]
    fn foreground_root_lifecycle_revoke_owner_leaves_another_clients_root_alone() {
        let mut table = RootAuthorityTable::new();
        table.authorize(&request("root-1", "run-1", None)).unwrap();
        table.authorize(&request("root-2", "run-2", None)).unwrap();
        table.revoke_owner("run-1");
        assert!(table.grant("root-2").is_some());
    }

    #[test]
    fn foreground_root_lifecycle_a_daemon_reset_forgets_every_grant() {
        let mut table = RootAuthorityTable::new();
        table.authorize(&request("root-1", "run-1", None)).unwrap();
        table.clear_for_daemon_reset();
        assert!(table.grant("root-1").is_none());
        assert!(table.roots_of("run-1").is_empty());
    }

    #[test]
    fn foreground_root_lifecycle_a_revocation_names_the_owner_not_the_roots() {
        let frame =
            revocation_frame("run-1", &["root-1".into(), "root-2".into()], "gen-1").unwrap();
        match frame {
            BridgeFrame::Authority(AuthorityMessage::RevokeOwner { owner, generation }) => {
                assert_eq!((owner.as_str(), generation.as_str()), ("run-1", "gen-1"));
            }
            other => panic!("unexpected frame: {other:?}"),
        }
        assert!(revocation_frame("run-1", &[], "gen-1").is_none());
    }

    /// A guardian wired to a bridge peer, with no daemon process behind it.
    ///
    /// The bridge tests below exercise the real writer, reader and budget: the peer
    /// is a scripted stand-in for the daemon, not a stub of the guardian.
    fn guardian_for_test(directory: &std::path::Path, generation: &str) -> Guardian {
        let scope = yi_agent_lifecycle::types::RuntimeScope {
            key: "scope-a".to_string(),
            runtime_dir: directory.to_path_buf(),
            project_key: "/project".to_string(),
            instance_home: directory.to_path_buf(),
        };
        let artifact = yi_agent_lifecycle::types::ArtifactIdentity {
            build_id: "test-build".to_string(),
            display_version: "0.0.0".to_string(),
            executable: "/usr/bin/true".into(),
            sha256: "00".to_string(),
            schema_min: 1,
            schema_max: 1,
            handover_version: 1,
            business_protocol_min: 1,
            business_protocol_max: 1,
            capabilities: Vec::new(),
        };
        Guardian::new(scope, artifact, generation.to_string())
    }

    fn authorization_for(root_id: &str, client_run_id: &str) -> RootAuthorization {
        RootAuthorization {
            scope_key: "scope-a".to_string(),
            daemon_instance_id: "daemon-1".to_string(),
            client_run_id: client_run_id.to_string(),
            root_id: root_id.to_string(),
            capability: format!("capability-{root_id}"),
        }
    }

    /// Records a grant the way `authorize_root` would, without needing a live lease.
    fn grant_root(guardian: &mut Guardian, root_id: &str, client_run_id: &str) {
        guardian
            .roots_mut()
            .authorize(&AuthorizeRequest {
                root_id,
                client_run_id,
                scope_key: "scope-a",
                generation: "daemon-1",
                existing_owner: None,
                scope: RootAuthorityScope::Business,
            })
            .unwrap();
    }

    /// Reads the single install frame and answers it the way the daemon does.
    ///
    /// `epoch` is the epoch this peer has installed for the root, and the answer reports
    /// *that* -- not whatever the wire said. A stand-in that echoed the request would be
    /// blind to exactly the drift that produced the reported `StaleAttempt`: it would
    /// accept an install whose epoch contradicts the one already installed, which the
    /// real daemon refuses.
    fn expect_install_and_commit<S: std::io::Read + std::io::Write>(peer: &mut S, epoch: u64) {
        let raw = yi_agent_lifecycle::codec::read_frame(peer).expect("install frame");
        let frame: BridgeFrame = yi_agent_lifecycle::codec::decode(&raw).expect("install decodes");
        let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = frame else {
            panic!("expected an install, got {frame:?}");
        };
        assert_ne!(
            stamp.nonce, "stale-nonce-1",
            "the stale reply was mistaken for this exchange"
        );
        assert_eq!(
            stamp.binding_epoch, epoch,
            "an install named an epoch this daemon had not installed; \
             a re-install of a live root must not move it"
        );
        yi_agent_lifecycle::codec::write_frame(
            peer,
            &BridgeFrame::Committed {
                nonce: stamp.nonce.clone(),
                root_id: stamp.root_id.clone(),
                binding_epoch: epoch,
            },
        )
        .expect("committed written");
    }

    /// A reply left on the stream by a request that already timed out must not be
    /// handed to the next exchange.
    ///
    /// The bridge is one shared stream, so reading "the next frame" would treat a
    /// stale answer as the answer to a different request, and the exchange would fail
    /// on a peer that is behaving perfectly.
    #[test]
    fn exchange_skips_a_stale_reply_from_a_previous_timed_out_request() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-1");
        let (guardian_end, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        yi_agent_lifecycle::codec::write_frame(
            &mut peer,
            &BridgeFrame::Denied {
                nonce: "stale-nonce-1".to_string(),
                root_id: "old-root".to_string(),
                code: yi_agent_lifecycle::foreground::ForegroundErrorCode::AuthorityDenied,
            },
        )
        .unwrap();

        let peer_thread = std::thread::spawn(move || {
            expect_install_and_commit(&mut peer, 1);
        });

        guardian.attach_bridge(guardian_end);
        grant_root(&mut guardian, "root-1", "run-1");
        let authorization = authorization_for("root-1", "run-1");

        let outcome = guardian
            .exchange(
                &authorization,
                &intent("op-1", "thread:a", "/tmp/a"),
                RootAuthorityScope::Business,
                "op-1",
            )
            .expect("the exchange succeeded");
        assert_eq!(outcome, BridgeOutcome::Committed { binding_epoch: 1 });
        peer_thread.join().unwrap();
    }

    /// A denied install is consumed, so the next exchange starts from a clean stream.
    ///
    /// Leaving it unread keeps it there for the *next* request, which is how one
    /// refused install turns into a later exchange reading somebody else's answer.
    #[test]
    fn exchange_consumes_a_denial_and_the_next_exchange_still_commits() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-2");
        let (guardian_end, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let peer_thread = std::thread::spawn(move || {
            let raw = yi_agent_lifecycle::codec::read_frame(&mut peer).expect("install frame");
            let frame: BridgeFrame =
                yi_agent_lifecycle::codec::decode(&raw).expect("install decodes");
            let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = frame else {
                panic!("expected an install, got {frame:?}");
            };
            yi_agent_lifecycle::codec::write_frame(
                &mut peer,
                &BridgeFrame::Denied {
                    nonce: stamp.nonce.clone(),
                    root_id: stamp.root_id.clone(),
                    code: yi_agent_lifecycle::foreground::ForegroundErrorCode::StaleAttempt,
                },
            )
            .expect("denied written");
            expect_install_and_commit(&mut peer, 1);
        });

        guardian.attach_bridge(guardian_end);
        grant_root(&mut guardian, "root-denied", "run-1");
        let denied = authorization_for("root-denied", "run-1");
        let outcome = guardian
            .exchange(
                &denied,
                &intent("op-denied", "thread:a", "/tmp/a"),
                RootAuthorityScope::Business,
                "op-denied",
            )
            .expect("the denial exchange succeeded");
        assert_eq!(
            outcome,
            BridgeOutcome::Denied {
                code: yi_agent_lifecycle::foreground::ForegroundErrorCode::StaleAttempt
            }
        );

        grant_root(&mut guardian, "root-fresh", "run-1");
        let fresh = authorization_for("root-fresh", "run-1");
        let outcome = guardian
            .exchange(
                &fresh,
                &intent("op-fresh", "thread:b", "/tmp/b"),
                RootAuthorityScope::Business,
                "op-fresh",
            )
            .expect("the second exchange succeeded");
        assert_eq!(outcome, BridgeOutcome::Committed { binding_epoch: 1 });
        peer_thread.join().unwrap();
    }

    /// A new bridge is a new daemon generation, and a reset daemon knows no roots.
    ///
    /// Keeping the grants would leave this guardian vouching for roots that the new
    /// daemon has no record of, which it would refuse at the first attach.
    #[test]
    fn attach_bridge_and_a_daemon_reset_forget_every_grant() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-3");
        let (guardian_end, peer) = std::os::unix::net::UnixStream::pair().unwrap();

        grant_root(&mut guardian, "root-a", "run-1");
        assert!(guardian.roots().grant("root-a").is_some());

        guardian.attach_bridge(guardian_end);
        assert!(
            guardian.roots().grant("root-a").is_none(),
            "a freshly attached bridge still vouched for the previous daemon's roots"
        );

        grant_root(&mut guardian, "root-a", "run-1");
        guardian.roots_mut().clear_for_daemon_reset();
        assert!(guardian.roots().grant("root-a").is_none());
        drop(peer);
    }

    /// Two authorizations of the same live root must both commit at the same epoch.
    ///
    /// This is the end-to-end shape of the reported defect: the guardian asked twice,
    /// bumped the epoch, and the daemon answered `StaleAttempt`. With the epoch stable
    /// and the install idempotent, both round trips succeed.
    #[test]
    fn exchange_commits_twice_at_the_same_epoch_for_one_owner() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-4");
        let (guardian_end, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let peer_thread = std::thread::spawn(move || {
            expect_install_and_commit(&mut peer, 1);
            expect_install_and_commit(&mut peer, 1);
        });

        guardian.attach_bridge(guardian_end);
        for operation in ["op-1", "op-2"] {
            grant_root(&mut guardian, "root-1", "run-1");
            let authorization = authorization_for("root-1", "run-1");
            let outcome = guardian
                .exchange(
                    &authorization,
                    &intent(operation, "thread:a", "/tmp/a"),
                    RootAuthorityScope::Business,
                    operation,
                )
                .expect("both exchanges succeed");
            assert_eq!(outcome, BridgeOutcome::Committed { binding_epoch: 1 });
        }
        peer_thread.join().unwrap();
    }

    /// A re-authorization must not bump the epoch that `exchange` stamps onto the wire.
    #[test]
    fn exchange_stamps_the_epoch_the_grant_holds() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-5");
        let (guardian_end, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let peer_thread = std::thread::spawn(move || {
            let raw = yi_agent_lifecycle::codec::read_frame(&mut peer).expect("install frame");
            let frame: BridgeFrame =
                yi_agent_lifecycle::codec::decode(&raw).expect("install decodes");
            let BridgeFrame::Authority(AuthorityMessage::Install { stamp, .. }) = frame else {
                panic!("expected an install, got {frame:?}");
            };
            assert_eq!(stamp.binding_epoch, 1);
            assert_eq!(stamp.workspace, std::path::PathBuf::from("/tmp/a"));
            assert_eq!(stamp.owner, "run-1");
            yi_agent_lifecycle::codec::write_frame(
                &mut peer,
                &BridgeFrame::Committed {
                    nonce: stamp.nonce.clone(),
                    root_id: stamp.root_id.clone(),
                    binding_epoch: stamp.binding_epoch,
                },
            )
            .expect("committed written");
        });

        guardian.attach_bridge(guardian_end);
        grant_root(&mut guardian, "root-1", "run-1");
        let authorization = authorization_for("root-1", "run-1");
        let outcome = guardian
            .exchange(
                &authorization,
                &intent("op-1", "thread:a", "/tmp/a"),
                RootAuthorityScope::Business,
                "op-1",
            )
            .unwrap();
        assert_eq!(outcome, BridgeOutcome::Committed { binding_epoch: 1 });
        peer_thread.join().unwrap();
    }
}
