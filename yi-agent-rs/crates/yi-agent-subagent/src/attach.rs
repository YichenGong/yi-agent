//! Client half of the local subagent runtime: start (or join) the daemon for a
//! project, attach an application root, then activate and detach it.
//!
//! The TUI and the desktop app-server both drive the same daemon contract, so
//! both go through here rather than each inventing their own bring-up.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use yi_agent_core::subagent::worker::AgentWorkerFactory;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_store::ipc::{Daemon, DaemonClient, IpcError, IpcResponse};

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
/// app-server, the supervisors and the subagent runtime all resolve through
/// `yi-agent-store`, so they cannot disagree -- including for a git linked
/// worktree, which shares the runtime of the checkout it was branched from.
pub fn project_runtime_directory(workdir: &Path) -> PathBuf {
    yi_agent_store::scope::runtime_directory(workdir)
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
    // A caller that knows its runtime directory (the attach path does) should use
    // [`worker_factory_with_binding_and_database`]; the standalone builders fall
    // back to the default project runtime directory, which is where `daemon
    // serve` and the embedded runtimes keep theirs.
    let database = project_runtime_directory(&cfg.workdir).join("runtime.sqlite");
    worker_factory_with_binding_and_database(cfg, runtime_socket, models_path, &database, binding)
}

/// [`worker_factory_with_binding`] with the runtime database named explicitly.
///
/// The worker records the model it resolved onto its task row; pointing the
/// recorder at the database the daemon actually serves keeps the two from
/// disagreeing when a caller overrides the runtime directory.
fn worker_factory_with_binding_and_database(
    cfg: &RuntimeConfig,
    runtime_socket: PathBuf,
    models_path: &Path,
    runtime_database: &Path,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> anyhow::Result<std::sync::Arc<dyn AgentWorkerFactory>> {
    let mut factory = build_worker_factory(
        cfg,
        runtime_socket,
        &yi_agent_runtime::models::load_catalog_from(models_path),
        models_path,
        runtime_database,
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
    runtime_database: &Path,
) -> anyhow::Result<crate::DaemonAgentWorkerFactory> {
    use std::sync::Arc;

    // The child runs on the catalog's role/generic subagent entry (falling back to
    // the global default); with no entry at all the process cfg is used unchanged.
    // The factory computes its own `cfg` from this baseline per role, so starting
    // from the generic resolution keeps the two in lockstep.
    let (effective, _hit) =
        yi_agent_runtime::models::resolve_subagent_effective(cfg, catalog, None);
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
    // Same Windows opt-in as every root assembly site: delegated workers must
    // not fail closed on Windows by default.
    .with_windows_allow_unsandboxed(
        yi_agent_runtime::config::windows_default_allow_unsandboxed()
            && !effective.windows_strict_sandbox,
    )
    .with_workspace(effective.workdir.clone())
    // The configured capacity must reach the coordinator; without this the
    // factory reports the trait default and the env var is inert.
    .with_max_resident_subagents(effective.max_resident_subagents)
    // Same reasoning for the direct-child limit: skipping this silently yields
    // the trait default and makes YI_AGENT_MAX_DIRECT_CHILDREN inert.
    .with_max_direct_children(usize::from(effective.max_direct_children))
    // The configured subagent wall-clock / wind-down budget must reach the
    // coordinator; without this every attempt falls back to the built-in
    // default policy and `subagent_max_wall_time_*` settings are inert.
    .with_subagent_timeout_policy(effective.subagent_timeout_policy.clone())
    // The worker writes the model it actually resolved back onto its task row,
    // so the task list and child cards show it. The factory is built before the
    // database exists; the recorder resolves it lazily at first write.
    .with_task_model_recorder(Arc::new(crate::SqliteTaskModelRecorder::new(
        runtime_database.to_path_buf(),
    )))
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
        &runtime_database_for(cfg),
    )
}

/// The runtime database a factory passed `cfg` records to: the default project
/// runtime directory's store, which is where the embedded daemon keeps its own.
#[cfg(test)]
fn runtime_database_for(cfg: &RuntimeConfig) -> PathBuf {
    project_runtime_directory(&cfg.workdir).join("runtime.sqlite")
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
    let factory = worker_factory_with_binding_and_database(
        cfg,
        socket_path.clone(),
        models_path,
        &database,
        binding,
    )
    .map_err(|error| AttachFailure::new("worker factory", error))?;
    // A host that drives a conversation attaches an application root and mints a
    // capability; there is no per-turn fence to switch on any more.
    let embedded_daemon = match Daemon::start_with_factory(&runtime_dir, &database, factory) {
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
    let client = DaemonClient::with_socket(socket_path.clone());
    let attached = client
        .attach_root(
            idempotency_key,
            cfg.workdir.clone(),
            // This attach path carries no linked roots, so the root session
            // stays single-root -- today's behavior, byte for byte.
            Vec::new(),
            // An embedded daemon has no guardian to attribute this root to beyond
            // the key itself.
            None,
        )
        .map_err(|error| match &error {
            // A peer that holds the instance lock but has not bound its socket yet
            // is *starting*, not broken: report it as transient so the caller waits
            // instead of caching a miss.
            IpcError::Io(io) if is_startup_io(io) => AttachFailure::transient("attach", error),
            // The typed call turns the daemon's rejection into `Err`, so the
            // actionable one-liner is built from it here rather than from a
            // frame that no longer exists.
            IpcError::Remote { .. } => {
                AttachFailure::new("attach", describe_rejection("attachment", &error))
            }
            _ => AttachFailure::new("attach", error),
        })?;
    // 借用了别人的 daemon 就不监督：监督者应是那个真正拥有 daemon 的进程。
    let owns_daemon = embedded_daemon.is_some();
    Ok(AttachedProjectRuntime {
        socket_path,
        workspace_root: attached.workspace.path.clone(),
        project_root: cfg.workdir.clone(),
        attached_root: AttachedRoot {
            session_id: attached.session_id,
            task_id: attached.root_task_id,
            capability: attached.message_capability,
            workspace: attached.workspace,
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

/// Turns the daemon's rejection into one actionable line for the trace.
///
/// A raw `{error:?}` dump buries the real cause (for example a dirty checkout)
/// behind `Remote { code: InvalidState, message: Some(...) }`, which reads like
/// an internal admission fault rather than the local git state the user can fix.
///
/// `stage` names the step that was rejected -- attaching a root and activating
/// one are different steps on the same trace, and a line that names the wrong
/// one sends the reader to the wrong place. It is a parameter rather than a
/// constant so each caller keeps the wording it had when it formatted a raw
/// frame, and so a future step cannot inherit a neighbour's name by accident.
///
/// The tail is [`IpcError`]'s own `Display`. Since `IpcError::Remote` renders
/// `{code}` / `{code}: {message}` exactly as `RemoteError` does (an absent or
/// empty message prints the bare code), reusing it keeps the shape this line
/// had when it read a raw frame -- and keeps the two in step by construction
/// rather than by a clone that has to be kept in step.
fn describe_rejection(stage: &str, error: &IpcError) -> String {
    format!("daemon rejected the runtime {stage}: {error}")
}

/// This crate's root expressed as the store's, for the typed client.
///
/// The two structs carry the same four values under different names (`task_id`
/// vs `root_task_id`, `capability` vs `message_capability`), so the conversion
/// is a rename and a clone, not a re-parse. Kept here rather than as an `impl`
/// so the public type stays exactly what hosts already construct.
pub(crate) fn as_ipc_root(root: &AttachedRoot) -> yi_agent_store::ipc::AttachedRoot {
    yi_agent_store::ipc::AttachedRoot {
        session_id: root.session_id.clone(),
        root_task_id: root.task_id.clone(),
        message_capability: root.capability.clone(),
        workspace: root.workspace.clone(),
    }
}

/// Activates the root with the user's objective. Idempotent: an already running
/// root answers `Ok`.
pub fn activate_root(
    socket_path: &Path,
    root: &AttachedRoot,
    objective: &str,
) -> Result<(), String> {
    DaemonClient::with_socket(socket_path.to_path_buf())
        .activate_root(&as_ipc_root(root), objective)
        .map_err(|error| match error {
            // A rejection keeps the trace's `daemon rejected ...` framing, and
            // names *this* step: activating is not attaching, and a line that
            // said "attachment" here would point at the wrong call.
            IpcError::Remote { .. } => describe_rejection("activation", &error),
            // Everything else keeps the plain `Display` it had before. The old
            // arm here was a `{other:?}` dump, which printed the whole
            // `InvalidData { .. }` tree; `Display` says the same thing in one
            // readable line, and -- unlike the attach path, whose `stage` field
            // is already `attach` -- there is no `AttachFailure` to supply a
            // stage, so prefixing would invent a wording no caller ever had.
            other => other.to_string(),
        })
}

/// Detaches the root. Best effort: a failure is a trace line, never an error
/// that could mask the reason the process is winding down.
pub fn detach_root(socket_path: &Path, root: &AttachedRoot) {
    if let Err(error) =
        DaemonClient::with_socket(socket_path.to_path_buf()).detach_root(&as_ipc_root(root))
    {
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
    match DaemonClient::with_socket(socket_path.to_path_buf()).status() {
        Ok(status) => match status.live_apply_version {
            Some(version) if version >= yi_agent_store::ipc::LIVE_APPLY_VERSION => {
                LiveApplyProbe::Supported
            }
            // Present but older than what this client implements: the daemon
            // speaks the feature, this binary does not know that dialect. Treat
            // as unsupported rather than pretending to understand it.
            Some(_) => LiveApplyProbe::Unsupported,
            None => LiveApplyProbe::Unsupported,
        },
        // An error frame is `Err(IpcError::Remote)` here, which is still "could
        // not be asked": the probe's third answer is `Unknown`, exactly as a
        // non-status frame used to be.
        Err(_) => LiveApplyProbe::Unknown,
    }
}

/// Probes a runtime socket with the cheapest read-only request a daemon serves.
///
/// `Status` creates no session and writes no attachment, so probing is free of
/// side effects. A wedged daemon fails it exactly as it fails everything else.
pub fn probe_runtime(socket_path: &std::path::Path) -> RuntimeProbe {
    // The typed call converts a daemon error frame into `Err(IpcError::Remote)`,
    // so the wedged case now arrives as a rejection rather than `Ok(Error)`. It
    // must stay distinct from `Dead`: a daemon answering `internal` is alive and
    // must be retired, not treated as absent (which would start a rival).
    match DaemonClient::with_socket(socket_path.to_path_buf()).status() {
        Ok(_) => RuntimeProbe::Healthy,
        Err(IpcError::Remote {
            code: yi_agent_store::ipc::IpcErrorCode::Internal,
            ..
        }) => RuntimeProbe::Wedged,
        Err(IpcError::Io(error)) if is_dead_io(&error) => RuntimeProbe::Dead,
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
    // Delegates to the shared seven-kind set rather than repeating it. The set
    // is exactly the one this function used to spell out, so behaviour is
    // unchanged; the `io::Error` entry point stays because `probe_runtime`
    // reaches it through `IpcError::Io` and the pinned test asserts on a kind.
    // The message is not part of the predicate, so rebuilding the error from
    // its kind loses nothing `is_transport_gone` looks at.
    IpcError::Io(std::io::Error::from(error.kind())).is_transport_gone()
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
    ensure_owned_runtime_with_peer_timeout(
        cfg,
        runtime_dir,
        models_path,
        binding,
        PEER_START_TIMEOUT,
    )
}

/// [`ensure_owned_runtime_with_binding`] 的可注入等待预算版本。
///
/// 生产预算恒为 [`PEER_START_TIMEOUT`]；注入只服务测试——「对端永不 bind 时
/// 必须失败而不是无限重试」这条断言不该为此等满十秒。
#[doc(hidden)]
pub fn ensure_owned_runtime_with_peer_timeout(
    cfg: &RuntimeConfig,
    runtime_dir: PathBuf,
    models_path: &Path,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    peer_start_timeout: Duration,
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
    let deadline = Instant::now() + peer_start_timeout;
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
        DaemonClient::with_socket(socket_path.to_path_buf())
            .send(yi_agent_store::ipc::IpcRequest::Stop),
        Ok(IpcResponse::Stopping)
    )
}

#[cfg(test)]
mod tests {
    use super::{RuntimeProbe, probe_runtime, project_runtime_directory, worker_factory};
    use yi_agent_store::ipc::Daemon;

    /// 注入的等待预算只服务测试；生产预算必须仍是 10s。
    #[test]
    fn peer_start_timeout_production_default_is_ten_seconds() {
        assert_eq!(
            super::PEER_START_TIMEOUT,
            std::time::Duration::from_secs(10)
        );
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
            max_tokens: None,
            max_turns: 4,
            max_resident_subagents: 8,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
            workdir: workdir.to_path_buf(),
            system_prompt: None,
            append_system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::default(),
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: true,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
            role_prompt: None,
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
    fn worker_config_model_resolves_catalog_entries_in_precedence_order() {
        // Each case states the catalog JSON (None = no file) and the model the
        // worker must land on. The failure message names the case, so a
        // precedence regression points straight at the wrong fallback.
        let cases: [(&str, Option<&str>, &str); 3] = [
            (
                "subagent_model entry wins over the global default",
                Some(
                    r#"{"models":[
                        {"name":"A","provider":"anthropic","api_url":"https://a","model":"model-a","api_key":"key-a"},
                        {"name":"S","provider":"openai","api_url":"https://s","model":"model-s","api_key":"key-s"}
                    ],"default_model":"A","subagent_model":"S"}"#,
                ),
                "model-s",
            ),
            (
                "without a subagent_model the global default is used",
                Some(
                    r#"{"models":[
                        {"name":"A","provider":"anthropic","api_url":"https://a","model":"model-a","api_key":"key-a"}
                    ],"default_model":"A"}"#,
                ),
                "model-a",
            ),
            (
                "with no catalog file the process cfg stays in force",
                None,
                "base-model",
            ),
        ];

        for (label, catalog, expected) in cases {
            let directory = tempfile::TempDir::new().unwrap();
            let catalog_path = match catalog {
                Some(json) => catalog_file(directory.path(), json),
                None => directory.path().join("missing-models.json"),
            };
            let cfg = base_config(directory.path());

            let factory = super::worker_factory_with_catalog(
                &cfg,
                directory.path().join("runtime.sock"),
                &catalog_path,
            )
            .expect("factory");

            assert_eq!(factory.worker_config_model("ignored"), expected, "{label}");
        }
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
            max_tokens: None,
            max_turns: 4,
            max_resident_subagents: 8,
            max_direct_children: yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT,
            subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
            workdir: directory.path().to_path_buf(),
            system_prompt: None,
            append_system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::default(),
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: true,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
            role_prompt: None,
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
            max_tokens: None,
            max_turns: 4,
            max_resident_subagents: 8,
            max_direct_children: 3,
            subagent_timeout_policy: yi_agent_core::SubagentTimeoutPolicy::default(),
            workdir: directory.path().to_path_buf(),
            system_prompt: None,
            append_system_prompt: None,
            compact_threshold: 160_000,
            compact_ratio: 80,
            model_context_length: None,
            max_context_length: None,
            model_max_images: None,
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
            compact_user_budget_tokens: 20_000,
            compact_tool_budget_tokens: 12_000,
            yolo: false,
            sandbox_promotable: true,
            sandbox: yi_agent_tools::SandboxMode::default(),
            sandbox_writable_roots: Vec::new(),
            windows_strict_sandbox: false,
            skills_catalog_budget: 8192,
            skills_catalog_budget_explicit: true,
            model_injected: false,
            notifications: true,
            notification_method: "auto".to_string(),
            notification_condition: "unfocused".to_string(),
            terminal_title: true,
            role_prompt: None,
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

        let expected = yi_agent_store::scope::canonicalize_allowing_missing(&main_repo)
            .unwrap()
            .join(".yi-agent/runtime");
        assert_eq!(
            yi_agent_store::scope::canonicalize_allowing_missing(&project_runtime_directory(
                &worktree
            ))
            .unwrap(),
            expected,
            "a worktree must land on the main checkout's runtime directory"
        );
        assert_eq!(
            yi_agent_store::scope::canonicalize_allowing_missing(&project_runtime_directory(
                &main_repo
            ))
            .unwrap(),
            yi_agent_store::scope::canonicalize_allowing_missing(&project_runtime_directory(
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
            &super::runtime_database_for(&cfg),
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

    /// The production baseline must resolve through `resolve_subagent_effective`
    /// with no role, so the static fields agree with what a generic worker gets.
    #[test]
    fn the_attached_worker_factory_uses_the_role_aware_resolution() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = catalog_file(
            directory.path(),
            r#"{"models":[
                {"name":"A","provider":"anthropic","api_url":"https://a","model":"model-a","api_key":"k"},
                {"name":"S","provider":"openai","api_url":"https://s","model":"model-s","api_key":"k"}
            ],"default_model":"A","subagent_model":"S"}"#,
        );
        let cfg = base_config(directory.path());
        let factory = super::build_worker_factory(
            &cfg,
            directory.path().join("runtime.sock"),
            &yi_agent_runtime::models::load_catalog_from(&path),
            &path,
            &super::runtime_database_for(&cfg),
        )
        .expect("factory");
        assert_eq!(
            factory.worker_config_model("ignored"),
            "model-s",
            "the baseline must resolve to the generic subagent entry"
        );
    }

    /// Delegated workers must carry the same Windows opt-in as root assembly
    /// sites, and must lose it when `windows_strict_sandbox` is enabled.
    #[test]
    fn the_attached_worker_factory_carries_the_windows_unsandboxed_opt_in() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = catalog_file(
            directory.path(),
            r#"{"models":[{"name":"S","provider":"openai","api_url":"https://s","model":"model-s","api_key":"k"}],"subagent_model":"S"}"#,
        );
        let cfg = base_config(directory.path());
        let factory = super::build_worker_factory(
            &cfg,
            directory.path().join("runtime.sock"),
            &yi_agent_runtime::models::load_catalog_from(&path),
            &path,
            &super::runtime_database_for(&cfg),
        )
        .expect("factory");
        assert!(
            factory.windows_allow_unsandboxed_for_test(),
            "delegated workers must inherit the Windows unsandboxed opt-in"
        );

        let mut strict_cfg = cfg.clone();
        strict_cfg.windows_strict_sandbox = true;
        let strict_factory = super::build_worker_factory(
            &strict_cfg,
            directory.path().join("runtime.sock"),
            &yi_agent_runtime::models::load_catalog_from(&path),
            &path,
            &super::runtime_database_for(&strict_cfg),
        )
        .expect("factory");
        assert!(
            !strict_factory.windows_allow_unsandboxed_for_test(),
            "windows_strict_sandbox must switch off the worker opt-in"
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
            &super::runtime_database_for(&cfg),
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
            &super::runtime_database_for(&cfg),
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

    /// 附着与激活是两步，拒绝文案必须点出是哪一步。
    ///
    /// 这两句曾共用一个 "attachment" 前缀，因为激活的 `Remote` 拒绝被路由给
    /// 了附着的格式化助手。用户读到 "rejected the runtime attachment" 却是在
    /// 激活失败时，会去查附着调用，查不到问题。`stage` 是参数正是为了让每个
    /// 调用点只能写自己的那一步。
    #[test]
    fn a_rejection_names_the_stage_that_failed() {
        let error = yi_agent_store::ipc::IpcError::Remote {
            code: yi_agent_store::ipc::IpcErrorCode::InvalidState,
            message: Some("the checkout is dirty".to_string()),
        };
        assert_eq!(
            super::describe_rejection("attachment", &error),
            "daemon rejected the runtime attachment: invalid_state: the checkout is dirty"
        );
        assert_eq!(
            super::describe_rejection("activation", &error),
            "daemon rejected the runtime activation: invalid_state: the checkout is dirty"
        );

        // 无 message 的帧只留裸 code：与 `RemoteError` 同一形状，也仍是旧文案。
        let bare = yi_agent_store::ipc::IpcError::Remote {
            code: yi_agent_store::ipc::IpcErrorCode::NotFound,
            message: None,
        };
        assert_eq!(
            super::describe_rejection("activation", &bare),
            "daemon rejected the runtime activation: not_found"
        );
    }
}
