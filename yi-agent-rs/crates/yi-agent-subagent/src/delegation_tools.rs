//! The delegation tools a conversation exposes to its model.
//!
//! Two dialects share one implementation. A daemon worker talks to its
//! supervisor (`IpcRequest::SendMessage` / `SpawnChild`, capability on the
//! worker field); an application conversation talks to the daemon root
//! (`SendApplicationMessage` / `SpawnApplicationChild`, capability plus the
//! conversation marker). The wire shapes differ, but the model-facing name,
//! description and schema must not: a model that learned `spawn_agent` in one
//! host has to get the same contract from the other.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{Value, json};

use yi_agent_core::subagent::task::ChildWriteMode;
use yi_agent_core::{Tool, ToolResult};
use yi_agent_store::terminal::text_completion_report;

use crate::thread_root::{RetryPolicy, ThreadRoot};
use crate::{CallerContext, TUI_WAIT_AGENT_TIMEOUT_MS, format_ipc_rejection, sandbox_mode_str};

/// Which wire dialect a delegation tool speaks.
///
/// The sandbox is resolved through this enum so a caller never has to remember
/// that a worker carries a fixed mode while an application carries a controller
/// that can change under it.
pub(crate) enum DelegationDialect {
    Worker {
        sandbox: yi_agent_tools::SandboxMode,
    },
    Application {
        controller: yi_agent_tools::SandboxController,
        /// The conversation this tool belongs to, captured at assembly time.
        /// Every child it spawns is tagged with it so a client can scope
        /// children to the conversation that asked for them. An older caller
        /// leaves it `None` and the daemon inherits the parent's marker.
        thread_id: Option<String>,
    },
}

impl DelegationDialect {
    pub(crate) fn worker(sandbox: yi_agent_tools::SandboxMode) -> Self {
        Self::Worker { sandbox }
    }

    pub(crate) fn application(
        controller: yi_agent_tools::SandboxController,
        thread_id: Option<String>,
    ) -> Self {
        Self::Application {
            controller,
            thread_id,
        }
    }

    /// The sandbox a `coding` child inherits from this caller.
    pub(crate) fn effective_sandbox(&self) -> yi_agent_tools::SandboxMode {
        match self {
            Self::Worker { sandbox } => *sandbox,
            Self::Application { controller, .. } => controller.effective(),
        }
    }

    /// The `send_message` request for this dialect. The capability field name
    /// differs on the wire (`worker_capability` vs `capability`), which is
    /// exactly the kind of thing a single constructor should own.
    pub(crate) fn build_send_message_request(
        &self,
        handle: &crate::binding::RuntimeHandle,
        recipient_task_id: String,
        message: String,
    ) -> yi_agent_store::ipc::IpcRequest {
        match self {
            Self::Worker { .. } => yi_agent_store::ipc::IpcRequest::SendMessage {
                session_id: handle.session_id.clone(),
                sender_task_id: handle.task_id.clone(),
                worker_capability: handle.capability.clone(),
                recipient_task_id,
                message,
            },
            Self::Application { .. } => yi_agent_store::ipc::IpcRequest::SendApplicationMessage {
                session_id: handle.session_id.clone(),
                sender_task_id: handle.task_id.clone(),
                capability: handle.capability.clone(),
                recipient_task_id,
                message,
            },
        }
    }

    /// The `spawn_agent` request for this dialect. Every argument is passed in
    /// already parsed so the two arms differ only in wire shape.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_spawn_request(
        &self,
        handle: &crate::binding::RuntimeHandle,
        objective: String,
        mode: String,
        model: Option<String>,
        workdir: Option<String>,
        sandbox: Option<String>,
        fork_token: Option<String>,
        subagent_role: Option<yi_agent_core::subagent::SubagentRole>,
    ) -> yi_agent_store::ipc::IpcRequest {
        match self {
            Self::Worker { .. } => yi_agent_store::ipc::IpcRequest::SpawnChild {
                session_id: handle.session_id.clone(),
                parent_task_id: handle.task_id.clone(),
                objective,
                mode: Some(mode),
                model,
                workdir,
                sandbox,
                fork_token,
                subagent_role,
            },
            Self::Application { thread_id, .. } => {
                yi_agent_store::ipc::IpcRequest::SpawnApplicationChild {
                    session_id: handle.session_id.clone(),
                    parent_task_id: handle.task_id.clone(),
                    capability: handle.capability.clone(),
                    objective,
                    mode: Some(mode),
                    model,
                    workdir,
                    thread_id: thread_id.clone(),
                    sandbox,
                    fork_token,
                    subagent_role,
                }
            }
        }
    }
}

pub(crate) struct DaemonInspectAgentTool {
    pub(crate) root: Arc<ThreadRoot>,
}

pub(crate) struct DaemonCancelAgentTool {
    pub(crate) root: Arc<ThreadRoot>,
}

pub(crate) struct DaemonWaitAgentTool {
    pub(crate) root: Arc<ThreadRoot>,
}

/// `send_message` as a worker and as an application conversation.
///
/// The description and schema are *per dialect* on purpose: the two hosts ship
/// different model-facing text today, and changing either would be a silent
/// prompt regression. Only the implementation is shared.
pub(crate) struct DaemonSendMessageTool {
    pub(crate) root: Arc<ThreadRoot>,
    pub(crate) dialect: DelegationDialect,
}

#[async_trait]
impl Tool for DaemonSendMessageTool {
    fn name(&self) -> &str {
        "send_message"
    }

    fn description(&self) -> &str {
        match self.dialect {
            DelegationDialect::Worker { .. } => {
                "Send a structured message to a direct parent or child task."
            }
            DelegationDialect::Application { .. } => "Send a direct message to an adjacent agent.",
        }
    }

    fn schema(&self) -> Value {
        match self.dialect {
            DelegationDialect::Worker { .. } => json!({
                "type": "object",
                "properties": {
                    "recipient": { "type": "string", "description": "Direct parent or child task ID." },
                    "message": { "type": "string", "description": "Non-empty message body." }
                },
                "required": ["recipient", "message"],
                "additionalProperties": false
            }),
            DelegationDialect::Application { .. } => json!({
                "type": "object",
                "properties": {
                    "recipient": { "type": "string", "description": "Recipient task ID." },
                    "message": { "type": "string", "description": "Message body." }
                },
                "required": ["recipient", "message"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(recipient) = args.get("recipient").and_then(Value::as_str) else {
            return ToolResult::error("recipient is required");
        };
        // Only the worker dialect has always insisted on a UUID here; keeping
        // the split preserves today's rejection message for each host.
        if matches!(self.dialect, DelegationDialect::Worker { .. })
            && recipient.parse::<yi_agent_core::TaskId>().is_err()
        {
            return ToolResult::error("recipient must be a task UUID");
        }
        let Some(message) = args.get("message").and_then(Value::as_str) else {
            return ToolResult::error("message is required");
        };
        if message.trim().is_empty() {
            return ToolResult::error("message must be non-empty");
        }
        let recipient = recipient.to_owned();
        let message = message.to_owned();
        // 发消息会改变 daemon 状态：身份层失败不重放，只修好运行时并让模型重试。
        match self.root.send_as_root(RetryPolicy::SingleShot, |handle| {
            self.dialect
                .build_send_message_request(handle, recipient.clone(), message.clone())
        }) {
            Ok(yi_agent_store::ipc::IpcResponse::MessageQueued) => {
                ToolResult::text("message queued")
            }
            Ok(other) => ToolResult::error(format_ipc_rejection("message", &other)),
            Err(error) => ToolResult::error(format!("daemon is unavailable: {error}")),
        }
    }
}

/// Resolves the optional `mode` argument for a daemon `spawn_agent` call via the
/// canonical [`ChildWriteMode::parse`], so the tool, the core tool, and the
/// IPC helper agree on the accepted spellings. An omitted mode defaults to
/// read-only; an explicit unknown or non-string value is rejected.
pub(crate) fn spawn_mode(args: &Value) -> Result<ChildWriteMode, ToolResult> {
    match args.get("mode") {
        None => Ok(ChildWriteMode::ReadOnly),
        Some(Value::String(value)) => ChildWriteMode::parse(value)
            .ok_or_else(|| ToolResult::error("mode must be 'coding' or 'read_only'")),
        Some(_) => Err(ToolResult::error("mode must be a string")),
    }
}

/// Resolves the optional `workdir` argument for a daemon `spawn_agent` call.
/// A blank or non-string value is rejected rather than silently ignored; an
/// omitted workdir means the runtime chooses the child's position.
pub(crate) fn spawn_workdir(args: &Value) -> Result<Option<String>, ToolResult> {
    match args.get("workdir") {
        None => Ok(None),
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(Some(value.clone())),
        Some(Value::String(_)) => Err(ToolResult::error("workdir must not be blank")),
        Some(_) => Err(ToolResult::error("workdir must be a string")),
    }
}

/// Resolves the optional `model` argument for a daemon `spawn_agent` call.
///
/// A child always inherits the configured model, so the only accepted shape is
/// an omitted `model`. An explicit one is refused here rather than forwarded to
/// the provider: a name the endpoint does not serve (`haiku` on a DeepSeek
/// endpoint) fails the worker with a 404 and strands its card in `running`
/// forever, which is exactly the failure this guard exists to prevent.
pub(crate) fn spawn_model(args: &Value) -> Result<Option<String>, ToolResult> {
    match args.get("model") {
        None => Ok(None),
        Some(_) => Err(ToolResult::error(
            "model is not caller-selectable: omit `model` so the child inherits the configured model",
        )),
    }
}

/// Resolves the optional `role` argument for a daemon `spawn_agent` call.
///
/// A role only routes the child to a configured model; it changes no sandbox,
/// worktree, or prompt. An omitted or explicit `null` role means "generic child",
/// exactly as before this argument existed. Any other non-string or unknown value
/// is rejected so a typo fails loudly instead of silently running on the generic
/// model.
pub(crate) fn spawn_role(
    args: &Value,
) -> Result<Option<yi_agent_core::subagent::SubagentRole>, String> {
    let rejected = || format!("role must be one of: {}", subagent_role_names());
    match args.get("role") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => yi_agent_core::subagent::SubagentRole::parse(value)
            .map(Some)
            .ok_or_else(rejected),
        Some(_) => Err(rejected()),
    }
}

/// The `sandbox` IPC field for a spawn: only a coding child inherits the
/// caller's effective sandbox; a read-only child carries nothing.
pub(crate) fn spawn_sandbox(
    args: &Value,
    effective: yi_agent_tools::SandboxMode,
) -> Result<Option<String>, ToolResult> {
    match spawn_mode(args)? {
        ChildWriteMode::Coding => Ok(Some(sandbox_mode_str(effective).to_string())),
        ChildWriteMode::ReadOnly => Ok(None),
    }
}

/// The raw bytes of forked context carried by each `AppendForkChunk`. Chosen
/// well under the IPC frame cap so a base64-encoded chunk still fits one frame.
const FORK_CHUNK_BYTES: usize = 256 * 1024;

/// Which fork behaviour a `spawn_agent` call asked for.
///
/// The distinction matters because the strict contract differs by origin: a
/// caller that explicitly asked to fork must never silently receive a
/// contextless child, while the default path must degrade to an unforked spawn
/// rather than fail a routine delegation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForkChoice {
    /// `fork` was omitted: fork, but degrade instead of failing.
    Default,
    /// `fork: true`: fork, and report a failure if that is impossible.
    Yes,
    /// `fork: false`: do not fork at all.
    No,
}

/// Resolves the optional `fork` argument for a daemon `spawn_agent` call.
///
/// Omitted means fork (the default); an explicit non-boolean value is rejected
/// rather than ignored.
pub(crate) fn spawn_fork(args: &Value) -> Result<ForkChoice, ToolResult> {
    match args.get("fork") {
        None => Ok(ForkChoice::Default),
        Some(Value::Bool(true)) => Ok(ForkChoice::Yes),
        Some(Value::Bool(false)) => Ok(ForkChoice::No),
        Some(_) => Err(ToolResult::error("fork must be a boolean")),
    }
}

/// How a fork upload talks to the daemon: one request in, one response or a
/// transport error out.
///
/// A seam rather than a socket, so the failure handling can be unit tested
/// without a live daemon.
type ForkTransport<'a> = dyn FnMut(
        yi_agent_store::ipc::IpcRequest,
    ) -> Result<yi_agent_store::ipc::IpcResponse, yi_agent_store::ipc::IpcError>
    + 'a;

/// Drops a half-received upload. Best effort and silent: this runs on a path
/// that is already failing, and aborting an unknown or already-consumed token
/// is itself an error.
fn abort_fork_upload(transport: &mut ForkTransport<'_>, token: &str) {
    let _ = transport(yi_agent_store::ipc::IpcRequest::AbortForkUpload {
        fork_token: token.to_string(),
    });
}

/// Opens an upload, pushes `payload` as base64 chunks, and returns the token the
/// spawn request names.
///
/// Every failure after `BeginForkUpload` succeeds aborts the upload before
/// returning. A chunk rejected by the daemon arrives as
/// `Ok(IpcResponse::Error { .. })` -- [`yi_agent_store::ipc::DaemonClient::send`] hands back whatever
/// frame the daemon sent and only transport faults become `Err` -- so the `Ok(other)`
/// arm is the normal rejection channel (bad base64, a seq gap, an over-length
/// chunk, an unknown token), not an exotic one. The store keeps abandoned
/// uploads until process exit with no TTL and no eviction, so a token dropped
/// here would leak its payload for the daemon's lifetime. The
/// `BeginForkUpload` request itself is the one failure with no token to abort.
pub(crate) fn drive_fork_upload(
    transport: &mut ForkTransport<'_>,
    session_id: String,
    caller_task_id: String,
    capability: String,
    payload: Vec<u8>,
) -> Result<String, ToolResult> {
    let token = match transport(yi_agent_store::ipc::IpcRequest::BeginForkUpload {
        session_id,
        caller_task_id,
        capability,
        total_bytes: payload.len() as u64,
    }) {
        Ok(yi_agent_store::ipc::IpcResponse::ForkUploadStarted { fork_token }) => fork_token,
        Ok(other) => {
            return Err(ToolResult::error(format_ipc_rejection(
                "fork upload",
                &other,
            )));
        }
        Err(error) => return Err(ToolResult::error(format!("daemon is unavailable: {error}"))),
    };
    for (seq, chunk) in payload.chunks(FORK_CHUNK_BYTES).enumerate() {
        let data = base64::engine::general_purpose::STANDARD.encode(chunk);
        let response = transport(yi_agent_store::ipc::IpcRequest::AppendForkChunk {
            fork_token: token.clone(),
            seq: seq as u64,
            data,
        });
        match response {
            Ok(yi_agent_store::ipc::IpcResponse::ForkChunkAccepted { .. }) => {}
            Ok(other) => {
                abort_fork_upload(transport, &token);
                return Err(ToolResult::error(format_ipc_rejection(
                    "fork chunk",
                    &other,
                )));
            }
            Err(error) => {
                abort_fork_upload(transport, &token);
                return Err(ToolResult::error(format!("daemon is unavailable: {error}")));
            }
        }
    }
    Ok(token)
}

/// Uploads the caller's current transcript as a forked-context payload and
/// returns the token the spawn request names.
///
/// The snapshot is taken here, at call time, so the child inherits the caller's
/// history as of this delegation rather than at tool-assembly time.
///
/// Failures here are returned as `Err`; whether they are fatal is decided by the
/// caller ([`spawn_fork_token`]): a `fork:true` request reports them, while the
/// default path degrades to an unforked spawn. This function deliberately does
/// not classify its failures, because the degradation policy is identical for
/// both cases and the daemon's size cap is env-configurable
/// (`YI_AGENT_FORK_MAX_BYTES`), so a client-side mirror of it would only drift.
fn upload_forked_context(
    socket: &Path,
    handle: &crate::binding::RuntimeHandle,
    caller: &CallerContext,
) -> Result<String, ToolResult> {
    let Some(messages) = caller.snapshot() else {
        return Err(ToolResult::error(
            "fork requested but no caller context available",
        ));
    };
    let payload = serde_json::to_vec(&messages)
        .map_err(|error| ToolResult::error(format!("could not encode forked context: {error}")))?;
    // The raw channel, not a typed method: `drive_fork_upload` reads a chunk
    // rejection off the *frame* (`Ok(IpcResponse::Error { .. })`), so it needs
    // the `Ok(error frame)` / `Err(transport)` split this client hands back
    // verbatim. A typed method would fold the two into one `Err` and erase the
    // distinction the upload's abort handling is built on.
    let client = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf());
    let mut transport = |request| client.send(request);
    drive_fork_upload(
        &mut transport,
        handle.session_id.clone(),
        handle.task_id.clone(),
        handle.capability.clone(),
        payload,
    )
}

/// Aborts a forked-context upload whose token a spawn request was meant to
/// consume but did not.
///
/// Reaching the failure arms of a spawn means no child was created, so nothing
/// will ever take the token: the store would retain the payload until process
/// exit. Best effort, like `abort_fork_upload`: a token already consumed by a
/// spawn that failed later is simply no longer there to abort. A `None` token
/// means the call did not fork, and there is nothing to clean up.
fn abort_unconsumed_fork(socket: &Path, fork_token: &Option<String>) {
    if let Some(token) = fork_token {
        let _ = yi_agent_store::ipc::DaemonClient::with_socket(socket.to_path_buf()).send(
            yi_agent_store::ipc::IpcRequest::AbortForkUpload {
                fork_token: token.clone(),
            },
        );
    }
}

/// Turns a spawn response into the tool result both spawn tools return.
///
/// Shared because the two tools differ only in which IPC request they send; the
/// response handling -- the queued payload, the abort of an unconsumed fork on
/// rejection, and the daemon-unavailable error -- is identical. Keeping it in one
/// place is what stops the `forked` contract from drifting between them.
/// The stable prefix the daemon puts on a git-precondition refusal. Mirrors
/// `yi_agent_store::runtime::CODING_REQUIRES_GIT_PREFIX`; this crate cannot
/// import it without a dependency cycle, so `spawn_agent_schema_pins_the_wire_contract`
/// and the tests below pin the spelling on both sides.
const CODING_REQUIRES_GIT_PREFIX: &str = "coding_requires_git:";

/// Rebuilds a structured rejection from the daemon's prefixed message.
///
/// The IPC protocol carries only `code` and `message`, so the model would
/// otherwise see `validation: coding_requires_git:...` and have to parse a
/// sentence. This turns it into the facts a model can act on: which directory,
/// why, what to run, and what to ask the user.
///
/// The prefix is located rather than anchored: the daemon wraps its message in
/// `daemon rejected spawn request: <code>: <message>`.
pub(crate) fn coding_requires_git_payload(message: &str) -> Option<String> {
    let start = message.find(CODING_REQUIRES_GIT_PREFIX)?;
    let rest = &message[start + CODING_REQUIRES_GIT_PREFIX.len()..];
    // Shape: "<reason> at <path>". Split from the right so a reason can never
    // swallow part of the path; the path may itself contain " at ".
    let (reason, workdir) = rest.rsplit_once(" at ")?;
    let reason = match reason.trim() {
        "not_a_repository" => "not_a_repository",
        "no_initial_commit" => "no_initial_commit",
        _ => return None,
    };
    let workdir = workdir.trim();
    if workdir.is_empty() {
        return None;
    }
    // `git init` only makes sense when there is no repository yet. Telling a
    // user to re-initialize an existing repo is wrong and sounds destructive.
    let commands: Vec<&str> = if reason == "not_a_repository" {
        vec!["git init", "git add -A", "git commit -m \"initial commit\""]
    } else {
        vec!["git add -A", "git commit -m \"initial commit\""]
    };
    Some(
        json!({
            "code": "coding_requires_git",
            "workdir": workdir,
            "reason": reason,
            "remedy": {
                "commands": commands,
                // Stated explicitly because `git init` alone still fails: with
                // no commit, `rev-parse HEAD` has nothing to point at.
                "requires_initial_commit": true,
                "note": "a repository with no commits still fails: the runtime needs a HEAD to recover into",
            },
            "ask_user": format!(
                "The coding subagent needs version control in {workdir}. I can create a git repository there and make an initial commit. Do you want me to?"
            ),
        })
        .to_string(),
    )
}

fn spawn_outcome(
    response: Result<yi_agent_store::ipc::IpcResponse, String>,
    socket: &Path,
    fork_token: &Option<String>,
    objective: &str,
) -> ToolResult {
    match response {
        Ok(yi_agent_store::ipc::IpcResponse::TaskSpawned { task_id }) => ToolResult::text(
            json!({
                "task_id": task_id,
                "objective": objective,
                "status": "queued",
                "forked": fork_token.is_some(),
            })
            .to_string(),
        ),
        Ok(other) => {
            abort_unconsumed_fork(socket, fork_token);
            let message = format_ipc_rejection("spawn request", &other);
            ToolResult::error(coding_requires_git_payload(&message).unwrap_or(message))
        }
        Err(error) => {
            abort_unconsumed_fork(socket, fork_token);
            // `send_as_root` 在身份层失败且策略为 SingleShot 时返回的提示已经
            // 说明「没有重发」；这里原样透出，不要包上 "daemon is unavailable"，
            // 否则模型会以为运行时挂了而实际上它刚被修好。
            if error.contains("was NOT re-sent") {
                return ToolResult::error(error);
            }
            let message = format!("daemon is unavailable: {error}");
            ToolResult::error(coding_requires_git_payload(&message).unwrap_or(message))
        }
    }
}

/// Resolves the `fork_token` a spawn request should carry: uploading the
/// caller's transcript whenever fork is enabled, which it is by default. `None`
/// means the child gets no inherited context, which happens only for an explicit
/// `fork: false` or a degraded default.
///
/// A [`ForkChoice::Default`] attempt that cannot produce a payload degrades to
/// `None`; a [`ForkChoice::Yes`] attempt reports the failure, because a caller
/// that asked for a fork must not silently get a contextless child.
pub(crate) fn spawn_fork_token(
    args: &Value,
    handle: &crate::binding::RuntimeHandle,
    caller: &CallerContext,
) -> Result<Option<String>, ToolResult> {
    match spawn_fork(args)? {
        ForkChoice::No => Ok(None),
        ForkChoice::Yes => upload_forked_context(&handle.socket_path, handle, caller).map(Some),
        ForkChoice::Default => match upload_forked_context(&handle.socket_path, handle, caller) {
            Ok(token) => Ok(Some(token)),
            Err(error) => {
                tracing::warn!(
                    ?error,
                    "default fork is unavailable; spawning without inherited context"
                );
                Ok(None)
            }
        },
    }
}

/// The role names derived from the single source of truth so the schema enum and
/// the rejection message cannot drift from `SubagentRole::ALL`.
fn subagent_roles() -> Vec<&'static str> {
    yi_agent_core::subagent::SubagentRole::ALL
        .iter()
        .map(|role| role.as_str())
        .collect()
}

/// The schema's `enum` for the `role` property: exactly the five routing roles.
fn subagent_role_enum() -> serde_json::Value {
    serde_json::Value::from(subagent_roles())
}

/// The role names as one comma-separated list, for the rejection message.
fn subagent_role_names() -> String {
    subagent_roles().join(", ")
}

/// `spawn_agent` 面向模型的文案。
///
/// `DaemonSpawnAgentTool` 的两个 `DelegationDialect` 分支共用这一份，避免文案漂移。
pub(crate) fn spawn_agent_description() -> &'static str {
    "Create an asynchronously scheduled direct child agent. A 'coding' child needs its own \
     dedicated, clean git worktree with at least one commit (never share one workdir across \
     concurrent coding children); when the spawn is refused with 'coding_requires_git', ask the \
     user whether to create one there, and do not retry a coding spawn in this session once they \
     decline. The \
     task tree is only two levels deep (root -> child -> leaf): an agent that is already a leaf \
     cannot spawn, so do that work yourself instead. Pass an optional `role` ('explore', 'plan', \
     'coding', 'review', 'chore') to run the child on that role's configured model; omit it for a \
     general child."
}

/// `spawn_agent` 的 JSON schema。
///
/// `DaemonSpawnAgentTool` 的两个 `DelegationDialect` 分支共用；差异只在 `call()`
/// 里沙箱来源（`dialect.effective_sandbox()`）与 wire variant，与 schema 无关。
pub(crate) fn spawn_agent_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "task": { "type": "string", "description": "Delegated objective." },
            "mode": {
                "type": "string",
                "enum": ["coding", "read_only"],
                "description": "Use 'coding' only when the child must change files. Defaults to 'read_only'."
            },
            "workdir": {
                "type": "string",
                "description": "Directory the child works in. Required for 'coding': it must be inside a git worktree that already has a commit and that is clean — `git status --porcelain` must be empty, because a dirty worktree is rejected at spawn time (commit, stash, or clean it first; never auto-stashed for you). Each concurrent 'coding' child must have its own dedicated worktree (spawning two concurrent 'coding' children in the same workdir is rejected; create separate worktrees with `git worktree add <path> -b <branch>` or wait for the active coding child to finish before reusing a workdir). Create it yourself with `git worktree add <path> -b <branch>` first, or after the user agrees to initialize the project with `git init` plus an initial commit. Omit it for 'read_only': a read-only child runs in your own position and works in dirty or non-git directories."
            },
            "fork": {
                "type": "boolean",
                "default": true,
                "description": "The child inherits this conversation's history by default. Pass false for an isolated child that should start clean."
            },
            "role": {
                "type": "string",
                "enum": subagent_role_enum(),
                "description": "Optional specialization that selects the configured model for this child: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification), 'chore' (routine maintenance, cleanup, and mechanical tasks). Omit for general tasks."
            }
        },
        "required": ["task"],
        "additionalProperties": false
    })
}

#[async_trait]
impl Tool for DaemonInspectAgentTool {
    fn name(&self) -> &str {
        "inspect_agent"
    }

    fn description(&self) -> &str {
        "Read one descendant's state, delivery and report, and optionally its diff. The task must be in your own subtree, and it may already be finished."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string", "description": "The child task to inspect." },
                "include_diff": {
                    "type": "boolean",
                    "default": false,
                    "description": "Also return the child's delivered diff. Off by default."
                }
            },
            "required": ["task_id"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(task_id) = args.get("task_id").and_then(Value::as_str) else {
            return ToolResult::error("task_id is required");
        };
        if task_id.parse::<yi_agent_core::TaskId>().is_err() {
            return ToolResult::error("task_id must be a task UUID");
        }
        let include_diff = args
            .get("include_diff")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let task_id = task_id.to_owned();
        // 只读查询：身份层失败（root 属于被换掉的 daemon）可以安全重放一次。
        let response =
            self.root
                .send_as_root(crate::thread_root::RetryPolicy::Idempotent, |handle| {
                    yi_agent_store::ipc::IpcRequest::InspectChild {
                        session_id: handle.session_id.clone(),
                        caller_task_id: handle.task_id.clone(),
                        capability: handle.capability.clone(),
                        task_id: task_id.clone(),
                    }
                });
        let detail = match response {
            Ok(yi_agent_store::ipc::IpcResponse::TaskDetail(detail)) => detail,
            Ok(other) => return ToolResult::error(format_ipc_rejection("inspect request", &other)),
            Err(error) => return ToolResult::error(format!("daemon is unavailable: {error}")),
        };
        let delivery: Value = serde_json::from_str(&detail.delivery_json).unwrap_or(Value::Null);
        let report = text_completion_report(detail.terminal_json.as_deref());
        let mut payload = json!({
            "task_id": detail.task_id,
            "state": detail.state,
            "delivery": delivery,
            "report": report,
        });
        if include_diff {
            // `send_as_root` 不返回句柄，而 diff 请求要打到当届 socket 上。此时
            // inspect 已经走通（root 已被证明可用），重新取一次句柄即可；若取不
            // 到就不附 diff，与过去「diff 请求失败就不附」的处理一致。
            let hop = self.root.handle();
            let diff = hop.ok().and_then(|handle| {
                yi_agent_store::ipc::DaemonClient::with_socket(handle.socket_path)
                    .read_diff(&task_id)
                    .ok()
            });
            // `IpcTaskDiff.diff` is `Option<String>` just like the frame's field
            // was, so assigning it whole keeps the old rendering: a task that
            // delivered but produced no diff still carries `"diff": null`
            // rather than losing the key.
            if let Some(diff) = diff {
                payload["diff"] = json!(diff.diff);
            }
        }
        ToolResult::text(payload.to_string())
    }
}

#[async_trait]
impl Tool for DaemonCancelAgentTool {
    fn name(&self) -> &str {
        "cancel_agent"
    }

    fn description(&self) -> &str {
        "Cancel one of your descendants. Use recursive to cancel its whole subtree. Only tasks in your own subtree may be cancelled."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "task_id": { "type": "string", "description": "The descendant task to cancel." },
                "recursive": {
                    "type": "boolean",
                    "default": false,
                    "description": "Also cancel the target's own descendants."
                }
            },
            "required": ["task_id"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(task_id) = args.get("task_id").and_then(Value::as_str) else {
            return ToolResult::error("task_id is required");
        };
        if task_id.parse::<yi_agent_core::TaskId>().is_err() {
            return ToolResult::error("task_id must be a task UUID");
        }
        let recursive = args
            .get("recursive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let task_id = task_id.to_owned();
        // 取消在 daemon 侧按稳定 task id 幂等（第二次找不到可取消目标即返回），
        // 所以身份层失败后可以安全重放一次。
        let response =
            self.root
                .send_as_root(crate::thread_root::RetryPolicy::Idempotent, |handle| {
                    yi_agent_store::ipc::IpcRequest::CancelChild {
                        session_id: handle.session_id.clone(),
                        caller_task_id: handle.task_id.clone(),
                        capability: handle.capability.clone(),
                        task_id: task_id.clone(),
                        recursive,
                    }
                });
        match response {
            Ok(yi_agent_store::ipc::IpcResponse::TaskCancelled) => {
                ToolResult::text(json!({ "task_id": task_id, "status": "cancelled" }).to_string())
            }
            Ok(other) => ToolResult::error(format_ipc_rejection("cancel request", &other)),
            Err(error) => ToolResult::error(format!("daemon is unavailable: {error}")),
        }
    }
}

#[async_trait]
impl Tool for DaemonWaitAgentTool {
    fn name(&self) -> &str {
        "wait_agent"
    }

    fn description(&self) -> &str {
        "Wait for one, all, or any direct child to report a terminal result."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": { "mode": { "type": "string", "enum": ["one", "all", "any"] } },
            "required": ["mode"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(mode) = args.get("mode").and_then(Value::as_str) else {
            return ToolResult::error("mode is required");
        };
        if !matches!(mode, "one" | "any" | "all") {
            return ToolResult::error("mode must be one, any, or all");
        }
        let mode = mode.to_owned();
        // 等待是查询：重放一次只是多等一次，没有额外副作用。
        let response =
            self.root
                .send_as_root(crate::thread_root::RetryPolicy::Idempotent, |handle| {
                    yi_agent_store::ipc::IpcRequest::WaitAgent {
                        session_id: handle.session_id.clone(),
                        caller_task_id: handle.task_id.clone(),
                        capability: handle.capability.clone(),
                        mode: mode.clone(),
                        timeout_ms: Some(TUI_WAIT_AGENT_TIMEOUT_MS),
                    }
                });
        match response {
            Ok(yi_agent_store::ipc::IpcResponse::WaitCompleted {
                status,
                children,
                reports,
            }) => ToolResult::text(
                json!({ "status": status, "children": children, "reports": reports }).to_string(),
            ),
            Ok(other) => ToolResult::error(format_ipc_rejection("wait request", &other)),
            Err(error) => ToolResult::error(format!("daemon is unavailable: {error}")),
        }
    }
}

/// `spawn_agent`, shared by both dialects.
pub(crate) struct DaemonSpawnAgentTool {
    pub(crate) root: Arc<ThreadRoot>,
    pub(crate) dialect: DelegationDialect,
    /// The live conversation that owns this tool, so a `fork:true` spawn can
    /// upload the caller's transcript at call time rather than at assembly.
    pub(crate) caller: CallerContext,
}

#[async_trait]
impl Tool for DaemonSpawnAgentTool {
    fn name(&self) -> &str {
        "spawn_agent"
    }

    fn description(&self) -> &str {
        spawn_agent_description()
    }

    fn schema(&self) -> Value {
        spawn_agent_schema()
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(task) = args.get("task").and_then(Value::as_str) else {
            return ToolResult::error("task is required");
        };
        if task.trim().is_empty() {
            return ToolResult::error("task must not be empty");
        }
        let mode = match spawn_mode(&args) {
            Ok(mode) => mode,
            Err(error) => return error,
        };
        let model = match spawn_model(&args) {
            Ok(model) => model,
            Err(error) => return error,
        };
        let subagent_role = match spawn_role(&args) {
            Ok(role) => role,
            Err(error) => return ToolResult::error(error),
        };
        let workdir = match spawn_workdir(&args) {
            Ok(workdir) => workdir,
            Err(error) => return error,
        };
        let sandbox = match spawn_sandbox(&args, self.dialect.effective_sandbox()) {
            Ok(sandbox) => sandbox,
            Err(error) => return error,
        };
        let mode = mode.as_str().to_string();
        let objective = task.to_string();
        // fork 上传必须先于 spawn，且它自己也走 wire：先把句柄拿到，再上传
        // （上传失败时 `spawn_fork_token` 已经按 fork 策略降级或报错）。
        let handle = match self.root.handle() {
            Ok(handle) => handle,
            Err(error) => return ToolResult::error(format!("daemon is unavailable: {error}")),
        };
        let fork_token = match spawn_fork_token(&args, &handle, &self.caller) {
            Ok(fork_token) => fork_token,
            Err(error) => return error,
        };
        // spawn 会创建子任务：身份层失败绝不重放，只修好运行时并让模型重试。
        let response = self.root.send_as_root(RetryPolicy::SingleShot, |handle| {
            self.dialect.build_spawn_request(
                handle,
                objective.clone(),
                mode.clone(),
                model.clone(),
                workdir.clone(),
                sandbox.clone(),
                fork_token.clone(),
                subagent_role,
            )
        });
        spawn_outcome(response, &handle.socket_path, &fork_token, &objective)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::RuntimeHandle;

    fn handle() -> RuntimeHandle {
        RuntimeHandle {
            socket_path: std::path::PathBuf::from("/tmp/runtime.sock"),
            workspace_root: std::path::PathBuf::from("/tmp/ws"),
            session_id: "session-1".into(),
            task_id: "11111111-1111-1111-1111-111111111111".into(),
            capability: "cap-1".into(),
        }
    }

    fn controller() -> yi_agent_tools::SandboxController {
        yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            false,
        )
    }

    /// The two dialects must not drift on the fields both carry. Anything that
    /// differs below is a wire-shape difference, never a semantic one.
    #[test]
    fn a_worker_dialect_speaks_the_worker_wire() {
        let dialect = DelegationDialect::worker(yi_agent_tools::SandboxMode::ReadOnly);
        let handle = handle();

        match dialect.build_send_message_request(&handle, "child".into(), "hi".into()) {
            yi_agent_store::ipc::IpcRequest::SendMessage {
                session_id,
                sender_task_id,
                worker_capability,
                recipient_task_id,
                message,
            } => {
                assert_eq!(session_id, "session-1");
                assert_eq!(sender_task_id, handle.task_id);
                assert_eq!(worker_capability, "cap-1");
                assert_eq!(recipient_task_id, "child");
                assert_eq!(message, "hi");
            }
            other => panic!("a worker must speak SendMessage, got {other:?}"),
        }

        match dialect.build_spawn_request(
            &handle,
            "objective".into(),
            "coding".into(),
            None,
            None,
            Some("workspace-write".into()),
            Some("fork-1".into()),
            None,
        ) {
            yi_agent_store::ipc::IpcRequest::SpawnChild {
                parent_task_id,
                mode,
                objective,
                fork_token,
                sandbox,
                ..
            } => {
                assert_eq!(parent_task_id, handle.task_id);
                assert_eq!(mode.as_deref(), Some("coding"));
                assert_eq!(objective, "objective");
                // A non-`None` fork token must survive the dialect switch: it is
                // the field a merged request builder is most likely to drop.
                assert_eq!(fork_token.as_deref(), Some("fork-1"));
                assert_eq!(sandbox.as_deref(), Some("workspace-write"));
            }
            other => panic!("a worker must speak SpawnChild, got {other:?}"),
        }
    }

    /// The application dialect carries the capability and the conversation
    /// marker, which is exactly what a worker dialect must never send.
    #[test]
    fn an_application_dialect_carries_capability_and_thread_id() {
        let dialect = DelegationDialect::application(controller(), Some("thread-9".to_string()));
        let handle = handle();

        match dialect.build_send_message_request(&handle, "child".into(), "hi".into()) {
            yi_agent_store::ipc::IpcRequest::SendApplicationMessage {
                capability,
                recipient_task_id,
                ..
            } => {
                assert_eq!(capability, "cap-1");
                assert_eq!(recipient_task_id, "child");
            }
            other => panic!("an application must speak SendApplicationMessage, got {other:?}"),
        }

        match dialect.build_spawn_request(
            &handle,
            "objective".into(),
            "read_only".into(),
            Some("small".into()),
            Some("/tmp/ws".into()),
            Some("read-only".into()),
            Some("fork-2".into()),
            Some(yi_agent_core::subagent::SubagentRole::Explore),
        ) {
            yi_agent_store::ipc::IpcRequest::SpawnApplicationChild {
                capability,
                thread_id,
                model,
                workdir,
                sandbox,
                fork_token,
                subagent_role,
                ..
            } => {
                assert_eq!(capability, "cap-1");
                assert_eq!(thread_id.as_deref(), Some("thread-9"));
                assert_eq!(model.as_deref(), Some("small"));
                assert_eq!(workdir.as_deref(), Some("/tmp/ws"));
                assert_eq!(sandbox.as_deref(), Some("read-only"));
                assert_eq!(fork_token.as_deref(), Some("fork-2"));
                assert_eq!(
                    subagent_role,
                    Some(yi_agent_core::subagent::SubagentRole::Explore)
                );
            }
            other => panic!("an application must speak SpawnApplicationChild, got {other:?}"),
        }
    }

    /// The sandbox a coding child inherits is dialect-dependent by design: a
    /// worker has a fixed mode, an application reads its controller live.
    #[test]
    fn the_effective_sandbox_is_resolved_per_dialect() {
        assert_eq!(
            DelegationDialect::worker(yi_agent_tools::SandboxMode::ReadOnly).effective_sandbox(),
            yi_agent_tools::SandboxMode::ReadOnly
        );
        assert_eq!(
            DelegationDialect::application(controller(), None).effective_sandbox(),
            yi_agent_tools::SandboxMode::WorkspaceWrite
        );
    }

    fn thread_root() -> Arc<crate::thread_root::ThreadRoot> {
        let handle = handle();
        crate::thread_root::ThreadRoot::from_handle(
            crate::binding::RuntimeBinding::fixed(handle.clone()),
            crate::AttachedRoot {
                session_id: handle.session_id.clone(),
                task_id: handle.task_id.clone(),
                capability: handle.capability.clone(),
                workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                    lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                    repository_root: handle.workspace_root.clone(),
                    path: handle.workspace_root.clone(),
                    branch: String::new(),
                    parent_branch: String::new(),
                    base_commit: String::new(),
                },
            },
        )
    }

    /// `send_message` is the one tool whose model-facing text is deliberately
    /// *per dialect*; this pins both halves so a future merge cannot quietly
    /// hand one host the other's prompt.
    #[test]
    fn the_send_message_contract_differs_per_dialect() {
        let root = thread_root();
        let worker = DaemonSendMessageTool {
            root: Arc::clone(&root),
            dialect: DelegationDialect::worker(yi_agent_tools::SandboxMode::ReadOnly),
        };
        let application = DaemonSendMessageTool {
            root,
            dialect: DelegationDialect::application(controller(), None),
        };

        assert_eq!(worker.name(), "send_message");
        assert_eq!(application.name(), "send_message");
        assert_eq!(
            worker.description(),
            "Send a structured message to a direct parent or child task."
        );
        assert_eq!(
            application.description(),
            "Send a direct message to an adjacent agent."
        );

        let worker_schema = worker.schema();
        assert_eq!(
            worker_schema["properties"]["recipient"]["description"],
            "Direct parent or child task ID."
        );
        assert_eq!(
            worker_schema["properties"]["message"]["description"],
            "Non-empty message body."
        );
        let application_schema = application.schema();
        assert_eq!(
            application_schema["properties"]["recipient"]["description"],
            "Recipient task ID."
        );
        assert_eq!(
            application_schema["properties"]["message"]["description"],
            "Message body."
        );
        // Each dialect keeps its own required set and closed-object stance.
        for schema in [&worker_schema, &application_schema] {
            assert_eq!(schema["required"], json!(["recipient", "message"]));
            assert_eq!(schema["additionalProperties"], json!(false));
        }
    }

    /// Only the worker dialect insists the recipient parses as a task UUID;
    /// it must reject before ever touching the daemon.
    #[tokio::test]
    async fn only_the_worker_dialect_rejects_a_non_uuid_recipient() {
        let root = thread_root();
        let worker = DaemonSendMessageTool {
            root: Arc::clone(&root),
            dialect: DelegationDialect::worker(yi_agent_tools::SandboxMode::ReadOnly),
        };
        let rejected = worker
            .call(json!({ "recipient": "not-a-uuid", "message": "hi" }))
            .await;
        assert!(rejected.is_error);
        assert!(
            format!("{:?}", rejected.content).contains("recipient must be a task UUID"),
            "worker must reject a non-UUID recipient, got {:?}",
            rejected.content
        );

        // The application dialect does not run that check: with an unreachable
        // runtime its failure is the daemon connection, never the UUID verdict.
        let application = DaemonSendMessageTool {
            root,
            dialect: DelegationDialect::application(controller(), None),
        };
        let attempted = application
            .call(json!({ "recipient": "not-a-uuid", "message": "hi" }))
            .await;
        let rendered = format!("{:?}", attempted.content);
        assert!(
            !rendered.contains("recipient must be a task UUID"),
            "application must not apply the worker UUID rule, got {rendered}"
        );
    }

    /// One name, one description, one schema, both dialects.
    #[test]
    fn the_model_facing_spawn_contract_is_identical_across_dialects() {
        let root = thread_root();
        let worker = DaemonSpawnAgentTool {
            root: Arc::clone(&root),
            dialect: DelegationDialect::worker(yi_agent_tools::SandboxMode::ReadOnly),
            caller: CallerContext::unbound(),
        };
        let application = DaemonSpawnAgentTool {
            root,
            dialect: DelegationDialect::application(controller(), None),
            caller: CallerContext::unbound(),
        };
        assert_eq!(worker.name(), application.name());
        assert_eq!(worker.description(), application.description());
        assert_eq!(worker.schema(), application.schema());
    }
}
