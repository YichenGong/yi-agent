//! The guardian's half of the private authority bridge.
//!
//! Two responsibilities, and they are deliberately in one file so the invariant they
//! share is visible:
//!
//! 1. **Root authority that the guardian is willing to vouch for.** A root may only be
//!    authorized by a client that holds a live `Business` lease; a `LeaseOnly`
//!    observer, a released client, and a tool process all fail the same check.
//! 2. **Answering the daemon's challenges.** The daemon owns the clock (see
//!    `BridgeFrame::Challenge`), so this side only answers questions it was asked, and
//!    only ever with the sequence number the question named or a higher one.
//!
//! The capabilities here are per root and generated at authorization time. Nothing is
//! derived from a thread key: the key is a lookup, and possession of it buys nothing.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use yi_agent_lifecycle::deadline::Deadline;
use yi_agent_lifecycle::foreground::{
    AuthorityMessage, AuthorityRefusal, AuthorityStamp, BridgeFrame, RootAuthorityScope,
    RootBindIntent,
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
    pub intent: &'a RootBindIntent,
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
    /// The last sequence this guardian issued, so a re-answer never goes backwards.
    pub last_authority_seq: u64,
}

impl GrantedRoot {
    /// Whether this grant still speaks for `client_run_id`.
    pub fn belongs_to(&self, client_run_id: &str) -> bool {
        self.client_run_id == client_run_id
    }
}

/// The guardian's authorization table plus the answers it owes the daemon.
#[derive(Debug, Default)]
pub struct RootAuthorityTable {
    granted: HashMap<String, GrantedRoot>,
    /// Roots whose authorization was withdrawn, with the sequence that withdrew it.
    ///
    /// Kept after the grant is gone because the *daemon* still has to be told, and a
    /// revocation that could not be delivered must be retried rather than forgotten.
    revoked: HashMap<String, u64>,
    /// Roots reserved by an in-flight prepare, keyed by their operation id.
    reserved: HashMap<String, ReservedRoot>,
    /// Roots the daemon has confirmed it installed.
    ///
    /// Not the same set as `granted`: a grant is minted by a prepare, and only the
    /// daemon's `Committed` answer proves the install landed. Keeping them apart is what
    /// lets a retried bind answer `Install` again after a crash between the two.
    installed: std::collections::HashSet<String>,
}

#[derive(Clone, Debug)]
struct ReservedRoot {
    root_id: String,
    workspace: std::path::PathBuf,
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

    /// Withdraws every root a client owned, returning them with the sequence that
    /// withdrew them.
    ///
    /// The sequence is one past the last one issued, so any message generated before
    /// this decision is refused by the daemon even if it arrives afterwards.
    pub fn revoke_owner(&mut self, client_run_id: &str) -> Vec<(String, u64)> {
        let roots: Vec<String> = self.roots_of(client_run_id);
        let mut revoked = Vec::new();
        for root in roots {
            if let Some(grant) = self.granted.remove(&root) {
                let seq = grant.last_authority_seq.saturating_add(1);
                self.revoked.insert(root.clone(), seq);
                revoked.push((root, seq));
            }
        }
        revoked
    }

    /// Forgets a grant this guardian could not finish handing out.
    ///
    /// Used when minting or pushing fails after `authorize` already recorded the
    /// grant. Leaving it behind would be worse than a plain leak: the next attempt
    /// for the same root would see an owner and bump its binding epoch, so a retried
    /// prepare would look like a takeover of a root that never existed.
    pub fn forget(&mut self, root_id: &str) {
        self.granted.remove(root_id);
        self.installed.remove(root_id);
    }

    /// Grants authority for `intent`, or refuses.
    ///
    /// `existing_owner` is what an already-bound root reports: a root bound to a live
    /// client may not be taken over by another one, even with a valid lease. That is
    /// the check that stops "guess the thread key" from becoming "steal the session".
    pub fn authorize(&mut self, request: &AuthorizeRequest<'_>) -> Result<GrantedRoot, String> {
        let AuthorizeRequest {
            intent,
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
        // A revoked root may come back, but only with a sequence above the revocation.
        // Starting at `revoked + 1` is what makes a queued frame for the old authority
        // lose against the new one instead of racing it.
        let binding_epoch = self
            .granted
            .get(root_id)
            .map(|grant| grant.binding_epoch.saturating_add(1))
            .unwrap_or(1);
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
            last_authority_seq: self
                .revoked
                .get(root_id)
                .map_or(1, |seq| seq.saturating_add(1)),
        };
        self.granted.insert(root_id.to_string(), grant.clone());
        self.reserved.insert(
            intent.operation_id.clone(),
            ReservedRoot {
                root_id: root_id.to_string(),
                workspace: intent.workspace.clone(),
            },
        );
        Ok(grant)
    }

    /// The reservation an operation id already holds, if any.
    ///
    /// Used to make a retried prepare idempotent: the same operation must resolve to the
    /// same root rather than creating a second one.
    pub fn reservation(&self, operation_id: &str) -> Option<String> {
        self.reserved
            .get(operation_id)
            .map(|reserved| reserved.root_id.clone())
    }

    /// The workspace a reserved operation was created for.
    pub fn reservation_workspace(&self, operation_id: &str) -> Option<&std::path::Path> {
        self.reserved
            .get(operation_id)
            .map(|reserved| reserved.workspace.as_path())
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
    /// the attach gate answers "the guard an never issued this capability" and the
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

    /// Whether this root has ever been installed into a daemon, as far as this
    /// guardian's table knows.
    ///
    /// The distinction decides which frame answers a challenge, and getting it wrong is
    /// silent: a `Renew` for a root the daemon has never installed is refused with
    /// `RecoveryAuthorityMissing`, so the host would be handed a capability that the
    /// daemon will never accept.
    pub fn is_installed(&self, root_id: &str) -> bool {
        self.installed.contains(root_id)
    }

    /// Marks a root as installed once the daemon confirmed the commit.
    pub fn mark_installed(&mut self, root_id: &str) {
        self.installed.insert(root_id.to_string());
    }

    /// Forgets which roots a daemon confirmed installing, keeping the grants.
    ///
    /// A newly attached bridge speaks to a daemon that has installed nothing yet, and
    /// a `Renew` for a root it never installed is refused as missing authority. The
    /// grants stay because they describe what *this guardian* vouched for, which no
    /// daemon restart changes.
    pub fn clear_installed(&mut self) {
        self.installed.clear();
    }

    /// Forgets everything about the daemon this table was keeping in step with.
    ///
    /// Called when the daemon exits. Its replacement starts with an empty ledger, so
    /// keeping `granted`, `installed`, or the revocation tombstones here would describe
    /// a generation nobody is serving: the next prepare would answer `Install` for a
    /// root the new daemon has no record of, and a stale tombstone would refuse a
    /// sequence the new daemon would have accepted.
    pub fn clear_for_daemon_reset(&mut self) {
        self.granted.clear();
        self.installed.clear();
        self.revoked.clear();
    }

    /// Answers one daemon challenge with the authority this guardian holds.
    ///
    /// The answer's sequence is the asked-for one or higher, never lower: a reply below
    /// the question would be refused by the daemon anyway, and replying high is what
    /// makes the withdrawal sequence authoritative.
    pub fn answer_challenge(
        &mut self,
        nonce: &str,
        root_id: &str,
        authority_seq: u64,
        generation: &str,
        remaining_lease: Duration,
        daemon_instance_id: &str,
    ) -> BridgeFrame {
        let Some(grant) = self.granted.get_mut(root_id) else {
            return BridgeFrame::Refused {
                nonce: nonce.to_string(),
                reason: AuthorityRefusal::NoOwner,
            };
        };
        let seq = authority_seq.max(grant.last_authority_seq);
        grant.last_authority_seq = seq;
        let stamp = AuthorityStamp {
            scope_key: grant.scope_key.clone(),
            generation: generation.to_string(),
            owner: grant.client_run_id.clone(),
            root_id: grant.root_id.clone(),
            binding_epoch: grant.binding_epoch,
            authority_seq: seq,
            challenge_nonce: nonce.to_string(),
            remaining_lease_ms: u64::try_from(remaining_lease.as_millis()).unwrap_or(u64::MAX),
            authority_scope: grant.scope,
        };
        let _ = daemon_instance_id;
        BridgeFrame::Authority(AuthorityMessage::Renew { stamp })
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
    /// Attaching is also the moment this guardian stops believing any daemon installed
    /// its roots: the peer on the other end is a new generation with an empty ledger,
    /// and a `Renew` for a root that generation never installed is refused outright.
    pub fn attach_bridge(&mut self, bridge: std::os::unix::net::UnixStream) {
        self.root_authority.clear_installed();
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
    /// that later arrives at the daemon is refused by its tombstone, not by a race with
    /// this table. The daemon write can then fail without the local state disagreeing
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

    /// Runs one prepare/install exchange with the daemon.
    ///
    /// The order is the security property, so it lives in one place:
    ///
    /// 1. the daemon reserves the root and issues the challenge (it owns the clock);
    /// 2. this guardian answers that challenge with the capability it minted;
    /// 3. only the daemon's `Committed` frame proves the install landed.
    ///
    /// A guardian that reported the binding on its own send would be describing an
    /// intent, not a fact. Returns [`BridgeOutcome::NoBridge`] for a runtime with no
    /// guardian-started daemon, which is a normal embedded state rather than an error.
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
        let nonce = new_capability_nonce();
        let root_id = authorization.root_id.clone();
        let requested_seq = self
            .root_authority
            .granted
            .get(&root_id)
            .map_or(1, |grant| grant.last_authority_seq);
        let prepare = BridgeFrame::Prepare {
            nonce: nonce.clone(),
            root_id: root_id.clone(),
            client_run_id: authorization.client_run_id.clone(),
            scope_key: authorization.scope_key.clone(),
            generation: authorization.daemon_instance_id.clone(),
            requested_seq,
            intent: intent.clone(),
            scope,
        };
        let Some(answer) = self.round_trip_for_nonce(&prepare, &nonce)? else {
            return Ok(BridgeOutcome::TimedOut);
        };
        let authority_seq = match answer {
            BridgeFrame::Challenge {
                authority_seq,
                root_id: asked,
                nonce: asked_nonce,
            } if asked == root_id && asked_nonce == nonce => authority_seq,
            BridgeFrame::Denied {
                code,
                nonce: answered_nonce,
                ..
            } if answered_nonce == nonce => return Ok(BridgeOutcome::Denied { code }),
            // Any other frame is a peer that is not following the protocol. Saying so
            // is better than guessing which half of the exchange failed.
            other => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("the daemon answered a prepare with {other:?}"),
                ));
            }
        };

        // The lease this answer may claim is the one the guardian can still verify at
        // the moment it answers, not the one it had when the prepare was sent.
        let remaining = self
            .root_authority
            .granted
            .get(&root_id)
            .filter(|grant| grant.belongs_to(&authorization.client_run_id))
            .map(|_| LEASE_EXPIRY)
            .unwrap_or(Duration::ZERO);
        let stamp_binding_epoch = self
            .root_authority
            .granted
            .get(&root_id)
            .map_or(1, |grant| grant.binding_epoch);
        let stamp = AuthorityStamp {
            scope_key: authorization.scope_key.clone(),
            generation: authorization.daemon_instance_id.clone(),
            owner: authorization.client_run_id.clone(),
            root_id: root_id.clone(),
            binding_epoch: stamp_binding_epoch,
            authority_seq,
            challenge_nonce: nonce.clone(),
            remaining_lease_ms: u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
            authority_scope: scope,
        };
        // A root the daemon has never installed needs an `Install`; a later bind of the
        // same root needs a `Renew`, because an install for an already-installed root
        // would be a second classification of the same container.
        let message = if self.roots().is_installed(&root_id) {
            AuthorityMessage::Renew { stamp }
        } else {
            AuthorityMessage::Install {
                stamp,
                authorization: authorization.clone(),
            }
        };
        if let Some(grant) = self.root_authority.granted.get_mut(&root_id) {
            grant.last_authority_seq = authority_seq;
        }
        // Both messages are answered. A `Renew` changes admission rather than the
        // persisted identity, but the daemon still has to say whether it accepted: a
        // send the guardian treated as success would report a renewal the daemon may
        // have denied, and the unread denial would then answer whatever request came
        // next on the one shared stream.
        let sent = BridgeFrame::Authority(message);
        let Some(answer) = self.round_trip_for_nonce(&sent, &nonce)? else {
            return Ok(BridgeOutcome::TimedOut);
        };
        match answer {
            BridgeFrame::Committed {
                binding_epoch,
                root_id: told,
                nonce: answered_nonce,
            } if told == root_id && answered_nonce == nonce => {
                self.roots_mut().mark_installed(&root_id);
                let _ = operation_id;
                Ok(BridgeOutcome::Committed { binding_epoch })
            }
            BridgeFrame::Denied {
                code,
                nonce: answered_nonce,
                ..
            } if answered_nonce == nonce => Ok(BridgeOutcome::Denied { code }),
            BridgeFrame::Refused {
                reason,
                nonce: answered_nonce,
            } if answered_nonce == nonce => Ok(BridgeOutcome::Refused { reason }),
            // A commit for a different root, or an answer under a nonce this exchange
            // never used, is a peer that is not following the protocol. Saying so beats
            // guessing which half of the exchange failed.
            other => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("the daemon answered an authority frame with {other:?}"),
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
        BridgeFrame::Challenge { nonce, .. }
        | BridgeFrame::Committed { nonce, .. }
        | BridgeFrame::Denied { nonce, .. }
        | BridgeFrame::Refused { nonce, .. } => Some(nonce.as_str()),
        BridgeFrame::RecoveryAnswer(answer) => Some(answer.nonce.as_str()),
        BridgeFrame::Prepare { .. } | BridgeFrame::Authority(_) | BridgeFrame::Recovery(_) => None,
    }
}

/// Reads nothing, but names the wait so a wedged peer cannot hang a caller forever.
///
/// The guardian's control connection has a two-second read timeout; the bridge waits
/// under the same budget because a client waiting for an authorization is waiting on
/// both hops. A peer that says nothing therefore fails the request rather than pinning
/// the control loop that owns every other client's lease.
pub const PREPARE_BUDGET: Duration = Duration::from_secs(2);

/// The outcome of one prepare/install exchange over the private bridge.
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
    /// The guardian refused to vouch for this root.
    Refused {
        reason: yi_agent_lifecycle::foreground::AuthorityRefusal,
    },
    /// No answer arrived inside the budget. Distinct from a refusal: a request that
    /// timed out must not be reported as "the guardian said no".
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
            Self::Refused { reason } => std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("this guardian will not vouch for the root: {reason:?}"),
            ),
            Self::TimedOut => std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the daemon did not answer the authority prepare in time",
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
/// The daemon uses [`yi_agent_store::ipc::authority::CHALLENGE_TTL`]; the guardian must
/// answer well inside it or the daemon will (correctly) refuse a late answer.
pub const BRIDGE_ANSWER_BUDGET: Duration = Duration::from_secs(2);

/// A challenge the guardian has seen, for logging and for the ordering assertion.
#[derive(Clone, Debug)]
pub struct SeenChallenge {
    pub nonce: String,
    pub root_id: String,
    pub authority_seq: u64,
    pub seen_at: Instant,
}

impl SeenChallenge {
    pub fn new(nonce: &str, root_id: &str, authority_seq: u64) -> Self {
        Self {
            nonce: nonce.to_string(),
            root_id: root_id.to_string(),
            authority_seq,
            seen_at: Instant::now(),
        }
    }
}

/// Answers a frame, or explains why it cannot.
///
/// Kept as a free function so the socket loop stays a loop: the parsing and the policy
/// are testable without a socket, and the loop's only job is to move bytes.
pub fn answer(
    table: &mut RootAuthorityTable,
    frame: &BridgeFrame,
    generation: &str,
    daemon_instance_id: &str,
    remaining_lease: Duration,
) -> Option<BridgeFrame> {
    match frame {
        BridgeFrame::Challenge {
            nonce,
            root_id,
            authority_seq,
        } => Some(table.answer_challenge(
            nonce,
            root_id,
            *authority_seq,
            generation,
            remaining_lease,
            daemon_instance_id,
        )),
        // The daemon never asks the guardian to answer an authority frame; if it does,
        // the peer is confused and silence is the honest reply. The same goes for the
        // frames only the daemon may originate: answering one would be a guardian
        // inventing a commit.
        BridgeFrame::Authority(_)
        | BridgeFrame::Refused { .. }
        | BridgeFrame::Prepare { .. }
        | BridgeFrame::Committed { .. }
        | BridgeFrame::Denied { .. }
        // Recovery frames travel guardian -> daemon and are answered there; a daemon
        // asking the guardian to answer one is confused.
        | BridgeFrame::Recovery(_)
        | BridgeFrame::RecoveryAnswer(_) => None,
    }
}

/// Builds the revocation frame a release owes the daemon.
///
/// One `RevokeOwner` per client rather than one frame per root: the daemon withdraws
/// by owner, and a per-root message stream would leave a window where some roots of a
/// gone client were still admitted. The sequence is the highest of the per-root
/// withdrawals, so the frame also outranks anything the client had already queued.
///
/// `None` when there is nothing to revoke, which is not a failure: a client that never
/// held a root owes the daemon no message.
pub fn revocation_frame(
    client_run_id: &str,
    revoked: &[(String, u64)],
    generation: &str,
) -> Option<BridgeFrame> {
    let seq = revoked.iter().map(|(_, seq)| *seq).max()?;
    Some(BridgeFrame::Authority(AuthorityMessage::RevokeOwner {
        owner: client_run_id.to_string(),
        generation: generation.to_string(),
        authority_seq: seq,
    }))
}

/// Answers one challenge with a refusal rather than an installation.
pub fn refusal(nonce: &str, reason: AuthorityRefusal) -> BridgeFrame {
    BridgeFrame::Refused {
        nonce: nonce.to_string(),
        reason,
    }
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

    #[test]
    fn foreground_root_lifecycle_authorize_mints_a_capability_not_derivable_from_the_key() {
        let mut table = RootAuthorityTable::new();
        let granted = table
            .authorize(&AuthorizeRequest {
                intent: &intent("op-1", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-1",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: None,

                scope: RootAuthorityScope::Business,
            })
            .unwrap();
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
            .authorize(&AuthorizeRequest {
                intent: &intent("op-2", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-2",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: Some("run-1"),

                scope: RootAuthorityScope::Business,
            })
            .unwrap_err();
        assert!(error.contains("cannot take it over"), "{error}");
        assert!(table.grant("root-1").is_none());
    }

    #[test]
    fn foreground_root_lifecycle_the_same_owner_may_renew_its_own_root() {
        let mut table = RootAuthorityTable::new();
        table
            .authorize(&AuthorizeRequest {
                intent: &intent("op-1", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-1",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: None,

                scope: RootAuthorityScope::Business,
            })
            .unwrap();
        let regranted = table
            .authorize(&AuthorizeRequest {
                intent: &intent("op-1", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-1",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: Some("run-1"),

                scope: RootAuthorityScope::Business,
            })
            .unwrap();
        // A re-authorization of the same root bumps the binding epoch: any driver bound
        // under the old epoch must re-bind, which is what makes a resume safe.
        assert_eq!(regranted.binding_epoch, 2);
    }

    #[test]
    fn foreground_root_lifecycle_revocation_issues_a_sequence_above_the_last_answer() {
        let mut table = RootAuthorityTable::new();
        table
            .authorize(&AuthorizeRequest {
                intent: &intent("op-1", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-1",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: None,

                scope: RootAuthorityScope::Business,
            })
            .unwrap();
        let frame =
            table.answer_challenge("n1", "root-1", 4, "gen-1", Duration::from_secs(30), "d");
        match frame {
            BridgeFrame::Authority(AuthorityMessage::Renew { stamp }) => {
                assert_eq!(stamp.authority_seq, 4)
            }
            other => panic!("unexpected answer: {other:?}"),
        }
        let revoked = table.revoke_owner("run-1");
        assert_eq!(revoked, vec![("root-1".to_string(), 5)]);
        assert!(table.grant("root-1").is_none());
    }

    #[test]
    fn foreground_root_lifecycle_a_challenge_for_an_unknown_root_is_refused() {
        let mut table = RootAuthorityTable::new();
        let frame = answer(
            &mut table,
            &BridgeFrame::Challenge {
                nonce: "n1".into(),
                root_id: "root-9".into(),
                authority_seq: 1,
            },
            "gen-1",
            "daemon-1",
            Duration::from_secs(30),
        )
        .unwrap();
        assert_eq!(refusal("n1", AuthorityRefusal::NoOwner), frame);
    }

    #[test]
    fn foreground_root_lifecycle_an_answer_never_goes_below_the_asked_sequence() {
        let mut table = RootAuthorityTable::new();
        table
            .authorize(&AuthorizeRequest {
                intent: &intent("op-1", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-1",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: None,

                scope: RootAuthorityScope::Business,
            })
            .unwrap();
        // A challenge that names a higher sequence than this guardian has issued wins:
        // the daemon knows about withdrawals this side may have missed.
        let frame =
            table.answer_challenge("n1", "root-1", 42, "gen-1", Duration::from_secs(30), "d");
        match frame {
            BridgeFrame::Authority(AuthorityMessage::Renew { stamp }) => {
                assert_eq!(stamp.authority_seq, 42)
            }
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    #[test]
    fn foreground_root_lifecycle_reservations_are_keyed_by_operation() {
        let mut table = RootAuthorityTable::new();
        table
            .authorize(&AuthorizeRequest {
                intent: &intent("op-1", "thread:a", "/tmp/a"),

                root_id: "root-1",

                client_run_id: "run-1",

                scope_key: "scope",

                generation: "gen-1",

                existing_owner: None,

                scope: RootAuthorityScope::Business,
            })
            .unwrap();
        assert_eq!(table.reservation("op-1").as_deref(), Some("root-1"));
        assert_eq!(
            table.reservation_workspace("op-1"),
            Some(std::path::Path::new("/tmp/a"))
        );
        assert!(table.reservation("op-2").is_none());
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
        let request_intent = intent("op-grant", "thread:a", "/tmp/a");
        guardian
            .roots_mut()
            .authorize(&AuthorizeRequest {
                intent: &request_intent,
                root_id,
                client_run_id,
                scope_key: "scope-a",
                generation: "daemon-1",
                existing_owner: None,
                scope: RootAuthorityScope::Business,
            })
            .unwrap();
    }

    /// Reads one prepared frame and answers it the way the daemon does.
    fn expect_prepare(peer: &mut std::os::unix::net::UnixStream) {
        let raw = yi_agent_lifecycle::codec::read_frame(&mut *peer).expect("prepare frame");
        let frame: BridgeFrame = yi_agent_lifecycle::codec::decode(&raw).expect("prepare decodes");
        match frame {
            BridgeFrame::Prepare {
                nonce,
                root_id,
                requested_seq,
                ..
            } => {
                assert_ne!(
                    nonce, "stale-nonce-1",
                    "the stale challenge was mistaken for this exchange"
                );
                yi_agent_lifecycle::codec::write_frame(
                    &mut *peer,
                    &BridgeFrame::Challenge {
                        nonce,
                        root_id,
                        authority_seq: requested_seq,
                    },
                )
                .expect("challenge written");
            }
            other => panic!("expected a prepare, got {other:?}"),
        }
    }

    /// Reads the authority frame answering the challenge just sent.
    fn expect_authority(peer: &mut std::os::unix::net::UnixStream) -> AuthorityMessage {
        let raw = yi_agent_lifecycle::codec::read_frame(&mut *peer).expect("authority frame");
        let frame: BridgeFrame =
            yi_agent_lifecycle::codec::decode(&raw).expect("authority decodes");
        match frame {
            BridgeFrame::Authority(message) => message,
            other => panic!("expected an authority frame, got {other:?}"),
        }
    }

    fn expect_install(message: AuthorityMessage) -> AuthorityStamp {
        match message {
            AuthorityMessage::Install { stamp, .. } => stamp,
            other => panic!("expected an install, got {other:?}"),
        }
    }

    fn expect_renew(message: AuthorityMessage) -> AuthorityStamp {
        match message {
            AuthorityMessage::Renew { stamp } => stamp,
            other => panic!("expected a renew, got {other:?}"),
        }
    }

    /// The daemon's stale `Challenge` from a prepare that already timed out must not
    /// be handed to the next exchange.
    ///
    /// A prepare that times out leaves its answer queued on the one shared stream.
    /// Reading "the next frame" would then treat a challenge nobody is waiting for as
    /// the answer to a different request, and the exchange would fail on a peer that
    /// is behaving perfectly.
    #[test]
    fn exchange_skips_stale_challenge_frame_from_previous_timed_out_prepare() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-1");
        let (guardian_end, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        // Left over from a prepare whose answer arrived too late for its own caller.
        yi_agent_lifecycle::codec::write_frame(
            &mut peer,
            &BridgeFrame::Challenge {
                nonce: "stale-nonce-1".to_string(),
                root_id: "old-root".to_string(),
                authority_seq: 1,
            },
        )
        .unwrap();

        let peer_thread = std::thread::spawn(move || {
            expect_prepare(&mut peer);
            let stamp = expect_install(expect_authority(&mut peer));
            yi_agent_lifecycle::codec::write_frame(
                &mut peer,
                &BridgeFrame::Committed {
                    nonce: stamp.challenge_nonce.clone(),
                    root_id: stamp.root_id.clone(),
                    binding_epoch: 1,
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
            .expect("the exchange succeeded");
        assert_eq!(outcome, BridgeOutcome::Committed { binding_epoch: 1 });
        peer_thread.join().unwrap();
    }

    /// A `Renew` is answered by the daemon, so the guardian has to read that answer.
    ///
    /// Leaving it unread keeps it on the stream for the *next* request, which is how
    /// one denied renewal turns into a later exchange that reads somebody else's
    /// answer.
    #[test]
    fn exchange_reads_renew_reply_and_does_not_leave_denied_frame_on_stream() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-2");
        let (guardian_end, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let peer_thread = std::thread::spawn(move || {
            // First exchange: a renewal of an installed root, which the daemon denies.
            expect_prepare(&mut peer);
            let stamp = expect_renew(expect_authority(&mut peer));
            yi_agent_lifecycle::codec::write_frame(
                &mut peer,
                &BridgeFrame::Denied {
                    nonce: stamp.challenge_nonce.clone(),
                    root_id: stamp.root_id.clone(),
                    code: yi_agent_lifecycle::foreground::ForegroundErrorCode::StaleAttempt,
                },
            )
            .expect("denied written");

            // Second exchange: a new root, installed from scratch.
            expect_prepare(&mut peer);
            let stamp = expect_install(expect_authority(&mut peer));
            yi_agent_lifecycle::codec::write_frame(
                &mut peer,
                &BridgeFrame::Committed {
                    nonce: stamp.challenge_nonce.clone(),
                    root_id: stamp.root_id.clone(),
                    binding_epoch: 2,
                },
            )
            .expect("committed written");
        });

        guardian.attach_bridge(guardian_end);
        grant_root(&mut guardian, "root-renew", "run-1");
        guardian.roots_mut().mark_installed("root-renew");
        let renewing = authorization_for("root-renew", "run-1");

        let outcome = guardian
            .exchange(
                &renewing,
                &intent("op-renew", "thread:a", "/tmp/a"),
                RootAuthorityScope::Business,
                "op-renew",
            )
            .expect("the renewal exchange succeeded");
        assert_eq!(
            outcome,
            BridgeOutcome::Denied {
                code: yi_agent_lifecycle::foreground::ForegroundErrorCode::StaleAttempt
            }
        );

        // The denied frame was consumed by the renewal, so this exchange starts from a
        // clean stream rather than reading somebody else's answer.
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
        assert_eq!(outcome, BridgeOutcome::Committed { binding_epoch: 2 });
        peer_thread.join().unwrap();
    }

    /// A new bridge is a new daemon generation, and a reset daemon knows no roots.
    ///
    /// Keeping `installed` across either event would make the guardian send a `Renew`
    /// for a root the daemon never installed, which the daemon refuses with
    /// `RecoveryAuthorityMissing` -- after the host was already handed a capability.
    #[test]
    fn attach_bridge_and_daemon_reset_clear_installed_roots() {
        let directory = tempfile::tempdir().unwrap();
        let mut guardian = guardian_for_test(directory.path(), "guardian-3");
        let (guardian_end, peer) = std::os::unix::net::UnixStream::pair().unwrap();

        grant_root(&mut guardian, "root-a", "run-1");
        guardian.roots_mut().mark_installed("root-a");
        assert!(guardian.roots().is_installed("root-a"));

        guardian.attach_bridge(guardian_end);
        assert!(
            !guardian.roots().is_installed("root-a"),
            "a freshly attached bridge still believed the new daemon had installed a root"
        );
        // The grant itself survives: what the guardian vouched for is separate from
        // what a particular daemon generation has accepted.
        assert!(guardian.roots().grant("root-a").is_some());

        guardian.roots_mut().mark_installed("root-a");
        guardian.roots_mut().clear_for_daemon_reset();
        assert!(
            guardian.roots().grant("root-a").is_none(),
            "a reset daemon left the guardian vouching for a root it never installed"
        );
        assert!(!guardian.roots().is_installed("root-a"));
        drop(peer);
    }

    #[test]
    fn foreground_root_lifecycle_the_bridge_never_answers_authority_echoes() {
        let mut table = RootAuthorityTable::new();
        let echoed = BridgeFrame::Authority(AuthorityMessage::Renew {
            stamp: AuthorityStamp {
                scope_key: "scope".into(),
                generation: "gen-1".into(),
                owner: "run-1".into(),
                root_id: "root-1".into(),
                binding_epoch: 1,
                authority_seq: 1,
                challenge_nonce: "n1".into(),
                remaining_lease_ms: 1000,
                authority_scope: RootAuthorityScope::Business,
            },
        });
        assert!(
            answer(
                &mut table,
                &echoed,
                "gen-1",
                "daemon-1",
                Duration::from_secs(30)
            )
            .is_none()
        );
    }
}
