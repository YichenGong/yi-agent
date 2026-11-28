//! Per-turn session delegation for every host that drives a conversation.
//!
//! The app-server used to treat delegation as a once-per-process activation: it
//! attached a root, got a capability, and handed that same capability to every
//! turn's tools. Two consequences were both wrong:
//!
//! * A tool from a finished turn kept a capability that could still write, so a
//!   slow call could spawn after its own turn ended.
//! * "The conversation may delegate" was decided once, so a conversation whose
//!   first activation failed stayed broken until the app restarted.
//!
//! The app-server was one such host; the TUI and `run` are the others, and they
//! need exactly the same ordering. So the machinery lives here, in the subagent
//! crate both of them already depend on, and each host keeps only its own wire.
//!
//! This module makes delegation a **per-turn** fact. Each turn prepares the
//! container binding, opens a turn, installs the turn's own tool set through
//! [`yi_agent_core::Agent::set_tools_for_next_run`], and closes the turn on every
//! exit path. The binding is reused across turns; only the turn and the secrets
//! change.
//!
//! Failure is reported, never silently swallowed: a turn whose delegation could
//! not be prepared still runs (the conversation must stay usable), but the caller
//! is handed the failure so "I could not spawn" is a visible state rather than a
//! mystery.

use std::path::Path;
use std::sync::Arc;

use crate::session_delegation::{SessionClientError, SessionHost, SessionTurnClient};
use crate::session_identity::SessionIdentityStore;
use crate::thread_root::ForegroundAuthority;
use crate::thread_root::ThreadRoot;
use yi_agent_lifecycle::foreground::{
    EvidenceSource, ExecutionIdentity, ForegroundFence, RootRef, SecretCapability, StopEvidence,
};
use yi_agent_lifecycle::session_delegation::{
    SessionFailure, SessionIdentity, SessionTurn, session_resume_digest,
};

/// Why a turn could not be prepared for delegation.
///
/// Only the first variant says something about the conversation; the second says
/// this build/daemon pair cannot offer the contract at all. Keeping them apart
/// matters because the first is worth retrying next turn and the second is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegationFailure {
    /// The daemon refused, or the identity did not check out.
    Refused(SessionFailure),
    /// No usable runtime, or the two sides disagree about the protocol.
    Unavailable(String),
}

impl DelegationFailure {
    /// The failure's stable code, for a host that reports it on its own wire.
    ///
    /// Serialized rather than formatted: the daemon already names codes in
    /// `snake_case`, so a client can branch on one without a second mapping.
    pub fn code(&self) -> String {
        match self {
            Self::Refused(failure) => serde_json::to_value(failure.code)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_else(|| "protocol_mismatch".to_string()),
            Self::Unavailable(_) => "unavailable".to_string(),
        }
    }

    /// The human half of the failure.
    pub fn reason(&self) -> &str {
        match self {
            Self::Refused(failure) => &failure.reason,
            Self::Unavailable(reason) => reason,
        }
    }

    /// Wraps a daemon decision, for a host that never saw the raw client error.
    pub fn from_rejected(failure: SessionFailure) -> Self {
        Self::Refused(failure)
    }

    /// Converts a client error: a rejection is a decision, anything else is a gap
    /// in this build or the connection.
    pub fn from_client(error: SessionClientError) -> Self {
        match error {
            SessionClientError::Rejected(failure) => Self::Refused(failure),
            // All the non-decision kinds mean "no usable runtime right now" to a
            // host that only reports why it could not prepare. A deadline is
            // included: nothing was decided, and the recovery logic above is the
            // layer that acts on the difference.
            SessionClientError::Transport(message)
            | SessionClientError::Timeout(message)
            | SessionClientError::Connect(message) => Self::Unavailable(message),
            SessionClientError::Protocol(message) => Self::Unavailable(message),
        }
    }
}

/// What a turn's delegation preparation produced.
///
/// `Ready` carries the turn client the tool set must hold. The other two carry a
/// failure *and* no capability: a turn that could not be prepared must not be
/// given a tool set that looks authorised.
pub enum PreparedTurn {
    /// The turn is open and its execution is registered, so the daemon will hold
    /// this turn's write authority until it is told the execution stopped.
    Ready {
        turn: Arc<SessionTurnClient>,
        execution: ExecutionIdentity,
    },
    NotReady(DelegationFailure),
}

impl PreparedTurn {
    /// Only the tests read the failure through this accessor; the driver matches
    /// on the variant, so an unused-in-production method would be dead code.
    #[cfg(test)]
    pub fn failure(&self) -> Option<&DelegationFailure> {
        match self {
            Self::Ready { .. } => None,
            Self::NotReady(failure) => Some(failure),
        }
    }
}

impl std::fmt::Debug for PreparedTurn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready { .. } => formatter.write_str("PreparedTurn::Ready"),
            Self::NotReady(failure) => formatter
                .debug_tuple("PreparedTurn::NotReady")
                .field(failure)
                .finish(),
        }
    }
}

/// The five tool names a turn's delegation replaces.
///
/// Named once, because every host has to strip them: a registry assembled before
/// the first turn (or before the runtime attached) still holds the legacy
/// instances, and leaving them in place is exactly how a settled history kept
/// answering `spawn_agent` after delegation should have stopped.
pub const DELEGATION_TOOL_NAMES: [&str; 5] = [
    "spawn_agent",
    "send_message",
    "wait_agent",
    "inspect_agent",
    "cancel_agent",
];

/// 摘掉五个委派工具，并把这次 `prepared` 已经确定的失败原样交出。
///
/// 会话没有委派驱动时用它（`--naked`、用户显式禁用委派）：没有驱动就没有 slot，
/// 不能凭空造一个，但装配期注册的旧实例仍必须摘掉——它们不带回合，调用只会在
/// daemon 那边被 `SessionIdentityRequired` 拒掉。失败照旧上报，`ready: false` 才是
/// 诚实的状态。
///
/// 调用方只有两个：app-server（`turn_driver.rs`）与 TUI（`main.rs`）。headless
/// 的 `run` 没有这条路径：整段装配被 `if let Some(runtime) = headless_runtime_ref`
/// 门住，没有运行时，装配期也不会注册委派工具，因此无物可摘。
pub fn strip_turn_tools(
    registry: &mut yi_agent_core::ToolRegistry,
    prepared: &PreparedTurn,
) -> Option<DelegationFailure> {
    for name in DELEGATION_TOOL_NAMES {
        registry.remove(name);
    }
    match prepared {
        PreparedTurn::Ready { .. } => None,
        PreparedTurn::NotReady(failure) => Some(failure.clone()),
    }
}

/// Installs this turn's delegation tools, replacing whatever was there.
///
/// 摘掉旧实例是必须的：clone 来的实例绑的是上一回合的 slot。但**摘完一定重新装**，
/// 无论 `prepared` 成不成功——工具的“在不在”不表达“能不能派”，后者由 daemon 在
/// 每次写入时判定。失败只作为返回值上报。
pub fn install_turn_tools(
    registry: &mut yi_agent_core::ToolRegistry,
    slot: std::sync::Arc<crate::turn_slot::TurnSlot>,
    prepared: PreparedTurn,
    controller: yi_agent_tools::SandboxController,
    thread_id: Option<String>,
    caller: crate::CallerContext,
) -> Option<DelegationFailure> {
    // 先按引用分离“有没有失败”，再把 prepared 交给 slot——不能 match 后再 move，
    // 那样 `prepared` 已经被移动进 match 的臂里。
    let failure = strip_turn_tools(registry, &prepared);
    slot.seed(prepared);
    crate::register_session_turn_tools(registry, slot, controller, thread_id, caller);
    failure
}

/// The delegation driver for one conversation.
///
/// Holds the host (which owns the binding secret) for as long as the thread lives.
/// The host is what makes a restart recoverable: the resume secret is on disk, so
/// a new process can prove it is the same conversation instead of creating a
/// second container.
pub struct ThreadDelegation {
    root: Arc<ThreadRoot>,
    identities: SessionIdentityStore,
    /// `None` until the first turn that had a usable runtime prepared it.
    host: Option<SessionHost>,
    /// The resume secret for this conversation, loaded once.
    secret: Option<SecretCapability>,
    /// Set when a turn closed locally but the daemon never confirmed it. Until it
    /// is cleared, a new turn must not open: two open turns for one conversation
    /// would let the older one's tools keep writing.
    ///
    /// Kept as the whole [`SessionTurn`], not just its id: `EndSessionTurn` takes
    /// that structure, so re-sending the same close on confirmation needs the turn
    /// exactly as it was opened. An id alone would demand a `turn_by_id` lookup
    /// that does not exist.
    unconfirmed_turn: Option<SessionTurn>,
    /// 本回合要退役、但没能报成功的执行。
    ///
    /// 存在即意味着 daemon 那边这一行还是 unsettled。它**不会**锁死会话：下一任
    /// driver 接管时会在提交新 epoch 的同一事务里清掉这些行（见
    /// `commit_session_binding`），所以补报是尽力而为，而不是自愈的唯一途径。
    /// 仍要在**本代之内**补报，是因为干净收尾比留给接管者清理更准确——补报点见
    /// `confirm_previous_close`。
    unrecorded_stop: Option<UnrecordedStop>,
    /// Set when the guardian refused this host on the most recent ask.
    ///
    /// Kept so the *current* turn reports `AuthorityDenied` instead of silently
    /// degrading to the embedded resume secret. Cleared by an accepted authority
    /// on a later turn; unlike the authority itself it is never sticky.
    refused: Option<String>,
    /// The foreground authority for this conversation, as last resolved.
    ///
    /// `None` means "not asked yet". Once an *accepted* answer (`Managed` or
    /// `Embedded`) is recorded it is never re-asked, which matches the guardian's
    /// contract (a bind, not a turn). A `Refused` answer is provisional: the next
    /// turn asks again, so a startup lease race heals instead of disabling the
    /// conversation until restart (see [`Self::needs_authority_resolution`]).
    authority: Option<ForegroundAuthority>,
    /// The run id a managed authorization was minted for.
    ///
    /// `authorization.client_run_id` has to equal `PrepareSession.host_run_id`, so a
    /// managed host must be built with *this* id, not a random one.
    managed_run_id: Option<String>,
}

/// 一次没能上报成功的停止，连同重发所需的全部事实。
///
/// 存的是"当时观测到的事实"，不是"当时的错误"：重发走的是同一条控制流请求，
/// 要的是 `StopEvidence` 的入参，而不是上一次的失败原因。
struct UnrecordedStop {
    execution: ExecutionIdentity,
    joined: bool,
    tools_stopped: bool,
}

impl ThreadDelegation {
    /// Builds the driver for one conversation.
    ///
    /// The identity directory is supplied by the host rather than derived here:
    /// the same conversation must find the same secret after a restart, and only
    /// the thread store knows where this workspace keeps it.
    pub fn new(root: Arc<ThreadRoot>, identities: SessionIdentityStore) -> Self {
        Self {
            root,
            identities,
            host: None,
            secret: None,
            unconfirmed_turn: None,
            unrecorded_stop: None,
            refused: None,
            authority: None,
            managed_run_id: None,
        }
    }

    /// Builds the driver from the thread id and the store's identity directory.
    ///
    /// Failing to load a *damaged* credential is reported as `Unavailable`: it is
    /// not a decision about this conversation, and silently minting a replacement
    /// would let a corrupted file claim a container it does not own.
    pub fn for_thread(root: Arc<ThreadRoot>, identity_directory: &Path) -> Self {
        let identities = SessionIdentityStore::new(identity_directory.to_path_buf());
        Self::new(root, identities)
    }

    /// Records the authority this host resolved, asking nothing itself.
    ///
    /// Asking is the caller's job because only the caller holds the guardian
    /// connection. Recording is idempotent **once an answer is accepted**: the
    /// first `Managed` or `Embedded` answer stands for the life of the driver, so
    /// a later turn cannot talk an already-authorized conversation out of its
    /// authority. A `Refused` answer is a *provisional* answer, not a decision
    /// about the host: it is recorded (so this turn reports `AuthorityDenied`
    /// rather than silently degrading to the resume secret) but the next turn may
    /// ask again and overwrite it. That is what lets a desktop-shell startup race
    /// heal instead of costing the conversation delegation until restart.
    pub fn set_authority(&mut self, authority: ForegroundAuthority) {
        if !self.needs_authority_resolution() {
            return;
        }
        match &authority {
            ForegroundAuthority::Managed(authorization) => {
                self.managed_run_id = Some(authorization.client_run_id.clone());
                self.refused = None;
            }
            ForegroundAuthority::Refused(reason) => {
                self.refused = Some(reason.clone());
            }
            ForegroundAuthority::Embedded => {
                self.refused = None;
            }
        }
        self.authority = Some(authority);
    }

    /// Whether the caller should (re-)ask the authority source before preparing a turn.
    ///
    /// `true` before any authority is recorded, and `true` when the previous attempt
    /// was refused (e.g. a startup lease race). Once an accepted authority (`Managed`
    /// or `Embedded`) is recorded this returns `false` for the life of the driver.
    pub fn needs_authority_resolution(&self) -> bool {
        matches!(self.authority, None | Some(ForegroundAuthority::Refused(_)))
    }

    /// The conversation this driver serves.
    ///
    /// Exposed so a host can ask its guardian about *this* root without keeping a
    /// second copy of the handle -- two copies could drift into asking about the
    /// wrong conversation, which is the one thing the identity check forbids.
    pub fn root(&self) -> Arc<ThreadRoot> {
        Arc::clone(&self.root)
    }

    /// The authority recorded so far, if the caller has asked.
    pub fn authority(&self) -> Option<&ForegroundAuthority> {
        self.authority.as_ref()
    }

    /// Prepares this turn and returns the client its tools must hold.
    ///
    /// Order matters and is the same on every path: prepare the binding, open the
    /// turn, and only then hand back a client. A caller that gets `Ready` can spawn;
    /// a caller that gets `NotReady` runs the conversation without delegation and
    /// reports why.
    ///
    /// No recorded authority means an embedded deployment: the host's own resume
    /// secret is the identity, which is what a TUI or a daemon worker has.
    pub fn prepare_turn(&mut self, turn_id: &str) -> PreparedTurn {
        if let Some(unclosed) = self.unconfirmed_turn.as_ref() {
            // Never open a second turn while the previous one is unaccounted for:
            // its tools may still be mid-call, and the daemon would replace it
            // underneath them. This is a *retryable* gate, not a permanent one:
            // `confirm_previous_close` clears it. A guardian refusal below is also
            // retryable, but only across turns: it is cleared by re-resolving the
            // authority, never by confirming a close.
            return PreparedTurn::NotReady(DelegationFailure::Unavailable(format!(
                "turn {} was never confirmed closed",
                unclosed.turn_id
            )));
        }
        // A guardian that refused is not a missing feature: delegation is refused and
        // the conversation keeps running. Falling back to the resume secret here
        // would answer "no" with "yes". The refusal only governs *this* turn --
        // `needs_authority_resolution` lets the next turn ask again.
        if let Some(reason) = self.refused.as_deref() {
            return PreparedTurn::NotReady(DelegationFailure::Refused(SessionFailure::new(
                yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied,
                format!("the runtime refused this host's delegation authority: {reason}"),
            )));
        }
        let secret = match self.identity() {
            Ok(secret) => secret,
            Err(failure) => return PreparedTurn::NotReady(failure),
        };
        // The digest is sent on every attach, not only the first: the daemon records
        // it **create-only** (`WHERE resume_digest IS NULL`), so re-sending is a
        // no-op on an existing container and is what lets a container created by an
        // earlier build -- or by a run that lost the reply -- still learn the
        // credential this conversation now holds. Sending `None` instead would leave
        // a brand-new container with no digest, and the very next `prepare` would be
        // refused with `SessionIdentityRequired`.
        // The attach names the identity the daemon will record. A managed host
        // presents the guardian's authorization; an embedded one presents its own
        // secret. The *digest* is only ever the embedded resume secret: a managed
        // container is authorized by the ledger, not by a stored hash.
        let identity = match self.authority.as_ref() {
            Some(ForegroundAuthority::Managed(authorization)) => {
                SessionIdentity::Managed(authorization.clone())
            }
            _ => SessionIdentity::Embedded(secret.clone()),
        };
        let creation_digest = match &identity {
            SessionIdentity::Managed(_) => None,
            _ => Some(session_resume_digest(&secret)),
        };
        // A host that lost its daemon must be able to prepare the *next* turn: the
        // four steps below are attempted once, and only when the failure provably
        // happened before any request was delivered (the daemon was down, so
        // nothing was written) is the runtime repaired and the same four steps
        // tried exactly once more. An ambiguous failure is never retried here --
        // `prepare`/`begin` mint authority, and a lost reply may already have
        // installed it.
        match self.establish(&identity, &secret, creation_digest.clone(), turn_id) {
            Ok(ready) => ready,
            Err(error) if error.never_reached_a_daemon() => {
                // The cached container address belongs to the daemon that died, and
                // the repair is what advances the generation: dropping the address
                // here is what stops the retry from short-circuiting onto a socket
                // that is gone.
                self.root.forget_session_container();
                if let Err(repair) = self.root.binding().repair() {
                    tracing::debug!(%repair, "could not repair the runtime for a session prepare");
                    return PreparedTurn::NotReady(DelegationFailure::from_client(error));
                }
                match self.establish(&identity, &secret, creation_digest.clone(), turn_id) {
                    Ok(ready) => ready,
                    Err(error) => PreparedTurn::NotReady(DelegationFailure::from_client(error)),
                }
            }
            Err(error) => PreparedTurn::NotReady(DelegationFailure::from_client(error)),
        }
    }

    /// Re-establishes this conversation's binding and opens a fresh turn after
    /// the daemon rejected a request with `StaleGeneration`.
    ///
    /// Drops cached container address, old host binding, and any unconfirmed
    /// close/stop from the defunct daemon generation. For managed sessions,
    /// revokes the stale cached authorization and re-brokers against the live
    /// daemon generation without ever degrading to an embedded resume secret.
    ///
    /// Why each field is dropped rather than reused:
    /// * the container address names the generation that just went away;
    /// * the cached `SessionHost` holds a binding that daemon no longer knows, and
    ///   re-sending it would be refused forever;
    /// * `unconfirmed_turn` / `unrecorded_stop` are debts to a process that no
    ///   longer exists -- its replacement clears unsettled rows on takeover, so
    ///   keeping them here would only block this rebuild.
    pub fn refresh_turn_for_stale_generation(&mut self, turn_id: &str) -> PreparedTurn {
        self.root.forget_session_container();
        self.host = None;
        self.unconfirmed_turn = None;
        self.unrecorded_stop = None;

        if matches!(self.authority, Some(ForegroundAuthority::Managed(_))) {
            match self.root.refresh_managed_root_authorization() {
                Ok(Some(authorization)) => {
                    self.managed_run_id = Some(authorization.client_run_id.clone());
                    self.refused = None;
                    self.authority = Some(ForegroundAuthority::Managed(authorization));
                }
                Ok(None) => {
                    // A managed driver with no managed context cannot be
                    // re-authorized. Falling through to `prepare_turn` would use
                    // `SessionIdentity::Embedded` and hand a managed conversation
                    // the resume secret instead of a brokered capability.
                    return PreparedTurn::NotReady(DelegationFailure::Refused(
                        SessionFailure::new(
                            yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied,
                            "managed session root has no managed context to refresh authority"
                                .to_string(),
                        ),
                    ));
                }
                Err(reason) => {
                    return PreparedTurn::NotReady(DelegationFailure::Refused(
                        SessionFailure::new(
                            yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied,
                            format!(
                                "failed to refresh managed delegation authority after daemon restart: {reason}"
                            ),
                        ),
                    ));
                }
            }
        }

        self.prepare_turn(turn_id)
    }

    /// Attaches, prepares, opens and registers one turn; no retrying here.
    fn establish(
        &mut self,
        identity: &SessionIdentity,
        secret: &SecretCapability,
        creation_digest: Option<String>,
        turn_id: &str,
    ) -> Result<PreparedTurn, SessionClientError> {
        // Every establish is one binding-commit *attempt*, and the daemon keys
        // committed attempts on this id: reusing one id for a different commit is
        // refused as `OwnerConflict` ("already committed with a different request").
        // The turn id cannot serve as that id, because a turn may now establish more
        // than once -- a mid-turn daemon replacement rebuilds the same turn -- and
        // the second attempt would collide with the first. A fresh id per attempt is
        // what keeps the id honouring its one real job, de-duplicating *retries of
        // the same* commit after a lost reply; concurrency safety does not depend on
        // it, because the daemon decides a takeover race on the binding epoch inside
        // its own CAS transaction.
        let operation_id = format!("{turn_id}:{}", uuid::Uuid::new_v4());
        let attached =
            self.root
                .attach_session_container(identity, &operation_id, creation_digest)?;
        // A host is reused across turns: a new `SessionHost` per turn would look like
        // a driver replacement every time and demand a stop proof that has nothing to
        // prove. It is rebuilt when the daemon generation moved -- a restarted daemon
        // has no binding for the old host, and the stale binding would otherwise be
        // re-sent forever as "the current one".
        let host_needs_rebuild = match self.host.as_ref() {
            None => true,
            Some(host) => host.attached().generation != attached.generation,
        };
        if host_needs_rebuild {
            // A managed binding is verified against the authorization's own
            // `client_run_id`, so the host must carry exactly that id. Reusing a
            // random one would be refused as "another root or host".
            let (host_identity, run_id) = match (identity, self.managed_run_id.clone()) {
                (SessionIdentity::Managed(authorization), Some(run_id)) => {
                    (SessionIdentity::Managed(authorization.clone()), run_id)
                }
                _ => (
                    SessionIdentity::Embedded(secret.clone()),
                    format!("host-{}", uuid::Uuid::new_v4()),
                ),
            };
            self.host = Some(SessionHost::new_for_run(
                Arc::clone(&self.root),
                host_identity,
                None,
                attached,
                run_id,
            ));
        }
        let host = self.host.as_mut().expect("a host was just built");
        // A stale binding after a restart is exactly what `prepare` fixes, so a
        // failure here is reported but the host is kept: the next turn retries
        // against the same root rather than rebuilding from scratch.
        // The prepare's own operation id is per-attempt for the same reason as the
        // attach above: the daemon de-duplicates a replayed commit by
        // `(root, operation_id)`, so a turn that legitimately establishes twice must
        // not present the same id twice.
        host.prepare(&format!("{turn_id}:{}", uuid::Uuid::new_v4()))?;
        let turn = host.begin_turn(turn_id)?;
        // Register *before* the tools exist. The durable `starting` row is what
        // keeps the next driver honest if this process dies mid-turn: without it a
        // successor would see "nothing was running" and take over while this turn's
        // tools might still be writing. Failing here therefore aborts the turn's
        // delegation rather than proceeding unregistered.
        match host.register_execution(turn_id) {
            Ok(execution) => Ok(PreparedTurn::Ready {
                turn: Arc::new(turn),
                execution,
            }),
            Err(error) => {
                // 回合已经开了，却无法登记：就地关掉，别让一个“什么都没登记”的
                // 回合留成写入窗口。
                turn.close_locally();
                match host.finish_turn(&turn) {
                    Ok(()) => {}
                    Err(close_error) => {
                        // 关闭也没确认（I4）：别把这颗失败丢掉。`SessionHost::unclosed`
                        // 现在是一道永久闸门——`begin_turn` 见到它就拒——而 daemon 层的
                        // `confirm_previous_close` 够不着它（driver 层的
                        // `unconfirmed_turn` 这时还是 `None`）。丢掉这里，本进程往后
                        // 每一个回合都会被这道闸门挡住，正是 Task 4 要清掉的那一类
                        // “一条丢掉的回执毒死整个进程”。
                        //
                        // 记在 driver 层，`confirm_previous_close` 就能按同样的
                        // `EndSessionTurn` 幂等语义重试一次。返回的仍是调用方要看的
                        // 那个登记失败，关闭本身的不确定另走日志，不改变错误种类。
                        self.unconfirmed_turn = Some(turn.context().clone());
                        tracing::warn!(
                            thread_id = %self.root.thread_id(),
                            turn_id = %turn.context().turn_id,
                            error = %close_error,
                            "the daemon did not confirm the close of an unregistered turn"
                        );
                    }
                }
                Err(error)
            }
        }
    }

    /// Reports what this driver actually observed about its execution's stop.
    ///
    /// Both facts are observations and neither is assumed: `joined` says the run's
    /// real root task was awaited to completion, and `tools_stopped` (from the
    /// caller's process manager) says every process group the turn left behind is
    /// gone. This module cannot see tool processes, so it must not guess them.
    ///
    /// Passing a `false` is legitimate and useful: the daemon refuses the record
    /// and the execution stays unsettled, which keeps the row honest about what was
    /// observed. It is not a lockout -- a later driver takes over silently and
    /// clears the unsettled rows -- so a refusal here costs accuracy, not the
    /// conversation.
    pub fn record_stopped(
        &mut self,
        execution: &ExecutionIdentity,
        joined: bool,
        tools_stopped: bool,
    ) -> Result<(), SessionClientError> {
        let result = self.try_record_stopped(execution, joined, tools_stopped);
        if result.is_ok() {
            self.unrecorded_stop = None;
        } else {
            // 失败即记账，包括"根本没有 host"这一路早退：没有 host 同样意味着
            // 这一行没有任何进程能替它作证，下一任 driver 会因此被拒。
            self.unrecorded_stop = Some(UnrecordedStop {
                execution: execution.clone(),
                joined,
                tools_stopped,
            });
        }
        result
    }

    /// Whether a stop this driver observed never made it to the daemon.
    pub fn has_unrecorded_stop(&self) -> bool {
        self.unrecorded_stop.is_some()
    }

    /// 用**新观测**补报一次未上报的停止。
    ///
    /// 收参数而不是复用存下来的快照：`tools_stopped` 是观测，会随时间变真。
    /// 收尾时进程组还没死、下一回合前死了——这一类只有重新观测才 settle 得掉。
    /// 重发的是 `Stopped`（`record_session_host_stop` 的条件更新，对已停止的行
    /// 无副作用），不会铸新权威。
    ///
    /// 没有待补报的停止时是 no-op 的 `Ok`：调用方（`confirm_previous_close`）
    /// 每个回合都调它，不该为此先查一次。
    pub fn retry_unrecorded_stop(
        &mut self,
        joined: bool,
        tools_stopped: bool,
    ) -> Result<(), SessionClientError> {
        let Some(pending) = self.unrecorded_stop.as_ref() else {
            return Ok(());
        };
        let execution = pending.execution.clone();
        // 走 `record_stopped`，让"失败要留住、成功要清空"只有一份实现。
        self.record_stopped(&execution, joined, tools_stopped)
    }

    /// 上报一次停止；不记账，记账由 [`Self::record_stopped`] 负责。
    fn try_record_stopped(
        &self,
        execution: &ExecutionIdentity,
        joined: bool,
        tools_stopped: bool,
    ) -> Result<(), SessionClientError> {
        let Some(host) = self.host.as_ref() else {
            return Err(SessionClientError::Transport(
                "no session host is prepared, so no execution can be retired".to_string(),
            ));
        };
        let Some(fence) = host.binding_fence() else {
            return Err(SessionClientError::Protocol(
                "the session host holds no binding, so no execution can be retired".to_string(),
            ));
        };
        host.record_stopped(StopEvidence {
            evidence_id: format!("host:{}:{}", execution.execution_id, fence.driver_epoch),
            fence: ForegroundFence {
                root: RootRef {
                    session_id: fence.root.session_id.clone(),
                    root_id: fence.root.root_id.clone(),
                    attempt_id: execution.attempt_id.clone(),
                },
                generation: fence.generation.clone(),
                binding_epoch: fence.binding_epoch,
                driver_epoch: fence.driver_epoch,
            },
            execution: execution.clone(),
            attempt_id: execution.attempt_id.clone(),
            source: EvidenceSource::Host,
            joined,
            tools_stopped,
            process_identity: None,
        })
    }

    /// Closes the turn, recording an unconfirmed close so the next turn refuses.
    pub fn finish_turn(&mut self, turn: &SessionTurnClient) {
        let Some(host) = self.host.as_mut() else {
            return;
        };
        // Local close first, always, so this turn's tools stop even if the daemon
        // never answers.
        turn.close_locally();
        match host.finish_turn(turn) {
            Ok(()) => self.unconfirmed_turn = None,
            Err(error) => {
                self.unconfirmed_turn = Some(turn.context().clone());
                tracing::warn!(
                    thread_id = %self.root.thread_id(),
                    turn_id = %turn.context().turn_id,
                    %error,
                    "the daemon did not confirm this turn's close"
                );
            }
        }
    }

    /// Whether the last turn's close was never confirmed by the daemon.
    ///
    /// Same question as [`SessionHost::has_unconfirmed_turn`] at the driver level;
    /// both are kept, because a host can be rebuilt (a new daemon generation) while
    /// the driver is what survives across turns.
    pub fn has_unconfirmed_turn(&self) -> bool {
        self.unconfirmed_turn.is_some()
    }

    /// 给上一回合那次未确认的关闭一次确认机会。
    ///
    /// `unconfirmed_turn` 原本没有清除路径：一旦置上，本进程内所有后续回合都会在
    /// `prepare_turn` 开头被拒。而 daemon 的 `end_session_turn` 对已经关闭或不存在的
    /// 回合都返回 `Ok`（`session_delegation.rs:463-478` 的 `let Some(open) = ... else
    /// { return Ok(()) }`），所以这里重发同一请求是幂等且安全的。仍然不确认时保留
    /// 该值，让调用方拿到结构化原因，而不是假装成功。
    ///
    /// 只重发 `EndSessionTurn`，绝不重发 `BeginSessionTurn`：后者会铸出一个新的回合
    /// 权威，那才是真正的副作用。
    pub fn confirm_previous_close(&mut self) -> Result<(), DelegationFailure> {
        // 未上报的停止和"回合关闭未确认"是同一类问题：都是"本进程欠 daemon 一个
        // 结论"。共用这里，因为 `TurnSlot::new` 在每个新回合前都会调本函数，而
        // 两个重发都是幂等的（关闭对已关闭回合返回 Ok，停止对已停止的行不改动）。
        // 先补停止：它决定的是"下一任 driver 能不能接班"，比关闭更硬。
        //
        // 失败仍留在字段里，下一回合再试；这里不把它变成新的错误，否则一个已
        // 收尾成功的回合会因为"补报失败"被误报成回合失败。
        //
        // 沿用**已存**的观测而不是重新观测：本函数拿不到进程管理器。对传输类
        // 失败这已经够了（那些进程本来就不在了）；"当时还没死、现在死了"那一类
        // 由持有进程管理器的调用方走 `retry_unrecorded_stop(joined, tools_stopped)`。
        if let Some(pending) = self.unrecorded_stop.as_ref() {
            let (joined, tools_stopped) = (pending.joined, pending.tools_stopped);
            let _ = self.retry_unrecorded_stop(joined, tools_stopped);
        }
        let Some(turn) = self.unconfirmed_turn.clone() else {
            return Ok(());
        };
        let Some(host) = self.host.as_mut() else {
            // 没有 host 就没有可发的关闭请求；但这次“未确认”并不因此变成永久阻断，
            // 下一回合建立 host 后仍会再试一次。
            return Err(DelegationFailure::Unavailable(
                "no session host is prepared, so a close cannot be confirmed".to_string(),
            ));
        };
        match host.end_turn(&turn) {
            Ok(()) => {
                self.unconfirmed_turn = None;
                Ok(())
            }
            // 失败时保留：下一次确认还能再试，而不是把这次“仍然没确认”当成已清空。
            Err(error) => Err(DelegationFailure::from_client(error)),
        }
    }

    /// Loads (or mints) this conversation's resume secret.
    fn identity(&mut self) -> Result<SecretCapability, DelegationFailure> {
        if let Some(secret) = self.secret.as_ref() {
            return Ok(secret.clone());
        }
        let secret = self
            .identities
            .load_or_create(self.root.thread_id())
            .map_err(|error| {
                DelegationFailure::Unavailable(format!(
                    "the conversation's resume credential is unusable: {error}"
                ))
            })?;
        self.secret = Some(secret.clone());
        Ok(secret)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A refused turn is never reported as ready, and keeps the daemon's reason.
    #[test]
    fn a_failure_is_reported_rather_than_degraded_silently() {
        let refused =
            DelegationFailure::from_client(SessionClientError::Rejected(SessionFailure::new(
                yi_agent_lifecycle::session_delegation::SessionFailureCode::SessionClosed,
                "closed by the user",
            )));
        let prepared = PreparedTurn::NotReady(refused);
        assert!(prepared.failure().is_some());
        assert!(matches!(
            prepared.failure(),
            Some(DelegationFailure::Refused(failure)) if failure.reason == "closed by the user"
        ));
    }

    /// Only a failure that provably never reached a daemon may be retried.
    ///
    /// This is the whole safety argument for the prepare-time recovery: a host that
    /// lost its daemon repairs and tries once, but it must not do that for a lost
    /// reply, which may already have installed a binding or a turn. The
    /// classification therefore lives on the error, not on a guess about the socket.
    #[test]
    fn only_an_undelivered_request_is_recoverable() {
        let undelivered = SessionClientError::Connect("No such file or directory".into());
        assert!(
            undelivered.never_reached_a_daemon(),
            "a failed connect wrote nothing, so a repair+retry cannot duplicate it"
        );
        for ambiguous in [
            SessionClientError::Transport("the daemon closed the stream".into()),
            SessionClientError::Protocol("another request was answered".into()),
            SessionClientError::Rejected(SessionFailure::new(
                yi_agent_lifecycle::session_delegation::SessionFailureCode::StaleTurn,
                "a newer turn replaced this one",
            )),
        ] {
            assert!(
                !ambiguous.never_reached_a_daemon(),
                "{ambiguous:?} may already have been applied; it must not be re-sent"
            );
        }
    }

    /// A deadline is not a transport fault, and it is not "never delivered".
    ///
    /// A `wait_agent` that blocks for two minutes is *supposed* to be quiet, so
    /// the client's own deadline firing says only "not finished yet". It told
    /// the model "the daemon is unavailable" instead, and the literal
    /// "Resource temporarily unavailable (os error 35)" leaked through because
    /// `IpcError::Io` is transparent.
    #[test]
    fn a_deadline_is_reported_as_a_timeout_not_a_dead_daemon() {
        let timeout = SessionClientError::Timeout(
            "the daemon did not answer within 135s (it may still be working)".into(),
        );
        assert!(timeout.is_timeout(), "a deadline must be recognisable");
        assert!(
            !timeout.never_reached_a_daemon(),
            "the request was written; the daemon may already have applied it"
        );
        let text = timeout.to_string();
        assert!(
            text.contains("timed out"),
            "the reason must say the wait expired: {text}"
        );
        assert!(
            !text.contains("unavailable") && !text.contains("os error"),
            "an expired wait is not a dead daemon: {text}"
        );
    }

    /// A guardian's refusal is a decision, not a missing feature.
    ///
    /// The bug this pins: `authorize_foreground_root` used to answer `None` for
    /// both "no guardian" and "the guardian refused", so a refused host fell back
    /// to its embedded resume secret. A policy "no" then became permission. The
    /// three states are now distinct and a refusal keeps delegation unavailable.
    #[test]
    fn a_refused_authority_is_not_downgraded_to_embedded() {
        assert_eq!(
            ForegroundAuthority::Refused("policy said no".into()).into_authorization(),
            None,
            "a refusal must not yield an authorization"
        );
        assert_eq!(
            ForegroundAuthority::Embedded.into_authorization(),
            None,
            "embedded hosts authorize nothing at the guardian"
        );
        // The two are still distinguishable, which is the point: only the refusal
        // has a reason, and only the managed case can spawn as managed.
        assert_ne!(
            ForegroundAuthority::Embedded,
            ForegroundAuthority::Refused("policy said no".into())
        );
    }

    /// A refusal is retryable: only an *accepted* authority locks the driver for good.
    ///
    /// A desktop shell registers its lease while the sidecar attaches, so the first
    /// turn of a fresh launch can lose that race and be refused. Locking on the very
    /// first answer turned one startup race into a conversation that could never
    /// delegate again. A refusal must therefore stay reportable but re-askable, while
    /// an accepted answer (`Managed` or `Embedded`) stands for the life of the driver.
    #[test]
    fn refused_authority_can_recover_when_guardian_later_allows() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = ThreadRoot::new(
            crate::binding::RuntimeBinding::fixed(crate::binding::RuntimeHandle {
                socket_path: dir.path().join("no-listener.sock"),
                workspace_root: dir.path().to_path_buf(),
                session_id: "unit-session".to_string(),
                task_id: "unit-task".to_string(),
                capability: "unit-capability".to_string(),
            }),
            "unit-thread",
            dir.path().to_path_buf(),
            Vec::new(),
        );
        let mut driver =
            ThreadDelegation::for_thread(root, &dir.path().join(".session-identities"));

        assert!(
            driver.needs_authority_resolution(),
            "nothing has been asked yet"
        );
        driver.set_authority(ForegroundAuthority::Refused("startup race".into()));
        assert!(
            driver.needs_authority_resolution(),
            "a refusal must allow re-asking on the next turn"
        );

        // While refused, `prepare_turn` must report AuthorityDenied and never fall
        // back to the embedded resume secret.
        match driver.prepare_turn("turn-refused") {
            PreparedTurn::NotReady(DelegationFailure::Refused(failure)) => {
                assert_eq!(
                    failure.code,
                    yi_agent_lifecycle::session_delegation::SessionFailureCode::AuthorityDenied
                );
            }
            _ => panic!("expected AuthorityDenied while refused"),
        }

        // Once resolved to Embedded (or Managed), the refusal clears and locks.
        driver.set_authority(ForegroundAuthority::Embedded);
        assert!(
            !driver.needs_authority_resolution(),
            "an accepted authority is locked for this driver"
        );

        // A later refusal must not overwrite an already-accepted authority.
        driver.set_authority(ForegroundAuthority::Refused("late refusal".into()));
        assert!(!driver.needs_authority_resolution());
        assert_eq!(driver.authority(), Some(&ForegroundAuthority::Embedded));
    }

    /// A credential must never live inside the directory a fork copies.
    ///
    /// Asserted on the subagent store itself, which is what every host uses to
    /// find its secret: a host-side path helper could drift and quietly put
    /// credentials where `fork_thread` would copy them to the child.
    #[test]
    fn the_identity_store_never_writes_inside_a_transcript_directory() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let store = SessionIdentityStore::new(directory.path().join(".session-identities"));
        let secret = store
            .load_or_create("thread-1")
            .expect("a minted credential");
        let path = store.directory().join("thread-1.json");
        assert!(
            path.exists(),
            "the secret was written where the store says it is"
        );
        assert!(
            !store
                .directory()
                .starts_with(directory.path().join("threads")),
            "never inside the transcripts a fork copies"
        );
        assert_eq!(store.load_or_create("thread-1").expect("stable"), secret);
    }

    /// S4: a turn that could not prepare still offers all five tools, and each of
    /// them answers through *this* turn's slot -- not through whatever the registry
    /// held before.
    ///
    /// 前半段（工具在）钉的是“准备失败不删工具”；后半段钉的是结果：宿主克隆来
    /// 的注册表里还留着上一回合的五个实例，装完之后任何一个名字都不能再落到旧
    /// 实例上（否则就是本计划要关的跨回合泄漏）。
    ///
    /// 注意这后半段断言的是**结果**而不是机制：`register` 是覆盖式写入，所以
    /// 只“装”不“摘”也能让这条观测成立。真正单独钉住“摘”的是同模块里
    /// `session_spawn_always_available_strip_removes_every_delegation_tool`——
    /// 没有那一步时，一个安装路径漏装的名字会让旧实例继续留在表里。
    ///
    /// 放在本 crate 的测试模块里，而不是 `tests/` 下：`TurnSlot::for_test` 是
    /// `#[cfg(test)] pub(crate)`，集成测试看不到它，也不该为了测试把它放成生产 API。
    #[tokio::test]
    async fn session_spawn_always_available_tools_survive_a_failed_prepare() {
        let mut registry = yi_agent_core::ToolRegistry::new();
        // 上一回合留下的五个实例：每个都带着一句独有的标记错误，只要调用打到
        // 它们身上就一定会被认出来。
        for name in DELEGATION_TOOL_NAMES {
            registry.register(Arc::new(DummyDelegationTool { name }));
        }
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let slot = crate::turn_slot::TurnSlot::for_test(Arc::clone(&calls), "daemon is down");
        let failure = install_turn_tools(
            &mut registry,
            Arc::clone(&slot),
            PreparedTurn::NotReady(DelegationFailure::Unavailable("daemon is down".into())),
            yi_agent_tools::SandboxController::new(
                yi_agent_core::autonomy::YoloSwitch::new(false),
                yi_agent_tools::SandboxMode::ReadOnly,
                false,
            ),
            None,
            crate::CallerContext::unbound(),
        );
        assert!(failure.is_some(), "the failure is still reported");
        // 1) 五个名字都还在：准备失败不删工具。
        for name in DELEGATION_TOOL_NAMES {
            assert!(
                registry.get(name).is_some(),
                "{name} must remain in the registry after a failed prepare"
            );
        }
        // 2) 而且没有一个还是旧的：本轮 slot 先本地关上，五个工具都该给出
        //    `stale_turn`，而不是上一回合那个标记错误。
        slot.close_local();
        for name in DELEGATION_TOOL_NAMES {
            let tool = registry.get(name).expect("asserted just above");
            // 合法参数：工具现在先校验参数再碰 slot（`session_spawn_always_available`
            // 计划要求如此），用空对象会被参数校验先拦住，就测不到“打到哪个 slot”。
            let args = match name {
                "spawn_agent" => serde_json::json!({ "task": "late", "fork": false }),
                "send_message" => serde_json::json!({
                    "recipient": "11111111-1111-1111-1111-111111111111",
                    "message": "late",
                }),
                "wait_agent" => serde_json::json!({ "mode": "any" }),
                "inspect_agent" => serde_json::json!({
                    "task_id": "11111111-1111-1111-1111-111111111111",
                    "include_diff": false,
                }),
                "cancel_agent" => serde_json::json!({
                    "task_id": "11111111-1111-1111-1111-111111111111",
                    "recursive": false,
                }),
                other => panic!("unexpected delegation tool {other}"),
            };
            let result = tool.call(args).await;
            assert!(result.is_error, "{name} on a closed slot must be an error");
            let text = format!("{:?}", result.content);
            assert!(
                text.contains("stale_turn"),
                "{name} must go through this turn's slot, not the previous \
                 turn's instance; got {text}"
            );
            assert!(
                !text.contains(DummyDelegationTool::MARKER),
                "{name} is still the previous turn's instance: {text}"
            );
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a closed slot must not prepare, so the dummy instances were never \
             the ones answering"
        );
    }

    /// 直接钉住“先摘”：`install_turn_tools` 的第一步必须让五个名字离开注册表。
    ///
    /// 这条不能用“装完之后旧实例还在不在”来替代：`register` 是覆盖式写入，
    /// 顺序换成“先装后摘”或“干脆不摘”都可能被那条结果断言放过。这里只看
    /// `strip_turn_tools` 自己的效果——摘干净的注册表里五个名字一个都不剩。
    #[test]
    fn session_spawn_always_available_strip_removes_every_delegation_tool() {
        let mut registry = yi_agent_core::ToolRegistry::new();
        for name in DELEGATION_TOOL_NAMES {
            registry.register(Arc::new(DummyDelegationTool { name }));
        }
        // 一个不属于委派集的工具，用它证明摘不是“清空注册表”。
        registry.register(Arc::new(DummyDelegationTool {
            name: "read_file_unrelated",
        }));
        let failure = strip_turn_tools(
            &mut registry,
            &PreparedTurn::NotReady(DelegationFailure::Unavailable("daemon is down".into())),
        );
        assert!(
            failure.is_some(),
            "the prepare failure is still reported when the tools are stripped"
        );
        for name in DELEGATION_TOOL_NAMES {
            assert!(
                registry.get(name).is_none(),
                "{name} must be stripped, not merely overwritten"
            );
        }
        assert!(
            registry.get("read_file_unrelated").is_some(),
            "stripping must not touch tools outside the delegation set"
        );
    }

    /// 上一回合留下的委派实例：一被调用就报出独有的标记错误。
    struct DummyDelegationTool {
        name: &'static str,
    }

    impl DummyDelegationTool {
        const MARKER: &'static str = "previous-turn instance";
    }

    #[async_trait::async_trait]
    impl yi_agent_core::Tool for DummyDelegationTool {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self) -> &str {
            "a delegation tool left over from a previous turn"
        }

        fn schema(&self) -> serde_json::Value {
            serde_json::json!({ "type": "object", "properties": {} })
        }

        async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
            yi_agent_core::ToolResult::error(format!("{} {}", Self::MARKER, self.name))
        }
    }

    /// A managed driver whose broker can no longer answer must fail closed.
    ///
    /// The failure mode this pins is the dangerous one: `prepare_turn` treats "no
    /// authority recorded" as an embedded deployment and binds with the resume
    /// secret. A managed conversation that silently took that branch would be
    /// delegating with the wrong identity entirely -- the daemon's ledger would
    /// refuse it, and worse, a host that is *supposed* to be guardian-controlled
    /// would be running on a locally-minted secret.
    #[test]
    fn refresh_turn_for_stale_generation_does_not_degrade_managed_authority_when_rebroker_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = crate::managed_binding::RootAuthorityStore::new();
        store.bind_epoch("epoch-1").expect("bind epoch");
        // No broker installed: re-brokering cannot succeed.
        let context = Arc::new(crate::managed_binding::ManagedContext::new(
            Arc::new(std::sync::Mutex::new(store)),
            "/tmp/scope",
            "client-run-1",
        ));
        let binding = crate::binding::RuntimeBinding::fixed(crate::binding::RuntimeHandle {
            socket_path: dir.path().join("missing.sock"),
            workspace_root: dir.path().to_path_buf(),
            session_id: "session-1".into(),
            task_id: "root-1".into(),
            capability: "cap".into(),
        });
        let root = ThreadRoot::managed(
            binding,
            "thread-managed-fail-closed",
            dir.path().to_path_buf(),
            Vec::new(),
            context,
        );
        let mut driver = ThreadDelegation::for_thread(root, dir.path());
        driver.set_authority(ForegroundAuthority::Managed(
            yi_agent_lifecycle::types::RootAuthorization {
                scope_key: "/tmp/scope".into(),
                daemon_instance_id: "gen-old".into(),
                client_run_id: "client-run-1".into(),
                root_id: "root-1".into(),
                capability: "rootcap1:old".into(),
            },
        ));

        let prepared = driver.refresh_turn_for_stale_generation("turn-1");
        let failure = prepared.failure().expect("must fail when broker is absent");
        assert_eq!(failure.code(), "authority_denied");
        assert!(
            matches!(driver.authority(), Some(ForegroundAuthority::Managed(_))),
            "a failed re-broker must not replace the managed authority with Embedded"
        );
    }
}
