//! A live handle onto a project's runtime.
//!
//! The application-side delegation tools must not freeze a socket path and a
//! root triple into themselves: a daemon can die and be replaced, and when it is
//! the old root is swept away. They hold a `RuntimeBinding` instead and resolve
//! the current handle per call, so a replacement is picked up automatically.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_store::ipc::{DaemonClient, IpcError, IpcRequest, IpcResponse};

use crate::attach::{self, AttachedProjectRuntime};

/// Everything one delegation call needs to reach the runtime: where to connect
/// and which root to act as.
#[derive(Clone, Debug)]
pub struct RuntimeHandle {
    pub socket_path: PathBuf,
    pub workspace_root: PathBuf,
    pub session_id: String,
    pub task_id: String,
    pub capability: String,
}

/// What is needed to bring the runtime back up when it is gone.
struct RepairPlan {
    cfg: RuntimeConfig,
    runtime_dir: PathBuf,
    /// The machine catalog path the worker factory must resolve against. Held
    /// here so a repaired daemon keeps reading the same catalog the original
    /// bring-up used instead of re-deriving it from `$HOME`.
    models_path: PathBuf,
    /// The live-settings binding the first bring-up used.
    ///
    /// A repaired daemon builds its own worker factory, so without this the
    /// replacement would silently fall back to static assembly: every session
    /// would keep its old parameters after any daemon death, even though the
    /// settings UI still says the new values.
    live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
}

/// The mutable half: which handle is current, and -- for a self-healing binding --
/// the attached runtime that keeps the embedded daemon alive.
struct BindingState {
    handle: RuntimeHandle,
    /// `None` for fixed bindings; `Some` for self-healing ones.
    runtime: Option<Arc<AttachedProjectRuntime>>,
    /// How many times a replacement runtime has been installed.
    ///
    /// A fresh binding is generation 0; every `repair()` that adopts a
    /// replacement runtime bumps this. A replacement daemon sweeps the previous
    /// daemon's roots away, so anything that cached a root across the boundary
    /// must be able to notice that the runtime it belongs to is gone.
    generation: u64,
}

/// A shared, self-healing reference to a project runtime.
///
/// A binding built by [`Self::managed`] repairs itself through the embedded
/// bring-up; `fixed` bindings (the TUI, which owns its daemon for the whole
/// session) only ever hand out the handle they were built with, preserving
/// today's behaviour exactly.
pub struct RuntimeBinding {
    state: Mutex<BindingState>,
    repair: Option<RepairPlan>,
    /// Where this project's runtime lives, when the binding knows.
    ///
    /// Separate from `repair` because the two answer different questions: `repair` is
    /// "can I bring it back", this is "where is it". A fixed binding (the TUI) can know
    /// the second and must never do the first.
    runtime_dir: Option<PathBuf>,
    /// Serialises repair so one thread starts the daemon while the others wait
    /// and then adopt its result instead of racing into a second start.
    flight: Mutex<()>,
    /// 本项目最近一次「有活干」的时刻。
    ///
    /// 由宿主在取句柄时刷新（`current` / `send` 都经过
    /// 这里），因此它记录的是真实的委派使用，而不是「进程还记着这个项目」。
    /// 回收判定据此区分「这个项目还在被用」与「只是表里留了个条目」。
    last_active: Mutex<Instant>,
}

impl RuntimeBinding {
    /// A self-healing binding over a project's embedded runtime.
    ///
    /// A repair brings the daemon back up through the embedded path, which is the
    /// only bring-up there is: this process may start a daemon inside itself.
    pub fn managed(
        cfg: &RuntimeConfig,
        runtime_dir: PathBuf,
        models_path: PathBuf,
        initial: Arc<AttachedProjectRuntime>,
    ) -> Arc<Self> {
        Self::managed_with_live_settings(cfg, runtime_dir, models_path, initial, None)
    }

    /// [`Self::managed`], plus the live-settings binding a repair must reuse.
    ///
    /// The binding is what makes "settings apply to every session" survive a
    /// daemon replacement. Passing it here is the only way a repaired embedded
    /// daemon can keep the same shared source instead of a static factory.
    pub fn managed_with_live_settings(
        cfg: &RuntimeConfig,
        runtime_dir: PathBuf,
        models_path: PathBuf,
        initial: Arc<AttachedProjectRuntime>,
        live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(BindingState {
                handle: Self::handle_of(&initial),
                runtime: Some(initial),
                generation: 0,
            }),
            runtime_dir: Some(runtime_dir.clone()),
            repair: Some(RepairPlan {
                cfg: cfg.clone(),
                runtime_dir,
                models_path,
                live_settings,
            }),
            flight: Mutex::new(()),
            last_active: Mutex::new(Instant::now()),
        })
    }

    pub fn fixed(handle: RuntimeHandle) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(BindingState {
                handle,
                runtime: None,
                generation: 0,
            }),
            runtime_dir: None,
            repair: None,
            flight: Mutex::new(()),
            last_active: Mutex::new(Instant::now()),
        })
    }

    fn handle_of(rt: &AttachedProjectRuntime) -> RuntimeHandle {
        RuntimeHandle {
            socket_path: rt.socket_path.clone(),
            workspace_root: rt.workspace_root.clone(),
            session_id: rt.attached_root.session_id.clone(),
            task_id: rt.attached_root.task_id.clone(),
            capability: rt.attached_root.capability.clone(),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, BindingState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The current handle, without any repair attempt.
    pub fn current(&self) -> Result<RuntimeHandle, String> {
        self.touch();
        Ok(self.lock_state().handle.clone())
    }

    /// The current handle **without** refreshing the idle clock.
    ///
    /// `current()` 会 `touch()`——那对「委派请求」是对的（请求本身算使用），
    /// 但对**探测**是错的：保活探测每 10s 问一次句柄，若顺手刷新空闲时钟，
    /// `evict_idle_runtimes` 的 `idle_for()` 就永远停在「刚刚」，
    /// `EVICT_IDLE_AFTER`（600s）永不触发，项目 daemon 永不回收。
    ///
    /// 这个函数只做读取。调用方只能是「问一句就走」的旁观者。
    pub fn current_handle_no_touch(&self) -> Result<RuntimeHandle, String> {
        Ok(self.lock_state().handle.clone())
    }

    /// 记一次「这个项目刚被用到」。
    fn touch(&self) {
        *self
            .last_active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
    }

    /// 仅用于测试：把空闲时钟拨到 `idle` 之前。
    ///
    /// 回收阈值是十分钟，测试不可能真等；这个缝隙让「一个项目已经空闲很久」
    /// 成为可构造的状态，而不是把阈值本身调小（那会让测试断言不到真实取值）。
    #[doc(hidden)]
    pub fn backdate_idle_clock(&self, idle: Duration) {
        *self
            .last_active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now()
            .checked_sub(idle)
            .unwrap_or_else(Instant::now);
    }

    /// 距上次活动过了多久。回收判定的输入之一。
    pub fn idle_for(&self) -> Duration {
        self.last_active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .elapsed()
    }

    /// The current handle and the generation that produced it, read from one
    /// state snapshot.
    ///
    /// Reading both under a single lock matters: a caller that caches something
    /// keyed on the generation must be sure the handle it pairs it with came from
    /// that very generation.
    pub(crate) fn current_with_generation(&self) -> (RuntimeHandle, u64) {
        // `send` / `send_with_generation` 走的是这条路径而不是 `current()`：
        // 委派请求本身也算「这个项目在被用」，不刷新时钟会让一个一直在干活的
        // 项目被误判为空闲而回收。
        self.touch();
        let state = self.lock_state();
        (state.handle.clone(), state.generation)
    }

    /// How many replacement runtimes this binding has installed.
    ///
    /// Starts at 0 and is bumped by every `repair()` that adopts a fresh runtime.
    /// A caller that caches something minted against one runtime (a conversation
    /// root, say) compares this before and after: a change means the runtime it
    /// cached against was replaced and whatever it cached is gone.
    pub fn generation(&self) -> u64 {
        self.lock_state().generation
    }

    /// The runtime directory this binding's daemon lives in.
    ///
    /// `None` for a fixed binding: the TUI and the daemon's own workers were handed
    /// an already-attached root and never learned where its runtime lives. A caller
    /// that needs the directory must treat `None` as "unknown" rather than guessing
    /// a path from the socket name -- the socket can live in TMPDIR when the
    /// runtime path is too long for `sun_path`.
    pub fn runtime_dir(&self) -> Option<PathBuf> {
        self.runtime_dir.clone()
    }

    /// A fixed binding that also knows where its runtime lives.
    ///
    /// The TUI owns its daemon for the whole session, so it must never repair -- but
    /// a caller may still need to know where the runtime lives (to key per-project
    /// bookkeeping, say). Without the runtime directory that caller would have to
    /// guess it from the socket name.
    pub fn fixed_in(runtime_dir: PathBuf, handle: RuntimeHandle) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(BindingState {
                handle,
                runtime: None,
                generation: 0,
            }),
            runtime_dir: Some(runtime_dir),
            repair: None,
            flight: Mutex::new(()),
            last_active: Mutex::new(Instant::now()),
        })
    }

    /// The project directory this binding was created for. Used to decide
    /// whether any live thread still needs it.
    pub fn project_root(&self) -> PathBuf {
        let state = self.lock_state();
        state
            .runtime
            .as_ref()
            .map(|rt| rt.project_root.clone())
            .unwrap_or_else(|| state.handle.workspace_root.clone())
    }

    /// Brings the runtime back up (single-flight) and adopts the result.
    /// 原地退休本 binding 持有的 runtime：停 daemon、停监督线程，会话与 binding
    /// 本身都留着。
    ///
    /// 为什么不能只靠 Drop：宿主的 `runtimes` / `thread_roots` 两张表只是
    /// **一部分**持有者。会话的 driver 里，委派工具各持一份 `Arc<ThreadRoot>`，
    /// root 又持着 `Arc<RuntimeBinding>`——只要会话还活着，binding 的 Drop 就永远
    /// 等不到，daemon 与监督线程会继续跑到底。这样「回收」只清空了表，进程一个
    /// 都没少。停进程必须在这里显式做。
    ///
    /// 会话不删：用户切回来应当看到原样的对话。代价是下一次委派要重建 runtime
    /// （冷启动），这与「宁可冷启动延迟，不要常驻资源」的取舍一致。
    ///
    /// 幂等：已经退休过的 binding 不再推进 generation，重复调用无副作用。
    pub fn retire(&self) {
        let mut state = self.lock_state();
        let Some(runtime) = state.runtime.take() else {
            return;
        };
        // 推进 generation 再释放 runtime：所有缓存了 root 的调用方（`ThreadRoot`
        // 的 `cached`）会在下一次 `attach` 时发现 root 属于一个已经不存在的
        // runtime，从而重新挂载，而不是拿着死 root 发请求。
        state.generation = state.generation.wrapping_add(1);
        drop(state);
        // `runtime` 在这里离开作用域：`AttachedProjectRuntime` 的字段随之 drop，
        // `embedded_daemon` 的 `Drop` 停监听与服务，`supervisor` 的 `Drop` 停监督
        // 线程。刻意显式写出来，表明这是有意停机而不是顺手释放。
        drop(runtime);
    }

    pub fn repair(&self) -> Result<RuntimeHandle, String> {
        self.repair_with_generation()
            .map(|(handle, _generation)| handle)
    }

    /// Like `repair`, but also reports the generation of the runtime adopted.
    fn repair_with_generation(&self) -> Result<(RuntimeHandle, u64), String> {
        let Some(plan) = &self.repair else {
            return Err("this runtime binding cannot be repaired".to_string());
        };
        let _flight = self
            .flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Another thread may have finished repairing while we waited for the
        // flight lock; if so, adopt its result instead of starting a second daemon.
        {
            let state = self.lock_state();
            if attach::probe_runtime(&state.handle.socket_path) == attach::RuntimeProbe::Healthy {
                return Ok((state.handle.clone(), state.generation));
            }
        }
        let fresh = attach::ensure_owned_runtime_with_binding(
            &plan.cfg,
            plan.runtime_dir.clone(),
            &plan.models_path,
            plan.live_settings.clone(),
        )
        .map_err(|failure| format!("{}: {}", failure.stage, failure.cause))?;
        let handle = Self::handle_of(&fresh);
        let mut state = self.lock_state();
        state.handle = handle.clone();
        state.runtime = Some(Arc::new(fresh));
        // A replacement runtime sweeps the old one's roots away; record the
        // boundary so callers that cached a root can notice it is stale.
        state.generation = state.generation.wrapping_add(1);
        Ok((handle, state.generation))
    }

    /// Sends one request, repairing and retrying once if the runtime turns out
    /// to be unreachable. `build` is called with whichever handle is current.
    pub fn send<F>(&self, build: F) -> Result<IpcResponse, String>
    where
        F: Fn(&RuntimeHandle) -> IpcRequest,
    {
        self.send_with_generation(build)
            .map(|(response, _generation)| response)
    }

    /// Like `send`, but also reports the generation of the runtime that served
    /// the request.
    ///
    /// The generation comes from the same snapshot as the handle, so an answer
    /// can never be attributed to a runtime other than the one that produced it
    /// -- a repair racing with the request cannot make a stale result look fresh.
    pub(crate) fn send_with_generation<F>(&self, build: F) -> Result<(IpcResponse, u64), String>
    where
        F: Fn(&RuntimeHandle) -> IpcRequest,
    {
        let (handle, generation) = self.current_with_generation();
        // The raw frame, not a typed method: the caller relays it and decides
        // what each variant means, which a typed `Result` would have to guess.
        match DaemonClient::with_socket(handle.socket_path.clone()).send(build(&handle)) {
            Ok(response) => Ok((response, generation)),
            Err(error) if is_liveness_error(&error) => {
                let (handle, generation) = self.repair_with_generation()?;
                DaemonClient::with_socket(handle.socket_path.clone())
                    .send(build(&handle))
                    .map(|response| (response, generation))
                    .map_err(|e| e.to_string())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    /// Activates the current root, repairing first only when unreachable.
    pub fn activate(&self, objective: &str) -> Result<(), String> {
        match self.send(|h| IpcRequest::ActivateApplicationRoot {
            session_id: h.session_id.clone(),
            root_task_id: h.task_id.clone(),
            capability: h.capability.clone(),
            objective: objective.to_owned(),
        }) {
            Ok(IpcResponse::ApplicationRootActivated) => Ok(()),
            Ok(other) => Err(format!("daemon rejected the runtime activation: {other:?}")),
            Err(error) => Err(error),
        }
    }

    /// Detaches the current root. Best effort: a failure is a trace line, never
    /// an error that could mask why the process is winding down. There is no
    /// repair here -- a detach against a dead daemon has nothing to undo.
    pub fn detach(&self) {
        let Ok(handle) = self.current() else {
            return;
        };
        // The raw frame, not `detach_root`: the typed method wants a whole
        // `AttachedRoot`, and a `RuntimeHandle` only knows the workspace root,
        // not the lease and branch the type carries. Inventing one to satisfy
        // the signature would put fiction on the wire; the detach frame itself
        // names only the triple below.
        if let Err(error) = DaemonClient::with_socket(handle.socket_path.clone()).send(
            IpcRequest::DetachApplicationRoot {
                session_id: handle.session_id.clone(),
                root_task_id: handle.task_id.clone(),
                capability: handle.capability.clone(),
            },
        ) {
            tracing::warn!(%error, "could not detach the application root");
        }
    }
}

/// Whether an IPC failure means "the runtime is unreachable", which is the only
/// class worth repairing. Business rejections (a frame too large, a validation
/// error) arrive as `Ok(Error { .. })` or as transport-adjacent errors and must
/// not trigger a takeover.
///
/// This is [`IpcError::is_transport_gone`] **plus** two things that helper
/// deliberately leaves out, because they answer a different question:
///
/// - A read deadline (`TimedOut` on Linux, `EAGAIN`/`WouldBlock` on macOS) proves
///   the peer accepted the connection and then stayed quiet. For *liveness* that
///   is still "worth repairing": a wedged daemon that never replies must be
///   replaced, or the self-heal path never runs. But it must never be read as
///   "the socket is gone" -- `attach::is_dead_io` and the transport-gone check
///   correctly exclude it, since answering "dead" there starts a rival daemon
///   beside a busy one.
/// - A truncated frame means bytes did come back, so the peer is not absent; yet
///   the request's fate is unknown and a repair-and-retry is the only recovery.
///
/// Keeping the extra conditions here, at the one caller that needs them, is why
/// the shared helper can stay narrow.
pub fn is_liveness_error(error: &IpcError) -> bool {
    error.is_transport_gone()
        || matches!(error, IpcError::Io(io) if matches!(
            io.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ))
        || matches!(error, IpcError::TruncatedFrame { .. })
}

/// 这个应答是否在说「你手里的 root 我不认识」。
///
/// 与 [`is_liveness_error`] 互补：那个判传输层（socket 没了），这个判身份层
/// （socket 很好，但这个 session / root 不是我的）。替换后的 daemon 会为新
/// root 重建 session 与 capability，旧 root 的三元组在它的
/// `application_root_attachments` 里查不到，于是稳定返回 `NotFound`；权限
/// 摘要不匹配则是 `AuthorityDenied`。两者对客户端是同一件事：手里的 root 过期了。
///
/// 业务拒绝（`Validation`、`RateLimited`、`InvalidState`、`Conflict`、`Internal`）
/// **不**属于这一类：那些错误重发一次不会好，触发 repair 只是浪费一次 daemon 启动。
pub fn is_stale_root_response(response: &IpcResponse) -> bool {
    matches!(
        response,
        IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::NotFound
                | yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            ..
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Error as IoError, ErrorKind};
    use yi_agent_store::ipc::IpcError;

    /// A `RuntimeConfig` for plan-level tests. Spelled out because the struct has
    /// no `Default`; only the fields a repair reads (`workdir`) matter here.
    fn repair_test_config(workdir: &std::path::Path) -> yi_agent_runtime::config::RuntimeConfig {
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

    /// A detachable `AttachedProjectRuntime` over a temp dir.
    ///
    /// Only the handle fields matter for these plan-level tests; the runtime is
    /// never started, so no daemon is left behind.
    fn attached(directory: &std::path::Path) -> crate::attach::AttachedProjectRuntime {
        crate::attach::AttachedProjectRuntime::detached_for_test(
            directory,
            crate::AttachedRoot {
                session_id: "s".into(),
                task_id: "t".into(),
                capability: "c".into(),
                workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                    lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                    repository_root: directory.to_path_buf(),
                    path: directory.to_path_buf(),
                    branch: String::new(),
                    parent_branch: String::new(),
                    base_commit: String::new(),
                },
            },
        )
    }

    fn handle(socket: &str) -> RuntimeHandle {
        RuntimeHandle {
            socket_path: socket.into(),
            workspace_root: "/tmp/ws".into(),
            session_id: "s".into(),
            task_id: "t".into(),
            capability: "c".into(),
        }
    }

    #[test]
    fn a_fixed_binding_hands_out_its_frozen_handle() {
        let binding = RuntimeBinding::fixed(handle("/tmp/frozen.sock"));
        assert_eq!(
            binding.current().unwrap().socket_path,
            PathBuf::from("/tmp/frozen.sock")
        );
    }

    /// A repair must reuse the *same* shared source, not a snapshot of it.
    ///
    /// The failure this pins is silent: a repaired daemon builds a new
    /// worker factory, so if the plan drops the binding every later subagent goes
    /// back to static assembly and keeps running pre-save parameters while the
    /// settings UI shows the new ones. Pointer equality is the strongest thing
    /// checkable without spawning a provider; a copied source would pass a mere
    /// `is_some` check and still stop seeing writes.
    ///
    /// Built through the real constructor on purpose: a test that fills the
    /// private plan by hand only proves the struct has a field.
    #[test]
    fn a_managed_binding_carries_the_shared_settings_source_into_its_repair_plan() {
        use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
        use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;

        let directory = tempfile::TempDir::new().unwrap();
        let live = yi_agent_runtime::live_settings::LiveSettings::shared(
            directory.path().join("settings.json"),
        );
        let settings = RuntimeSettingsBinding {
            live: std::sync::Arc::clone(&live),
            sources: std::sync::Arc::new(FrozenRuntimeSources::default()),
        };
        let cfg = repair_test_config(directory.path());

        let binding = RuntimeBinding::managed_with_live_settings(
            &cfg,
            directory.path().join("runtime"),
            directory.path().join("models.json"),
            std::sync::Arc::new(attached(directory.path())),
            Some(settings.clone()),
        );

        let carried = binding
            .repair
            .as_ref()
            .expect("a self-healing binding always has a repair plan")
            .live_settings
            .as_ref()
            .expect("the plan must carry the binding");
        assert!(
            std::sync::Arc::ptr_eq(&carried.live, &settings.live),
            "a repaired daemon must read the same source instance it started with"
        );
    }

    /// The historical four-argument constructor stays static.
    ///
    /// Callers that never opted into live settings must not start reading a
    /// `settings.json` they never asked for, so this pins the default.
    #[test]
    fn a_plain_managed_binding_has_no_live_settings() {
        let directory = tempfile::TempDir::new().unwrap();
        let cfg = repair_test_config(directory.path());
        let binding = RuntimeBinding::managed(
            &cfg,
            directory.path().join("runtime"),
            directory.path().join("models.json"),
            std::sync::Arc::new(attached(directory.path())),
        );
        assert!(
            binding
                .repair
                .as_ref()
                .expect("a self-healing binding always has a repair plan")
                .live_settings
                .is_none(),
            "without an explicit binding the repair plan must stay static"
        );
    }

    #[test]
    fn a_fixed_binding_cannot_repair() {
        let binding = RuntimeBinding::fixed(handle("/tmp/frozen.sock"));
        assert!(
            binding.repair().is_err(),
            "TUI bindings have no repair plan"
        );
    }

    #[test]
    fn a_dead_socket_is_a_liveness_error() {
        let dead = IpcError::Io(IoError::new(ErrorKind::ConnectionRefused, "refused"));
        assert!(is_liveness_error(&dead));
    }

    #[test]
    fn a_frame_too_large_is_not_a_liveness_error() {
        assert!(!is_liveness_error(&IpcError::FrameTooLarge));
    }

    /// A read deadline is the transport telling us "no reply yet".
    ///
    /// macOS reports it as `EAGAIN` (`WouldBlock`), Linux may report `TimedOut`,
    /// and neither used to count as a liveness failure -- so the self-heal path
    /// that repairs a dead runtime and retries an idempotent request never ran
    /// for a timeout on macOS.
    #[test]
    fn a_read_deadline_is_a_liveness_error() {
        for kind in [
            ErrorKind::TimedOut,
            ErrorKind::WouldBlock,
            ErrorKind::UnexpectedEof,
        ] {
            let error = IpcError::Io(IoError::new(kind, "no reply"));
            assert!(is_liveness_error(&error), "{kind:?} must self-heal");
        }
    }

    /// A timeout is *ambiguous*, never "the request never left".
    ///
    /// `never_left_the_client` decides whether a single-shot write may be resent
    /// after a repair. A deadline fires on the read side, so the daemon may have
    /// applied the request already; treating it as "never delivered" would let a
    /// spawn happen twice.
    #[test]
    fn a_timeout_does_not_prove_the_request_never_left() {
        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            let error = IpcError::Io(IoError::new(kind, "no reply"));
            assert!(is_liveness_error(&error));
            assert!(
                !crate::thread_root::never_left_the_client_for_test(&error),
                "{kind:?} must stay on the ambiguous side"
            );
        }
    }

    /// 陈旧 root 的判据：daemon 明确说「这个 session / root 我不认识」。
    /// 实测替换后的 daemon 对 send_message / spawn_agent / wait_agent / detach
    /// 四条路径稳定返回 NotFound（见 spec §1.3）。
    #[test]
    fn a_not_found_response_marks_the_root_stale() {
        let response = IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::NotFound,
            message: None,
        };
        assert!(is_stale_root_response(&response));
    }

    #[test]
    fn an_authority_denied_response_marks_the_root_stale() {
        let response = IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::AuthorityDenied,
            message: None,
        };
        assert!(is_stale_root_response(&response));
    }

    /// 业务拒绝绝不能被当成「root 过期」，否则一次参数错误就会触发 repair。
    #[test]
    fn a_business_rejection_is_not_a_stale_root() {
        for code in [
            yi_agent_store::ipc::IpcErrorCode::Validation,
            yi_agent_store::ipc::IpcErrorCode::RateLimited,
            yi_agent_store::ipc::IpcErrorCode::InvalidState,
            yi_agent_store::ipc::IpcErrorCode::Conflict,
            yi_agent_store::ipc::IpcErrorCode::Internal,
        ] {
            let response = IpcResponse::Error {
                code,
                message: Some("business".into()),
            };
            assert!(
                !is_stale_root_response(&response),
                "{code} is business-layer"
            );
        }
        assert!(!is_stale_root_response(&IpcResponse::Stopping));
    }
}

#[cfg(test)]
mod idle_clock_tests {
    use super::*;

    fn fixed_binding() -> Arc<RuntimeBinding> {
        RuntimeBinding::fixed(RuntimeHandle {
            socket_path: "/tmp/frozen.sock".into(),
            workspace_root: "/tmp/ws".into(),
            session_id: "s".into(),
            task_id: "t".into(),
            capability: "c".into(),
        })
    }

    /// 取句柄就是「用了一次」：空闲计时必须被刷新，否则一个一直在被委派的
    /// 项目会被误判为空闲而回收。
    #[test]
    fn reading_the_handle_resets_the_idle_clock() {
        let binding = fixed_binding();
        std::thread::sleep(Duration::from_millis(120));
        assert!(
            binding.idle_for() >= Duration::from_millis(100),
            "the clock must advance while the binding is unused"
        );

        let _ = binding.current().expect("fixed bindings always resolve");
        assert!(
            binding.idle_for() < Duration::from_millis(100),
            "reading the handle must reset the clock"
        );
    }

    /// 探测不得刷新空闲时钟：调 `current_handle_no_touch` 之后 `idle_for` 必须
    /// 继续按真实时间增长，而 `current()` 会把它压回零。
    #[test]
    fn current_handle_no_touch_does_not_reset_the_idle_clock() {
        let binding = RuntimeBinding::fixed(RuntimeHandle {
            socket_path: PathBuf::from("/tmp/x.sock"),
            workspace_root: PathBuf::from("/tmp"),
            session_id: String::new(),
            task_id: String::new(),
            capability: String::new(),
        });
        binding.backdate_idle_clock(Duration::from_secs(500));
        let before = binding.idle_for();
        let _ = binding.current_handle_no_touch().unwrap();
        let after = binding.idle_for();
        assert!(
            after >= before,
            "probing must not rewind the idle clock: before={before:?} after={after:?}"
        );

        binding.backdate_idle_clock(Duration::from_secs(500));
        let _ = binding.current().unwrap();
        assert!(
            binding.idle_for() < Duration::from_secs(60),
            "current() is documented to touch; this pins the difference"
        );
    }

    /// 委派请求走的不是 `current()`，而是 `current_with_generation()` 那条路。
    /// 它同样必须刷新时钟，否则一个不停接活的项目会被判成空闲。
    #[test]
    fn sending_through_the_generation_path_resets_the_idle_clock() {
        let binding = fixed_binding();
        std::thread::sleep(Duration::from_millis(120));
        assert!(binding.idle_for() >= Duration::from_millis(100));

        let _ = binding.send(|_handle| IpcRequest::Status);
        assert!(
            binding.idle_for() < Duration::from_millis(100),
            "a delegation attempt counts as activity"
        );
    }

    /// 回收必须能在**会话还活着**的前提下真正停掉进程。
    ///
    /// 只从宿主的两张表里摘条目不够：driver 里的委派工具各持一份
    /// `Arc<ThreadRoot>`，root 又持着 `Arc<RuntimeBinding>`，于是 binding 的
    /// Drop 永远等不到，daemon 与监督线程继续跑——「回收」只骗过了表。
    ///
    /// 所以回收要能**原地退休**：丢掉 binding 里的 runtime（Drop 即停进程与监督
    /// 线程），并推进 generation。会话不必删；下次真要委派时 `send` 会照既有
    /// 路径重建 runtime。
    ///
    /// 用 fixed binding 表达这条语义：它没有自己的 runtime，"退休" 的可见效果
    /// 就是 generation 不动（不能去停别人的 daemon），这也是一条要钉住的行为。
    #[test]
    fn retiring_a_binding_that_owns_no_runtime_changes_nothing() {
        let binding = fixed_binding();
        let before = binding.generation();
        binding.retire();
        assert_eq!(
            binding.generation(),
            before,
            "a binding that adopted someone else's daemon must not pretend to drop it"
        );
        assert!(binding.current().is_ok());
    }
}
