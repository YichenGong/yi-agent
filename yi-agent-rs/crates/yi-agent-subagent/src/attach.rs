//! Client half of the local subagent runtime: start (or join) the daemon for a
//! project, attach an application root, then activate and detach it.
//!
//! The TUI and the desktop app-server both drive the same daemon contract, so
//! both go through here rather than each inventing their own bring-up.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use yi_agent_core::subagent::worker::AgentWorkerFactory;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_store::ipc::{Daemon, IpcError, IpcErrorCode, IpcResponse, send_request};

use crate::AttachedRoot;

/// Why a runtime could not be brought up. Every field is diagnostics for the
/// trace: delegation is optional, so none of them reaches the user as an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachFailure {
    /// The bring-up step that failed: `runtime directory`, `worker factory`,
    /// `daemon start`, or `attach`.
    pub stage: &'static str,
    pub cause: String,
    /// Whether the same call could plausibly succeed later.
    ///
    /// Callers cache failures so a doomed bring-up is not re-run on every
    /// thread, but a *transient* failure must never be cached: on 2026-11-01 the
    /// desktop's first attach raced the daemon's bind, got ENOENT, and the
    /// cached `Err` left every later thread in that process without
    /// `spawn_agent` until the app was restarted. Only failures that no retry
    /// can fix -- a missing catalogue, an unusable runtime directory, a rejected
    /// attachment -- are permanent.
    pub retryable: bool,
}

impl AttachFailure {
    /// A failure that another attempt cannot fix (a bad directory, an
    /// unreadable catalogue, a rejection by the daemon).
    pub fn new(stage: &'static str, cause: impl std::fmt::Display) -> Self {
        Self {
            stage,
            cause: cause.to_string(),
            retryable: false,
        }
    }

    /// A failure that is only about *when* the call happened: the peer's socket
    /// was not there yet, or the daemon was still coming up. The caller should
    /// wait and try again, and must not cache the miss.
    pub fn transient(stage: &'static str, cause: impl std::fmt::Display) -> Self {
        Self {
            stage,
            cause: cause.to_string(),
            retryable: true,
        }
    }
}

impl std::fmt::Display for AttachFailure {
    /// `stage: cause` -- the shape the desktop's trace line has always used.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.stage, self.cause)
    }
}

/// A project's attached runtime. Dropping it releases the embedded daemon (when
/// this process started one) but never detaches the root: callers detach
/// explicitly, because detaching is a durable state change.
pub struct AttachedProjectRuntime {
    pub socket_path: PathBuf,
    /// The Git checkout the delegation tools resolve their workdir against.
    pub workspace_root: PathBuf,
    /// The project directory the root was attached for.
    pub project_root: PathBuf,
    pub attached_root: AttachedRoot,
    /// Held only when this process started the daemon.
    pub embedded_daemon: Option<Daemon>,
    /// 插件监督句柄：本进程起了 daemon 才真的监督，借用别人的则空转。
    /// 生命周期交给 Drop，随 binding 一起结束。
    // Held only for its Drop side effect (it stops supervision when dropped);
    // the value itself is never read.
    #[allow(dead_code)]
    supervisor: yi_agent_runtime::supervise::SuperviseHandle,
}

impl AttachedProjectRuntime {
    /// An attached runtime that owns nothing, for plan-level tests.
    ///
    /// `supervisor` is private because only this module may decide who supervises
    /// a daemon; tests still need a value that drops cleanly (`idle` stops
    /// nothing), so the constructor lives here instead of being widened.
    #[cfg(test)]
    pub(crate) fn detached_for_test(directory: &Path, attached_root: crate::AttachedRoot) -> Self {
        Self {
            socket_path: directory.join("runtime.sock"),
            workspace_root: directory.to_path_buf(),
            project_root: directory.to_path_buf(),
            attached_root,
            embedded_daemon: None,
            supervisor: yi_agent_runtime::supervise::idle(),
        }
    }
}

/// The project-local runtime directory. The TUI's slash commands, the CLI, the
/// app-server and the desktop shell all resolve through `yi-agent-lifecycle`, so
/// they cannot disagree -- including for a git linked worktree, which shares the
/// runtime of the checkout it was branched from.
pub fn project_runtime_directory(workdir: &Path) -> PathBuf {
    yi_agent_lifecycle::scope::runtime_directory(workdir)
}

/// Records the project-local state root in the shared git exclude.
///
/// Creating `<workdir>/.yi-agent/` dirties a checkout that does not already
/// ignore it, and a dirty parent is exactly what makes the first delegation
/// fail. Must run *before* the daemon creates that directory. A non-git or
/// unreadable workdir is a no-op: the exclusion is a convenience, never a
/// precondition the caller has to satisfy.
pub fn ignore_project_local_runtime_state(workdir: &Path) {
    let state_root = workdir.join(".yi-agent");
    let service = yi_agent_tools::worktree::WorktreeService::new();
    if let Err(error) = service.ignore_project_path(&state_root) {
        tracing::debug!(
            error = %error,
            workdir = %workdir.display(),
            "could not record the project-local runtime state in git exclude"
        );
    }
}

/// Builds the daemon-side worker factory for `cfg` (provider, skills-only
/// registry, sandbox, project workspace).
///
/// The child's model and credentials come from the machine catalog's
/// `subagent_model` entry, falling back to the global default, and finally to
/// `cfg` itself when neither is configured (see [`build_worker_factory`]).
///
/// `models_path` is passed in rather than resolved from `$HOME` here, so the
/// app-server injects the *same* catalog its `model/*` RPCs read and a test can
/// isolate one without mutating process-wide state. Pass
/// `yi_agent_runtime::models::models_path()` for the production location.
pub fn worker_factory(
    cfg: &RuntimeConfig,
    runtime_socket: PathBuf,
    models_path: &Path,
) -> anyhow::Result<std::sync::Arc<dyn AgentWorkerFactory>> {
    worker_factory_with_binding(cfg, runtime_socket, models_path, None)
}

/// [`worker_factory`], plus the process-wide live-settings binding.
///
/// Every worker this factory starts adopts the same shared settings source, so a
/// runtime-settings save reaches an already-running worker at its next safe
/// point instead of at the next delegation. `None` is byte-for-byte today's
/// static behaviour.
///
/// The binding is handed over only after the factory's catalog is configured,
/// so the composer used for a live refresh is the one that rendered the static
/// prompt -- that is what keeps the stable context identical across a save.
pub fn worker_factory_with_binding(
    cfg: &RuntimeConfig,
    runtime_socket: PathBuf,
    models_path: &Path,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> anyhow::Result<std::sync::Arc<dyn AgentWorkerFactory>> {
    let mut factory = build_worker_factory(
        cfg,
        runtime_socket,
        &yi_agent_runtime::models::load_catalog_from(models_path),
        models_path,
    )?;
    if let Some(binding) = binding {
        factory = factory.with_live_settings(cfg.clone(), binding);
    }
    Ok(std::sync::Arc::new(factory))
}

/// Builds the factory from an already-loaded catalog.
///
/// The catalog is a parameter, never re-read from `HOME` here, so a test (or a
/// caller that already holds one) resolves the same way the process does without
/// mutating process-wide environment state.
fn build_worker_factory(
    cfg: &RuntimeConfig,
    runtime_socket: PathBuf,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    models_path: &Path,
) -> anyhow::Result<crate::DaemonAgentWorkerFactory> {
    use std::sync::Arc;

    // The child runs on the catalog's `subagent_model` entry (falling back to the
    // global default); with no entry at all the process cfg is used unchanged.
    let effective = yi_agent_runtime::models::resolve_effective(
        cfg,
        catalog,
        catalog.subagent_model.as_deref(),
    );
    let effective = &effective;
    let provider = yi_agent_runtime::bootstrap::build_provider(effective)?;
    // Skills-only registry: the worker's deliberate contract is to NOT register
    // builtin/process tools here (the recovery path adds its own workspace-rooted
    // set, and the worker start call adds its own).
    let prompt = yi_agent_runtime::bootstrap::build_prompt_setup(effective)?;
    let catalog = prompt.catalog;
    let mut registry = yi_agent_core::ToolRegistry::new();
    if let Some(skills) = &prompt.skills {
        registry.register(Arc::new(yi_agent_tools::SkillTool::new(skills.clone())));
    }
    let agent_config =
        yi_agent_runtime::bootstrap::build_agent_config(effective, prompt.system_prompt);
    Ok(crate::DaemonAgentWorkerFactory::new(
        provider,
        Arc::new(registry),
        agent_config,
        runtime_socket,
    )
    .with_catalog(catalog)
    // Recovery must inspect the same worktree ordinary builtin tools use.
    .with_sandbox(effective.sandbox, effective.sandbox_writable_roots.clone())
    .with_workspace(effective.workdir.clone())
    // The configured capacity must reach the coordinator; without this the
    // factory reports the trait default and the env var is inert.
    .with_max_resident_subagents(effective.max_resident_subagents)
    // Same reasoning for the direct-child limit: skipping this silently yields
    // the trait default and makes YI_AGENT_MAX_DIRECT_CHILDREN inert.
    .with_max_direct_children(usize::from(effective.max_direct_children))
    // 本次新增：装刷新器，使 daemon 跟随 models.json 的运行期变更。
    .with_catalog_watcher(
        cfg.clone(),
        yi_agent_runtime::models::CatalogWatcher::new(models_path.to_path_buf()),
    ))
}

/// Test-only seam: build the concrete factory from an explicit catalog path so a
/// test can read its resolved values without going through the trait object.
#[cfg(test)]
fn worker_factory_with_catalog(
    cfg: &RuntimeConfig,
    runtime_socket: PathBuf,
    catalog_path: &Path,
) -> anyhow::Result<crate::DaemonAgentWorkerFactory> {
    build_worker_factory(
        cfg,
        runtime_socket,
        &yi_agent_runtime::models::load_catalog_from(catalog_path),
        catalog_path,
    )
}

/// Starts (or joins) the project daemon and attaches an application root.
///
/// `runtime_dir` is passed in rather than derived from the environment, so a
/// caller (and a test) can isolate one project's runtime without mutating
/// process-wide state. Pass `project_runtime_directory(&cfg.workdir)` for the
/// default location.
///
/// `models_path` is passed in for the same reason: the daemon's worker factory
/// resolves the subagent model from the machine catalog, and whoever brings the
/// runtime up must point it at the *same* catalog its own `model/*` surface
/// reads (see [`worker_factory`]). Pass `models::models_path()` for production.
pub fn attach_project_runtime(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    attach_project_runtime_with_environment(cfg, runtime_dir, models_path, None, None)
}

/// [`attach_project_runtime`], plus the caller's live-settings binding.
///
/// An *embedded* daemon runs inside this process, so its worker factory is built
/// right here and can be handed the same shared settings source every session
/// uses. Without it, a subagent worker started before a save would keep running
/// the values it was built with until the next delegation.
///
/// A *managed* daemon is a separate process: nothing in memory crosses that
/// boundary, and that process resolves the same `settings.json` itself (see
/// `run_internal_daemon`). Passing a binding here is therefore only meaningful
/// for the embedded policy, and harmless otherwise -- the factory this builds is
/// simply never used.
pub fn attach_project_runtime_with_binding(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    attach_project_runtime_with_environment_and_binding(
        cfg,
        runtime_dir,
        models_path,
        None,
        None,
        binding,
    )
}

/// [`attach_project_runtime`] 的可注入版本：`flags_path` 覆盖 `flags.json` 的位置，
/// `build_kind` 覆盖监督器读开关时用的构建类型。
///
/// 存在的理由与 `yi_agent_runtime::supervise::for_daemon_ownership_with_environment`
/// 相同：集成测试编译的是普通 lib，没有 `#[cfg(test)]` 分支可用，而测试二进制的
/// 构建类型恒为 `release`——`release` 下开关一律读成关，监督器便永远不起插件。
/// 生产两条入口都传 `None`，语义与原来逐字一致。
pub fn attach_project_runtime_with_environment(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    flags_path: Option<PathBuf>,
    build_kind: Option<&str>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    attach_project_runtime_with_environment_and_binding(
        cfg,
        runtime_dir,
        models_path,
        flags_path,
        build_kind,
        None,
    )
}

/// [`attach_project_runtime_with_environment`] plus the caller's binding.
///
/// The two seams exist for the same reason as their binding-less twins: tests
/// need to override the flags location and the build kind. The binding rides
/// along unchanged into the worker factory.
pub fn attach_project_runtime_with_environment_and_binding(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    flags_path: Option<PathBuf>,
    build_kind: Option<&str>,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    let database = runtime_dir.join("runtime.sqlite");
    let socket_path = yi_agent_store::ipc::socket_path_for(&runtime_dir)
        .map_err(|error| AttachFailure::new("runtime directory", error))?;
    // Record the project-local state before the daemon creates it, otherwise the
    // root provisioning sees a checkout dirtied by our own store.
    ignore_project_local_runtime_state(&cfg.workdir);
    let factory = worker_factory_with_binding(cfg, socket_path.clone(), models_path, binding)
        .map_err(|error| AttachFailure::new("worker factory", error))?;
    // A host that drives a conversation claims the fenced contract, so its daemon
    // is started with turn enforcement on. The IPC test constructors keep the old
    // answer: they assert budgets and delivery, not this gate.
    let embedded_daemon = match Daemon::start_with_factory_enforcing_session_turns(
        &runtime_dir,
        &database,
        factory,
    ) {
        Ok(daemon) => Some(daemon),
        Err(IpcError::AlreadyRunning { .. }) => None,
        Err(error) => return Err(AttachFailure::new("daemon start", error)),
    };
    // The startup sweep reclaims tasks whose owning root is gone, and whoever
    // owns the terminal announces the count: `main.rs` prints the historical
    // line for `daemon serve` and headless runs, and the TUI renders a
    // transcript notice. This shared path has no terminal contract -- it serves
    // the desktop's app-server -- so the count would otherwise vanish with no
    // way to tell "the sweep tidied up leftovers" from "it reclaimed nothing".
    // Record it instead of writing to a stream this process does not own.
    if let Some(daemon) = &embedded_daemon {
        let reclaimed = daemon.reclaimed_orphans();
        if reclaimed > 0 {
            tracing::info!(reclaimed, "reclaimed orphaned subagent tasks");
        }
    }
    let idempotency_key = format!(
        "project:{}:{}:{}",
        std::process::id(),
        cfg.workdir.display(),
        uuid::Uuid::new_v4()
    );
    let response = send_request(
        &socket_path,
        yi_agent_store::ipc::IpcRequest::AttachApplicationRoot {
            idempotency_key,
            workspace: cfg.workdir.clone(),
            // This attach path carries no linked roots, so the root session
            // stays single-root -- today's behavior, byte for byte.
            extra_roots: Vec::new(),
            // An embedded daemon has no guardian and no managed attach, so it has
            // nothing to attribute this root to beyond the key itself.
            client_run_id: None,
        },
    )
    .map_err(|error| match &error {
        // A peer that holds the instance lock but has not bound its socket yet
        // is *starting*, not broken: report it as transient so the caller waits
        // instead of caching a miss.
        IpcError::Io(io) if is_startup_io(io) => AttachFailure::transient("attach", error),
        _ => AttachFailure::new("attach", error),
    })?;
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        workspace,
    } = response
    else {
        return Err(AttachFailure::new("attach", describe_rejection(&response)));
    };
    // 借用了别人的 daemon 就不监督：监督者应是那个真正拥有 daemon 的进程。
    let owns_daemon = embedded_daemon.is_some();
    Ok(AttachedProjectRuntime {
        socket_path,
        workspace_root: workspace.path.clone(),
        project_root: cfg.workdir.clone(),
        attached_root: AttachedRoot {
            session_id,
            task_id: root_task_id,
            capability: message_capability,
            workspace,
        },
        embedded_daemon,
        supervisor: yi_agent_runtime::supervise::for_daemon_ownership_with_environment(
            &cfg.workdir,
            &runtime_dir,
            owns_daemon,
            flags_path,
            build_kind,
        ),
    })
}

/// Turns a rejected attach response into one actionable line for the trace.
///
/// A raw `{response:?}` dump buries the real cause (for example a dirty
/// checkout) behind `Error { code: InvalidState, message: Some(...) }`, which
/// reads like an internal admission fault rather than the local git state the
/// user can fix.
fn describe_rejection(response: &IpcResponse) -> String {
    match response {
        IpcResponse::Error {
            code,
            message: Some(message),
        } => format!("daemon rejected the runtime attachment: {code}: {message}"),
        IpcResponse::Error {
            code,
            message: None,
        } => {
            format!("daemon rejected the runtime attachment: {code}")
        }
        other => format!("daemon rejected the runtime attachment: {other:?}"),
    }
}

/// Activates the root with the user's objective. Idempotent: an already running
/// root answers `Ok`.
pub fn activate_root(
    socket_path: &Path,
    root: &AttachedRoot,
    objective: &str,
) -> Result<(), String> {
    let response = send_request(
        socket_path,
        yi_agent_store::ipc::IpcRequest::ActivateApplicationRoot {
            session_id: root.session_id.clone(),
            root_task_id: root.task_id.clone(),
            capability: root.capability.clone(),
            objective: objective.to_owned(),
        },
    )
    .map_err(|error| error.to_string())?;
    match response {
        IpcResponse::ApplicationRootActivated => Ok(()),
        other => Err(format!("daemon rejected the runtime activation: {other:?}")),
    }
}

/// Detaches the root. Best effort: a failure is a trace line, never an error
/// that could mask the reason the process is winding down.
pub fn detach_root(socket_path: &Path, root: &AttachedRoot) {
    let response = send_request(
        socket_path,
        yi_agent_store::ipc::IpcRequest::DetachApplicationRoot {
            session_id: root.session_id.clone(),
            root_task_id: root.task_id.clone(),
            capability: root.capability.clone(),
        },
    );
    if let Err(error) = response {
        tracing::warn!(%error, "could not detach the application root");
    }
}

/// How reachable and healthy the project runtime is.
///
/// `Unknown` is deliberately separate: a permission error or an exhausted file
/// descriptor table is not "the daemon died", and must never trigger a takeover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeProbe {
    /// Answered a read-only `Status` normally.
    Healthy,
    /// Listening, but answers `internal` -- alive yet unusable (see the TUI's
    /// `replace_wedged_daemon`), so it must be retired and replaced.
    Wedged,
    /// The socket is gone or nobody is accepting on it.
    Dead,
    /// Any other outcome. Never taken over; the caller degrades as before.
    Unknown,
}

/// What a daemon's `Status` frame says about live settings apply.
///
/// Separate from [`RuntimeProbe`] on purpose: "is the daemon usable" and "will
/// my save reach work already in flight" are different questions with different
/// consequences. An old daemon is perfectly usable -- it just only applies a
/// save to work that has not started yet, and callers must say so rather than
/// promise a hot reload they will not get.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveApplyProbe {
    /// The daemon reports a live-apply version this client understands.
    Supported,
    /// The daemon answered `Status` but did not advertise the capability.
    Unsupported,
    /// The daemon could not be asked (dead socket, error frame, no answer).
    Unknown,
}

/// Asks a runtime socket whether it applies settings to in-flight work.
///
/// Uses the same read-only `Status` request as [`probe_runtime`], so it costs
/// one round trip and has no side effects. A missing field is the normal case
/// for an older daemon, not an error: the frame parses and the capability is
/// simply absent.
pub fn probe_live_apply(socket_path: &std::path::Path) -> LiveApplyProbe {
    match send_request(socket_path, yi_agent_store::ipc::IpcRequest::Status) {
        Ok(yi_agent_store::ipc::IpcResponse::Status {
            live_apply_version, ..
        }) => match live_apply_version {
            Some(version) if version >= yi_agent_store::ipc::LIVE_APPLY_VERSION => {
                LiveApplyProbe::Supported
            }
            // Present but older than what this client implements: the daemon
            // speaks the feature, this binary does not know that dialect. Treat
            // as unsupported rather than pretending to understand it.
            Some(_) => LiveApplyProbe::Unsupported,
            None => LiveApplyProbe::Unsupported,
        },
        Ok(_) | Err(_) => LiveApplyProbe::Unknown,
    }
}

/// Probes a runtime socket with the cheapest read-only request a daemon serves.
///
/// `Status` creates no session and writes no attachment, so probing is free of
/// side effects. A wedged daemon fails it exactly as it fails everything else.
pub fn probe_runtime(socket_path: &std::path::Path) -> RuntimeProbe {
    match send_request(socket_path, yi_agent_store::ipc::IpcRequest::Status) {
        Ok(yi_agent_store::ipc::IpcResponse::Status { .. }) => RuntimeProbe::Healthy,
        Ok(yi_agent_store::ipc::IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::Internal,
            ..
        }) => RuntimeProbe::Wedged,
        Ok(_) => RuntimeProbe::Unknown,
        Err(yi_agent_store::ipc::IpcError::Io(error)) if is_dead_io(&error) => RuntimeProbe::Dead,
        Err(_) => RuntimeProbe::Unknown,
    }
}

/// Whether a *connect* failure means "no live daemon", as opposed to "we were
/// not allowed to find out".
///
/// Only errors that can come out of `connect`/the very first read of a socket
/// that never had a peer belong here. `TimedOut`/`WouldBlock` must not: an
/// expired read deadline proves the peer *accepted* the connection and then
/// stayed quiet, which is a busy daemon, not a dead one. The client normalises
/// macOS `EAGAIN` into `TimedOut`, so listing it here made a slow probe report
/// `Dead` -- and `ensure_owned_runtime` answers `Dead` by starting a
/// replacement daemon.
fn is_dead_io(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::NotFound
            | ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::BrokenPipe
            | ErrorKind::NotConnected
            | ErrorKind::UnexpectedEof
    )
}

/// How long a caller waits for a peer daemon that holds the instance lock but
/// has not bound its socket yet.
///
/// `Daemon::start` proves liveness with an exclusive `flock`, then deletes the
/// stale socket node and binds a fresh one. A caller that loses the lock race
/// sees `AlreadyRunning` *and* a socket path that may not exist yet: connecting
/// then fails with ENOENT even though a daemon is starting. Waiting is the only
/// correct answer -- treating it as "dead" is what stranded the desktop's
/// delegation tools on 2026-11-01.
const PEER_START_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the wait above re-probes the socket.
const PEER_START_POLL: Duration = Duration::from_millis(25);

/// How long a project attach keeps retrying while the daemon answers
/// `AuthorityDenied`.
///
/// The refusal has two causes that look identical on the wire: a guardian that
/// never vouched for this client, and a `ClientLeased` still travelling the
/// lifeline. The second resolves itself in milliseconds *when the shell is warm*,
/// so this number alone would be enough -- but it is not the whole story on a cold
/// start, where the guardian is still forking and the daemon is still coming up
/// (that window is [`MANAGED_START_BUDGET`], 30 s). A fixed 5 s raced against it
/// and lost, and losing once was enough to leave the conversation without
/// `spawn_agent` for the rest of the process.
///
/// So this is now a *floor*, not the budget: callers that know the real bring-up
/// window pass their own deadline, and the wait is that deadline clamped to never
/// be shorter than this. A guardian that genuinely never vouched still fails,
/// because it keeps answering the same refusal until whatever budget runs out.
const ATTACH_AUTHORITY_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the authority wait above re-sends the attach.
const ATTACH_AUTHORITY_POLL: Duration = Duration::from_millis(50);

/// Whether a failed `attach` request can only be about the peer's startup window
/// (the socket was not bound yet, or the daemon was still initialising).
fn is_startup_io(error: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

/// Waits until `deadline` for the peer's socket to stop answering `Dead`.
///
/// Returns as soon as the probe is no longer `Dead`: a `Healthy` daemon can be
/// attached, and `Unknown`/`Wedged` are real answers the caller must see rather
/// than keep waiting on. Returns `false` only when the budget ran out with the
/// socket still missing, which is when the failure is genuine.
fn wait_for_peer_socket(socket_path: &Path, deadline: Instant) -> bool {
    loop {
        if probe_runtime(socket_path) != RuntimeProbe::Dead {
            return true;
        }
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(PEER_START_POLL.min(deadline - now));
    }
}

/// Starts, joins, or replaces the project daemon so *this* process ends up
/// owning a usable runtime.
///
/// Strategy B: a healthy daemon is adopted -- its owner keeps it, we never
/// steal it. Only a `Dead` socket (nobody listening) or a `Wedged` daemon
/// (alive but answering `internal`) is replaced, because those cannot serve us
/// and would only keep failing.
///
/// `Unknown` is not a takeover signal: it is returned as an `AttachFailure` so
/// the caller degrades exactly as it did before.
///
/// `models_path` is forwarded to [`attach_project_runtime`] so a replacement
/// daemon's worker factory resolves the subagent model from the caller's
/// catalog rather than re-reading `$HOME`.
pub fn ensure_owned_runtime(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    ensure_owned_runtime_with_binding(cfg, runtime_dir, models_path, None)
}

/// [`ensure_owned_runtime`], plus the caller's live-settings binding.
///
/// The binding is only ever consumed by a daemon started *inside this process*
/// (see [`attach_project_runtime_with_binding`]); it is threaded through the
/// retry loop so a bring-up that has to try again still hands the same source to
/// the factory it eventually builds.
pub fn ensure_owned_runtime_with_binding(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    let socket_path = yi_agent_store::ipc::socket_path_for(&runtime_dir)
        .map_err(|error| AttachFailure::new("runtime directory", error))?;
    match probe_runtime(&socket_path) {
        RuntimeProbe::Healthy => {}
        RuntimeProbe::Dead => {}
        RuntimeProbe::Wedged => {
            if !retire_if_wedged(&socket_path) {
                return Err(AttachFailure::new(
                    "daemon start",
                    "the local runtime answered `internal` and could not be retired",
                ));
            }
        }
        RuntimeProbe::Unknown => {
            return Err(AttachFailure::new(
                "daemon start",
                "the local runtime could not be probed",
            ));
        }
    }
    // `attach_project_runtime` already implements the three outcomes this
    // classification implies: a fresh start, a join on `AlreadyRunning`, or a
    // start over the socket node a dead daemon left behind.
    //
    // The one race it cannot handle on its own is a peer that already holds the
    // instance lock: we take the `AlreadyRunning` branch while that peer is
    // still between "lock acquired" and "socket bound", so the attach that
    // follows fails with ENOENT/ECONNREFUSED. Retry within a bounded budget --
    // the peer will either finish binding or never show up, and only then is
    // the failure real.
    let deadline = Instant::now() + PEER_START_TIMEOUT;
    loop {
        match attach_project_runtime_with_binding(
            cfg,
            runtime_dir.clone(),
            models_path,
            binding.clone(),
        ) {
            Ok(attached) => return Ok(attached),
            Err(failure) if failure.retryable => {
                // Do not spin: wait for the peer's socket to answer, then retry
                // the whole bring-up (which re-takes the lock and re-attaches).
                if !wait_for_peer_socket(&socket_path, deadline) {
                    return Err(failure);
                }
                // The socket can be up while the daemon is still refusing
                // requests; a retry loop tighter than the poll interval would
                // burn the whole budget in microseconds.
                std::thread::sleep(PEER_START_POLL);
            }
            Err(failure) => return Err(failure),
        }
    }
}

/// Brings up a project runtime according to `policy`.
///
/// This is the seam Task 18 adds. Both callers that used to reach
/// [`ensure_owned_runtime`] directly (the app-server's project attach and the
/// binding's repair path) now come through here, so switching the default is one
/// decision in one place rather than an edit at every call site.
///
/// The two branches differ in *who owns the daemon*, and that is not a detail:
///
/// * `Embedded` may start a daemon inside this process, so this process's exit can
///   take the runtime down. That is the historical behaviour and stays available
///   for a manual daemon and for an explicitly-chosen legacy runtime.
/// * `Managed` never starts a daemon here. It goes through the guardian, which owns
///   the daemon and every process group, so this process exiting cannot stop the
///   runtime another frontend is still using.
///
/// `expected` is the artifact the caller expects. It is `None` for the embedded
/// path, which has no version coordination to do, and required for the managed one:
/// a managed bring-up without an expectation cannot classify the runtime it finds,
/// and `Unknown` is deliberately not a licence to run work.
pub fn ensure_owned_runtime_with_policy(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    instance_home: &Path,
    policy: BringUpPolicy,
    expected: Option<&yi_agent_lifecycle::types::ArtifactIdentity>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    ensure_owned_runtime_with_policy_and_binding(
        cfg,
        runtime_dir,
        models_path,
        instance_home,
        policy,
        expected,
        None,
        None,
    )
}

/// [`ensure_owned_runtime_with_policy`], plus the caller's live-settings binding.
///
/// Only the embedded branch can use it: the managed branch starts a daemon in
/// its own process, which resolves the same `settings.json` itself.
#[allow(clippy::too_many_arguments)]
pub fn ensure_owned_runtime_with_policy_and_binding(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    instance_home: &Path,
    policy: BringUpPolicy,
    expected: Option<&yi_agent_lifecycle::types::ArtifactIdentity>,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    client_run_id: Option<&str>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    match policy {
        BringUpPolicy::Embedded => {
            ensure_owned_runtime_with_binding(cfg, runtime_dir, models_path, binding)
        }
        BringUpPolicy::Managed => {
            let Some(expected) = expected else {
                // A managed start that cannot say what it expects would have to guess
                // the version, and the whole point of the managed path is that the
                // guess is not silent. Refusing is the honest answer.
                return Err(AttachFailure::new(
                    "runtime bring-up",
                    "the managed policy needs the artifact identity this client expects, \
                     and none was supplied",
                ));
            };
            // A managed start may legitimately take longer than a single control
            // exchange: it forks a guardian, the guardian starts a daemon, and the
            // daemon has to answer. The budget matches the guardian's own start
            // allowance plus room for the attach that follows.
            let deadline = yi_agent_lifecycle::deadline::Deadline::after(MANAGED_START_BUDGET);
            attach_managed_project_runtime(
                cfg,
                runtime_dir,
                instance_home,
                expected,
                yi_agent_supervisors::lifecycle::bringup::BringUpIntent::Business,
                deadline,
                client_run_id,
            )
        }
    }
}

/// How long a managed bring-up may take, end to end.
///
/// The guardian's daemon start alone is allowed 20 s; another 10 s covers the
/// guardian fork itself, the coordination lock and the business attach. It is a
/// ceiling for a wedged path, not an expected duration -- a warm runtime answers in
/// milliseconds.
pub const MANAGED_START_BUDGET: Duration = Duration::from_secs(30);

/// Retires a *wedged* daemon (listening, but every request answers `internal`)
/// so a fresh `Daemon::start` can take over.
///
/// Returns `true` only when a `Stop` was accepted. Every other outcome --
/// including a healthy daemon or a `Stop` that could not be delivered -- returns
/// `false`, because such a daemon is not ours to replace. Shared by the TUI's
/// bring-up and the desktop's self-heal so both apply one rule.
pub fn retire_if_wedged(socket_path: &std::path::Path) -> bool {
    if probe_runtime(socket_path) != RuntimeProbe::Wedged {
        return false;
    }
    tracing::warn!(
        socket = %socket_path.display(),
        "local runtime answered `internal`; retiring it so this session can start a working one"
    );
    matches!(
        send_request(socket_path, yi_agent_store::ipc::IpcRequest::Stop),
        Ok(yi_agent_store::ipc::IpcResponse::Stopping)
    )
}

#[cfg(test)]
#[cfg(test)]
mod authority_budget_tests {
    use super::{ATTACH_AUTHORITY_TIMEOUT, MANAGED_START_BUDGET, authority_wait_budget};
    use std::time::Duration;

    /// The bug this guards: the wait used to be a fixed 5 s while a managed cold
    /// start is allowed 30 s. The attach therefore lost a race it had no business
    /// losing, and losing it once left the conversation without `spawn_agent`
    /// until the process restarted.
    #[test]
    fn a_cold_managed_start_is_not_shorter_than_the_bring_up_it_waits_on() {
        assert_eq!(
            authority_wait_budget(Some(MANAGED_START_BUDGET)),
            MANAGED_START_BUDGET,
            "the authority wait must be allowed to use the whole bring-up window"
        );
        assert!(
            MANAGED_START_BUDGET > ATTACH_AUTHORITY_TIMEOUT,
            "if the bring-up budget ever drops below the floor this test stops proving anything"
        );
    }

    /// An embedded caller has no deadline to offer, and must keep behaving exactly
    /// as it did: a genuine refusal still fails, promptly.
    #[test]
    fn an_unknown_budget_keeps_the_historical_floor() {
        assert_eq!(authority_wait_budget(None), ATTACH_AUTHORITY_TIMEOUT);
    }

    /// A caller whose budget is nearly gone must not have its wait collapsed to
    /// zero: "the peer is slow" is not "this refusal is final".
    #[test]
    fn a_nearly_spent_budget_keeps_the_floor() {
        assert_eq!(
            authority_wait_budget(Some(Duration::from_millis(10))),
            ATTACH_AUTHORITY_TIMEOUT
        );
        assert_eq!(
            authority_wait_budget(Some(Duration::ZERO)),
            ATTACH_AUTHORITY_TIMEOUT
        );
    }

    /// More than the floor is spent, not clamped back down to it.
    #[test]
    fn a_budget_above_the_floor_is_spent() {
        let generous = ATTACH_AUTHORITY_TIMEOUT + Duration::from_secs(7);
        assert_eq!(authority_wait_budget(Some(generous)), generous);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BringUpPolicy, RuntimeProbe, probe_runtime, project_runtime_directory, worker_factory,
    };
    use yi_agent_store::ipc::Daemon;

    /// A fixture identity: the mapping never inspects the fields, so only their
    /// presence is asserted.
    fn context_fixture(declared: bool) -> super::ManagedContext {
        super::ManagedContext {
            expected: yi_agent_lifecycle::types::ArtifactIdentity {
                build_id: "fixture-build".into(),
                display_version: "0.0.0".into(),
                executable: std::path::PathBuf::from("/usr/bin/true"),
                sha256: String::new(),
                schema_min: 1,
                schema_max: 1,
                handover_version: 1,
                business_protocol_min: 1,
                business_protocol_max: 1,
                capabilities: Vec::new(),
            },
            instance_home: std::path::PathBuf::from("/fixture/instance"),
            managed_frontend: declared,
        }
    }

    /// The precedence table must not depend on a process-global env var or the
    /// `OnceLock`: the pure half takes both inputs, so each case is independent.
    ///
    /// Phase 1 cut the declaration out of the decision: a declared frontend no
    /// longer selects anything of its own, so both the declared and undeclared rows
    /// land on `Embedded`. Only an explicit `YI_AGENT_BRINGUP=managed` still asks
    /// for the managed path, which the `(false, Some("managed"), ..)` row pins.
    #[test]
    fn effective_bringup_choice_preserves_context_and_overrides() {
        let cases = [
            (true, None, BringUpPolicy::Embedded),
            (false, None, BringUpPolicy::Embedded),
            (true, Some("embedded"), BringUpPolicy::Embedded),
            (false, Some("managed"), BringUpPolicy::Managed),
            (true, Some("invalid"), BringUpPolicy::Embedded),
            (false, Some("invalid"), BringUpPolicy::Embedded),
        ];
        for (declared, value, expected_policy) in cases {
            let context = context_fixture(declared);
            let choice = super::bringup_choice_from(value, Some(&context));
            assert_eq!(
                choice.policy, expected_policy,
                "declared={declared} value={value:?}"
            );
            // A policy carried without its identity would fail every later repair
            // with "needs the artifact identity" long after the launch looked fine.
            assert_eq!(
                choice.expected.as_ref(),
                Some(&context.expected),
                "expected must survive the mapping (declared={declared} value={value:?})"
            );
            assert_eq!(
                choice.instance_home.as_ref(),
                Some(&context.instance_home),
                "instance home must survive the mapping (declared={declared} value={value:?})"
            );
        }
        let absent = super::bringup_choice_from(None, None);
        assert_eq!(absent.policy, BringUpPolicy::Embedded);
        assert!(absent.expected.is_none());
        assert!(absent.instance_home.is_none());
    }

    /// A process that never installed a context may still be pinned by env, but it
    /// has no artifact identity to classify -- the fields stay absent so a managed
    /// bring-up refuses instead of guessing.
    #[test]
    fn a_contextless_process_carries_no_identity() {
        let choice = super::bringup_choice_from(Some("managed"), None);
        assert_eq!(choice.policy, BringUpPolicy::Managed);
        assert!(choice.expected.is_none());
        assert!(choice.instance_home.is_none());
    }

    /// A fully-populated config for the factory tests. Every field the resolved
    /// catalog entry could clobber is set to a recognizable "base" value so a
    /// test can tell the entry's value from the process cfg's.
    fn base_config(workdir: &std::path::Path) -> yi_agent_runtime::config::RuntimeConfig {
        yi_agent_runtime::config::RuntimeConfig {
            provider: "anthropic".into(),
            api_url: "https://api.anthropic.com".into(),
            api_key: String::new(),
            model: "base-model".into(),
            api_style: yi_agent_core::ApiStyle::Auto,
            reasoning_effort: None,
            max_turns: 4,
            max_resident_subagents: 8,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            workdir: workdir.to_path_buf(),
            system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            model_max_images: None,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::default(),
            sandbox_writable_roots: Vec::new(),
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: true,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
        }
    }

    /// Writes a models.json into a per-test temp dir and returns its path. The
    /// catalog is injected by path, so no test mutates the process `HOME`.
    fn catalog_file(dir: &std::path::Path, json: &str) -> std::path::PathBuf {
        let path = dir.join("models.json");
        std::fs::write(&path, json).unwrap();
        path
    }

    /// The factory must land the child on the catalog's `subagent_model` entry,
    /// not the process cfg's model: a worker running the global default model
    /// would ignore the user's dedicated (often cheaper) subagent choice.
    #[test]
    fn the_worker_uses_the_subagent_model_entry() {
        let directory = tempfile::TempDir::new().unwrap();
        let catalog_path = catalog_file(
            directory.path(),
            r#"{"models":[
                {"name":"A","provider":"anthropic","api_url":"https://a","model":"model-a","api_key":"key-a"},
                {"name":"S","provider":"openai","api_url":"https://s","model":"model-s","api_key":"key-s"}
            ],"default_model":"A","subagent_model":"S"}"#,
        );
        let cfg = base_config(directory.path());

        let factory = super::worker_factory_with_catalog(
            &cfg,
            directory.path().join("runtime.sock"),
            &catalog_path,
        )
        .expect("factory");

        assert_eq!(
            factory.worker_config_model("ignored"),
            "model-s",
            "the worker must run on the subagent_model entry, not the global default"
        );
    }

    /// With no `subagent_model`, the global default is the truthful choice, so
    /// the worker falls back to it rather than the process cfg.
    #[test]
    fn the_worker_falls_back_to_the_global_default() {
        let directory = tempfile::TempDir::new().unwrap();
        let catalog_path = catalog_file(
            directory.path(),
            r#"{"models":[
                {"name":"A","provider":"anthropic","api_url":"https://a","model":"model-a","api_key":"key-a"}
            ],"default_model":"A"}"#,
        );
        let cfg = base_config(directory.path());

        let factory = super::worker_factory_with_catalog(
            &cfg,
            directory.path().join("runtime.sock"),
            &catalog_path,
        )
        .expect("factory");

        assert_eq!(
            factory.worker_config_model("ignored"),
            "model-a",
            "without a subagent_model the global default must be used"
        );
    }

    /// An empty catalog (no default, no subagent) leaves the process cfg intact,
    /// which is the pre-catalog behavior every existing deployment relies on.
    #[test]
    fn the_worker_falls_back_to_the_process_cfg_without_a_catalog() {
        let directory = tempfile::TempDir::new().unwrap();
        let catalog_path = directory.path().join("missing-models.json");
        let cfg = base_config(directory.path());

        let factory = super::worker_factory_with_catalog(
            &cfg,
            directory.path().join("runtime.sock"),
            &catalog_path,
        )
        .expect("factory");

        assert_eq!(
            factory.worker_config_model("ignored"),
            "base-model",
            "no catalog entry must leave the process cfg's model in place"
        );
    }

    /// The public `worker_factory` must resolve against the catalog path it is
    /// handed, never `$HOME`.
    ///
    /// This is the seam the app-server relies on: its `model/*` RPCs read an
    /// injected `models_path`, and the worker factory a project's daemon starts
    /// must read that same file. Before this was a parameter the factory called
    /// `load_catalog()` (i.e. `$HOME`), so on any machine with a
    /// `subagent_model`/`default_model` entry the resolved provider silently
    /// diverged from the caller's `cfg` — which is exactly what turned three
    /// app-server delegation tests red on a host with a configured catalog.
    ///
    /// The two cases below are a pair: together they pin "the injected path
    /// decides" in *every* environment. With a configured `$HOME`, the second
    /// case fails on the old code (which would read that catalog and succeed);
    /// with an empty `$HOME`, the first case fails on the old code (which would
    /// find no catalog and reject `cfg`'s provider).
    #[test]
    fn the_public_worker_factory_reads_the_injected_catalog() {
        let directory = tempfile::TempDir::new().unwrap();
        // `cfg` names a provider `build_provider` rejects; the injected catalog
        // must override it with its `subagent_model` entry.
        let catalog_path = catalog_file(
            directory.path(),
            r#"{"models":[
                {"name":"S","provider":"openai","api_url":"https://s","model":"model-s","api_key":"key-s"}
            ],"subagent_model":"S"}"#,
        );
        let mut cfg = base_config(directory.path());
        cfg.provider = "isolated-placeholder".into();

        let factory =
            super::worker_factory(&cfg, directory.path().join("runtime.sock"), &catalog_path);

        assert!(
            factory.is_ok(),
            "the injected catalog's provider must win over cfg, got {:?}",
            factory.err().map(|e| e.to_string())
        );
    }

    /// The complement: with no catalog at the injected path, the factory must
    /// fall through to `cfg` (and reject this deliberately unknown provider)
    /// rather than reaching for the developer's real `$HOME`.
    #[test]
    fn the_public_worker_factory_never_falls_back_to_home() {
        let directory = tempfile::TempDir::new().unwrap();
        let mut cfg = base_config(directory.path());
        cfg.provider = "isolated-placeholder".into();

        let factory = super::worker_factory(
            &cfg,
            directory.path().join("runtime.sock"),
            &directory.path().join("missing-models.json"),
        );

        assert!(
            factory.is_err(),
            "a missing injected catalog must leave cfg in force, not read $HOME"
        );
    }

    /// The configured capacity must survive the trip through the factory: this
    /// is what makes `YI_AGENT_MAX_RESIDENT_SUBAGENTS` effective in the daemon
    /// instead of inert. A regression that drops the `with_max_resident_subagents`
    /// chain in `worker_factory` fails this with 64 against 8.
    #[test]
    fn the_configured_resident_capacity_reaches_the_worker_factory() {
        let directory = tempfile::TempDir::new().unwrap();
        let cfg = yi_agent_runtime::config::RuntimeConfig {
            provider: "anthropic".into(),
            api_url: "https://api.anthropic.com".into(),
            api_key: String::new(),
            model: "test-model".into(),
            api_style: yi_agent_core::ApiStyle::Auto,
            reasoning_effort: None,
            max_turns: 4,
            max_resident_subagents: 8,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            workdir: directory.path().to_path_buf(),
            system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            model_max_images: None,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::default(),
            sandbox_writable_roots: Vec::new(),
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: true,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
        };
        let socket = directory.path().join("runtime.sock");

        // A missing catalog keeps this test off the developer's real `$HOME`:
        // the capacity assertions do not depend on the resolved model.
        let factory = worker_factory(&cfg, socket, &directory.path().join("missing-models.json"))
            .expect("factory");

        assert_eq!(
            factory.max_resident_subagents(),
            8,
            "the configured capacity must reach the factory, not the trait default"
        );
    }

    /// The configured direct-child limit must survive the trip through the
    /// factory: this is what makes `YI_AGENT_MAX_DIRECT_CHILDREN` effective in
    /// the daemon instead of inert. A regression that drops the
    /// `with_max_direct_children` chain in `worker_factory` fails this with 4
    /// against 3.
    #[test]
    fn the_configured_direct_child_limit_reaches_the_worker_factory() {
        let directory = tempfile::TempDir::new().unwrap();
        let cfg = yi_agent_runtime::config::RuntimeConfig {
            provider: "anthropic".into(),
            api_url: "https://api.anthropic.com".into(),
            api_key: String::new(),
            model: "test-model".into(),
            api_style: yi_agent_core::ApiStyle::Auto,
            reasoning_effort: None,
            max_turns: 4,
            max_resident_subagents: 8,
            max_direct_children: 3,
            workdir: directory.path().to_path_buf(),
            system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            model_max_images: None,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::default(),
            sandbox_writable_roots: Vec::new(),
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: true,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
        };
        let socket = directory.path().join("runtime.sock");

        // Same as the capacity test: a missing catalog keeps this off `$HOME`.
        let factory = worker_factory(&cfg, socket, &directory.path().join("missing-models.json"))
            .expect("factory");

        assert_eq!(
            factory.max_direct_children(),
            3,
            "the configured limit must reach the factory, not the trait default"
        );
    }

    /// The daemon, the TUI and the app-server must land on one location, so
    /// this is the single place the default is spelled out.
    #[test]
    fn a_project_runtime_directory_is_workdir_local() {
        assert_eq!(
            project_runtime_directory(std::path::Path::new("/tmp/project-a")),
            std::path::PathBuf::from("/tmp/project-a/.yi-agent/runtime"),
        );
    }

    /// Two projects must never share a runtime: the socket and the SQLite store
    /// both hang off this path.
    #[test]
    fn two_projects_get_distinct_runtime_directories() {
        assert_ne!(
            project_runtime_directory(std::path::Path::new("/tmp/project-a")),
            project_runtime_directory(std::path::Path::new("/tmp/project-b")),
        );
    }

    /// A git linked worktree must share the main repository's runtime directory:
    /// the desktop shell only leases the main checkout's scope, so a worktree that
    /// opened its own runtime would start a daemon that never vouched for the
    /// sidecar and refused the attach with `authority_denied`.
    #[test]
    fn a_git_linked_worktree_shares_its_main_repository_runtime_directory() {
        if std::env::var_os("YI_AGENT_RUNTIME_DIR").is_some() {
            return;
        }
        let dir = tempfile::TempDir::new().unwrap();
        let main_repo = dir.path().join("repo");
        std::fs::create_dir_all(&main_repo).unwrap();

        let run_git = |cwd: &std::path::Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .expect("git must be installed for this test");
            assert!(status.success(), "git {args:?} failed in {cwd:?}");
        };
        run_git(&main_repo, &["init", "-q"]);
        run_git(&main_repo, &["config", "user.email", "test@example.com"]);
        run_git(&main_repo, &["config", "user.name", "Test"]);
        std::fs::write(main_repo.join("README.md"), "hello\n").unwrap();
        run_git(&main_repo, &["add", "README.md"]);
        run_git(&main_repo, &["commit", "-q", "-m", "init"]);

        let worktree = main_repo.join(".worktrees/kanban/card-1");
        run_git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "kanban/card-1",
                worktree.to_str().unwrap(),
            ],
        );

        let expected = yi_agent_lifecycle::scope::canonicalize_allowing_missing(&main_repo)
            .unwrap()
            .join(".yi-agent/runtime");
        assert_eq!(
            yi_agent_lifecycle::scope::canonicalize_allowing_missing(&project_runtime_directory(
                &worktree
            ))
            .unwrap(),
            expected,
            "a worktree must land on the main checkout's runtime directory"
        );
        assert_eq!(
            yi_agent_lifecycle::scope::canonicalize_allowing_missing(&project_runtime_directory(
                &main_repo
            ))
            .unwrap(),
            yi_agent_lifecycle::scope::canonicalize_allowing_missing(&project_runtime_directory(
                &worktree
            ))
            .unwrap(),
        );
    }

    /// A read deadline is not proof the daemon died.
    ///
    /// `probe_runtime` sends `Status` and waits for the reply. A read deadline
    /// firing means the connection was *accepted* and then stayed quiet: the
    /// daemon is alive and busy, which is the opposite of dead. Classifying it
    /// as `Dead` is not a harmless label -- `ensure_owned_runtime` answers `Dead`
    /// by starting a replacement daemon, which would tear the runtime out from
    /// under a delegation that is still running.
    ///
    /// The client now normalises a socket read deadline into `TimedOut` on every
    /// platform (macOS says `EAGAIN`), so `TimedOut` must not appear here.
    #[test]
    fn a_read_deadline_does_not_prove_a_daemon_is_dead() {
        use std::io::ErrorKind;
        for alive_but_slow in [ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            assert!(
                !super::is_dead_io(&std::io::Error::from(alive_but_slow)),
                "{alive_but_slow:?} means the peer accepted and then went quiet"
            );
        }
        for unreachable in [ErrorKind::NotFound, ErrorKind::ConnectionRefused] {
            assert!(
                super::is_dead_io(&std::io::Error::from(unreachable)),
                "{unreachable:?} means nobody is listening"
            );
        }
    }

    /// Nothing is listening: the socket path does not resolve to a live daemon,
    /// so the runtime must be reported dead rather than merely unhealthy.
    #[test]
    fn probe_reports_dead_without_a_socket() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("runtime.sock");
        assert_eq!(probe_runtime(&socket), RuntimeProbe::Dead);
    }

    /// A live daemon answers the read-only `Status` probe. This is the only
    /// outcome that must lead to reuse rather than replacement.
    #[test]
    fn probe_reports_healthy_on_status() {
        let runtime = tempfile::TempDir::new().unwrap();
        let database = runtime.path().join("runtime.sqlite");
        let daemon = Daemon::start(runtime.path(), &database).expect("daemon starts");
        let socket = yi_agent_store::ipc::socket_path_for(runtime.path()).unwrap();
        assert_eq!(probe_runtime(&socket), RuntimeProbe::Healthy);
        drop(daemon);
    }

    /// The attach path must actually spend the binding it is handed.
    ///
    /// A factory built with `None` is indistinguishable from one built with a
    /// source until a worker is spawned, so a dropped argument here would only
    /// show up as "saves do not reach subagents" in production. Assert on the
    /// concrete factory instead, and assert the *same* shared source survived,
    /// because a copy would stop seeing writes.
    #[test]
    fn the_attach_factory_keeps_the_live_settings_binding() {
        use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
        use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

        let directory = tempfile::TempDir::new().unwrap();
        let path = catalog_file(
            directory.path(),
            r#"{"models":[{"name":"S1","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-one","api_key":"k"}],"subagent_model":"S1"}"#,
        );
        let cfg = base_config(directory.path());
        let live = yi_agent_runtime::live_settings::LiveSettings::shared(
            directory.path().join("settings.json"),
        );
        let binding = RuntimeSettingsBinding {
            live: std::sync::Arc::clone(&live),
            sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
        };

        // 走生产装配路径，并保留具体类型以便断言内部字段。
        let factory = super::build_worker_factory(
            &cfg,
            directory.path().join("runtime.sock"),
            &yi_agent_runtime::models::load_catalog_from(&path),
            &path,
        )
        .expect("factory");
        assert!(
            !factory.has_live_settings_for_test(),
            "without a binding the factory must stay static"
        );

        let cfg_with_binding = cfg.clone();
        let factory = factory.with_live_settings(cfg_with_binding, binding);
        assert!(
            factory.has_live_settings_for_test(),
            "an attached factory must carry the live-settings source"
        );
    }

    /// 生产装配路径必须装上刷新器：改 `models.json` 的 `subagent_model` 后，
    /// 工厂解析出的模型必须跟着变（这是 daemon 侧对本次事故的直接回归门禁）。
    #[test]
    fn the_attached_worker_factory_follows_a_changed_catalog() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = catalog_file(
            directory.path(),
            r#"{"models":[
                {"name":"S1","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-one","api_key":"k"},
                {"name":"S2","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-two","api_key":"k"}
            ],"subagent_model":"S1"}"#,
        );
        let cfg = base_config(directory.path());
        let socket = directory.path().join("runtime.sock");

        // 走生产装配路径 `build_worker_factory`（返回具体类型，便于断言）。
        let factory = super::build_worker_factory(
            &cfg,
            socket,
            &yi_agent_runtime::models::load_catalog_from(&path),
            &path,
        )
        .expect("factory");
        assert_eq!(
            factory.resolved_model_for_test(),
            "model-one",
            "the factory must start from the on-disk catalog"
        );

        std::fs::write(
            &path,
            r#"{"models":[
                {"name":"S1","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-one","api_key":"k"},
                {"name":"S2","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-two","api_key":"k"}
            ],"subagent_model":"S2"}"#,
        )
        .unwrap();

        assert_eq!(
            factory.resolved_model_for_test(),
            "model-two",
            "changing models.json must take effect without restarting the daemon"
        );
    }

    /// 坏清单不得让工厂崩掉或清空配置：保留上一次可用值。
    #[test]
    fn the_attached_worker_factory_survives_a_corrupt_catalog() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = catalog_file(
            directory.path(),
            r#"{"models":[{"name":"S1","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-one","api_key":"k"}],"subagent_model":"S1"}"#,
        );
        let cfg = base_config(directory.path());
        let factory = super::build_worker_factory(
            &cfg,
            directory.path().join("runtime.sock"),
            &yi_agent_runtime::models::load_catalog_from(&path),
            &path,
        )
        .expect("factory");
        assert_eq!(factory.resolved_model_for_test(), "model-one");

        std::fs::write(&path, "{ broken").unwrap();
        assert_eq!(
            factory.resolved_model_for_test(),
            "model-one",
            "a corrupt catalog must keep the last known good model"
        );

        std::fs::write(
            &path,
            r#"{"models":[{"name":"S1","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"healed","api_key":"k"}],"subagent_model":"S1"}"#,
        )
        .unwrap();
        assert_eq!(
            factory.resolved_model_for_test(),
            "healed",
            "a fixed catalog must take effect on the next call"
        );
    }
    /// The mapping must be pure and pinned: flipping the default is a deliberate
    /// release decision, and a typo in the variable's value must not silently
    /// select the managed path.
    #[test]
    fn only_the_exact_managed_value_selects_managed() {
        assert_eq!(
            BringUpPolicy::from_value(Some("managed")),
            BringUpPolicy::Managed
        );
        assert_eq!(
            BringUpPolicy::from_value(Some("Managed")),
            BringUpPolicy::default_for_build()
        );
        assert_eq!(
            BringUpPolicy::from_value(Some("embedded")),
            BringUpPolicy::default_for_build()
        );
        assert_eq!(
            BringUpPolicy::from_value(None),
            BringUpPolicy::default_for_build()
        );
    }

    /// The default must stay embedded until flipping it is validated separately.
    #[test]
    fn the_build_default_is_embedded() {
        assert_eq!(BringUpPolicy::default_for_build(), BringUpPolicy::Embedded);
    }

    /// With no context installed the choice still names a policy but carries no
    /// expectation, which is exactly what makes a *managed* bring-up refuse
    /// rather than compare against an identity it invented.
    ///
    /// The installed branch is not asserted here: `OnceLock` is process-wide and
    /// every test in this binary shares it, so the result would depend on test
    /// order. The install path is covered where it matters instead -- the
    /// app-server rejects a managed bring-up that has no context.
    #[test]
    fn an_uninstalled_context_yields_no_expectation() {
        if crate::attach::managed_context().is_some() {
            return;
        }
        let choice = crate::attach::process_bringup_choice();
        assert!(choice.expected.is_none());
        assert!(choice.instance_home.is_none());
    }
}

// ---------------------------------------------------------------------------
// Managed bring-up
// ---------------------------------------------------------------------------

/// Which way a runtime is brought up.
///
/// The default stays the embedded path until the managed one has been through real
/// process validation (Task 18): switching the default here would make every user
/// the test of a path that has not run end to end yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BringUpPolicy {
    /// Today's behaviour: the caller may embed a daemon in its own process.
    Embedded,
    /// The one managed path: guardian, then the daemon under it.
    Managed,
}

impl BringUpPolicy {
    /// The policy this build uses by default.
    ///
    /// Deliberately `Embedded`. Flipping it is a separate, validated step, and
    /// doing it here would hide the choice inside a default that no test names.
    pub fn default_for_build() -> Self {
        Self::Embedded
    }

    /// The policy a frontend that would have declared itself managed uses.
    ///
    /// Phase 1 is embedded-only: no entry point -- the desktop sidecar, the TUI, a
    /// headless `run` -- asks the guardian to own its runtime any more, so this
    /// answers `Embedded` and agrees with [`Self::default_for_build`].
    ///
    /// Kept as a separate name rather than folded into the default so the caller
    /// that once selected the managed path stays explicit and reviewable. The managed
    /// path itself is not gone: `YI_AGENT_BRINGUP=managed` still selects it through
    /// [`Self::from_value`], which is what the managed integration suites use.
    pub fn for_managed_frontend() -> Self {
        Self::Embedded
    }

    /// Explicit selection, e.g. from an internal mode a test drives.
    pub fn from_env() -> Self {
        Self::from_value(std::env::var("YI_AGENT_BRINGUP").ok().as_deref())
    }

    /// The pure part of [`Self::from_env`], so the mapping can be tested without
    /// mutating a process-global variable every other test also reads.
    pub fn from_value(value: Option<&str>) -> Self {
        match value {
            Some("managed") => Self::Managed,
            _ => Self::default_for_build(),
        }
    }
}

/// The inputs a managed bring-up needs that only the *binary* can supply.
///
/// `ArtifactIdentity` carries the build id and executable that `yi-agent`'s build
/// script produced; `yi-agent-app-server` is a library the binary depends on, so it
/// cannot read them. Rather than thread two more parameters through every transport
/// and test-only entry point, the binary installs them once at startup, exactly like
/// the other process-wide facts this codebase already pins (`YI_AGENT_HOME`,
/// the model catalogue).
///
/// `None` here is not "unmanaged": the policy alone decides that. It means the
/// process never said what it is, so a *managed* bring-up has nothing to classify
/// against and must refuse rather than guess.
#[derive(Clone, Debug)]
pub struct ManagedContext {
    /// The artifact this process expects the runtime to be.
    pub expected: yi_agent_lifecycle::types::ArtifactIdentity,
    /// The instance home the scope is resolved against.
    pub instance_home: PathBuf,
    /// Whether the *entry point* this process is running has declared itself a
    /// managed frontend.
    ///
    /// This is not "a context exists": the binary installs a context for every
    /// command so the artifact identity is available everywhere, and `daemon`
    /// installs it too while deliberately owning its own runtime. The declaration
    /// is the entry point's own statement, and during the Phase 1 cutover it is
    /// `false` everywhere -- the TUI, a headless `run`, a shell-launched sidecar and
    /// a manual daemon all own an embedded runtime, so
    /// [`BringUpPolicy::for_managed_frontend`] no longer selects the managed path.
    /// The managed path stays reachable only through an explicit
    /// `YI_AGENT_BRINGUP=managed`.
    pub managed_frontend: bool,
}

static MANAGED_CONTEXT: std::sync::OnceLock<ManagedContext> = std::sync::OnceLock::new();

/// Installs the process-wide managed bring-up context.
///
/// Called by the `yi-agent` binary at startup. A second install is ignored: the
/// first one belongs to the process that is actually running, and silently
/// replacing it mid-flight would change what a later attach classifies against.
pub fn install_managed_context(context: ManagedContext) {
    let _ = MANAGED_CONTEXT.set(context);
}

/// The installed context, or `None` when this process never identified itself.
pub fn managed_context() -> Option<&'static ManagedContext> {
    MANAGED_CONTEXT.get()
}

/// Whether this process's entry point declared itself a managed frontend.
///
/// `false` covers both "an embedded entry point" and "nothing installed a
/// context": each means the same thing to a caller asking whether a
/// guardian-owned runtime is what this process uses, and neither is a claim that
/// a managed runtime exists.
///
/// Unattended daemon starters consult this. A managed frontend already has the
/// guardian's daemon, and starting an embedded one beside it makes the two fight
/// over one socket -- the loser exits, and a `managedReady` project becomes
/// unreachable, which reads to a user as "the delegation tools disappeared".
pub fn is_managed_frontend() -> bool {
    MANAGED_CONTEXT
        .get()
        .is_some_and(|context| context.managed_frontend)
}

/// The bring-up choice this process should use, assembled from the installed context.
///
/// One function so the two call sites (the app-server's project attach and the
/// binding's repair) cannot disagree about which policy or which expectation to use.
/// When no context was installed this still returns the policy, with `expected: None`
/// — which is precisely what makes a managed bring-up refuse instead of guess.
///
/// Precedence, in order:
///
/// 1. `YI_AGENT_BRINGUP` when set, in both directions: an operator can pin either
///    behaviour, and `managed` remains the only way to reach the managed path.
/// 2. The entry point's own declaration. During the Phase 1 cutover no entry point
///    declares itself managed, so [`BringUpPolicy::for_managed_frontend`] answers
///    `Embedded` and this rule no longer selects the managed path.
/// 3. [`BringUpPolicy::default_for_build`], which is also `Embedded`.
///
/// The order still matters for rule 1: an explicit selector must win in both
/// directions, and a context-presence rule (rather than an explicit declaration)
/// would sweep a manual `daemon` into a guardian-owned runtime it never asked for.
pub fn process_bringup_choice() -> crate::binding::BringUpChoice {
    bringup_choice_from(
        std::env::var("YI_AGENT_BRINGUP").ok().as_deref(),
        managed_context(),
    )
}

/// The pure half of [`process_bringup_choice`].
///
/// Takes both inputs explicitly so the precedence table can be tested without
/// mutating a process-global environment variable or the `OnceLock` every other
/// test in the binary also reads. The production caller is the only place that
/// reads either.
///
/// The mapping is the documented one: an explicit `YI_AGENT_BRINGUP` wins in both
/// directions; otherwise the entry point's declaration is consulted, which during
/// the Phase 1 cutover always resolves to embedded; then the build default.
pub fn bringup_choice_from(
    value: Option<&str>,
    context: Option<&ManagedContext>,
) -> crate::binding::BringUpChoice {
    let declared = context.is_some_and(|context| context.managed_frontend);
    let policy = match value {
        Some("managed") => BringUpPolicy::Managed,
        Some("embedded") => BringUpPolicy::Embedded,
        _ if declared => BringUpPolicy::for_managed_frontend(),
        _ => BringUpPolicy::default_for_build(),
    };
    match context {
        Some(context) => crate::binding::BringUpChoice {
            policy,
            expected: Some(context.expected.clone()),
            instance_home: Some(context.instance_home.clone()),
        },
        None => crate::binding::BringUpChoice {
            policy,
            expected: None,
            instance_home: None,
        },
    }
}

/// Attaches to a project's runtime through the managed bring-up path.
///
/// Difference from [`attach_project_runtime`]: it never starts a daemon in this
/// process. The guardian owns the daemon, so this process exiting cannot take the
/// runtime down while another frontend is still using it — which is the whole point
/// of the managed mode.
///
/// `expected` describes the artifact this caller wants. A runtime that answers with
/// anything else comes back as a version choice rather than being used silently.
/// The first half of a managed start: make sure a guardian-supervised runtime exists.
///
/// Split from the attach because a managed frontend must be a *frontend first*: the
/// lease has to exist, and the conversation's root has to be authorized, before any
/// attach is attempted. Attaching first would let a runtime the guardian knows nothing
/// about hand out a root, and the reclaim that follows would then target work it never
/// agreed to supervise.
///
/// Nothing here attaches a root or registers a client. It only answers "is a runtime
/// this build may use running there now".
pub fn prepare_managed_runtime(
    cfg: &RuntimeConfig,
    runtime_dir: &Path,
    instance_home: &Path,
    expected: &yi_agent_lifecycle::types::ArtifactIdentity,
    intent: yi_agent_supervisors::lifecycle::bringup::BringUpIntent,
    deadline: yi_agent_lifecycle::deadline::Deadline,
) -> Result<(), AttachFailure> {
    use yi_agent_supervisors::lifecycle::bringup::{
        BringUpResult, ensure_managed, scope_for_existing,
    };

    let scope = scope_for_existing(runtime_dir, &cfg.workdir, instance_home)
        .map_err(|error| AttachFailure::new("runtime scope", error))?;
    match ensure_managed(&scope, expected, intent, deadline) {
        Ok(BringUpResult::Connected { .. }) => Ok(()),
        Ok(BringUpResult::VersionChoiceRequired { identity }) => {
            // Not a failure to work around: the user has to choose. Reporting it as
            // a plain attach error would look like a bug rather than a decision.
            Err(AttachFailure::new(
                "runtime version",
                format!(
                    "the running runtime is build {} and differs from this client; \
                     it must be switched or temporarily accepted explicitly",
                    identity.daemon_build_id.as_deref().unwrap_or("unknown")
                ),
            ))
        }
        Ok(BringUpResult::ManualActionRequired { reason }) => {
            Err(AttachFailure::new("runtime bring-up", reason))
        }
        Err(error) => Err(AttachFailure::new("runtime bring-up", error)),
    }
}

/// Attaches one root with an authorization the caller already obtained.
///
/// The capability *is* the attach key on a managed daemon: it is what tells the daemon
/// whose root this is, and it is the only key it will attribute. A caller that invented
/// its own key here would be asking for an unattributed root, which a managed daemon
/// refuses -- so this entry point exists rather than a flag on the project attach.
pub fn attach_authorized_root(
    cfg: &RuntimeConfig,
    runtime_dir: &Path,
    capability: &str,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    attach_to_answer(
        cfg,
        runtime_dir,
        None,
        Some(capability.to_string()),
        None,
        None,
    )
}

pub fn attach_managed_project_runtime(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    instance_home: &Path,
    expected: &yi_agent_lifecycle::types::ArtifactIdentity,
    intent: yi_agent_supervisors::lifecycle::bringup::BringUpIntent,
    deadline: yi_agent_lifecycle::deadline::Deadline,
    // The App run this attach speaks for, when the caller knows one. A shell-launched
    // sidecar does (it comes off the authenticated `initialize`), and a managed
    // daemon needs it to attribute a *project* attach -- see `attach_to_answer`.
    client_run_id: Option<&str>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    prepare_managed_runtime(
        cfg,
        &runtime_dir,
        instance_home,
        expected,
        intent,
        deadline.clone(),
    )?;
    // No root capability here on purpose. This is the *project* attach: it opens the
    // connection a conversation will later attach its own root over. Minting or
    // carrying a root capability at this level is exactly the coupling this design
    // removes -- a project-wide credential would be the "pre-attach a root for the
    // whole project and hope every conversation inherits it" shape, and the daemon
    // would see one root shared by conversations that must not share one.
    //
    // What does travel is the *identity* of the run doing the attaching. The daemon
    // still requires one for a managed attach; without it this call was refused with
    // `no root authorization matches this capability`, which aborted delegation
    // setup at its first step and left `spawn_agent` unregistered.
    // What is left of the bring-up budget is what the authority wait may spend: the
    // lease can only arrive inside the window this call was allowed to start in.
    let remaining = deadline.remaining();
    attach_to_answer(
        cfg,
        &runtime_dir,
        // The managed path never owns the daemon, so it never supervises plugins.
        // It does know the instance home, so it passes it rather than letting the
        // attach re-derive it from the environment.
        Some(instance_home),
        None,
        client_run_id,
        Some(remaining),
    )
}

/// Attaches one root over an already-decided runtime.
///
/// Split from the bring-up so both paths share the attach request: a second copy of
/// it is exactly how the two would drift apart on what a rejection means.
/// How long the `AuthorityDenied` wait may last, given what the caller has left.
///
/// Split out so the rule is testable without a socket: the whole point of this
/// change is that the wait must not be shorter than the bring-up it depends on,
/// and that is exactly the kind of statement a comment cannot enforce.
///
/// * No deadline (embedded callers, and the authorized-root entry point): the
///   historical short budget, unchanged.
/// * A deadline with more left than the floor: spend it. On a cold start the
///   guardian is still forking and the daemon is still coming up, so a lease can
///   legitimately arrive many seconds after the attach begins.
/// * A deadline with less left than the floor: keep the floor. A caller whose
///   budget is nearly spent has already had its chance; collapsing the wait to
///   zero would turn "the peer is slow" into "this refusal is final".
fn authority_wait_budget(remaining: Option<Duration>) -> Duration {
    match remaining {
        Some(remaining) if remaining > ATTACH_AUTHORITY_TIMEOUT => remaining,
        _ => ATTACH_AUTHORITY_TIMEOUT,
    }
}

fn attach_to_answer(
    cfg: &RuntimeConfig,
    runtime_dir: &Path,
    instance_home: Option<&Path>,
    idempotency_key: Option<String>,
    client_run_id: Option<&str>,
    // How long the caller is still willing to wait for its bring-up. `None` means
    // "no opinion" and keeps the historical short budget. A managed attach always
    // has one -- it is the same deadline the bring-up itself ran under, so the
    // authority wait cannot outlive the start it is waiting on, and cannot be
    // shorter than it either.
    authority_budget: Option<Duration>,
) -> Result<AttachedProjectRuntime, AttachFailure> {
    // A caller that knows the instance home is authoritative: re-deriving it from the
    // environment would target a different instance than the daemon it just brought
    // up, and the attach would fail against a socket that does not exist. Callers that
    // only hold a runtime directory keep the environment lookup.
    let socket_path = match instance_home {
        Some(home) => {
            let socket = yi_agent_lifecycle::scope::daemon_socket(runtime_dir, home);
            if socket.as_os_str().len() > yi_agent_lifecycle::scope::MAX_SOCKET_PATH_BYTES {
                return Err(AttachFailure::new(
                    "runtime directory",
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!(
                            "the daemon socket would be {} bytes, over the {}-byte sun_path limit: {}",
                            socket.as_os_str().len(),
                            yi_agent_lifecycle::scope::MAX_SOCKET_PATH_BYTES,
                            socket.display()
                        ),
                    ),
                ));
            }
            socket
        }
        None => yi_agent_store::ipc::socket_path_for(runtime_dir)
            .map_err(|error| AttachFailure::new("runtime directory", error))?,
    };
    // When the guardian minted authority for this root, the capability *is* the
    // attach key: the daemon resolves it to the binding the guardian pushed, and
    // that is the only way it can learn whose root this is. Inventing a key here
    // would be an unattributed attach on a managed daemon, which it refuses.
    let idempotency_key = idempotency_key.unwrap_or_else(|| {
        format!(
            "project:{}:{}:{}",
            std::process::id(),
            cfg.workdir.display(),
            uuid::Uuid::new_v4()
        )
    });
    // The daemon answers `AuthorityDenied` while the guardian's `ClientLeased` is
    // still on the lifeline, and that window is real rather than theoretical: the
    // shell registers the lease and pushes it, while the sidecar attaches as soon
    // as `_shell/prepare` returns, so the two race. Retry within a bounded budget
    // so an in-flight lease is waited out. The budget is deliberately small -- a
    // client the guardian genuinely never vouched for must still fail, and it keeps
    // answering the same refusal until the budget runs out.
    //
    // Only an *authority* refusal is retried here. Everything else -- a dirty
    // checkout, a stale capability, a bad workspace -- is the caller's to fix, and
    // retrying it would turn a clear answer into a delayed one.
    let deadline = Instant::now() + authority_wait_budget(authority_budget);
    let response = loop {
        let attempt = send_request(
            &socket_path,
            yi_agent_store::ipc::IpcRequest::AttachApplicationRoot {
                idempotency_key: idempotency_key.clone(),
                workspace: cfg.workdir.clone(),
                extra_roots: Vec::new(),
                client_run_id: client_run_id.map(str::to_string),
            },
        )
        .map_err(|error| match &error {
            // A peer that holds the instance lock but has not bound its socket yet
            // is *starting*, not broken: report it as transient so the caller waits
            // instead of caching a miss.
            IpcError::Io(io) if is_startup_io(io) => AttachFailure::transient("attach", error),
            _ => AttachFailure::new("attach", error),
        })?;
        let refused_on_authority = matches!(
            &attempt,
            IpcResponse::Error {
                code: IpcErrorCode::AuthorityDenied,
                ..
            }
        );
        if !refused_on_authority {
            break attempt;
        }
        if Instant::now() >= deadline {
            // Out of budget with the refusal still standing. Report it as
            // *transient*: the guardian may still deliver the lease a moment from
            // now, and the caller caches permanent failures for the whole process.
            // Caching this one is precisely how a single startup race left every
            // later conversation in the app without `spawn_agent` until a restart.
            return Err(AttachFailure::transient(
                "attach",
                describe_rejection(&attempt),
            ));
        }
        std::thread::sleep(ATTACH_AUTHORITY_POLL.min(deadline - Instant::now()));
    };
    let IpcResponse::ApplicationRootAttached {
        session_id,
        root_task_id,
        message_capability,
        workspace,
    } = response
    else {
        return Err(AttachFailure::new("attach", describe_rejection(&response)));
    };
    Ok(AttachedProjectRuntime {
        socket_path,
        workspace_root: workspace.path.clone(),
        project_root: cfg.workdir.clone(),
        attached_root: AttachedRoot {
            session_id,
            task_id: root_task_id,
            capability: message_capability,
            workspace,
        },
        // Managed mode never owns a daemon: the guardian does, and a client that
        // held a handle to it would reintroduce "the client's exit kills the
        // runtime".
        embedded_daemon: None,
        supervisor: yi_agent_runtime::supervise::for_daemon_ownership(
            &cfg.workdir,
            runtime_dir,
            false,
        ),
    })
}
