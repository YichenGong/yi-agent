//! Cross-process DTOs for the foreground root lifecycle.
//!
//! A foreground application root is the container a long-lived user conversation
//! runs in. It is **not** a background worker attempt, so it must not be settled by
//! the worker watchdog ([`crate::types`] stays the home of lease/grant secrets).
//! Everything here is wire data: it crosses from the guardian to the daemon, from
//! the daemon back to the host, and from the host to the UI.
//!
//! Two rules bind every type in this module:
//!
//! * Secrets get a `Debug` that prints `<redacted>`. [`SecretCapability`] is the
//!   only home for a root capability, and it never implements `Display`, so an
//!   accidental `{}` in a format string cannot leak it.
//! * Anything compared for admission derives `PartialEq`/`Eq`; nothing stores a
//!   float, because the wire values are compared for equality, not for range.

use serde::{Deserialize, Serialize};

/// The wire capability name for the whole closed-loop feature.
///
/// It is advertised only once every entry point is wired; an intermediate build
/// that defines the types must not claim it.
pub const FOREGROUND_ROOT_CAPABILITY: &str = "foreground_root_lifecycle_v1";

/// What the host asks the guardian for when a conversation needs a root.
///
/// `thread_key` is the stable conversation key; `previous_root_capability` is only
/// present when a host is asking to recover a conversation whose old owner is
/// already gone. It is never derivable from the thread key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RootBindIntent {
    pub operation_id: String,
    pub thread_key: String,
    pub workspace: std::path::PathBuf,
    pub extra_roots: Vec<std::path::PathBuf>,
    pub previous_root_capability: Option<SecretCapability>,
}

/// How much authority one installed root authorization carries.
///
/// `RecoveryOnly` exists to break the "you must stop it before you are allowed to
/// authorise it, and you must be authorised before you may stop it" cycle: it can
/// inspect, freeze, stop, prepare and query, but it can never bind a driver, spawn,
/// write activity, or start a tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootAuthorityScope {
    Business,
    RecoveryOnly,
}

/// The admission facts the guardian installs alongside a root authorization.
///
/// `nonce` is the correlation key for the one request/response round trip this frame
/// belongs to: the guardian answers a reply only when its nonce matches, so a late
/// reply from a timed-out exchange cannot be mistaken for the current one.
///
/// `remaining_lease_ms` is the guard against a message outliving the lease it proves.
/// The daemon records its own receipt instant and computes the conservative deadline
/// as `receipt + remaining_lease_ms`, never "receipt time + the full window".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityStamp {
    pub scope_key: String,
    pub generation: String,
    pub owner: String,
    pub root_id: String,
    pub binding_epoch: u64,
    pub nonce: String,
    pub remaining_lease_ms: u64,
    pub authority_scope: RootAuthorityScope,
    /// The project the install's intent named.
    ///
    /// Carried on the install because it is the only place a root id (a digest) can be
    /// joined to "which project this authority belongs to"; the attach that follows has
    /// to answer that question and the digest cannot.
    pub workspace: std::path::PathBuf,
}

/// One message on the private guardian -> daemon authority bridge.
///
/// This is not a business IPC variant: the daemon accepts it only from the inherited
/// descriptor created at bring-up, never from the public socket, so a tool holding a
/// managed-spawn channel cannot install authority for itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthorityMessage {
    /// Install (or re-install) authority for one root. Idempotent: the same owner may
    /// send this as often as it likes and each send refreshes the capability and lease.
    ///
    /// The authorization is boxed because it is four times the size of every other
    /// variant: the frame is one transient message, and inlining the credential would
    /// make each variant -- and each `BridgeFrame` around it -- carry that width
    /// whether or not it is an install.
    Install {
        stamp: AuthorityStamp,
        authorization: Box<crate::types::RootAuthorization>,
    },
    /// Withdraw every root one client owns. Fire-and-forget: the daemon never answers.
    RevokeOwner { owner: String, generation: String },
    /// Withdraw every root in this generation. Fire-and-forget: the daemon never answers.
    Drain { generation: String },
}

/// One frame on the private guardian <-> daemon authority bridge.
///
/// One `Authority(Install)` frame is answered by exactly one `Committed` or `Denied`
/// frame, matched by `nonce`. The one-way notifications (`RevokeOwner`, `Drain`) are
/// never answered, so they cannot leave an unread frame on the stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeFrame {
    /// Daemon -> guardian: the install was validated and committed in the same step.
    ///
    /// This is the only frame that answers "is this root now managed". A guardian that
    /// treated its own `Authority` send as success would report a binding the daemon
    /// had refused.
    Committed {
        nonce: String,
        root_id: String,
        binding_epoch: u64,
    },
    /// Daemon -> guardian: the install could not proceed, with a wire-safe reason.
    Denied {
        nonce: String,
        root_id: String,
        code: ForegroundErrorCode,
    },
    /// Guardian -> daemon: one ordered authority message.
    Authority(AuthorityMessage),
}

/// Machine-readable failure reasons for every foreground operation.
///
/// Deliberately payload-free and compared by value: dispatch on these, never on an
/// English error string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForegroundErrorCode {
    Unsupported,
    AuthorityDenied,
    AdmissionClosed,
    StaleAttempt,
    StaleDriver,
    InvalidActivity,
    SequenceConflict,
    RecoveryRequired,
    RecoveryAuthorityMissing,
    StopUnproven,
    ConfirmationRequired,
    ConfirmationExpired,
    OperationConflict,
    CorruptBinding,
}

/// A structured foreground rejection on the wire.
///
/// `StopUnproven` carries its blocking entities here rather than in the code, so the
/// code enum stays a pure discriminant. `reason` is a short whitelisted phrase, never
/// a formatted upstream error: error text has leaked paths and secrets before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundFailure {
    pub code: ForegroundErrorCode,
    pub blocked_execution_ids: Vec<String>,
    pub reason: String,
}

impl ForegroundFailure {
    /// Builds a failure with no blocking entities.
    pub fn new(code: ForegroundErrorCode, reason: impl Into<String>) -> Self {
        Self {
            code,
            blocked_execution_ids: Vec::new(),
            reason: reason.into(),
        }
    }
}

/// A capability that must never be printed.
///
/// There is no `Display` impl on purpose: `tracing`'s `{}` and `format!` both need
/// one, so their absence is a compile error rather than a leak. `Debug` exists
/// because the containing DTOs derive it, and prints `<redacted>`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretCapability(String);

impl SecretCapability {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// The only way to read the secret. Call sites should be few and auditable.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretCapability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}
