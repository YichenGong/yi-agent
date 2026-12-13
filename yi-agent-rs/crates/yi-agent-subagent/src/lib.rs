//! Application-owned construction for daemon subagent workers, plus the client
//! half of the local runtime: attaching an application root and giving it the
//! five delegation tools.
//!
//! There is one delegation tool set: [`register_attached_root_tools`], backed by
//! the conversation's attached [`crate::thread_root::ThreadRoot`]. The per-turn
//! `SessionTurn*Tool` set (all five delegation tools) was removed with the
//! turn-fencing protocol.
//!
//! The TUI and the desktop app-server both drive the same daemon contract, so
//! both build their runtime wiring here rather than each keeping a copy.

pub mod attach;
pub mod binding;
pub mod thread_root;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use futures::StreamExt;
use serde_json::{Value, json};
use yi_agent_core::subagent::task::DeliveryReport;
use yi_agent_core::subagent::task::{
    AttemptId, ChildWriteMode, RootSessionId, TaskId, WorkspaceLeaseId,
};
use yi_agent_core::subagent::trace::TraceAggregator;
use yi_agent_core::subagent::worker::{
    AgentWorkerFactory, StopWitness, WorkerError, WorkerHandle, WorkerRecoveryAttestation,
    WorkerRecoveryContext, WorkerRecoveryPreflight, WorkerRecoveryPreflightResult, WorkerStart,
    WorkerWorkspace, WorkerWorkspaceProvider, WorkerWorkspaceRegistry,
};
use yi_agent_core::{
    Agent, AgentConfig, AgentError, AgentEvent, ContentBlock, Message, Provider, ProviderError,
    ProviderTurnGate, Session, Tool, ToolRegistry, ToolResult,
};
use yi_agent_runtime::models::CatalogWatcher;
use yi_agent_store::schedule::{RetryDecision, RetryFailure, evaluate_retry};
use yi_agent_store::terminal::text_completion_report;

const DEFAULT_PROVIDER_RETRY_LIMIT: u16 = 3;

/// How often an in-flight tool call refreshes the worker's idle clock.
///
/// A single healthy long-running tool (a cold `cargo test` in a fresh worktree
/// easily exceeds a minute) emits no `ToolResult`, so without a heartbeat the
/// 300s idle watchdog kills the worker as `stalled`. Kept comfortably below
/// `WatchdogLimits::default().max_idle_time_secs` at a low write frequency, and
/// it is *only* armed while at least one tool call is outstanding: generated
/// text must never refresh the clock.
const DEFAULT_IN_FLIGHT_TOOL_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);

/// Names a tool result whose originating tool call was not seen. The trace
/// schema requires a name, and this is never a plausible tool name.
const UNKNOWN_TOOL_NAME: &str = "unknown";
#[cfg(not(test))]
const TUI_WAIT_AGENT_TIMEOUT_MS: u64 = 120_000;
#[cfg(test)]
const TUI_WAIT_AGENT_TIMEOUT_MS: u64 = 10;

/// Reuses the selected provider, tool registry, and system prompt for each
/// delegated worker while the supervisor supplies its narrow objective.
/// 由 `effective` 派生、供 worker 启动使用的一组对象。
///
/// 与 `DaemonAgentWorkerFactory` 的静态字段一一对应：装刷新器后它们由
/// 当前清单重建，未装时仍用 `new()` 传入的那份。
struct WorkerParts {
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    config: AgentConfig,
    sandbox: yi_agent_tools::SandboxMode,
    /// The composer the static prompt was rendered by. Kept so a live refresh
    /// composes from the *same* composer instead of a second one whose stable
    /// context could silently differ.
    composer: Arc<yi_agent_runtime::live_settings::prompt::LivePromptComposer>,
    /// The declared context window of the model these parts were built for; the
    /// live threshold must divide by the real window, not a default.
    model_context_length: u32,
    /// The human-facing model name for this task: the catalog entry the role
    /// resolved to, or the effective model string when nothing was hit. Written
    /// back to `tasks.model` so the task list shows what actually ran.
    display_model: String,
}

impl WorkerParts {
    /// 从清单按角色解析出 `effective` 并重建全部派生件。
    ///
    /// 装配口径与 `attach::build_worker_factory` 一致：skills-only 注册表、
    /// 同一组 `bootstrap` 构造函数。两处若漂移，刷新路径就会产出一个与启动
    /// 路径不同的 worker。`role` 只影响模型选择，不影响沙箱或提示词。
    fn rebuild_for_role(
        cfg: &yi_agent_runtime::config::RuntimeConfig,
        catalog: &yi_agent_runtime::models::ModelCatalog,
        role: Option<yi_agent_core::subagent::SubagentRole>,
    ) -> anyhow::Result<Self> {
        let (effective, hit) =
            yi_agent_runtime::models::resolve_subagent_effective(cfg, catalog, role);
        let provider = yi_agent_runtime::bootstrap::build_provider(&effective)?;
        let prompt = yi_agent_runtime::bootstrap::build_prompt_setup(&effective)?;
        let mut registry = ToolRegistry::new();
        if let Some(skills) = &prompt.skills {
            registry.register(Arc::new(yi_agent_tools::SkillTool::new(skills.clone())));
        }
        let config =
            yi_agent_runtime::bootstrap::build_agent_config(&effective, prompt.system_prompt);
        let composer =
            yi_agent_runtime::bootstrap::composer_for(&effective, prompt.catalog.as_ref());
        let model_context_length = effective
            .model_context_length
            .unwrap_or(yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH);
        let display_model = hit.unwrap_or_else(|| effective.model.clone());
        Ok(Self {
            provider,
            tools: Arc::new(registry),
            config,
            sandbox: effective.sandbox,
            composer,
            model_context_length,
            display_model,
        })
    }
}

/// 决定派生件是否需要重建的键：`resolve_effective` 覆盖的 6 个字段全等即命中。
///
/// 刻意**不派生 `Debug`**：`api_key` 是敏感字段，不得进入任何可打印位置。
#[derive(PartialEq, Eq)]
struct EffectiveKey {
    provider: String,
    api_url: String,
    api_key: String,
    model: String,
    api_style: yi_agent_core::ApiStyle,
    reasoning_effort: Option<String>,
}

impl EffectiveKey {
    fn of(cfg: &yi_agent_runtime::config::RuntimeConfig) -> Self {
        Self {
            provider: cfg.provider.clone(),
            api_url: cfg.api_url.clone(),
            api_key: cfg.api_key.clone(),
            model: cfg.model.clone(),
            api_style: cfg.api_style,
            reasoning_effort: cfg.reasoning_effort.clone(),
        }
    }
}

/// 一个角色槽位：决定重建的键 + 该角色上次成功构建的派生件。
///
/// 键里带上解析命中的目录条目名（`Option<String>`），而不只是连接字段：
/// 把某个角色从 `explore_fast` 重新绑定到连接字段逐字节相同、只是改了个名的
/// `explore_model` 时，`EffectiveKey` 会命中，若键里没有条目名就会一直沿用旧
/// 派生件，把已不是绑定条目的旧名字回填进 `tasks.model`。带上名字后这种
/// 重绑定会重建槽位，展示值随之更新。
type RoleSlot = ((EffectiveKey, Option<String>), Arc<WorkerParts>);

/// 按指纹重建派生件所需的一切。
struct WorkerRefresh {
    cfg: yi_agent_runtime::config::RuntimeConfig,
    watcher: Arc<CatalogWatcher>,
    /// 每个角色一个槽位：`None` 是通用子代理，`Some(role)` 是某一角色的路由。
    /// 单槽位会在「explore 与 review 交替委派」时反复重建，故按角色分开。
    cache: Mutex<HashMap<Option<yi_agent_core::subagent::SubagentRole>, RoleSlot>>,
}

impl WorkerRefresh {
    /// 取该角色按当前清单解析出的派生件；键命中则复用该角色的缓存。
    ///
    /// 重建失败（例如新条目 provider 名非法）时保留**该角色**上一次可用派生件：
    /// 一次坏编辑不该当场打断所有委派（与设计文档 §5 的降级策略一致）。若该
    /// 槽位从未成功过，返回 `None`，由工厂回落到启动时装配的基线派生件。
    fn parts(
        &self,
        role: Option<yi_agent_core::subagent::SubagentRole>,
    ) -> Option<Arc<WorkerParts>> {
        let catalog = self.watcher.current();
        let (effective, hit) =
            yi_agent_runtime::models::resolve_subagent_effective(&self.cfg, &catalog, role);
        let key = (EffectiveKey::of(&effective), hit);
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((cached_key, parts)) = cache.get(&role)
            && *cached_key == key
        {
            return Some(Arc::clone(parts));
        }
        match WorkerParts::rebuild_for_role(&self.cfg, &catalog, role) {
            Ok(parts) => {
                let parts = Arc::new(parts);
                cache.insert(role, (key, Arc::clone(&parts)));
                Some(parts)
            }
            Err(error) => {
                tracing::warn!(%error, role = ?role, "could not rebuild worker parts from the current catalog; keeping this role's previous ones");
                cache.get(&role).map(|(_, parts)| Arc::clone(parts))
            }
        }
    }
}

pub struct DaemonAgentWorkerFactory {
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    config: AgentConfig,
    runtime_socket: PathBuf,
    sandbox: yi_agent_tools::SandboxMode,
    sandbox_writable_roots: Vec<PathBuf>,
    workspace_service: Option<Arc<DaemonWorkspaceService>>,
    /// The single registry instance the coordinator registers into and workers
    /// read from. Separate from the position provider so both sides share one map.
    workspace_registry: Option<Arc<DaemonWorkspaceService>>,
    recovery_workspace: Option<PathBuf>,
    catalog: Option<yi_agent_runtime::bootstrap::SkillsCatalogHandle>,
    /// Resident subagent capacity the daemon's coordinator admits. Roots do not
    /// consume it. Defaults to [`yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT`]
    /// so a construction path that omits the builder is unchanged.
    max_resident_subagents: u16,
    /// Direct-child limit passed to each supervisor this daemon creates.
    /// Defaults to [`yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT`].
    max_direct_children: usize,
    /// 装了它才按指纹重建派生件；未装则完全沿用 `new()` 传入的静态字段
    /// （全部测试构造点因此行为不变）。
    refresh: Option<WorkerRefresh>,
    /// 进程级运行期设置绑定。装了它，每个 worker 都会挂上同一份共享来源：
    /// 保存的运行参数因此在 worker 的下一处安全点生效，而不是等下一次委派。
    /// 未装时行为与历史逐字一致（静态装配）。
    live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    /// 静态装配路径（未装刷新器）用的 composer 与上下文长度。两者都只在装了
    /// 绑定时才有值：没有绑定就永远不构造来源，行为与历史逐字一致。
    live_static: Option<(
        Arc<yi_agent_runtime::live_settings::prompt::LivePromptComposer>,
        u32,
    )>,
    /// 装了它，worker 启动前会把本次实际解析出的模型名回填到 `tasks.model`。
    /// 未装时行为与历史逐字一致（不回填）。
    task_model_recorder: Option<Arc<dyn TaskModelRecorder>>,
    /// Periodic idle-clock refresh while a tool call is in flight. Production
    /// default is [`DEFAULT_IN_FLIGHT_TOOL_HEARTBEAT_INTERVAL`]; a field (not a
    /// global) so parallel tests can shorten it without racing each other.
    tool_heartbeat_interval: Duration,
}

/// Writes the model name a worker actually resolved onto its task row.
///
/// The store owns `tasks.model`, so the factory depends on this narrow trait
/// rather than on a coordinator or repository type: a ledger for display
/// metadata must not be a cross-crate dependency, and a write failure is only a
/// warning (execution never blocks on it).
pub trait TaskModelRecorder: Send + Sync {
    fn record(&self, task: &TaskId, model: &str) -> anyhow::Result<()>;
}

/// Default recorder: a lazily opened SQLite connection to the runtime database.
///
/// The factory is built before the daemon creates its database, so the path is
/// resolved on the first write rather than at construction. [`set_task_model`]
/// is a no-op for a missing row, so this never fails a start over a task that
/// settled between resolution and the write.
///
/// [`set_task_model`]: yi_agent_store::repository::RuntimeRepository::set_task_model
pub struct SqliteTaskModelRecorder {
    database: PathBuf,
    repository: Mutex<Option<yi_agent_store::repository::RuntimeRepository>>,
}

impl SqliteTaskModelRecorder {
    pub fn new(database: PathBuf) -> Self {
        Self {
            database,
            repository: Mutex::new(None),
        }
    }

    fn write(&self, task: &TaskId, model: &str) -> anyhow::Result<()> {
        let mut slot = self.repository.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            *slot = Some(yi_agent_store::repository::RuntimeRepository::open(
                &self.database,
            )?);
        }
        slot.as_mut()
            .expect("repository was just opened")
            .set_task_model(task, model)?;
        Ok(())
    }
}

impl TaskModelRecorder for SqliteTaskModelRecorder {
    fn record(&self, task: &TaskId, model: &str) -> anyhow::Result<()> {
        self.write(task, model)
    }
}

impl DaemonAgentWorkerFactory {
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Arc<ToolRegistry>,
        config: AgentConfig,
        runtime_socket: PathBuf,
    ) -> Self {
        Self {
            provider,
            tools,
            config,
            runtime_socket,
            sandbox: yi_agent_tools::SandboxMode::WorkspaceWrite,
            sandbox_writable_roots: Vec::new(),
            workspace_service: None,
            workspace_registry: None,
            recovery_workspace: None,
            catalog: None,
            max_resident_subagents: yi_agent_runtime::config::RESIDENT_SUBAGENTS_DEFAULT,
            max_direct_children: usize::from(yi_agent_runtime::config::DIRECT_CHILDREN_DEFAULT),
            refresh: None,
            live_settings: None,
            live_static: None,
            task_model_recorder: None,
            tool_heartbeat_interval: DEFAULT_IN_FLIGHT_TOOL_HEARTBEAT_INTERVAL,
        }
    }

    /// Hand the process-wide live-settings binding to every worker this factory
    /// starts. Cloning it per worker is cheap and shares one source, so a save
    /// reaches all live workers at once.
    /// Hand the process-wide live-settings binding to every worker this factory
    /// starts.
    ///
    /// Call it after [`Self::with_catalog`] / [`Self::with_catalog_watcher`] so
    /// the static composer is the one that rendered this factory's prompt: the
    /// stable context must be identical between the static and live renders.
    pub fn with_live_settings(
        mut self,
        cfg: yi_agent_runtime::config::RuntimeConfig,
        binding: yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding,
    ) -> Self {
        self.live_static = Some((
            yi_agent_runtime::bootstrap::composer_for(&cfg, self.catalog.as_ref()),
            cfg.model_context_length
                .unwrap_or(yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH),
        ));
        self.live_settings = Some(binding);
        self
    }

    /// The child's model: always the factory's configured model.
    ///
    /// A caller-supplied model is deliberately ignored. Letting a child run on
    /// an arbitrary string means an orchestration agent can name a model the
    /// provider does not serve (e.g. `haiku` on a DeepSeek endpoint); the
    /// worker then fails with a 404 and its card is stranded in `running`.
    fn worker_config_model(&self, _requested: &str) -> String {
        self.config.model.clone()
    }

    pub fn with_sandbox(
        mut self,
        sandbox: yi_agent_tools::SandboxMode,
        writable_roots: Vec<PathBuf>,
    ) -> Self {
        self.sandbox = sandbox;
        self.sandbox_writable_roots = writable_roots;
        self
    }

    /// 让工厂按指纹跟随 `models.json`：`cfg` 是 `resolve_effective` 的基准，
    /// `watcher` 提供当前清单。未调用它时工厂完全静态（零回归）。
    pub fn with_catalog_watcher(
        mut self,
        cfg: yi_agent_runtime::config::RuntimeConfig,
        watcher: Arc<CatalogWatcher>,
    ) -> Self {
        self.refresh = Some(WorkerRefresh {
            cfg,
            watcher,
            cache: Mutex::new(HashMap::new()),
        });
        self
    }

    /// Records the model each worker actually resolved onto its task row.
    ///
    /// Installed on the production daemon path so the task list shows the role's
    /// real model. A construction path that omits it is unchanged: no write, no
    /// read, byte-for-byte today's behaviour.
    pub fn with_task_model_recorder(mut self, recorder: Arc<dyn TaskModelRecorder>) -> Self {
        self.task_model_recorder = Some(recorder);
        self
    }

    /// Test seam: shorten the in-flight tool heartbeat so a unit test can watch
    /// several ticks without waiting a production interval.
    #[cfg(test)]
    fn with_tool_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.tool_heartbeat_interval = interval;
        self
    }

    /// Whether this factory hands a live-settings source to its workers.
    ///
    /// The app-server's project attach takes a binding and must actually spend
    /// it: a factory built with `None` looks identical from the outside until a
    /// worker is spawned, which is far too late to catch a dropped argument.
    #[cfg(test)]
    pub(crate) fn has_live_settings_for_test(&self) -> bool {
        self.live_settings.is_some() && self.live_static.is_some()
    }

    /// 测试接缝：当前清单解析出的模型名。未装刷新器时回落静态配置。
    #[cfg(test)]
    fn resolved_model_for_test(&self) -> String {
        match &self.refresh {
            Some(refresh) => refresh
                .parts(None)
                .map(|parts| parts.config.model.clone())
                .unwrap_or_else(|| self.config.model.clone()),
            None => self.config.model.clone(),
        }
    }

    /// Configures the Git repository from which task worktrees are created.
    pub fn with_workspace(mut self, workspace: PathBuf) -> Self {
        self.recovery_workspace = Some(workspace.clone());
        self.workspace_service = Some(Arc::new(DaemonWorkspaceService::new(workspace.clone())));
        self.workspace_registry = Some(Arc::new(DaemonWorkspaceService::new(workspace)));
        self
    }

    /// Refresh the skills catalog before each worker task starts.
    pub fn with_catalog(
        mut self,
        catalog: Option<yi_agent_runtime::bootstrap::SkillsCatalogHandle>,
    ) -> Self {
        self.catalog = catalog;
        self
    }

    /// Configures the resident subagent capacity this daemon's coordinator
    /// admits, so the configured value reaches the coordinator rather than the
    /// trait default. Roots do not consume it.
    pub fn with_max_resident_subagents(mut self, max_resident_subagents: u16) -> Self {
        self.max_resident_subagents = max_resident_subagents;
        self
    }

    /// Configures how many non-terminal direct children one agent may own, so
    /// the configured value reaches the coordinator rather than the trait
    /// default.
    pub fn with_max_direct_children(mut self, max_direct_children: usize) -> Self {
        self.max_direct_children = max_direct_children;
        self
    }

    /// Recovery/attestation naming path: the tool *names* a single workspace
    /// yields, which the inherited root set never changes. The live worker path
    /// is [`Self::worker_tool_registry`], where the inherited roots do reach
    /// both the FS root set and the shell sandbox.
    fn tool_registry_for_workspace(&self, workspace: PathBuf) -> ToolRegistry {
        let mut tools = (*self.tools).clone();
        // FS 根集就是这一根；shell 沙箱的额外可写根仍走原来的 `sandbox_writable_roots`。
        yi_agent_tools::register_builtin_tools_with_sandbox(
            &mut tools,
            vec![workspace],
            self.sandbox,
            self.sandbox_writable_roots.clone(),
        );
        tools
    }

    fn worker_tool_registry(
        &self,
        workspace: &WorkerWorkspace,
        workspace_mode: ChildWriteMode,
        inherited: Option<yi_agent_core::InheritedSandbox>,
        inherited_roots: Vec<PathBuf>,
    ) -> ToolRegistry {
        self.worker_tool_registry_with_base(
            workspace,
            workspace_mode,
            inherited,
            inherited_roots,
            Arc::clone(&self.tools),
        )
    }

    /// 与 [`Self::worker_tool_registry`] 同逻辑，但基准工具集由调用方给出
    /// （刷新路径传入当前清单重建出的那份）。
    ///
    /// `inherited_roots` 是父会话传下来的关联根集（主根除外；空集 = 今天的
    /// 单根行为）。它进**两个**参数：FS 根集（`read`/`write`/`edit`/`glob`/
    /// `grep` 的路径解析）与 shell 沙箱的可写根集。
    fn worker_tool_registry_with_base(
        &self,
        workspace: &WorkerWorkspace,
        workspace_mode: ChildWriteMode,
        inherited: Option<yi_agent_core::InheritedSandbox>,
        inherited_roots: Vec<PathBuf>,
        base: Arc<ToolRegistry>,
    ) -> ToolRegistry {
        let mut tools = (*base).clone();
        // FS 根集与 shell 沙箱可写根是**两个**参数，必须分开算。顺序上自有
        // worktree 在前：它是这一根 worker 的主根，相对路径与 cwd 都挂在它上面。
        let mut fs_roots = vec![workspace.path.clone()];
        fs_roots.extend(inherited_roots.iter().cloned());
        let (sandbox, writable_roots) = match workspace_mode {
            ChildWriteMode::Coding => {
                // shell 沙箱的可写位置 = FS 根集 + git 内部目录（后者只属于沙箱）。
                let mut writable_roots = fs_roots.clone();
                writable_roots.extend(git_writable_roots_for_worktree(&workspace.path));
                (
                    resolve_effective_sandbox(self.sandbox, inherited),
                    writable_roots,
                )
            }
            // 只读子 agent 继承根集只扩大**读**路径解析；沙箱可写根仍为空。
            ChildWriteMode::ReadOnly => (yi_agent_tools::SandboxMode::ReadOnly, Vec::new()),
        };
        // `writable_roots`（含 git 内部目录）是 shell 沙箱专属，**不得**混进
        // FS 根集——否则 FS 工具能写 git 内部目录。`fs_roots` 里只有该 worker
        // 自己的 worktree 与继承来的关联根。
        //
        // 子代理 shell 必须带上 `YI_AGENT_SUBAGENT=1`：即使继承了父会话历史里的
        // 看板卡片指令，卡片级 CLI（`yi-agent kanban state`）也能据此硬拦截子代理
        // 越权修改整张卡的状态。
        let controller = yi_agent_tools::SandboxController::new(
            yi_agent_core::autonomy::YoloSwitch::new(false),
            sandbox,
            false,
        );
        yi_agent_tools::register_builtin_tools_with_controller_and_env(
            &mut tools,
            fs_roots,
            controller,
            writable_roots,
            vec![("YI_AGENT_SUBAGENT".to_string(), "1".to_string())],
        );
        tools
    }

    fn worker_tool_names_for_workspace(&self, workspace: PathBuf) -> Vec<String> {
        let mut names = self
            .tool_registry_for_workspace(workspace)
            .schemas()
            .into_iter()
            .map(|schema| schema.name)
            .collect::<Vec<_>>();
        names.extend([
            "spawn_agent".to_string(),
            "send_message".to_string(),
            "wait_agent".to_string(),
            "inspect_agent".to_string(),
            "cancel_agent".to_string(),
        ]);
        names.sort();
        names.dedup();
        names
    }

    fn worker_tool_names(&self) -> Vec<String> {
        self.recovery_workspace
            .clone()
            .map(|workspace| self.worker_tool_names_for_workspace(workspace))
            .unwrap_or_else(|| {
                let mut names = self
                    .tools
                    .schemas()
                    .into_iter()
                    .map(|schema| schema.name)
                    .collect::<Vec<_>>();
                names.extend([
                    "spawn_agent".to_string(),
                    "send_message".to_string(),
                    "wait_agent".to_string(),
                    "inspect_agent".to_string(),
                    "cancel_agent".to_string(),
                ]);
                names.sort();
                names.dedup();
                names
            })
    }

    fn recovery_context_for_workspace(
        &self,
        workspace: PathBuf,
        workspace_mode: ChildWriteMode,
    ) -> WorkerRecoveryContext {
        let git_root = git_output(&workspace, &["rev-parse", "--show-toplevel"]);
        let git_head = git_output(&workspace, &["rev-parse", "HEAD"]);
        let git_status = git_command_output(&workspace, &["status", "--porcelain"]).ok();
        let tool_names = self.worker_tool_names_for_workspace(workspace.clone());
        // A read-only worker runs in place: when the position is not a git
        // worktree there is nothing to recover into, and the checkpoint says so
        // explicitly rather than leaving an empty lease to be misread.
        let (worktree_lease, checkpoint_kind) = match (git_root, workspace_mode) {
            (Some(directory), _) => (Some(format!("worktree:{directory}")), "worker_admission"),
            (None, ChildWriteMode::ReadOnly) => (None, "read_only_checkpoint"),
            (None, ChildWriteMode::Coding) => (None, "worker_admission"),
        };
        WorkerRecoveryContext {
            workspace_lease_id: Some(format!("workspace:{}", workspace.display())),
            worktree_lease,
            checkpoint_json: json!({
                "kind": checkpoint_kind,
                "git_head": git_head,
                "git_status": git_status,
            })
            .to_string(),
            tool_state_json: json!({
                "state": "available",
                "registered_tools": tool_names,
            })
            .to_string(),
        }
    }
}

pub struct DaemonWorkspaceService {
    repository_root: PathBuf,
    service: yi_agent_tools::worktree::WorktreeService,
    /// Workspaces resolved from a parent-chosen workdir.
    prepared: Mutex<HashMap<PathBuf, WorkerWorkspace>>,
}

impl DaemonWorkspaceService {
    pub fn new(workspace: PathBuf) -> Self {
        let repository_root = git_output(&workspace, &["rev-parse", "--show-toplevel"])
            .map_or(workspace, PathBuf::from);
        Self {
            repository_root,
            service: yi_agent_tools::worktree::WorktreeService::new(),
            prepared: Mutex::new(HashMap::new()),
        }
    }

    /// Records the position for a parent-chosen workdir.
    ///
    /// The parent prepares the directory itself (`git worktree add`); the daemon
    /// only observes it. A workdir that does not exist, or that git does not
    /// recognize as a worktree, is refused so a coding child cannot silently run
    /// somewhere unprepared.
    pub fn register_workdir(
        &self,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let canonical = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        if !canonical.is_dir() {
            return Err(WorkerError::Startup(format!(
                "workdir does not exist: {} — create it with `git worktree add` first",
                workdir.display()
            )));
        }
        // A coding position must be a git worktree *with a HEAD*. `git init`
        // alone passes `--show-toplevel` while `rev-parse HEAD` fails, so
        // accepting it would defer the failure to delivery, after the child has
        // already run its whole task. Checked before the cache lookup so a
        // position can never be admitted once and then reused after it stopped
        // qualifying.
        let toplevel =
            git_output(&canonical, &["rev-parse", "--show-toplevel"]).ok_or_else(|| {
                WorkerError::Startup(format!(
                    "coding_requires_git:not_a_repository at {}",
                    workdir.display()
                ))
            })?;
        let head = git_output(&canonical, &["rev-parse", "HEAD"]).ok_or_else(|| {
            WorkerError::Startup(format!(
                "coding_requires_git:no_initial_commit at {}",
                workdir.display()
            ))
        })?;
        if let Some(existing) = self
            .prepared
            .lock()
            .expect("prepared workspace mutex poisoned")
            .get(&canonical)
            .cloned()
        {
            return Ok(existing);
        }
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: PathBuf::from(toplevel),
            path: canonical.clone(),
            branch: current_git_branch(&canonical).unwrap_or_default(),
            parent_branch: String::new(),
            base_commit: head,
        };
        self.prepared
            .lock()
            .expect("prepared workspace mutex poisoned")
            .insert(canonical, workspace.clone());
        Ok(workspace)
    }

    fn inspect_delivery_report(
        &self,
        workspace: &WorkerWorkspace,
    ) -> Result<DeliveryReport, WorkerError> {
        // The parent prepared this directory; the daemon only reports on it, so
        // a plain workdir probe replaces the former daemon-managed-worktree
        // inspection.
        let delivery = self
            .service
            .inspect_workdir(&workspace.path, &workspace.base_commit)
            .map_err(|error| WorkerError::Startup(format!("Git workspace error: {error}")))?;
        let head_commit = delivery.head_commit.clone();
        // The base ref is the branch the workdir is on: a delivery is `that
        // branch` at `head_commit`. `parent_branch` is empty for an observed
        // workdir, so using it here would leave the delivery without a base and
        // the reducer would reject it as invalid evidence.
        let base_ref = if delivery.branch.trim().is_empty() {
            workspace.branch.clone()
        } else {
            delivery.branch.clone()
        };
        Ok(DeliveryReport::coding(
            head_commit,
            base_ref,
            workspace.lease_id.clone(),
            serde_json::json!({
                "kind": "clean_delivery",
                "branch": delivery.branch,
                "base_commit": delivery.base_commit,
                "head_commit": delivery.head_commit,
                "clean": delivery.clean,
            })
            .to_string(),
        ))
    }
}

impl WorkerWorkspaceProvider for DaemonWorkspaceService {
    fn read_only_workspace(
        &self,
        parent: Option<&WorkerWorkspace>,
        _task_id: &TaskId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        let path = parent
            .map(|workspace| workspace.path.clone())
            .unwrap_or_else(|| self.repository_root.clone());
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path,
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }

    fn in_place_workspace(
        &self,
        _root_session_id: &RootSessionId,
        _task_id: &TaskId,
        _attempt_id: &AttemptId,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // A task without a parent-prepared workdir runs in the project directory.
        // No branch is recorded: an in-place position is not a worktree the
        // daemon owns.
        Ok(WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: self.repository_root.clone(),
            path: self.repository_root.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        })
    }

    fn workspace_in(
        &self,
        task_id: &TaskId,
        workdir: &std::path::Path,
    ) -> Result<WorkerWorkspace, WorkerError> {
        // The parent already created the directory and the coordinator recorded
        // it; resolve the recorded position, and fall back to probing the workdir
        // itself when this instance holds no record (a different instance than
        // the one the spawn registered into). A workdir the parent never created
        // is still refused.
        if let Some(workspace) =
            WorkerWorkspaceRegistry::prepared_workspace_for_workdir(self, workdir)
        {
            return Ok(workspace);
        }
        let canonical = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        if !canonical.is_dir() {
            return Err(WorkerError::Startup(format!(
                "no prepared workspace for workdir {}; the parent must prepare it before spawning {task_id}",
                workdir.display()
            )));
        }
        self.register_workdir(&canonical)
    }
}

impl WorkerWorkspaceRegistry for DaemonWorkspaceService {
    fn inspect_delivery(&self, workspace: &WorkerWorkspace) -> Result<DeliveryReport, WorkerError> {
        self.inspect_delivery_report(workspace)
    }

    fn observe_workdir(&self, workdir: &std::path::Path) -> Result<WorkerWorkspace, WorkerError> {
        self.register_workdir(workdir)
    }

    fn register_prepared(&self, workspace: &WorkerWorkspace) {
        let canonical = workspace
            .path
            .canonicalize()
            .unwrap_or_else(|_| workspace.path.clone());
        self.prepared
            .lock()
            .expect("prepared workspace mutex poisoned")
            .insert(canonical, workspace.clone());
    }

    fn prepared_workspace_for_workdir(&self, workdir: &std::path::Path) -> Option<WorkerWorkspace> {
        let canonical = workdir
            .canonicalize()
            .unwrap_or_else(|_| workdir.to_path_buf());
        self.prepared
            .lock()
            .expect("prepared workspace mutex poisoned")
            .get(&canonical)
            .cloned()
    }
}

fn provider_retry_failure(error: &AgentError) -> Option<RetryFailure> {
    match error {
        // A timeout is the only transport condition that was always a
        // `Network` failure.
        AgentError::Provider(ProviderError::Network(_)) => Some(RetryFailure::ProviderNetwork),
        // `Connection` is new as a *variant*, but not as a failure: a
        // non-timeout transport break used to arrive here as `Stream` and was
        // classified `ProviderStream`. Keeping that category preserves the
        // runtime's existing retry budget, backoff and telemetry for exactly
        // the same wire condition. Whether a connection break should be
        // retried differently is a core-agent decision (Task 2), not something
        // this compatibility shim may pre-empt.
        AgentError::Provider(ProviderError::Connection(_) | ProviderError::Stream(_)) => {
            Some(RetryFailure::ProviderStream)
        }
        AgentError::Provider(ProviderError::RateLimited) => Some(RetryFailure::ProviderRateLimited),
        AgentError::Provider(ProviderError::Server(_)) => Some(RetryFailure::ProviderServer),
        AgentError::Provider(ProviderError::Auth(_) | ProviderError::InvalidRequest(_))
        | AgentError::ProviderTurnAdmission(_)
        // A failed settings snapshot is a controlled stop, not a transport
        // condition: resending the same operation would only fail the same way.
        | AgentError::LiveSettings(_)
        | AgentError::Compact(_)
        | AgentError::Budget(_)
        | AgentError::RequestTooLarge { .. } => None,
    }
}

fn retry_jitter_millis() -> u16 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| (duration.subsec_millis() % 250) as u16)
        .unwrap_or(0)
}

impl AgentWorkerFactory for DaemonAgentWorkerFactory {
    fn provider_profile_id(&self) -> Option<String> {
        // A daemon owns one configured provider profile; this identifier never
        // contains the API key or any other credential material.
        Some("daemon-default".into())
    }

    fn max_resident_subagents(&self) -> u16 {
        self.max_resident_subagents
    }

    fn max_direct_children(&self) -> usize {
        self.max_direct_children
    }

    fn live_admission_limits(
        &self,
    ) -> Option<std::sync::Arc<dyn yi_agent_core::live_settings::AdmissionLimitsSource>> {
        // Only a factory that was handed a live binding has a source; the
        // static fields above stay authoritative otherwise.
        self.live_settings
            .as_ref()
            .map(|binding| binding.admission_source())
    }

    fn default_workspace_service(&self) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        self.workspace_service
            .as_ref()
            .map(|service| Arc::clone(service) as Arc<dyn WorkerWorkspaceProvider>)
    }

    fn workspace_service_for_project(
        &self,
        workspace: &std::path::Path,
    ) -> Option<Arc<dyn WorkerWorkspaceProvider>> {
        Some(Arc::new(DaemonWorkspaceService::new(
            workspace.to_path_buf(),
        )))
    }

    fn worker_workspace_registry(&self) -> Option<Arc<dyn WorkerWorkspaceRegistry>> {
        // One registry instance for the whole daemon: the coordinator registers a
        // parent-prepared workdir here, and the worker-start read must reach the
        // same map. The per-project position provider stays separate.
        self.workspace_registry
            .as_ref()
            .map(|service| service.clone() as Arc<dyn WorkerWorkspaceRegistry>)
    }

    fn project_workspace_matches(
        &self,
        workspace: &std::path::Path,
        recorded: &WorkerWorkspace,
    ) -> bool {
        // A tracked project is identified by its repository, so a worktree and its
        // checkout are the same project even though their paths differ.
        if let Some(repository_root) = git_output(workspace, &["rev-parse", "--show-toplevel"]) {
            return recorded.repository_root == std::path::Path::new(&repository_root);
        }
        // Not a repository at all -- a plain directory, which is an ordinary
        // workdir for a conversation that never asked for a worktree. There is no
        // repository identity to compare, so the directory *is* the identity, and
        // refusing the match would make re-attaching a root in such a directory
        // impossible: the same root, under the same key, would be rejected as
        // "another repository" forever. Canonicalized, because `$TMPDIR` reaches
        // it as `/var/...` on one path and `/private/var/...` on another.
        canonical_or_self(workspace) == canonical_or_self(&recorded.repository_root)
    }

    fn recovery_context(&self) -> WorkerRecoveryContext {
        // No request to read a mode from, so this stays exactly as it was: the
        // configured recovery workspace is always judged as a coding position.
        self.recovery_workspace
            .clone()
            .map(|workspace| self.recovery_context_for_workspace(workspace, ChildWriteMode::Coding))
            .unwrap_or_default()
    }

    fn recovery_context_for(&self, request: &WorkerStart) -> WorkerRecoveryContext {
        request
            .workspace
            .as_ref()
            .map(|workspace| {
                self.recovery_context_for_workspace(workspace.path.clone(), request.workspace_mode)
            })
            .unwrap_or_else(|| self.recovery_context())
    }

    fn preflight_recovery(
        &self,
        request: WorkerRecoveryPreflight,
    ) -> WorkerRecoveryPreflightResult {
        let actual_tools = recovery_workspace_path(&request.context)
            .map(|workspace| self.worker_tool_names_for_workspace(workspace))
            .unwrap_or_else(|| self.worker_tool_names());
        match validate_recovery_context(&request.context, actual_tools) {
            Ok(attestation) => WorkerRecoveryPreflightResult::Attested(attestation),
            Err(reason) => WorkerRecoveryPreflightResult::Conflict(reason),
        }
    }

    fn start(
        &self,
        request: WorkerStart,
    ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        self.start_with_provider_turn_gate(request, None)
    }

    fn start_with_provider_turn_gate(
        &self,
        request: WorkerStart,
        provider_turn_gate: Option<Arc<dyn ProviderTurnGate>>,
    ) -> futures::future::BoxFuture<'static, Result<WorkerHandle, WorkerError>> {
        // 装了刷新器就用「当前清单」重建出的派生件；否则用 `new()` 传入的静态字段。
        // The role is a lightweight model router: it picks which `WorkerParts`
        // (and so which model) this task runs on, and nothing else. A role with no
        // usable catalog entry falls back to the generic parts.
        let refreshed = self
            .refresh
            .as_ref()
            .and_then(|refresh| refresh.parts(request.subagent_role));
        // Backfill the model this task actually resolved before execution starts,
        // so every list/card read sees it immediately. Display metadata only: a
        // write failure must never block the task.
        if let (Some(recorder), Some(parts)) = (&self.task_model_recorder, refreshed.as_ref())
            && let Err(error) = recorder.record(&request.task_id, &parts.display_model)
        {
            tracing::warn!(
                %error,
                task = %request.task_id,
                model = %parts.display_model,
                "could not record the resolved worker model on the task; continuing"
            );
        }
        let provider = refreshed
            .as_ref()
            .map(|parts| Arc::clone(&parts.provider))
            .unwrap_or_else(|| Arc::clone(&self.provider));
        let Some(workspace) = request.workspace.clone() else {
            return Box::pin(async {
                Err(WorkerError::Startup(
                    "worker workspace assignment is required".into(),
                ))
            });
        };
        let workspace_mode = request.workspace_mode;
        let base_sandbox = refreshed
            .as_ref()
            .map_or(self.sandbox, |parts| parts.sandbox);
        let effective_sandbox = match workspace_mode {
            ChildWriteMode::Coding => {
                resolve_effective_sandbox(base_sandbox, request.inherited_sandbox)
            }
            ChildWriteMode::ReadOnly => yi_agent_tools::SandboxMode::ReadOnly,
        };
        // `request.extra_roots` is not `Copy` and `request` is partially moved
        // further down (`objective`, `initial_user_messages`, `fork_messages`),
        // so take the root set before those moves.
        let extra_roots = request.extra_roots.clone();
        let worker_tools = Arc::new(match refreshed.as_ref() {
            Some(parts) => self.worker_tool_registry_with_base(
                &workspace,
                workspace_mode,
                request.inherited_sandbox,
                extra_roots.clone(),
                Arc::clone(&parts.tools),
            ),
            None => self.worker_tool_registry(
                &workspace,
                workspace_mode,
                request.inherited_sandbox,
                extra_roots.clone(),
            ),
        });
        let mut config = refreshed
            .as_ref()
            .map(|parts| parts.config.clone())
            .unwrap_or_else(|| self.config.clone());
        // 未装刷新器时才走静态取值：有刷新器时 `parts.config.model` 已是当前
        // 清单解析出的模型，不能被静态配置覆盖回去。
        if refreshed.is_none() {
            config.model = self.worker_config_model(&request.model);
        }
        if let Some(catalog) = &self.catalog
            && let Some(prompt) = catalog.current_system_prompt()
        {
            config.system_prompt = Some(prompt);
        }
        let runtime_socket = self.runtime_socket.clone();
        let tool_heartbeat_interval = self.tool_heartbeat_interval;
        let cancellation = request.cancellation.clone();
        let objective = request.objective;
        let initial_user_messages = request.initial_user_messages;
        // The caller's transcript to seed the worker's session with, when the
        // caller asked for a fork. Moved into the spawned thread below.
        let fork_messages = request.fork_messages;
        // The worker's own live transcript, handed to its delegation tools just
        // before the runtime starts so a child forking *this* worker reads the
        // worker's real conversation.
        let worker_caller = CallerContext::unbound();
        let workspace_service = self.workspace_service.clone();
        let workspace_for_delivery = workspace.clone();
        // Built once per worker: the source holds the shared settings `Arc` and
        // the frozen fixed-source table, so the worker adopts a save at its next
        // safe point. The composer is the one that rendered this worker's static
        // prompt, keeping the stable context byte-identical across a refresh.
        let live_settings = match (&self.live_settings, refreshed.as_ref()) {
            (Some(binding), Some(parts)) => Some(binding.agent_source(
                yi_agent_runtime::live_settings::binding::AgentSettingsContext {
                    model_context_length: parts.model_context_length,
                    prompt: Arc::clone(&parts.composer),
                },
            )),
            (Some(binding), None) => self.live_static.as_ref().map(|(composer, length)| {
                binding.agent_source(
                    yi_agent_runtime::live_settings::binding::AgentSettingsContext {
                        model_context_length: *length,
                        prompt: Arc::clone(composer),
                    },
                )
            }),
            (None, _) => None,
        };

        Box::pin(async move {
            if objective.trim().is_empty() {
                return Err(WorkerError::Startup("worker objective is required".into()));
            }
            // The stop proof comes from an observer that joins the real thread,
            // never from the worker's own terminal report. A worker may report
            // `Completed` while its thread, provider stream, and tool children are
            // still alive; only the join returning proves the execution is over.
            let (stop_witness, stop_confirmation) = StopWitness::pair();
            let handle =
                WorkerHandle::new(cancellation.clone()).with_confirmation(stop_confirmation);
            for message in initial_user_messages {
                handle.deliver_worker_message(message);
            }
            let reporter = handle.clone();
            let mut mailbox = handle.subscribe_messages();
            let mut pause = handle.subscribe_pause();
            let mut worker_tools = (*worker_tools).clone();
            // A worker is a short-lived child of the daemon that admitted it, so
            // nothing can replace that daemon underneath it: a fixed binding keeps
            // today's behaviour -- one frozen socket and root for the worker's life.
            let worker_binding =
                crate::binding::RuntimeBinding::fixed(crate::binding::RuntimeHandle {
                    socket_path: runtime_socket.clone(),
                    workspace_root: workspace.path.clone(),
                    session_id: request.root_session_id.to_string(),
                    task_id: request.task_id.to_string(),
                    capability: request.message_capability.clone(),
                });
            let worker_root = crate::thread_root::ThreadRoot::from_handle(
                Arc::clone(&worker_binding),
                crate::AttachedRoot {
                    session_id: request.root_session_id.to_string(),
                    task_id: request.task_id.to_string(),
                    capability: request.message_capability.clone(),
                    workspace: workspace.clone(),
                },
            );
            for tool in [
                Arc::new(DaemonSpawnAgentTool {
                    root: Arc::clone(&worker_root),
                    sandbox: effective_sandbox,
                    // Bound to the worker's own live session below, once the
                    // Agent (and any forked session) exists.
                    caller: worker_caller.clone(),
                }) as Arc<dyn Tool>,
                Arc::new(DaemonSendMessageTool {
                    root: Arc::clone(&worker_root),
                }),
                Arc::new(DaemonWaitAgentTool {
                    root: Arc::clone(&worker_root),
                }),
                Arc::new(DaemonInspectAgentTool {
                    root: Arc::clone(&worker_root),
                }),
                Arc::new(DaemonCancelAgentTool {
                    root: Arc::clone(&worker_root),
                }),
            ] {
                worker_tools.register(tool);
            }
            let worker_tools = Arc::new(worker_tools);
            let worker_thread = std::thread::Builder::new()
                .name("yi-agent-subagent-worker".into())
                .spawn(move || {
                    // The panic fallback needs its own handle: the body below moves
                    // `reporter` into the closures the event loop builds.
                    let panic_reporter = reporter.clone();
                    run_worker_guarding_panics(panic_reporter, move || {
                    let Ok(runtime) = tokio::runtime::Runtime::new() else {
                        reporter.report_failure("could not initialize subagent runtime");
                        return;
                    };
                    runtime.block_on(async move {
                        let mut agent = Agent::new(provider, worker_tools, config);
                        if let Some(fork) = fork_messages {
                            agent = agent.with_session(yi_agent_core::Session::from_messages(fork));
                        }
                        // Reattach after construction: `Agent::new` starts with no
                        // source, and a worker without one would run forever on the
                        // values this daemon was started with.
                        agent = yi_agent_runtime::bootstrap::attach_live_source(
                            agent,
                            live_settings.clone(),
                        );
                        // Ordering matters: bind *after* `with_session`, or the
                        // tool handle would point at the replaced session Arc.
                        worker_caller.bind(agent.session_handle());
                        if let Some(gate) = provider_turn_gate {
                            agent = agent.with_provider_turn_gate(gate);
                        }
                        let mut aggregator = TraceAggregator::new();
                        // Tool call names, kept so a result can be labelled
                        // even though the result event carries only the id.
                        let mut trace_tool_results: HashMap<String, String> = HashMap::new();
                        // Releases buffered text and then states why the child
                        // stopped, so the trace ends with the child's own last
                        // words followed by the reason. Callers run this before
                        // the terminal `reporter.report_*` for that ordering.
                        let end_trace = |aggregator: &mut TraceAggregator, note: &str| {
                            let mut facts = aggregator.flush(Instant::now());
                            facts.extend(aggregator.push_state_note(note, Instant::now()));
                            for fact in facts {
                                reporter.report_trace(fact);
                            }
                        };
                        let mut prompt = objective;
                        let mut provider_retries = 0;
                        let mut requested_delivery_commit = false;
                        let mut retrying_provider = false;
                        'run: loop {
                            let stream = match if retrying_provider {
                                agent.retry_current_session().await
                            } else {
                                agent.run(prompt.clone()).await
                            } {
                                Ok(stream) => stream,
                                Err(error) => {
                                    end_trace(&mut aggregator, &format!("failed: {error}"));
                                    reporter.report_failure(error.to_string());
                                    return;
                                }
                            };
                            let agent_cancellation = agent.cancel_token();
                            let mut stream = Box::pin(stream);
                            let mut cancellation_forwarded = false;
                            let mut pause_forwarded = false;
                            let mut message_prompt = None;
                            let mut assistant_report = String::new();
                            trace_tool_results.clear();
                            // Created per stream pass: `'run` restarts after a
                            // provider retry or a follow-up prompt, and each pass
                            // begins with no tool in flight.
                            let mut tool_heartbeat =
                                tokio::time::interval(tool_heartbeat_interval);
                            tool_heartbeat
                                .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            // `interval` fires immediately on its first tick.
                            // Consume it so the first heartbeat lands one full
                            // interval after a tool actually starts.
                            tool_heartbeat.tick().await;
                            loop {
                                // A silent stretch must still release buffered
                                // text, so the window is checked every pass.
                                for fact in aggregator.due(Instant::now()) {
                                    reporter.report_trace(fact);
                                }
                                tokio::select! {
                                    message = mailbox.recv(), if message_prompt.is_none() => {
                                        let Some(message) = message else {
                                            end_trace(
                                                &mut aggregator,
                                                "failed: worker mailbox closed",
                                            );
                                            reporter.report_failure("worker mailbox closed");
                                            break 'run;
                                        };
                                        // Agent cancellation rolls back an incomplete tool turn.
                                        // The next run keeps the session and adds this message.
                                        message_prompt = Some(format!(
                                            "Direct task message received. Incorporate it before continuing:\n{}",
                                            message.body,
                                        ));
                                        // The message is now bound to the next prompt. Report this
                                        // checkpoint so the daemon can durably prevent replay.
                                        reporter.report_message_consumed(message.id);
                                        agent_cancellation.cancel();
                                    },
                                    _ = cancellation.cancelled(), if !cancellation_forwarded => {
                                        agent_cancellation.cancel();
                                        cancellation_forwarded = true;
                                    },
                                    _ = pause.requested(), if !pause_forwarded => {
                                        agent_cancellation.cancel();
                                        pause_forwarded = true;
                                    },
                                    // Armed only while a tool is outstanding: a
                                    // long healthy call must refresh the idle
                                    // clock, but generated text and streamed
                                    // stdout alone never may.
                                    _ = tool_heartbeat.tick(), if !trace_tool_results.is_empty() => {
                                        reporter.report_meaningful_progress();
                                    },
                                    event = stream.next() => match event {
                                        Some(AgentEvent::Usage { usage, .. }) => {
                                            // 四个分项全带上：worker 是子任务的用量源头，
                                            // 只报 input+output 会让 cache read 在这一层就丢失。
                                            // `cache_*` 是 Option：老 provider 不回该字段。
                                            reporter.report_provider_usage(
                                                u64::from(usage.input_tokens),
                                                u64::from(usage.output_tokens),
                                                u64::from(
                                                    usage.cache_creation_input_tokens.unwrap_or(0),
                                                ),
                                                u64::from(
                                                    usage.cache_read_input_tokens.unwrap_or(0),
                                                ),
                                            );
                                        }
                                        Some(AgentEvent::AssistantText(text)) => {
                                            assistant_report.push_str(&text);
                                            for fact in aggregator.push_text(&text, Instant::now()) {
                                                reporter.report_trace(fact);
                                            }
                                        }
                                        Some(AgentEvent::ToolRetry { .. }) => {
                                            reporter.report_tool_retry();
                                        }
                                        Some(AgentEvent::ProviderRetry { .. }) => {
                                            reporter.report_provider_retry();
                                        }
                                        Some(AgentEvent::ToolResult { id, result }) => {
                                            // Recorded before the success-only
                                            // watchdog signal below, so a failed
                                            // result still reaches the trace.
                                            let name = trace_tool_results
                                                .remove(&id)
                                                .unwrap_or_else(|| UNKNOWN_TOOL_NAME.to_string());
                                            let facts = aggregator.push_tool_result(
                                                &name,
                                                result.is_error,
                                                &trace_tool_result_summary(&result),
                                                Instant::now(),
                                            );
                                            for fact in facts {
                                                reporter.report_trace(fact);
                                            }
                                            if !result.is_error {
                                                // A successful tool result is external, durable progress;
                                                // generated text and streamed stdout are intentionally excluded.
                                                reporter.report_meaningful_progress();
                                            }
                                        }
                                        done @ (Some(AgentEvent::Done { .. }) | None) => {
                                            // `None` is the stream ending, which is
                                            // never a turn-budget stop; only an
                                            // explicit MaxTurns done is.
                                            let done_reason = match &done {
                                                Some(AgentEvent::Done { reason }) => Some(reason),
                                                _ => None,
                                            };
                                            if pause_forwarded {
                                                end_trace(&mut aggregator, "paused");
                                                reporter.report_paused();
                                                break 'run;
                                            }
                                            if matches!(
                                                done_reason,
                                                Some(yi_agent_core::agent::DoneReason::MaxTurns)
                                            ) {
                                                // The loop was cut off at its turn
                                                // ceiling. Never dress the truncated
                                                // transcript up as a finished report.
                                                if workspace_mode == ChildWriteMode::Coding {
                                                    match workspace_service.as_ref() {
                                                        Some(service)
                                                            if service
                                                                .inspect_delivery(&workspace_for_delivery)
                                                                .is_ok() =>
                                                        {
                                                            // Real work landed; the
                                                            // delivery is the result.
                                                            end_trace(&mut aggregator, "completed");
                                                            reporter
                                                                .report_completed_without_delivery();
                                                            break 'run;
                                                        }
                                                        _ => {}
                                                    }
                                                }
                                                end_trace(&mut aggregator, "budget_exhausted");
                                                reporter.report_budget_exhausted(
                                                    assistant_report.trim(),
                                                );
                                                break 'run;
                                            }
                                            if let Some(next_prompt) = message_prompt.take() {
                                                prompt = next_prompt;
                                                retrying_provider = false;
                                                assistant_report.clear();
                                                continue 'run;
                                            }
                                            if workspace_mode == ChildWriteMode::Coding {
                                                if let Some(service) = workspace_service.as_ref() {
                                                    match service.inspect_delivery(&workspace_for_delivery) {
                                                        Ok(delivery) => {
                                                            end_trace(&mut aggregator, "completed");
                                                            reporter.report_delivery(delivery)
                                                        }
                                                        Err(error)
                                                            if !requested_delivery_commit
                                                                && is_dirty_delivery_error(&error) =>
                                                        {
                                                            requested_delivery_commit = true;
                                                            prompt = "Your worktree contains uncommitted changes, so the delivery cannot be reviewed. Run `git status --porcelain`, then stage every intended change with `git add` and create a commit with `git commit -m` in your assigned worktree. Do not only describe the commands; execute them. After committing, verify `git status --porcelain` is empty.".into();
                                                            retrying_provider = false;
                                                            assistant_report.clear();
                                                            continue 'run;
                                                        }
                                                        Err(error)
                                                            if !assistant_report.trim().is_empty()
                                                                && is_empty_delivery_error(&error) =>
                                                        {
                                                            end_trace(&mut aggregator, "completed");
                                                            reporter.report_completed(assistant_report.trim())
                                                        }
                                                        Err(error) => {
                                                            end_trace(
                                                                &mut aggregator,
                                                                &format!("failed: {error}"),
                                                            );
                                                            reporter.report_failure(error.to_string())
                                                        }
                                                    }
                                                } else {
                                                    end_trace(&mut aggregator, "completed");
                                                    reporter.report_completed(assistant_report.trim());
                                                }
                                            } else {
                                                end_trace(&mut aggregator, "completed");
                                                reporter.report_completed(assistant_report.trim());
                                            }
                                            break 'run;
                                        }
                                        Some(AgentEvent::Cancelled) => {
                                            if pause_forwarded {
                                                end_trace(&mut aggregator, "paused");
                                                reporter.report_paused();
                                                break 'run;
                                            }
                                            if let Some(next_prompt) = message_prompt.take() {
                                                prompt = next_prompt;
                                                retrying_provider = false;
                                                assistant_report.clear();
                                                continue 'run;
                                            }
                                            end_trace(&mut aggregator, "cancelled");
                                            reporter.report_cancelled();
                                            break 'run;
                                        }
                                        Some(AgentEvent::Error(error)) => {
                                            let retry = provider_retry_failure(&error).and_then(|failure| {
                                                match evaluate_retry(
                                                    failure,
                                                    provider_retries,
                                                    DEFAULT_PROVIDER_RETRY_LIMIT,
                                                    retry_jitter_millis(),
                                                ) {
                                                    RetryDecision::RetryAfter(delay) => Some(delay),
                                                    RetryDecision::Blocked | RetryDecision::Failed => None,
                                                }
                                            });
                                            if let Some(delay) = retry {
                                                provider_retries += 1;
                                                retrying_provider = true;
                                                reporter.report_provider_retry();
                                                tokio::select! {
                                                    _ = tokio::time::sleep(delay) => continue 'run,
                                                    _ = cancellation.cancelled() => {
                                                        end_trace(&mut aggregator, "cancelled");
                                                        reporter.report_cancelled();
                                                        break 'run;
                                                    }
                                                    _ = pause.requested() => {
                                                        end_trace(&mut aggregator, "paused");
                                                        reporter.report_paused();
                                                        break 'run;
                                                    }
                                                }
                                            }
                                            end_trace(&mut aggregator, &format!("failed: {error}"));
                                            reporter.report_failure(error.to_string());
                                            break 'run;
                                        }
                                        Some(AgentEvent::ToolCall { id, name, input }) => {
                                            // First tool of this pass: restart the
                                            // heartbeat clock so the first tick is a
                                            // full interval away.
                                            if trace_tool_results.is_empty() {
                                                tool_heartbeat.reset();
                                            }
                                            trace_tool_results.insert(id, name.clone());
                                            let facts = aggregator.push_tool_call(
                                                &name,
                                                &trace_tool_call_summary(&input),
                                                Instant::now(),
                                            );
                                            for fact in facts {
                                                reporter.report_trace(fact);
                                            }
                                            // Starting a tool call is an external
                                            // action, not generated text: this also
                                            // covers a non-fatal tool error followed
                                            // by a follow-up call.
                                            reporter.report_meaningful_progress();
                                        }
                                        Some(_) => {}
                                    }
                                }
                            }
                        }
                    });
                    });
                })
                .map_err(|error| {
                    WorkerError::Startup(format!("could not start worker thread: {error}"))
                })?;
            // Observer: its only job is to join. Proof is published *after* the
            // join returns, so the handle can never claim a stop while the real
            // thread still runs. A panic inside the worker also reaches here --
            // `join` returns `Err` once it has unwound -- and still counts as
            // stopped, which is true: the thread is gone.
            std::thread::Builder::new()
                .name("yi-agent-subagent-observer".into())
                .spawn(move || {
                    let _ = worker_thread.join();
                    stop_witness.mark_joined();
                })
                .map_err(|error| {
                    WorkerError::Startup(format!("could not start worker observer: {error}"))
                })?;
            Ok(handle)
        })
    }
}

/// Runs a worker thread's body with panics turned into a reported failure.
///
/// A worker thread has no caller to unwind into: on a shared daemon the thread
/// simply disappears and its task keeps looking alive until the watchdog reaps
/// it. Catching the panic here converts it into the one thing the parent can act
/// on -- a `Failed` event naming the panic -- so the task fails immediately,
/// with a message a user can read, instead of silently.
///
/// `AssertUnwindSafe` is deliberate: this closure is the end of the thread, and
/// nothing observes its state after an unwind. The alternative (proving every
/// captured value is unwind-safe) would buy nothing here.
fn run_worker_guarding_panics<F>(reporter: WorkerHandle, body: F)
where
    F: FnOnce(),
{
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        reporter.report_failure(format!(
            "subagent worker panicked: {}",
            panic_message(&payload)
        ));
    }
}

/// The message a caught panic carried, when it carried one Rust can read.
///
/// `panic!` payloads are `&'static str` or `String` for every ordinary panic;
/// anything else is a custom payload a caller built, and there is nothing to say
/// about it beyond "it panicked".
fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    "non-string panic payload".to_string()
}

/// A short rendering of a tool call's input for the trace: `bash` shows the
/// command it was asked to run, everything else falls back to its JSON. The
/// aggregator truncates long summaries.
fn trace_tool_call_summary(input: &Value) -> String {
    input
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| input.to_string())
}

/// The text a tool produced, joined across its content blocks. Images and other
/// non-text blocks contribute nothing to the trace.
fn trace_tool_result_summary(result: &ToolResult) -> String {
    let mut summary = String::new();
    for block in &result.content {
        if let ContentBlock::Text(text) = block {
            if !summary.is_empty() {
                summary.push('\n');
            }
            summary.push_str(text);
        }
    }
    summary
}

fn is_dirty_delivery_error(error: &WorkerError) -> bool {
    error.to_string().contains("child worktree is dirty")
}

fn is_empty_delivery_error(error: &WorkerError) -> bool {
    error
        .to_string()
        .contains("child delivery has no commits beyond")
}

fn sandbox_mode_from(inherited: yi_agent_core::InheritedSandbox) -> yi_agent_tools::SandboxMode {
    use yi_agent_core::InheritedSandbox;
    use yi_agent_tools::SandboxMode;
    match inherited {
        InheritedSandbox::ReadOnly => SandboxMode::ReadOnly,
        InheritedSandbox::WorkspaceWrite => SandboxMode::WorkspaceWrite,
        InheritedSandbox::DangerFullAccess => SandboxMode::DangerFullAccess,
    }
}

/// Coding children clamp up to at least `WorkspaceWrite` so they can always
/// write their worktree and commit; a `ReadOnly` inheritance cannot make a
/// coding child unable to deliver.
fn resolve_effective_sandbox(
    base: yi_agent_tools::SandboxMode,
    inherited: Option<yi_agent_core::InheritedSandbox>,
) -> yi_agent_tools::SandboxMode {
    use yi_agent_tools::SandboxMode;
    let target = inherited.map(sandbox_mode_from).unwrap_or(base);
    match target {
        SandboxMode::ReadOnly => SandboxMode::WorkspaceWrite,
        other => other,
    }
}

fn sandbox_mode_str(mode: yi_agent_tools::SandboxMode) -> &'static str {
    use yi_agent_tools::SandboxMode;
    match mode {
        SandboxMode::ReadOnly => "read-only",
        SandboxMode::WorkspaceWrite => "workspace-write",
        SandboxMode::DangerFullAccess => "danger-full-access",
    }
}

fn git_writable_roots_for_worktree(workspace: &std::path::Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(git_dir) = git_dir_for_worktree(workspace) {
        roots.push(git_dir.clone());
        if let Some(common_dir) = git_output(workspace, &["rev-parse", "--git-common-dir"]) {
            let common_dir = PathBuf::from(common_dir);
            roots.push(if common_dir.is_absolute() {
                common_dir
            } else {
                workspace.join(common_dir)
            });
        }
    }
    roots
}

fn git_dir_for_worktree(workspace: &std::path::Path) -> Option<PathBuf> {
    let git_dir = git_output(workspace, &["rev-parse", "--git-dir"])?;
    let git_dir = PathBuf::from(git_dir);
    if git_dir.is_absolute() {
        Some(git_dir)
    } else {
        Some(workspace.join(git_dir))
    }
}

/// The checked-out branch of `workdir`, or `None` on a detached HEAD.
fn current_git_branch(workdir: &std::path::Path) -> Option<String> {
    let branch = git_output(workdir, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    (!branch.trim().is_empty() && branch != "HEAD").then_some(branch)
}

/// The path with every symlink resolved, or as given when it cannot be.
///
/// A comparison helper, not a filesystem verdict: a path that does not resolve
/// is still compared, so a diagnostic about a missing directory stays the
/// caller's to make.
fn canonical_or_self(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn git_output(directory: &std::path::Path, args: &[&str]) -> Option<String> {
    git_command_output(directory, args)
        .ok()
        .filter(|value| !value.is_empty())
}

fn git_command_output(directory: &std::path::Path, args: &[&str]) -> Result<String, ()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .map_err(|_| ())?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .ok_or(())
}

fn recovery_workspace_path(context: &WorkerRecoveryContext) -> Option<PathBuf> {
    context
        .workspace_lease_id
        .as_deref()
        .and_then(|value| value.strip_prefix("workspace:"))
        .map(PathBuf::from)
}

/// Performs the recovery gate before an Agent or ordinary worker tool exists.
fn validate_recovery_context(
    context: &WorkerRecoveryContext,
    mut actual: Vec<String>,
) -> Result<WorkerRecoveryAttestation, String> {
    let workspace = context
        .workspace_lease_id
        .as_deref()
        .and_then(|value| value.strip_prefix("workspace:"))
        .ok_or_else(|| "recorded workspace lease is missing".to_string())?;
    let worktree = context
        .worktree_lease
        .as_deref()
        .and_then(|value| value.strip_prefix("worktree:"))
        .ok_or_else(|| "recorded worktree lease is missing".to_string())?;
    let workspace = std::path::Path::new(workspace)
        .canonicalize()
        .map_err(|_| "recorded workspace cannot be inspected".to_string())?;
    let worktree = std::path::Path::new(worktree)
        .canonicalize()
        .map_err(|_| "recorded worktree cannot be inspected".to_string())?;
    if !workspace.starts_with(&worktree) {
        return Err("recorded workspace and worktree cannot prove a safe base".into());
    }
    let checkpoint: Value = serde_json::from_str(&context.checkpoint_json)
        .map_err(|_| "recorded checkpoint is invalid".to_string())?;
    let expected_head = checkpoint
        .get("git_head")
        .and_then(Value::as_str)
        .ok_or_else(|| "recorded checkpoint has no Git HEAD".to_string())?;
    let expected_status = checkpoint
        .get("git_status")
        .and_then(Value::as_str)
        .ok_or_else(|| "recorded checkpoint has no Git status".to_string())?;
    let actual_head = git_command_output(&worktree, &["rev-parse", "HEAD"])
        .map_err(|_| "cannot inspect recorded Git HEAD".to_string())?;
    if actual_head != expected_head {
        return Err("recorded Git HEAD no longer matches checkpoint".into());
    }
    let actual_status = git_command_output(&worktree, &["status", "--porcelain"])
        .map_err(|_| "cannot inspect recorded Git status".to_string())?;
    if actual_status != expected_status {
        return Err("recorded Git status no longer matches checkpoint".into());
    }
    let tool_state: Value = serde_json::from_str(&context.tool_state_json)
        .map_err(|_| "recorded tool state is invalid".to_string())?;
    if tool_state.get("state").and_then(Value::as_str) != Some("available") {
        return Err("recorded tool state is unavailable".into());
    }
    let mut expected = tool_state
        .get("registered_tools")
        .and_then(Value::as_array)
        .ok_or_else(|| "recorded tool list is missing".to_string())?
        .iter()
        .map(|name| {
            name.as_str()
                .map(str::to_owned)
                .ok_or_else(|| "recorded tool list is invalid".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    expected.sort();
    actual.sort();
    if expected != actual {
        return Err("recorded tool state no longer matches the worker".into());
    }
    Ok(WorkerRecoveryAttestation {
        checkpoint_json: json!({
            "kind": "recovery_attestation",
            "git_head": actual_head,
            "git_status": actual_status,
        })
        .to_string(),
        tool_state_json: json!({
            "state": "available",
            "registered_tools": actual,
        })
        .to_string(),
        evidence_json: json!({
            "kind": "deterministic_recovery_preflight",
            "workspace": workspace,
            "worktree": worktree,
            "result": "attested",
        })
        .to_string(),
    })
}

struct DaemonApplicationSendMessageTool {
    root: Arc<crate::thread_root::ThreadRoot>,
}

struct DaemonSendMessageTool {
    root: Arc<crate::thread_root::ThreadRoot>,
}

#[async_trait]
impl Tool for DaemonApplicationSendMessageTool {
    fn name(&self) -> &str {
        "send_message"
    }

    fn description(&self) -> &str {
        "Send a direct message to an adjacent agent."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "recipient": { "type": "string", "description": "Recipient task ID." },
                "message": { "type": "string", "description": "Message body." }
            },
            "required": ["recipient", "message"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(recipient) = args.get("recipient").and_then(Value::as_str) else {
            return ToolResult::error("recipient is required");
        };
        let Some(message) = args.get("message").and_then(Value::as_str) else {
            return ToolResult::error("message is required");
        };
        if message.trim().is_empty() {
            return ToolResult::error("message must be non-empty");
        }
        let recipient = recipient.to_owned();
        let message = message.to_owned();
        // 发消息会改变 daemon 状态：身份层失败不重放，只修好运行时并让模型重试。
        match self
            .root
            .send_as_root(crate::thread_root::RetryPolicy::SingleShot, |handle| {
                yi_agent_store::ipc::IpcRequest::SendApplicationMessage {
                    session_id: handle.session_id.clone(),
                    sender_task_id: handle.task_id.clone(),
                    capability: handle.capability.clone(),
                    recipient_task_id: recipient.clone(),
                    message: message.clone(),
                }
            }) {
            Ok(yi_agent_store::ipc::IpcResponse::MessageQueued) => {
                ToolResult::text("message queued")
            }
            Ok(other) => ToolResult::error(format_ipc_rejection("message", &other)),
            Err(error) => ToolResult::error(format!("daemon is unavailable: {error}")),
        }
    }
}

#[async_trait]
impl Tool for DaemonSendMessageTool {
    fn name(&self) -> &str {
        "send_message"
    }

    fn description(&self) -> &str {
        "Send a structured message to a direct parent or child task."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "recipient": { "type": "string", "description": "Direct parent or child task ID." },
                "message": { "type": "string", "description": "Non-empty message body." }
            },
            "required": ["recipient", "message"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let Some(recipient) = args.get("recipient").and_then(Value::as_str) else {
            return ToolResult::error("recipient is required");
        };
        if recipient.parse::<yi_agent_core::TaskId>().is_err() {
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
        match self
            .root
            .send_as_root(crate::thread_root::RetryPolicy::SingleShot, |handle| {
                yi_agent_store::ipc::IpcRequest::SendMessage {
                    session_id: handle.session_id.clone(),
                    sender_task_id: handle.task_id.clone(),
                    worker_capability: handle.capability.clone(),
                    recipient_task_id: recipient.clone(),
                    message: message.clone(),
                }
            }) {
            Ok(yi_agent_store::ipc::IpcResponse::MessageQueued) => {
                ToolResult::text("message queued")
            }
            Ok(other) => ToolResult::error(format_ipc_rejection("message", &other)),
            Err(error) => ToolResult::error(format!("daemon is unavailable: {error}")),
        }
    }
}

/// The live conversation of whoever is calling a delegation tool.
///
/// Held by the tools and re-resolved on every call, so a rebuilt Agent (new
/// tool registry, post-compaction session) never leaves a tool reading a stale
/// transcript. `bind` is called by the host right after it builds the Agent.
#[derive(Clone, Default)]
pub struct CallerContext {
    session: Arc<Mutex<Option<Arc<Mutex<Session>>>>>,
}

impl CallerContext {
    pub fn unbound() -> Self {
        Self::default()
    }

    pub fn new(session: Arc<Mutex<Session>>) -> Self {
        Self {
            session: Arc::new(Mutex::new(Some(session))),
        }
    }

    pub fn bind(&self, session: Arc<Mutex<Session>>) {
        *self.session.lock().unwrap() = Some(session);
    }

    /// The caller's provider-valid transcript, or `None` when unbound.
    pub fn snapshot(&self) -> Option<Vec<Message>> {
        let guard = self.session.lock().unwrap();
        guard
            .as_ref()
            .map(|session| yi_agent_core::forkable_messages(&session.lock().unwrap()))
    }
}

/// The application root a client attached to, plus what it takes to reach it.
///
/// A root is per project: it names the session, the task the daemon schedules
/// children under, and the capability that proves this client owns the root.
///
/// `Debug` is hand-written rather than derived: `capability` is a live
/// credential, and this type ends up inside values whose rendering reaches the
/// UI (the degraded-delegation warning forwards a cause verbatim). The fields
/// that make a diagnostic useful stay; the capability is printed as a fixed
/// placeholder so no `{:?}` on this type can leak it.
#[derive(Clone, PartialEq, Eq)]
pub struct AttachedRoot {
    pub session_id: String,
    pub task_id: String,
    pub capability: String,
    pub workspace: WorkerWorkspace,
}

impl std::fmt::Debug for AttachedRoot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AttachedRoot")
            .field("session_id", &self.session_id)
            .field("task_id", &self.task_id)
            .field("capability", &"<redacted>")
            .field("workspace", &self.workspace)
            .finish()
    }
}

/// Adds the five delegation tools to a root agent's registry.
pub fn register_attached_root_tools(
    registry: &mut ToolRegistry,
    root: Arc<crate::thread_root::ThreadRoot>,
    controller: yi_agent_tools::SandboxController,
    caller: CallerContext,
) {
    register_attached_root_tools_in_thread(registry, root, controller, None, caller);
}

/// Register the delegation tools with a conversation marker.
///
/// The marker has to be captured here, at assembly time, because the model that
/// calls `spawn_agent` never sees a thread id: it only knows the objective. A
/// client that runs several conversations in one directory therefore binds each
/// conversation's id into its own tool instances, and every child spawned
/// through them is tagged with the conversation that asked for it.
pub fn register_attached_root_tools_in_thread(
    registry: &mut ToolRegistry,
    root: Arc<crate::thread_root::ThreadRoot>,
    controller: yi_agent_tools::SandboxController,
    thread_id: Option<String>,
    caller: CallerContext,
) {
    register_application_subagent_tools_in_thread(registry, root, controller, thread_id, caller);
}

pub fn register_application_subagent_tools(
    registry: &mut ToolRegistry,
    root: Arc<crate::thread_root::ThreadRoot>,
    controller: yi_agent_tools::SandboxController,
    caller: CallerContext,
) {
    register_application_subagent_tools_in_thread(registry, root, controller, None, caller);
}

pub fn register_application_subagent_tools_in_thread(
    registry: &mut ToolRegistry,
    root: Arc<crate::thread_root::ThreadRoot>,
    controller: yi_agent_tools::SandboxController,
    thread_id: Option<String>,
    caller: CallerContext,
) {
    registry.register(Arc::new(DaemonApplicationSpawnAgentTool {
        root: Arc::clone(&root),
        controller,
        thread_id,
        caller,
    }));
    registry.register(Arc::new(DaemonApplicationSendMessageTool {
        root: Arc::clone(&root),
    }));
    registry.register(Arc::new(DaemonWaitAgentTool {
        root: Arc::clone(&root),
    }));
    registry.register(Arc::new(DaemonInspectAgentTool {
        root: Arc::clone(&root),
    }));
    registry.register(Arc::new(DaemonCancelAgentTool {
        root: Arc::clone(&root),
    }));
}

fn format_ipc_rejection(action: &str, response: &yi_agent_store::ipc::IpcResponse) -> String {
    match response {
        yi_agent_store::ipc::IpcResponse::Error {
            code,
            message: Some(message),
        } => format!("daemon rejected {action}: {code}: {message}"),
        yi_agent_store::ipc::IpcResponse::Error {
            code,
            message: None,
        } => format!("daemon rejected {action}: {code}"),
        other => format!("daemon rejected {action}: {other:?}"),
    }
}

/// Resolves the optional `mode` argument for a daemon `spawn_agent` call via the
/// canonical [`ChildWriteMode::parse`], so the tool, the core tool, and the
/// IPC helper agree on the accepted spellings. An omitted mode defaults to
/// read-only; an explicit unknown or non-string value is rejected.
fn spawn_mode(args: &Value) -> Result<ChildWriteMode, ToolResult> {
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
fn spawn_workdir(args: &Value) -> Result<Option<String>, ToolResult> {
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
fn spawn_model(args: &Value) -> Result<Option<String>, ToolResult> {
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
fn spawn_role(args: &Value) -> Result<Option<yi_agent_core::subagent::SubagentRole>, String> {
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
fn spawn_sandbox(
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
enum ForkChoice {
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
fn spawn_fork(args: &Value) -> Result<ForkChoice, ToolResult> {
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
/// `Ok(IpcResponse::Error { .. })` -- `send_request` hands back whatever frame
/// the daemon sent and only transport faults become `Err` -- so the `Ok(other)`
/// arm is the normal rejection channel (bad base64, a seq gap, an over-length
/// chunk, an unknown token), not an exotic one. The store keeps abandoned
/// uploads until process exit with no TTL and no eviction, so a token dropped
/// here would leak its payload for the daemon's lifetime. The
/// `BeginForkUpload` request itself is the one failure with no token to abort.
fn drive_fork_upload(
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
    let mut transport = |request| yi_agent_store::ipc::send_request(socket, request);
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
        let _ = yi_agent_store::ipc::send_request(
            socket,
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
fn coding_requires_git_payload(message: &str) -> Option<String> {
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
fn spawn_fork_token(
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

struct DaemonSpawnAgentTool {
    root: Arc<crate::thread_root::ThreadRoot>,
    sandbox: yi_agent_tools::SandboxMode,
    /// The live conversation that owns this tool, so a `fork:true` spawn can
    /// upload the caller's transcript at call time rather than at assembly.
    caller: CallerContext,
}

struct DaemonApplicationSpawnAgentTool {
    root: Arc<crate::thread_root::ThreadRoot>,
    controller: yi_agent_tools::SandboxController,
    /// The conversation this tool belongs to, captured at assembly time. Every
    /// child it spawns is tagged with it so a client can scope children to the
    /// conversation that asked for them. An older caller leaves it `None` and
    /// the daemon inherits the parent task's marker instead.
    thread_id: Option<String>,
    /// The live conversation that owns this tool, so a `fork:true` spawn can
    /// upload the caller's transcript at call time rather than at assembly.
    caller: CallerContext,
}

struct DaemonInspectAgentTool {
    root: Arc<crate::thread_root::ThreadRoot>,
}

struct DaemonCancelAgentTool {
    root: Arc<crate::thread_root::ThreadRoot>,
}

struct DaemonWaitAgentTool {
    root: Arc<crate::thread_root::ThreadRoot>,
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
/// 普通 worker（`DaemonSpawnAgentTool`）与应用级子代理
/// （`DaemonApplicationSpawnAgentTool`）共用这一份，避免文案漂移。
pub(crate) fn spawn_agent_description() -> &'static str {
    "Create an asynchronously scheduled direct child agent. A 'coding' child needs a git \
     worktree with at least one commit; when the spawn is refused with 'coding_requires_git', \
     ask the user whether to create one there, and do not retry a coding spawn in this session \
     once they decline. The task tree is only two levels deep (root -> child -> leaf): an agent \
     that is already a leaf cannot spawn, so do that work yourself instead. Pass an optional `role` \
     ('explore', 'plan', 'coding', 'review', 'chore') to run the child on that role's configured model; \
     omit it for a general child."
}

/// `spawn_agent` 的 JSON schema。
///
/// 两个 `Daemon*SpawnAgentTool` 共用；两工具的差异只在 `call()` 里沙箱来源
/// （`self.sandbox` vs `self.controller.effective()`），与 schema 无关。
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
                "description": "Directory the child works in. Required for 'coding': it must be inside a git worktree that already has a commit. Create it yourself with `git worktree add <path> -b <branch>` first, or after the user agrees to initialize the project with `git init` plus an initial commit. Omit it for 'read_only': a read-only child runs in your own position and works in non-git directories."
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
impl Tool for DaemonApplicationSpawnAgentTool {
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
        let sandbox = match spawn_sandbox(&args, self.controller.effective()) {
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
        let thread_id = self.thread_id.clone();
        // spawn 会创建子任务：身份层失败绝不重放，只修好运行时并让模型重试。
        let response =
            self.root
                .send_as_root(crate::thread_root::RetryPolicy::SingleShot, |handle| {
                    yi_agent_store::ipc::IpcRequest::SpawnApplicationChild {
                        session_id: handle.session_id.clone(),
                        parent_task_id: handle.task_id.clone(),
                        capability: handle.capability.clone(),
                        objective: objective.clone(),
                        mode: Some(mode.clone()),
                        model: model.clone(),
                        workdir: workdir.clone(),
                        sandbox: sandbox.clone(),
                        fork_token: fork_token.clone(),
                        thread_id: thread_id.clone(),
                        subagent_role,
                    }
                });
        spawn_outcome(response, &handle.socket_path, &fork_token, &objective)
    }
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
            let diff = hop.map(|handle| {
                yi_agent_store::ipc::send_request(
                    &handle.socket_path,
                    yi_agent_store::ipc::IpcRequest::ReadTaskDiff {
                        task_id: task_id.clone(),
                    },
                )
            });
            if let Ok(Ok(yi_agent_store::ipc::IpcResponse::TaskDiff { diff, .. })) = diff {
                payload["diff"] = json!(diff);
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
        let sandbox = match spawn_sandbox(&args, self.sandbox) {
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
        let response =
            self.root
                .send_as_root(crate::thread_root::RetryPolicy::SingleShot, |handle| {
                    yi_agent_store::ipc::IpcRequest::SpawnChild {
                        session_id: handle.session_id.clone(),
                        parent_task_id: handle.task_id.clone(),
                        objective: objective.clone(),
                        mode: Some(mode.clone()),
                        model: model.clone(),
                        workdir: workdir.clone(),
                        sandbox: sandbox.clone(),
                        fork_token: fork_token.clone(),
                        subagent_role,
                    }
                });
        spawn_outcome(response, &handle.socket_path, &fork_token, &objective)
    }
}

#[cfg(test)]
mod worker_panic_isolation_tests {
    use super::*;
    use yi_agent_core::subagent::worker::WorkerEvent;

    /// A panicking worker must fail its own task, not the whole daemon.
    ///
    /// On a shared daemon there is no user at the terminal to notice the thread
    /// disappeared: without this, the task simply stops reporting and stays
    /// "running" until the watchdog reaps it. The failure has to be *reported*,
    /// and it has to name the panic so the parent can tell it from a normal error.
    #[test]
    fn a_worker_panic_is_reported_as_a_failure() {
        let handle = WorkerHandle::new(tokio_util::sync::CancellationToken::new());

        run_worker_guarding_panics(handle.clone(), || {
            panic!("the provider stream exploded");
        });

        let events = handle.take_events();
        let failed = events
            .iter()
            .find_map(|event| match event {
                WorkerEvent::Failed(message) => Some(message.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("a panic must be reported as a failure, got {events:?}"));
        assert!(
            failed.contains("subagent worker panicked"),
            "the failure must say what happened: {failed}"
        );
        assert!(
            failed.contains("the provider stream exploded"),
            "the failure must carry the panic message: {failed}"
        );
    }

    /// A worker that returns normally must not be reported as failed.
    #[test]
    fn a_worker_that_returns_reports_nothing() {
        let handle = WorkerHandle::new(tokio_util::sync::CancellationToken::new());
        run_worker_guarding_panics(handle.clone(), || {});
        assert!(
            handle.take_events().is_empty(),
            "a clean return must not invent a failure"
        );
    }
}

#[cfg(test)]
mod tests {
    /// Review I1: the runtime retry category for a non-timeout connection break
    /// must be the one a non-timeout transport break already had. Before the
    /// `Connection` variant existed those failures arrived as `Stream`, so
    /// `ProviderStream` is the only compatible mapping; folding them into
    /// `ProviderNetwork` would silently change the budget/backoff/telemetry of
    /// the same wire event.
    #[test]
    fn a_connection_break_keeps_the_retry_category_a_transport_break_had() {
        use super::provider_retry_failure;
        use yi_agent_core::agent::AgentError;
        use yi_agent_core::provider::ProviderError;
        use yi_agent_store::schedule::RetryFailure;

        assert_eq!(
            provider_retry_failure(&AgentError::Provider(ProviderError::Connection(
                "connection reset by peer".into()
            ))),
            Some(RetryFailure::ProviderStream),
            "a connection break must keep the category a non-timeout transport break had"
        );
        assert_eq!(
            provider_retry_failure(&AgentError::Provider(ProviderError::Network(
                "timed out".into()
            ))),
            Some(RetryFailure::ProviderNetwork),
            "a timeout is still the only Network failure"
        );
        assert_eq!(
            provider_retry_failure(&AgentError::Provider(ProviderError::Stream(
                "bad json".into()
            ))),
            Some(RetryFailure::ProviderStream)
        );
        assert_eq!(
            provider_retry_failure(&AgentError::Provider(ProviderError::Auth("no key".into()))),
            None,
            "a credential failure is deterministic and must not be retried"
        );
    }

    /// A plain directory is still a project, so re-attaching its root must work.
    ///
    /// The repository check asked git for the top level, and a directory that is not
    /// a repository has none. Reporting "not the same project" for a workdir that is
    /// simply not under git made every re-attach of that root fail forever -- the
    /// exact refusal a conversation saw as `application root workspace does not match
    /// its recorded repository` when it delegated from a scratch directory.
    #[test]
    fn a_directory_that_is_not_a_repository_matches_itself() {
        let directory = tempfile::tempdir().expect("a temp dir");
        let project = directory.path().join("plain-project");
        std::fs::create_dir_all(&project).expect("a plain project directory");
        let worker = tests::worker_factory(yi_agent_tools::SandboxMode::WorkspaceWrite);
        let recorded = yi_agent_core::subagent::worker::WorkerWorkspace {
            lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
            repository_root: project.clone(),
            path: project.clone(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        };

        assert!(
            worker.project_workspace_matches(&project, &recorded),
            "a non-repository directory must be identified by its own path"
        );
        assert!(
            !worker.project_workspace_matches(directory.path(), &recorded),
            "a different directory is still a different project"
        );
    }

    /// The whole point of the root refactor: the five application delegation tools
    /// share one conversation root instead of freezing their own socket.
    #[test]
    fn application_tools_share_one_root() {
        let root = test_root(
            PathBuf::from("/tmp/unused.sock"),
            "s".into(),
            "t".into(),
            "c".into(),
        );
        let mut registry = ToolRegistry::new();
        register_attached_root_tools(
            &mut registry,
            root,
            yi_agent_tools::SandboxController::new(
                yi_agent_core::autonomy::YoloSwitch::new(false),
                yi_agent_tools::SandboxMode::WorkspaceWrite,
                false,
            ),
            CallerContext::unbound(),
        );
        for name in [
            "spawn_agent",
            "wait_agent",
            "send_message",
            "inspect_agent",
            "cancel_agent",
        ] {
            assert!(registry.get(name).is_some(), "{name} must be registered");
        }
        // 交付即完成：验收是父自己的 git 动作，运行时不再有交互式 review 工具。
        assert!(
            registry.get("review_agent").is_none(),
            "review_agent must not be registered: delivery is terminal and integration is the parent's own git action"
        );
    }

    #[test]
    fn a_bound_caller_context_snapshots_the_live_session() {
        let session = Arc::new(Mutex::new(Session::new()));
        let caller = CallerContext::new(Arc::clone(&session));
        session
            .lock()
            .unwrap()
            .push(Message::user("parent history"));

        let snapshot = caller.snapshot().expect("bound context yields a snapshot");
        assert_eq!(snapshot.len(), 1);

        // 活句柄：绑定后新增的消息，下一次 snapshot 必须看得到
        session.lock().unwrap().push(Message::user("later"));
        assert_eq!(caller.snapshot().unwrap().len(), 2);
    }

    #[test]
    fn an_unbound_caller_context_has_no_snapshot() {
        assert!(CallerContext::unbound().snapshot().is_none());
    }

    /// The application spawn tool's schema, so the `fork` contract is asserted
    /// against the same tool a client actually registers.
    fn application_spawn_schema() -> Value {
        DaemonApplicationSpawnAgentTool {
            root: test_root(
                PathBuf::from("/tmp/unused.sock"),
                "s".into(),
                "t".into(),
                "c".into(),
            ),
            controller: yi_agent_tools::SandboxController::new(
                yi_agent_core::autonomy::YoloSwitch::new(false),
                yi_agent_tools::SandboxMode::WorkspaceWrite,
                false,
            ),
            thread_id: None,
            caller: CallerContext::unbound(),
        }
        .schema()
    }

    /// The core spawn tool's schema: a daemon worker's own delegation surface.
    fn core_spawn_schema() -> Value {
        DaemonSpawnAgentTool {
            root: test_root(
                PathBuf::from("/tmp/unused.sock"),
                "s".into(),
                "t".into(),
                "c".into(),
            ),
            sandbox: yi_agent_tools::SandboxMode::ReadOnly,
            caller: CallerContext::unbound(),
        }
        .schema()
    }

    #[test]
    fn both_spawn_schemas_offer_fork_and_default_to_true() {
        for schema in [application_spawn_schema(), core_spawn_schema()] {
            assert_eq!(schema["properties"]["fork"]["type"], "boolean");
            assert_eq!(schema["properties"]["fork"]["default"], true);
            assert_eq!(
                schema["required"],
                json!(["task"]),
                "fork must stay optional"
            );
        }
    }

    #[test]
    fn spawn_agent_schema_pins_the_wire_contract() {
        let schema = spawn_agent_schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["required"], serde_json::json!(["task"]));
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            serde_json::json!(["coding", "read_only"])
        );
        // The first sentence is the tool's identity and must survive any later
        // elaboration; the rest of this test pins what that elaboration says.
        let description = spawn_agent_description();
        assert!(
            description.starts_with("Create an asynchronously scheduled direct child agent."),
            "{description}"
        );
        assert!(
            description.contains("coding_requires_git"),
            "the model knows this code only if the tool description names it: {description}"
        );
        // A leaf that tries to spawn only learns the limit from a refusal. The
        // description is the one place the model can learn it *before* wasting a
        // call, so the two-level rule has to be stated here.
        assert!(
            description.contains("two levels"),
            "the description must state the two-level limit so a leaf does not try: {description}"
        );
        let workdir = schema["properties"]["workdir"]["description"]
            .as_str()
            .expect("workdir description");
        assert!(
            workdir.contains("git worktree") || workdir.contains("git repository"),
            "the model must know coding needs git: {workdir}"
        );
        assert!(
            workdir.contains("commit"),
            "a repository with no commit still fails, so the description must say so: {workdir}"
        );
    }

    #[tokio::test]
    async fn fork_requested_without_a_bound_caller_fails_explicitly() {
        let tool = DaemonSpawnAgentTool {
            root: test_root(
                PathBuf::from("/tmp/unused.sock"),
                "s".into(),
                "t".into(),
                "c".into(),
            ),
            sandbox: yi_agent_tools::SandboxMode::ReadOnly,
            caller: CallerContext::unbound(),
        };

        let result = tool.call(json!({ "task": "do it", "fork": true })).await;

        assert!(result.is_error);
        assert!(matches!(
            result.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)]
                if text.contains("fork requested but no caller context available")
        ));
    }

    /// A daemon-side chunk rejection arrives as `Ok(IpcResponse::Error { .. })`:
    /// `send_request` only turns transport faults into `Err`. That arm is the
    /// normal rejection channel, and it must abort the upload rather than leave
    /// the store holding a payload it has no TTL or eviction for.
    #[test]
    fn a_rejected_chunk_aborts_the_fork_upload_instead_of_leaking_it() {
        let mut requests = Vec::new();
        let mut transport = |request: yi_agent_store::ipc::IpcRequest| -> Result<
            yi_agent_store::ipc::IpcResponse,
            yi_agent_store::ipc::IpcError,
        > {
            let response = match &request {
                yi_agent_store::ipc::IpcRequest::BeginForkUpload { total_bytes, .. } => {
                    assert_eq!(*total_bytes, 4, "the declared length is the payload's");
                    Ok(yi_agent_store::ipc::IpcResponse::ForkUploadStarted {
                        fork_token: "tok".into(),
                    })
                }
                yi_agent_store::ipc::IpcRequest::AppendForkChunk { .. } => {
                    Ok(yi_agent_store::ipc::IpcResponse::Error {
                        code: yi_agent_store::ipc::IpcErrorCode::Validation,
                        message: Some("chunk is not valid base64".into()),
                    })
                }
                yi_agent_store::ipc::IpcRequest::AbortForkUpload { .. } => {
                    Ok(yi_agent_store::ipc::IpcResponse::ForkUploadAborted)
                }
                other => panic!("unexpected request after the rejection: {other:?}"),
            };
            requests.push(request);
            response
        };

        let result = drive_fork_upload(
            &mut transport,
            "session".into(),
            "caller".into(),
            "capability".into(),
            vec![1, 2, 3, 4],
        );

        let error = result.expect_err("a rejected chunk must fail the upload");
        assert!(error.is_error);
        assert!(
            matches!(
                error.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(text)]
                    if text.contains("daemon rejected fork chunk")
                        && text.contains("chunk is not valid base64")
            ),
            "the daemon's rejection must surface: {:?}",
            error.content
        );
        assert!(
            matches!(
                requests.as_slice(),
                [
                    yi_agent_store::ipc::IpcRequest::BeginForkUpload { .. },
                    yi_agent_store::ipc::IpcRequest::AppendForkChunk { .. },
                    yi_agent_store::ipc::IpcRequest::AbortForkUpload { fork_token },
                ] if fork_token == "tok"
            ),
            "the rejected upload must be aborted, got {requests:?}"
        );
    }

    /// The transport-fault arm keeps aborting the upload, and must do so without
    /// the abort's own reply being mistaken for a chunk acknowledgement.
    #[test]
    fn a_transport_fault_on_a_chunk_still_aborts_the_fork_upload() {
        let mut requests = Vec::new();
        let mut transport = |request: yi_agent_store::ipc::IpcRequest| -> Result<
            yi_agent_store::ipc::IpcResponse,
            yi_agent_store::ipc::IpcError,
        > {
            let response = match &request {
                yi_agent_store::ipc::IpcRequest::BeginForkUpload { .. } => {
                    Ok(yi_agent_store::ipc::IpcResponse::ForkUploadStarted {
                        fork_token: "tok".into(),
                    })
                }
                yi_agent_store::ipc::IpcRequest::AppendForkChunk { .. } => {
                    Err(yi_agent_store::ipc::IpcError::Json(serde_json::Error::io(
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "simulated transport failure",
                        ),
                    )))
                }
                yi_agent_store::ipc::IpcRequest::AbortForkUpload { .. } => {
                    Ok(yi_agent_store::ipc::IpcResponse::ForkUploadAborted)
                }
                other => panic!("unexpected request after the fault: {other:?}"),
            };
            requests.push(request);
            response
        };

        let result = drive_fork_upload(
            &mut transport,
            "session".into(),
            "caller".into(),
            "capability".into(),
            vec![1, 2, 3, 4],
        );

        let error = result.expect_err("a transport fault must fail the upload");
        assert!(error.is_error);
        assert!(
            matches!(
                error.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(text)]
                    if text.contains("daemon is unavailable")
            ),
            "the transport fault must surface: {:?}",
            error.content
        );
        assert!(
            matches!(
                requests.as_slice(),
                [
                    yi_agent_store::ipc::IpcRequest::BeginForkUpload { .. },
                    yi_agent_store::ipc::IpcRequest::AppendForkChunk { .. },
                    yi_agent_store::ipc::IpcRequest::AbortForkUpload { fork_token },
                ] if fork_token == "tok"
            ),
            "the faulted upload must be aborted, got {requests:?}"
        );
    }

    /// A fixed binding over literals, for tools exercised without a live daemon.
    fn test_binding(
        socket: PathBuf,
        session: String,
        task: String,
        capability: String,
    ) -> Arc<crate::binding::RuntimeBinding> {
        crate::binding::RuntimeBinding::fixed(crate::binding::RuntimeHandle {
            socket_path: socket,
            workspace_root: PathBuf::from("/tmp/unused-ws"),
            session_id: session,
            task_id: task,
            capability,
        })
    }

    /// A root handle over literals, for tools exercised without a live daemon.
    fn test_root(
        socket: PathBuf,
        session: String,
        task: String,
        capability: String,
    ) -> Arc<crate::thread_root::ThreadRoot> {
        let binding = test_binding(socket, session.clone(), task.clone(), capability.clone());
        crate::thread_root::ThreadRoot::from_handle(
            binding,
            crate::AttachedRoot {
                session_id: session,
                task_id: task,
                capability,
                workspace: yi_agent_core::subagent::worker::WorkerWorkspace {
                    lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                    repository_root: PathBuf::from("/tmp/unused-ws"),
                    path: PathBuf::from("/tmp/unused-ws"),
                    branch: String::new(),
                    parent_branch: String::new(),
                    base_commit: String::new(),
                },
            },
        )
    }

    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use futures::StreamExt;
    use futures::stream::BoxStream;
    use tempfile::TempDir;
    use yi_agent_core::subagent::task::{AttemptId, MessageId, RootSessionId, TaskId};
    use yi_agent_core::subagent::trace::TraceFact;
    use yi_agent_core::subagent::worker::{
        AgentWorkerFactory, WorkerEvent, WorkerMessage, WorkerStart, WorkerWatchdogEvent,
    };
    use yi_agent_core::{ProviderError, ProviderEvent, ProviderRequest, TokenUsage};
    use yi_agent_store::ipc::{Daemon, IpcRequest, IpcResponse, send_request};
    use yi_agent_store::repository::RuntimeRepository;
    use yi_agent_store::runtime::RuntimeCoordinator;

    use super::*;

    struct HangingProvider;

    #[async_trait]
    impl Provider for HangingProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            Ok(futures::stream::pending().boxed())
        }
    }

    #[test]
    fn ipc_rejection_formatter_includes_error_message() {
        let response = IpcResponse::Error {
            code: yi_agent_store::ipc::IpcErrorCode::InvalidState,
            message: Some("an agent may have at most 8 direct children".into()),
        };

        assert_eq!(
            format_ipc_rejection("spawn request", &response),
            "daemon rejected spawn request: invalid_state: an agent may have at most 8 direct children"
        );
    }

    /// 测试用 `RuntimeConfig`：`RuntimeConfig` 无 `Default`，逐字段写出。
    /// 字段集与 `attach.rs` 的 `base_config` 同构。
    fn watcher_test_config(workdir: &std::path::Path) -> yi_agent_runtime::config::RuntimeConfig {
        yi_agent_runtime::config::RuntimeConfig {
            provider: "openai".into(),
            api_url: "http://127.0.0.1:9/v1".into(),
            api_key: "k".into(),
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
            max_history_images: None,
            max_image_dimension: yi_agent_runtime::config::MAX_IMAGE_DIMENSION_DEFAULT,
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
            role_prompt: None,
        }
    }

    /// 装了 watcher 的工厂必须在下一次调用用上新清单：改 `models.json` 的
    /// `subagent_model` 指向另一条条目后，解析出的模型必须跟着变。
    /// 这是「daemon 不再冻结启动快照」的最小可观测断言。
    #[test]
    fn a_watcher_backed_factory_follows_a_changed_subagent_model() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let catalog = |subagent: &str| {
            format!(
                r#"{{"models":[
                    {{"name":"S1","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-one","api_key":"k"}},
                    {{"name":"S2","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"model-two","api_key":"k"}}
                ],"subagent_model":"{subagent}"}}"#
            )
        };
        std::fs::write(&path, catalog("S1")).unwrap();

        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            dir.path().join("runtime.sock"),
        )
        .with_catalog_watcher(
            watcher_test_config(dir.path()),
            yi_agent_runtime::models::CatalogWatcher::new(path.clone()),
        );

        assert_eq!(factory.resolved_model_for_test(), "model-one");

        std::fs::write(&path, catalog("S2")).unwrap();

        assert_eq!(
            factory.resolved_model_for_test(),
            "model-two",
            "the next call must use the new catalog, not the startup snapshot"
        );
    }

    /// The factory must expose its live limits, otherwise the store's admission
    /// path silently falls back to the static fields and every save is ignored.
    ///
    /// Both directions matter: a factory with no binding must expose nothing
    /// (static callers keep working), and one with a binding must see a save
    /// without being re-created.
    #[test]
    fn a_live_factory_exposes_admission_limits_that_follow_a_save() {
        use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
        use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;
        use yi_agent_runtime::settings::store::PatchMode;

        let directory = TempDir::new().unwrap();
        let settings_path = directory.path().join("settings.json");
        std::fs::write(
            &settings_path,
            r#"{"agent": {"max_direct_children": 3, "max_resident_subagents": 5}}"#,
        )
        .unwrap();

        let static_factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );
        assert!(
            AgentWorkerFactory::live_admission_limits(&static_factory).is_none(),
            "a factory without a binding must keep the static fields authoritative"
        );

        let live = yi_agent_runtime::live_settings::LiveSettings::shared(settings_path);
        let binding = RuntimeSettingsBinding {
            live: Arc::clone(&live),
            sources: Arc::new(FrozenRuntimeSources::default()),
        };
        let factory =
            static_factory.with_live_settings(watcher_test_config(directory.path()), binding);

        let source = AgentWorkerFactory::live_admission_limits(&factory)
            .expect("a live factory must expose its source");
        let limits = source.snapshot().unwrap();
        assert_eq!(limits.direct_children, 3);
        assert_eq!(limits.resident_subagents, 5);

        // One save, no re-creation: the same source reads the new values.
        live.commit(
            &serde_json::json!({
                "agent.max_direct_children": 1,
                "agent.max_resident_subagents": 2,
            }),
            PatchMode::ReplaceProvided,
        )
        .unwrap();
        let limits = source.snapshot().unwrap();
        assert_eq!(limits.direct_children, 1);
        assert_eq!(limits.resident_subagents, 2);
    }

    /// 未装 watcher 的工厂行为必须逐字节不变（零回归门禁）。
    #[test]
    fn a_factory_without_a_watcher_keeps_its_static_config() {
        let dir = tempfile::TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig {
                model: "static-model".into(),
                ..AgentConfig::default()
            },
            dir.path().join("runtime.sock"),
        );
        assert_eq!(factory.worker_config_model("ignored"), "static-model");
    }

    #[test]
    fn a_spawn_ignores_a_requested_model_and_runs_on_the_configured_one() {
        // A child that runs on an arbitrary model string can be pointed at one
        // the provider does not serve (`haiku` on a DeepSeek endpoint), which
        // fails the worker with a 404 and strands its card. The configured
        // model is the only truthful choice.
        let directory = tempfile::TempDir::new().unwrap();
        let factory_config = AgentConfig {
            model: "factory-model".into(),
            ..AgentConfig::default()
        };
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            factory_config,
            directory.path().join("runtime.sock"),
        );

        assert_eq!(
            factory.worker_config_model("small-model"),
            "factory-model",
            "a requested model must never override the configured one"
        );
        assert_eq!(
            factory.worker_config_model(""),
            "factory-model",
            "an empty request inherits the configured model"
        );
    }

    #[test]
    fn recovery_tool_names_include_every_child_orchestration_tool() {
        let directory = tempfile::TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );

        let names = factory.worker_tool_names();

        for expected in [
            "spawn_agent",
            "send_message",
            "wait_agent",
            "inspect_agent",
            "cancel_agent",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "the recovery preflight must know {expected}, got {names:?}"
            );
        }
        // 交付即完成：恢复预检同样不得再暴露已下线的 review 工具。
        assert!(
            !names.contains(&"review_agent".to_string()),
            "the recovery preflight must not know review_agent: delivery is terminal, integration is the parent's own git action, got {names:?}"
        );
    }

    #[tokio::test]
    async fn cancel_agent_requires_a_task_id_and_a_valid_uuid() {
        let tool = DaemonCancelAgentTool {
            root: test_root(
                PathBuf::from("/tmp/unused.sock"),
                "s".into(),
                "c".into(),
                "k".into(),
            ),
        };
        assert!(tool.call(json!({})).await.is_error, "task_id is required");
        assert!(
            tool.call(json!({"task_id": "nope"})).await.is_error,
            "task_id must be a UUID"
        );
    }

    #[tokio::test]
    async fn inspect_agent_rejects_a_missing_task_id_and_returns_a_delivery_summary() {
        let directory = tempfile::TempDir::new().unwrap();
        let socket = directory.path().join("runtime.sock");
        let tool = DaemonInspectAgentTool {
            root: test_root(
                socket.clone(),
                "session".into(),
                "caller".into(),
                "capability".into(),
            ),
        };

        let missing = tool.call(json!({})).await;
        assert!(missing.is_error, "task_id is required");

        let reached = tool.call(json!({"task_id": "not-a-uuid"})).await;
        assert!(
            reached.is_error,
            "a malformed task id fails before any daemon call"
        );
    }

    #[test]
    fn inspect_agent_schema_defaults_include_diff_to_false() {
        let schema = DaemonInspectAgentTool {
            root: test_root(
                PathBuf::from("/tmp/unused.sock"),
                "s".into(),
                "c".into(),
                "k".into(),
            ),
        }
        .schema();
        assert_eq!(schema["properties"]["include_diff"]["default"], false);
        assert_eq!(schema["required"], json!(["task_id"]));
    }

    #[test]
    fn spawn_model_rejects_any_explicit_model() {
        // Children inherit the configured model; an explicit `model` is refused
        // at the tool boundary rather than forwarded to the provider, where an
        // unknown name would fail the worker with a 404.
        let rejected = spawn_model(&json!({"model": "small-model"}))
            .expect_err("an explicit model must be rejected");
        assert!(
            format!("{rejected:?}").contains("model"),
            "the error must name the offending field: {rejected:?}"
        );
        // Omitting `model` remains the only accepted shape.
        assert_eq!(spawn_model(&json!({})).unwrap(), None);
    }

    #[test]
    fn daemon_spawn_mode_uses_the_canonical_parser() {
        assert_eq!(
            spawn_mode(&json!({})).unwrap(),
            ChildWriteMode::ReadOnly,
            "an omitted mode defaults to read-only"
        );
        assert_eq!(
            spawn_mode(&json!({ "mode": "coding" })).unwrap(),
            ChildWriteMode::Coding
        );
        assert_eq!(
            spawn_mode(&json!({ "mode": "read_only" })).unwrap(),
            ChildWriteMode::ReadOnly
        );

        let unknown = spawn_mode(&json!({ "mode": "bogus" })).unwrap_err();
        assert!(unknown.is_error);
        assert!(matches!(
            unknown.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)]
                if text.contains("mode must be 'coding' or 'read_only'")
        ));

        let non_string = spawn_mode(&json!({ "mode": 5 })).unwrap_err();
        assert!(non_string.is_error);
        assert!(matches!(
            non_string.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)] if text.contains("mode must be a string")
        ));
    }

    /// A fresh handle over literals, for exercising the fork helpers without a
    /// live daemon. `test_root` cannot be used here: it is a `ThreadRoot`, not
    /// the `RuntimeHandle` these helpers take.
    fn fork_test_handle() -> crate::binding::RuntimeHandle {
        crate::binding::RuntimeHandle {
            socket_path: PathBuf::from("/tmp/unused.sock"),
            workspace_root: PathBuf::from("/tmp/unused-ws"),
            session_id: "s".into(),
            task_id: "t".into(),
            capability: "c".into(),
        }
    }

    #[test]
    fn daemon_spawn_fork_defaults_to_yes_and_parses_both_explicit_spellings() {
        assert_eq!(
            spawn_fork(&json!({})).unwrap(),
            ForkChoice::Default,
            "an omitted fork must take the new default-on path"
        );
        assert_eq!(
            spawn_fork(&json!({ "fork": true })).unwrap(),
            ForkChoice::Yes,
            "an explicit true is a caller requirement"
        );
        assert_eq!(
            spawn_fork(&json!({ "fork": false })).unwrap(),
            ForkChoice::No,
            "an explicit false is the escape hatch"
        );

        let bad = spawn_fork(&json!({ "fork": "yes" })).unwrap_err();
        assert!(bad.is_error);
        assert!(matches!(
            bad.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)]
                if text.contains("fork must be a boolean")
        ));
    }

    #[test]
    fn an_explicit_fork_false_never_attempts_an_upload() {
        let handle = fork_test_handle();
        let caller = CallerContext::unbound();
        // `fork:false` must short-circuit before touching any socket, so the
        // unreachable path is fine: reaching it would be the failure.
        let token = spawn_fork_token(&json!({ "fork": false }), &handle, &caller)
            .expect("fork:false is a clean no-op, not an error");
        assert_eq!(token, None, "fork:false must not upload anything");
    }

    /// The caller's transcript being unavailable is fatal only when the caller
    /// demanded fork. On the default path it degrades: the delegation still
    /// happens, just without inherited context.
    #[test]
    fn an_unbound_caller_degrades_on_the_default_path_but_fails_when_demanded() {
        let handle = fork_test_handle();
        let caller = CallerContext::unbound();

        let default_token = spawn_fork_token(&json!({}), &handle, &caller)
            .expect("the default path must degrade, not fail, when no context is bound");
        assert_eq!(
            default_token, None,
            "a degraded spawn carries no fork token"
        );

        let demanded = spawn_fork_token(&json!({ "fork": true }), &handle, &caller)
            .expect_err("an explicit fork:true must report the missing context");
        assert!(demanded.is_error);
        assert!(matches!(
            demanded.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)]
                if text.contains("fork requested but no caller context available")
        ));
    }

    /// Every upload failure degrades on the default path, not just the
    /// "no context" one. A bound caller over an unreachable socket exercises the
    /// transport-failure class, which is the same class an oversized payload
    /// lands in (the daemon rejects it at `BeginForkUpload`) -- so this test
    /// covers the degradation policy without needing a daemon whose size cap is
    /// settable only through a process-global env var.
    #[test]
    fn an_unreachable_daemon_degrades_on_the_default_path_but_fails_when_demanded() {
        let handle = fork_test_handle();
        let session = Arc::new(Mutex::new(Session::from_messages(vec![Message::user(
            "parent history",
        )])));
        let caller = CallerContext::new(session);

        let default_token = spawn_fork_token(&json!({}), &handle, &caller)
            .expect("a transport failure must degrade on the default path");
        assert_eq!(
            default_token, None,
            "a degraded spawn carries no fork token"
        );

        let demanded = spawn_fork_token(&json!({ "fork": true }), &handle, &caller)
            .expect_err("an explicit fork:true must report the transport failure");
        assert!(demanded.is_error);
        assert!(matches!(
            demanded.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)]
                if text.contains("daemon is unavailable")
        ));
    }

    #[derive(Default)]
    pub(crate) struct RecordingProvider {
        requests: Mutex<Vec<ProviderRequest>>,
    }

    #[async_trait]
    impl Provider for RecordingProvider {
        async fn call_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request);
            Ok(futures::stream::iter([ProviderEvent::Stop {
                reason: yi_agent_core::StopReason::EndTurn,
            }])
            .boxed())
        }
    }

    #[derive(Default)]
    struct RecordingHangingProvider {
        requests: Mutex<Vec<ProviderRequest>>,
    }

    #[derive(Default)]
    struct DirtyDeliveryProvider {
        calls: Mutex<usize>,
        requests: Mutex<Vec<ProviderRequest>>,
    }

    #[async_trait]
    impl Provider for DirtyDeliveryProvider {
        async fn call_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request);
            let mut calls = self.calls.lock().unwrap();
            let events = match *calls {
                0 => vec![
                    ProviderEvent::ToolUseStart {
                        id: "write-delivery".into(),
                        name: "bash".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "write-delivery".into(),
                        partial_json: r#"{"command":"printf 'ready\\n' > delivery.txt"}"#.into(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "write-delivery".into(),
                    },
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ],
                1 => vec![ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                }],
                2 => vec![
                    ProviderEvent::ToolUseStart {
                        id: "commit-delivery".into(),
                        name: "bash".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "commit-delivery".into(),
                        partial_json:
                            r#"{"command":"git add delivery.txt && git commit -m 'deliver'"}"#
                                .into(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "commit-delivery".into(),
                    },
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ],
                3 => vec![ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                }],
                call => {
                    return Err(ProviderError::InvalidRequest(format!(
                        "unexpected call {call}"
                    )));
                }
            };
            *calls += 1;
            Ok(futures::stream::iter(events).boxed())
        }
    }

    struct UsageReportingProvider;

    struct TextAnswerProvider;

    #[async_trait]
    impl Provider for TextAnswerProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            Ok(futures::stream::iter([
                ProviderEvent::TextDelta("sub-agent 正常完成，结果可读".into()),
                ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                },
            ])
            .boxed())
        }
    }

    #[async_trait]
    impl Provider for UsageReportingProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            Ok(futures::stream::iter([
                ProviderEvent::Usage(TokenUsage {
                    input_tokens: 11,
                    output_tokens: 5,
                    // 非零的 cache 分项：断言它们真的被带到 watchdog 事件里，
                    // 而不是在 worker 这一层被丢掉。
                    cache_creation_input_tokens: Some(3),
                    cache_read_input_tokens: Some(7),
                    ..TokenUsage::default()
                }),
                ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                },
            ])
            .boxed())
        }
    }

    #[derive(Default)]
    struct OneTransientFailureProvider {
        calls: Mutex<u8>,
        message_counts: Mutex<Vec<usize>>,
    }

    #[async_trait]
    impl Provider for OneTransientFailureProvider {
        async fn call_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.message_counts
                .lock()
                .unwrap()
                .push(request.messages.len());
            let mut calls = self.calls.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                return Err(ProviderError::Network("temporary disconnect".into()));
            }
            Ok(futures::stream::iter([ProviderEvent::Stop {
                reason: yi_agent_core::StopReason::EndTurn,
            }])
            .boxed())
        }
    }

    #[async_trait]
    impl Provider for RecordingHangingProvider {
        async fn call_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            self.requests.lock().unwrap().push(request);
            Ok(futures::stream::pending().boxed())
        }
    }

    /// Polls `condition` until it holds, then returns; panics after `timeout`.
    ///
    /// Work handed to a worker thread completes on its own schedule, so a test
    /// that needs to observe that work must wait for the observable effect (a
    /// recorded request, a queued event) rather than sleeping for a guessed
    /// duration. A guessed delay races whenever the machine is loaded, which is
    /// exactly how these tests flaked under parallel execution.
    async fn wait_until(condition: impl Fn() -> bool, description: &str) {
        let timeout = Duration::from_secs(10);
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if condition() {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out after {timeout:?} waiting for {description}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn initialize_git_repository(directory: &std::path::Path) -> String {
        for args in [
            vec!["init"],
            vec!["config", "user.email", "tests@example.com"],
            vec!["config", "user.name", "Recovery Tests"],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(directory)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        std::fs::write(directory.join("checkpoint.txt"), "stable\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", "checkpoint.txt"])
                .current_dir(directory)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "test checkpoint"])
                .current_dir(directory)
                .status()
                .unwrap()
                .success()
        );
        git_output(directory, &["rev-parse", "HEAD"]).unwrap()
    }

    fn worker_workspace(directory: &std::path::Path) -> WorkerWorkspace {
        WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.to_path_buf(),
            path: directory.to_path_buf(),
            branch: "feat/yi-agent-test-root".into(),
            parent_branch: "main".into(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        }
    }

    /// 与 `sandbox_inheritance_tests::factory_with_sandbox` 同一构造口径，但
    /// 落在本模块，好和 `worker_workspace` / `initialize_git_repository` 一起用。
    fn worker_factory(sandbox: yi_agent_tools::SandboxMode) -> DaemonAgentWorkerFactory {
        DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            std::env::temp_dir().join("runtime.sock"),
        )
        .with_sandbox(sandbox, Vec::new())
    }

    #[tokio::test]
    async fn child_worker_registry_allows_git_index_writes_in_its_repository() {
        let repository = TempDir::new().unwrap();
        let base_head = initialize_git_repository(repository.path());
        let child_path = repository.path().join(".worktrees/child");
        // The parent prepares the worktree itself; the daemon only observes it.
        assert!(
            Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    "feat/yi-agent-child-registry",
                    child_path.to_str().unwrap(),
                ])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: repository.path().to_path_buf(),
            path: child_path,
            branch: "feat/yi-agent-child-registry".into(),
            parent_branch: "main".into(),
            base_commit: base_head,
        };
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            repository.path().join("runtime.sock"),
        )
        .with_sandbox(yi_agent_tools::SandboxMode::WorkspaceWrite, Vec::new());
        let registry =
            factory.worker_tool_registry(&workspace, ChildWriteMode::Coding, None, Vec::new());
        let write = registry.get("write").expect("write tool");
        assert!(
            !write
                .call(json!({"path":"delivery.txt","content":"ready\n"}))
                .await
                .is_error
        );
        let bash = registry.get("bash").expect("bash tool");
        let add = bash.call(json!({"command":"git add delivery.txt"})).await;
        assert!(
            !add.is_error,
            "child sandbox must start Git staging: {add:?}"
        );
        // The result now leads with a `cwd:` line, so the exit status can no
        // longer be checked with `starts_with`; `contains` also keeps working
        // for the refusals below, where exit is non-zero.
        assert!(
            matches!(
                add.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(output)] if output.contains("exit: 0\n")
            ),
            "child sandbox must permit its Git index writes: {add:?}"
        );
        let commit = bash
            .call(json!({
                "command": "git -c user.name=test -c user.email=test@example.invalid commit -m delivery"
            }))
            .await;
        assert!(
            !commit.is_error,
            "child sandbox must start Git commit: {commit:?}"
        );
        assert!(
            matches!(
                commit.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(output)] if output.contains("exit: 0\n")
            ),
            "child sandbox must permit Git commit metadata writes: {commit:?}"
        );
        assert_eq!(
            git_output(&workspace.path, &["status", "--porcelain"]),
            None,
            "a committed child delivery must leave its worktree clean",
        );
        assert_ne!(
            git_output(&workspace.path, &["rev-parse", "HEAD"]),
            Some(workspace.base_commit),
            "the child commit must advance HEAD beyond its delivery base",
        );
    }

    #[tokio::test]
    async fn child_tool_registry_enforces_workspace_sandbox_boundaries() {
        let parent = TempDir::new().unwrap();
        let child = TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            parent.path().join("runtime.sock"),
        )
        .with_sandbox(yi_agent_tools::SandboxMode::WorkspaceWrite, Vec::new());
        let registry = factory.tool_registry_for_workspace(child.path().to_path_buf());
        let write = registry
            .get("write")
            .expect("workspace-write includes write");

        assert!(
            !write
                .call(json!({"path":"inside.txt","content":"inside"}))
                .await
                .is_error
        );
        assert!(
            write
                .call(json!({"path":"../parent.txt","content":"escape"}))
                .await
                .is_error
        );
        assert!(
            write
                .call(json!({"path":parent.path().join("absolute.txt"),"content":"escape"}))
                .await
                .is_error
        );
        assert_eq!(
            std::fs::read_to_string(child.path().join("inside.txt")).unwrap(),
            "inside"
        );
        assert!(!parent.path().join("parent.txt").exists());
        assert!(!parent.path().join("absolute.txt").exists());

        let read_only = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            parent.path().join("runtime.sock"),
        )
        .with_sandbox(yi_agent_tools::SandboxMode::ReadOnly, Vec::new())
        .tool_registry_for_workspace(child.path().to_path_buf());
        assert!(read_only.get("write").is_none());
        assert!(read_only.get("edit").is_none());
    }

    #[test]
    fn read_only_workers_get_no_write_tools() {
        let directory = tempfile::TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_sandbox(yi_agent_tools::SandboxMode::WorkspaceWrite, Vec::new());
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.path().to_path_buf(),
            path: directory.path().to_path_buf(),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        };

        let read_only =
            factory.worker_tool_registry(&workspace, ChildWriteMode::ReadOnly, None, Vec::new());
        let read_only_names: Vec<_> = read_only
            .schemas()
            .into_iter()
            .map(|schema| schema.name)
            .collect();
        assert!(
            !read_only_names
                .iter()
                .any(|name| name == "write" || name == "edit"),
            "read-only registry must omit write/edit, got {read_only_names:?}"
        );

        let coding =
            factory.worker_tool_registry(&workspace, ChildWriteMode::Coding, None, Vec::new());
        let coding_names: Vec<_> = coding
            .schemas()
            .into_iter()
            .map(|schema| schema.name)
            .collect();
        assert!(
            coding_names.iter().any(|name| name == "write")
                && coding_names.iter().any(|name| name == "edit"),
            "coding registry must include write/edit, got {coding_names:?}"
        );
    }

    /// 用户可见契约（工作流 2）：coding 子 agent 的 FS 工具覆盖「主根 + 继承的
    /// 关联根」，同时仍然拒绝根集之外的位置。
    #[tokio::test]
    async fn coding_worker_gets_fs_tools_over_the_inherited_roots() {
        let dir = tempfile::TempDir::new().unwrap();
        let linked = tempfile::TempDir::new().unwrap();
        std::fs::write(linked.path().join("linked.txt"), "linked content\n").unwrap();
        let outsider = tempfile::TempDir::new().unwrap();
        let factory = worker_factory(yi_agent_tools::SandboxMode::WorkspaceWrite);
        let workspace = worker_workspace(dir.path());
        let registry = factory.worker_tool_registry(
            &workspace,
            ChildWriteMode::Coding,
            None,
            vec![linked.path().to_path_buf()],
        );
        let names: Vec<String> = registry.schemas().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"write".to_string()));
        assert!(names.contains(&"read".to_string()));

        // 继承来的关联根读得到。
        let read = registry.get("read").expect("read tool");
        let linked_read = read
            .call(json!({"path": linked.path().join("linked.txt")}))
            .await;
        assert!(
            !linked_read.is_error,
            "an inherited root must be readable: {linked_read:?}"
        );

        // 继承来的关联根也写得到。
        let write = registry.get("write").expect("write tool");
        assert!(
            !write
                .call(json!({"path": linked.path().join("delivery.txt"), "content": "ready\n"}))
                .await
                .is_error,
            "an inherited root must be writable for a coding child",
        );
        assert_eq!(
            std::fs::read_to_string(linked.path().join("delivery.txt")).unwrap(),
            "ready\n"
        );

        // 自带 worktree 仍是主根：相对路径落在它里面，不是关联根里。
        assert!(
            !write
                .call(json!({"path": "own.txt", "content": "own\n"}))
                .await
                .is_error
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("own.txt")).unwrap(),
            "own\n"
        );

        // 根集之外仍被拒绝：继承根集只加宽，不放宽。
        assert!(
            write
                .call(json!({"path": outsider.path().join("escape.txt"), "content": "no"}))
                .await
                .is_error,
            "a path outside every root must stay refused",
        );
        assert!(!outsider.path().join("escape.txt").exists());
    }

    /// 只读子 agent 继承根集只扩大**读**路径解析：仍然没有 write/edit，
    /// shell 沙箱也仍是 read-only。
    #[tokio::test]
    async fn read_only_worker_inherits_roots_without_write_tools() {
        let dir = tempfile::TempDir::new().unwrap();
        let linked = tempfile::TempDir::new().unwrap();
        std::fs::write(linked.path().join("linked.txt"), "linked content\n").unwrap();
        let outsider = tempfile::TempDir::new().unwrap();
        std::fs::write(outsider.path().join("outsider.txt"), "outsider content\n").unwrap();
        let factory = worker_factory(yi_agent_tools::SandboxMode::WorkspaceWrite);
        let workspace = worker_workspace(dir.path());
        let registry = factory.worker_tool_registry(
            &workspace,
            ChildWriteMode::ReadOnly,
            None,
            vec![linked.path().to_path_buf()],
        );
        let names: Vec<String> = registry.schemas().into_iter().map(|s| s.name).collect();
        assert!(!names.contains(&"write".to_string()));
        assert!(!names.contains(&"edit".to_string()));
        assert!(names.contains(&"read".to_string()));

        // 关联根可读。
        let read = registry.get("read").expect("read tool");
        assert!(
            !read
                .call(json!({"path": linked.path().join("linked.txt")}))
                .await
                .is_error,
            "a read-only child must still read its inherited roots",
        );
        // 根集之外仍不可读。
        assert!(
            read.call(json!({"path": outsider.path().join("outsider.txt")}))
                .await
                .is_error
        );
        // 继承不改变只读沙箱。
        assert!(registry.get("write").is_none());
        assert_eq!(
            registry.get("bash").unwrap().sandbox_mode(),
            Some("read-only")
        );
    }

    /// shell 沙箱的可写根集同样含继承的关联根，且仍把别处挡住。
    #[tokio::test]
    async fn coding_worker_shell_sandbox_covers_the_inherited_roots() {
        let dir = tempfile::TempDir::new().unwrap();
        let linked = tempfile::TempDir::new().unwrap();
        let outsider = tempfile::TempDir::new().unwrap();
        let factory = worker_factory(yi_agent_tools::SandboxMode::WorkspaceWrite);
        let workspace = worker_workspace(dir.path());
        let registry = factory.worker_tool_registry(
            &workspace,
            ChildWriteMode::Coding,
            None,
            vec![linked.path().to_path_buf()],
        );
        let bash = registry.get("bash").expect("bash tool");

        let linked_probe = linked.path().join("probe.txt");
        let linked_write = bash
            .call(json!({"command": format!("touch {}", linked_probe.display())}))
            .await;
        assert!(
            matches!(
                linked_write.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(output)] if output.contains("exit: 0\n")
            ),
            "the shell sandbox must let a child write its inherited roots: {linked_write:?}"
        );
        assert!(linked_probe.exists());

        let outsider_probe = outsider.path().join("probe.txt");
        let outsider_write = bash
            .call(json!({"command": format!("touch {}", outsider_probe.display())}))
            .await;
        assert!(
            !matches!(
                outsider_write.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(output)] if output.contains("exit: 0\n")
            ),
            "the shell sandbox must still refuse paths outside every root: {outsider_write:?}"
        );
        assert!(!outsider_probe.exists());
    }

    /// 两个根集**不许**混：`git_writable_roots_for_worktree` 的 git 内部目录
    /// 只能进 shell 沙箱，绝不能进 FS 根集，否则 `write` 能直写 git 内部。
    #[tokio::test]
    async fn fs_roots_stay_clear_of_the_git_roots_the_shell_sandbox_needs() {
        let repository = TempDir::new().unwrap();
        let base_head = initialize_git_repository(repository.path());
        let child_path = repository.path().join(".worktrees/child");
        assert!(
            Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    "feat/yi-agent-fs-root-split",
                    child_path.to_str().unwrap(),
                ])
                .current_dir(repository.path())
                .status()
                .unwrap()
                .success()
        );
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: repository.path().to_path_buf(),
            path: child_path.clone(),
            branch: "feat/yi-agent-fs-root-split".into(),
            parent_branch: "main".into(),
            base_commit: base_head,
        };
        let factory = worker_factory(yi_agent_tools::SandboxMode::WorkspaceWrite);
        let registry =
            factory.worker_tool_registry(&workspace, ChildWriteMode::Coding, None, Vec::new());

        // git 内部目录在 FS 根集之外：`write` 必须写不进去。
        let config = repository.path().join(".git/config");
        let before = std::fs::read_to_string(&config).unwrap();
        let write = registry.get("write").expect("write tool");
        assert!(
            write
                .call(json!({"path": config, "content": "[core]\n\tevil = true\n"}))
                .await
                .is_error,
            "FS tools must not reach the git metadata roots",
        );
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            before,
            "a refused write must not touch the git config",
        );

        // 同一份 git 根必须仍进 shell 沙箱：`git add` 要能成功。
        std::fs::write(child_path.join("delivery.txt"), "ready\n").unwrap();
        let bash = registry.get("bash").expect("bash tool");
        let add = bash.call(json!({"command": "git add delivery.txt"})).await;
        assert!(
            matches!(
                add.content.as_slice(),
                [yi_agent_core::ContentBlock::Text(output)] if output.contains("exit: 0\n")
            ),
            "the shell sandbox must keep the git roots writable: {add:?}"
        );
    }

    /// 发一次 `read`（关联根内）+ 一次 `read`（根集外），把结果回灌给 provider。
    ///
    /// 用来测 `start_with_provider_turn_gate` 的接线：只测 `worker_tool_registry`
    /// 会漏掉「`WorkerStart.extra_roots` 没被传下去」这一类缺陷。
    struct LinkedRootReadProvider {
        linked_file: String,
        outsider_file: String,
        requests: Mutex<Vec<ProviderRequest>>,
    }

    #[async_trait]
    impl Provider for LinkedRootReadProvider {
        async fn call_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut requests = self.requests.lock().unwrap();
            let turn = requests.len();
            requests.push(request);
            let events = match turn {
                0 => vec![
                    ProviderEvent::ToolUseStart {
                        id: "read-linked".into(),
                        name: "read".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "read-linked".into(),
                        partial_json: json!({"path": self.linked_file}).to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "read-linked".into(),
                    },
                    ProviderEvent::ToolUseStart {
                        id: "read-outsider".into(),
                        name: "read".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "read-outsider".into(),
                        partial_json: json!({"path": self.outsider_file}).to_string(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "read-outsider".into(),
                    },
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ],
                _ => vec![ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                }],
            };
            Ok(futures::stream::iter(events).boxed())
        }
    }

    fn tool_results_in(request: &ProviderRequest) -> Vec<(String, bool, String)> {
        request
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                yi_agent_core::ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                } => {
                    let text = content
                        .iter()
                        .filter_map(|block| match block {
                            yi_agent_core::ContentBlock::Text(text) => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    Some((tool_use_id.clone(), *is_error, text))
                }
                _ => None,
            })
            .collect()
    }

    /// 端到端接线：`WorkerStart.extra_roots` 必须真的到达 worker 自己的 FS 工具。
    #[tokio::test]
    async fn worker_start_hands_the_inherited_roots_to_its_fs_tools() {
        let dir = TempDir::new().unwrap();
        let linked = TempDir::new().unwrap();
        let outsider = TempDir::new().unwrap();
        std::fs::write(linked.path().join("linked.txt"), "linked content\n").unwrap();
        std::fs::write(outsider.path().join("outsider.txt"), "outsider content\n").unwrap();
        let provider = Arc::new(LinkedRootReadProvider {
            linked_file: linked
                .path()
                .join("linked.txt")
                .to_string_lossy()
                .into_owned(),
            outsider_file: outsider
                .path()
                .join("outsider.txt")
                .to_string_lossy()
                .into_owned(),
            requests: Mutex::new(Vec::new()),
        });
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            dir.path().join("runtime.sock"),
        )
        .with_sandbox(yi_agent_tools::SandboxMode::WorkspaceWrite, Vec::new());
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Read both files.")
            .with_workspace_mode(ChildWriteMode::Coding)
            .with_workspace(worker_workspace(dir.path()))
            .with_extra_roots(vec![linked.path().to_path_buf()]);
        let handle = factory.start(request).await.unwrap();
        wait_until(
            || provider.requests.lock().unwrap().len() >= 2,
            "the worker to feed its read results back to the provider",
        )
        .await;
        handle.cancel();

        let requests = provider.requests.lock().unwrap();
        let results = tool_results_in(&requests[1]);
        let (_, linked_error, linked_text) = results
            .iter()
            .find(|(id, ..)| id == "read-linked")
            .expect("the worker must run the inherited-root read");
        assert!(
            !linked_error && linked_text.contains("linked content"),
            "extra_roots must reach the worker's FS tools: {results:?}"
        );
        let (_, outsider_error, _) = results
            .iter()
            .find(|(id, ..)| id == "read-outsider")
            .expect("the worker must run the outside-root read");
        assert!(
            *outsider_error,
            "the inherited root set must not widen the boundary: {results:?}"
        );
    }

    /// The model must be able to act on a refusal: what is wrong, what to run,
    /// and what to ask the user. A bare "validation error" makes it guess.
    #[test]
    fn a_coding_requires_git_rejection_becomes_an_actionable_payload() {
        let payload =
            coding_requires_git_payload("coding_requires_git:not_a_repository at /tmp/notes")
                .expect("the prefix marks a rejectable refusal");

        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["code"], "coding_requires_git");
        assert_eq!(value["workdir"], "/tmp/notes");
        assert_eq!(value["reason"], "not_a_repository");
        assert_eq!(value["remedy"]["requires_initial_commit"], true);
        let commands = value["remedy"]["commands"].as_array().unwrap();
        assert!(commands.iter().any(|command| command == "git init"));
        assert!(
            value["ask_user"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty()),
            "the model needs a sentence it can put to the user"
        );
    }

    /// The daemon wraps the message in its own sentence, so the prefix is not at
    /// the start. Locating it anywhere is what makes the tool layer work against
    /// the real wire format rather than only against the unit-test spelling.
    #[test]
    fn a_prefixed_rejection_inside_a_daemon_sentence_is_still_recognized() {
        let payload = coding_requires_git_payload(
            "daemon rejected spawn request: validation: \
             coding_requires_git:not_a_repository at /tmp/notes",
        )
        .expect("the prefix is found wherever the daemon put it");
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["workdir"], "/tmp/notes");
    }

    /// A repository that exists but has no commit must not be told to
    /// re-initialize: that would be wrong and sounds destructive.
    #[test]
    fn a_missing_commit_omits_git_init_from_the_remedy() {
        let payload =
            coding_requires_git_payload("coding_requires_git:no_initial_commit at /tmp/notes")
                .unwrap();
        let value: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(value["reason"], "no_initial_commit");
        let commands = value["remedy"]["commands"].as_array().unwrap();
        assert!(
            !commands.iter().any(|command| command == "git init"),
            "an existing repository must not be re-initialized: {commands:?}"
        );
        assert!(
            commands
                .iter()
                .any(|command| command == "git commit -m \"initial commit\"")
        );
    }

    #[test]
    fn an_unrelated_rejection_is_left_alone() {
        assert!(coding_requires_git_payload("daemon rejected spawn request: conflict").is_none());
    }

    /// The tool layer keys off this prefix to rebuild a structured rejection, so
    /// it must survive here even though this crate cannot import the store's
    /// constant (that would be a dependency cycle). It is located rather than
    /// anchored: `WorkerError::Startup` prepends `worker startup failed: `.
    const CODING_REQUIRES_GIT_PREFIX: &str = "coding_requires_git:";

    #[test]
    fn register_workdir_reports_a_plain_directory_as_not_a_repository() {
        let directory = tempfile::TempDir::new().unwrap();
        let service = DaemonWorkspaceService::new(directory.path().to_path_buf());
        let plain = directory.path().join("plain");
        std::fs::create_dir(&plain).unwrap();

        let error = service.register_workdir(&plain).unwrap_err().to_string();
        assert!(error.contains(CODING_REQUIRES_GIT_PREFIX), "{error}");
        assert!(error.contains("not_a_repository"), "{error}");
    }

    /// `git init` without a commit leaves `--show-toplevel` working while
    /// `rev-parse HEAD` fails. Admitting it here would defer the failure to the
    /// delivery step, after the child already did all its work.
    #[test]
    fn register_workdir_reports_an_empty_repository_as_missing_a_commit() {
        let directory = tempfile::TempDir::new().unwrap();
        let service = DaemonWorkspaceService::new(directory.path().to_path_buf());
        let empty = directory.path().join("empty");
        std::fs::create_dir(&empty).unwrap();
        // `-b main` matches this file's `initialize_git_repository` helper. No
        // commit is made: that is exactly the state under test.
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&empty)
                .status()
                .unwrap()
                .success()
        );

        let error = service.register_workdir(&empty).unwrap_err().to_string();
        assert!(error.contains(CODING_REQUIRES_GIT_PREFIX), "{error}");
        assert!(error.contains("no_initial_commit"), "{error}");
    }

    #[test]
    fn observe_workdir_resolves_a_prepared_directory_and_rejects_a_missing_one() {
        let directory = TempDir::new().unwrap();
        let repository = directory.path().join("repository");
        std::fs::create_dir(&repository).unwrap();
        initialize_git_repository(&repository);
        let service = DaemonWorkspaceService::new(repository.clone());

        let observed = service
            .observe_workdir(&repository)
            .expect("an existing git checkout is a usable workdir");
        assert_eq!(observed.path, repository.canonicalize().unwrap());
        assert_eq!(observed.repository_root, repository.canonicalize().unwrap());

        // A parent only runs `git worktree add`; a workdir that was never
        // prepared must be refused rather than silently used as the project.
        let missing = directory.path().join("never-created");
        let error = service
            .observe_workdir(&missing)
            .expect_err("a missing workdir is refused");
        assert!(
            error.to_string().contains("workdir does not exist"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_workdir_outside_any_repository_is_still_accepted() {
        // A non-git directory has no repository root to fall back to, yet a
        // position must still resolve: the workdir itself is the position.
        let directory = TempDir::new().unwrap();
        let service = DaemonWorkspaceService::new(directory.path().to_path_buf());

        let workspace = service
            .read_only_workspace(None, &TaskId::new())
            .expect("a non-git workdir still gets an in-place position");

        assert_eq!(workspace.path, directory.path());
    }

    #[test]
    fn registry_round_trips_a_prepared_workdir_to_its_workspace() {
        let directory = TempDir::new().unwrap();
        let repository = directory.path().join("repository");
        std::fs::create_dir(&repository).unwrap();
        initialize_git_repository(&repository);
        let service = DaemonWorkspaceService::new(repository.clone());

        let workspace = service.observe_workdir(&repository).unwrap();
        let registry: Arc<dyn WorkerWorkspaceRegistry> =
            Arc::new(DaemonWorkspaceService::new(repository.clone()));
        registry.register_prepared(&workspace);

        assert_eq!(
            registry
                .prepared_workspace_for_workdir(&repository)
                .map(|found| found.path),
            Some(workspace.path.clone())
        );
        assert_eq!(
            registry.prepared_workspace_for_workdir(&directory.path().join("elsewhere")),
            None
        );
    }

    #[test]
    fn recovery_gate_attests_matching_git_and_tool_state_without_provider_action() {
        let directory = TempDir::new().unwrap();
        let head = initialize_git_repository(directory.path());
        let provider = Arc::new(RecordingProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let result = factory.preflight_recovery(WorkerRecoveryPreflight {
            task_id: TaskId::new(),
            attempt_id: AttemptId::new(),
            context: factory.recovery_context(),
        });

        let WorkerRecoveryPreflightResult::Attested(attestation) = result else {
            panic!("matching recovery evidence must be attested");
        };
        assert!(attestation.checkpoint_json.contains(&head));
        assert!(
            attestation
                .evidence_json
                .contains("\"result\":\"attested\"")
        );
        assert!(provider.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn recovery_gate_rejects_mismatched_git_and_tools_without_provider_action() {
        let directory = TempDir::new().unwrap();
        initialize_git_repository(directory.path());
        let provider = Arc::new(RecordingProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let mut context = factory.recovery_context();
        context.checkpoint_json = json!({
            "git_head": "0000000000000000000000000000000000000000",
            "git_status": "",
        })
        .to_string();
        let result = factory.preflight_recovery(WorkerRecoveryPreflight {
            task_id: TaskId::new(),
            attempt_id: AttemptId::new(),
            context,
        });

        assert!(matches!(
            result,
            WorkerRecoveryPreflightResult::Conflict(reason) if reason.contains("Git HEAD")
        ));
        let mut context = factory.recovery_context();
        context.tool_state_json =
            r#"{"state":"available","registered_tools":["unexpected_tool"]}"#.into();
        let result = factory.preflight_recovery(WorkerRecoveryPreflight {
            task_id: TaskId::new(),
            attempt_id: AttemptId::new(),
            context,
        });
        assert!(matches!(
            result,
            WorkerRecoveryPreflightResult::Conflict(reason) if reason.contains("tool state")
        ));
        assert!(provider.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn read_only_workspace_inherits_the_parent_path() {
        let directory = tempfile::TempDir::new().unwrap();
        let service = DaemonWorkspaceService::new(directory.path().to_path_buf());
        let parent = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.path().to_path_buf(),
            path: directory.path().join("parent-view"),
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        };

        let workspace = service
            .read_only_workspace(Some(&parent), &TaskId::new())
            .unwrap();
        assert_eq!(workspace.path, parent.path);
    }

    #[tokio::test]
    async fn restarted_daemon_worker_receives_durable_recovery_evidence_from_normal_work() {
        let directory = TempDir::new().unwrap();
        let database = directory.path().join("runtime.sqlite");
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        initialize_git_repository(&workspace);
        let provider = Arc::new(RecordingHangingProvider::default());
        let factory = Arc::new(
            DaemonAgentWorkerFactory::new(
                provider.clone(),
                Arc::new(ToolRegistry::new()),
                AgentConfig::default(),
                directory.path().join("runtime.sock"),
            )
            .with_workspace(workspace),
        );
        let coordinator = RuntimeCoordinator::open(&database, factory.clone()).unwrap();
        let session = coordinator.create_session().unwrap();
        let task = coordinator.root_task_id(&session).unwrap();
        coordinator.start_worker(&session, &task).await.unwrap();
        let first_worker = coordinator
            .worker_cancellation(&session, &task)
            .await
            .unwrap();

        // The worker runs on its own thread, so `start_worker` returning says
        // nothing about whether it has reached the provider yet. Cancel only
        // after the first turn is recorded: cancelling earlier can land before
        // the worker ever issues its request, and then `requests[0]` is never
        // written and the assertion below can never be satisfied.
        wait_until(
            || !provider.requests.lock().unwrap().is_empty(),
            "the first worker to issue its provider request",
        )
        .await;

        RuntimeRepository::open(&database)
            .unwrap()
            .recover_inflight_tasks()
            .unwrap();
        first_worker.cancel();

        let restarted = RuntimeCoordinator::open(&database, factory).unwrap();
        restarted.resume_task(&session, &task).await.unwrap();

        wait_until(
            || provider.requests.lock().unwrap().len() == 2,
            "the resumed worker to issue its provider request",
        )
        .await;

        let requests = provider.requests.lock().unwrap();
        let resumed_prompt = match &requests[1].messages[0].content[..] {
            [yi_agent_core::ContentBlock::Text(text)] => text,
            content => panic!("expected a text-only resumed prompt, got {content:?}"),
        };
        assert!(resumed_prompt.contains("Root session objective not specified."));
        assert!(!resumed_prompt.contains("RECOVERY_CONTROLLER"));
    }

    /// Always emits assistant text and then requests one more turn. With
    /// `max_turns = 1` the loop is cut off right after the first turn, which is
    /// exactly the shape that used to masquerade as a finished report.
    struct AlwaysWorkingProvider;

    #[async_trait]
    impl Provider for AlwaysWorkingProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            Ok(futures::stream::iter([
                ProviderEvent::TextDelta("I was halfway through rewriting the parser when".into()),
                ProviderEvent::ToolUseStart {
                    id: "keep-going".into(),
                    name: "noop".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: "keep-going".into(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd {
                    id: "keep-going".into(),
                },
                ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                },
            ])
            .boxed())
        }
    }

    struct NoopTool;

    #[async_trait]
    impl yi_agent_core::Tool for NoopTool {
        fn name(&self) -> &str {
            "noop"
        }

        fn schema(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        }

        fn description(&self) -> &str {
            "Does nothing; keeps the worker issuing turns."
        }

        async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
            yi_agent_core::ToolResult::text("ok")
        }
    }

    #[tokio::test]
    async fn worker_stopped_by_its_turn_ceiling_reports_budget_exhaustion_not_completion() {
        let directory = tempfile::TempDir::new().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(NoopTool));
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(AlwaysWorkingProvider),
            Arc::new(tools),
            AgentConfig {
                max_turns: Some(1),
                ..AgentConfig::default()
            },
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Rewrite the parser.")
            .with_workspace(worker_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        // The loop stops before issuing a second turn, so no provider call waits
        // on a timer here; the generous bound only guards against a hang.
        let events = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let events = handle.take_events();
                if events.iter().any(|event| {
                    matches!(
                        event,
                        WorkerEvent::BudgetExhausted { .. } | WorkerEvent::Completed { .. }
                    )
                }) {
                    return events;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the worker should report a terminal outcome");

        match events
            .iter()
            .find(|event| {
                matches!(
                    event,
                    WorkerEvent::BudgetExhausted { .. } | WorkerEvent::Completed { .. }
                )
            })
            .expect("a terminal outcome event")
        {
            WorkerEvent::BudgetExhausted { report } => assert_eq!(
                report, "I was halfway through rewriting the parser when",
                "the partial transcript must survive as the report"
            ),
            WorkerEvent::Completed { report } => panic!(
                "a turn-ceiling stop must not masquerade as a completion, got report {report:?}"
            ),
            other => panic!("unexpected terminal event: {other:?}"),
        }
    }

    /// Emits one tool call per turn, so the worker keeps issuing requests and a
    /// settings save has a *next* turn to land on.
    #[derive(Default)]
    struct LoopingProvider {
        requests: Mutex<Vec<ProviderRequest>>,
    }

    #[async_trait]
    impl Provider for LoopingProvider {
        async fn call_stream(
            &self,
            request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let turn = {
                let mut requests = self.requests.lock().unwrap();
                requests.push(request);
                requests.len()
            };
            let id = format!("turn-{turn}");
            Ok(futures::stream::iter([
                ProviderEvent::ToolUseStart {
                    id: id.clone(),
                    name: "noop".into(),
                },
                ProviderEvent::ToolUseDelta {
                    id: id.clone(),
                    partial_json: "{}".into(),
                },
                ProviderEvent::ToolUseEnd { id },
                ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                },
            ])
            .boxed())
        }
    }

    /// Blocks the worker between turns until the test releases it.
    ///
    /// The snapshot a turn runs on is taken *before* the provider call, so gating
    /// the provider would only delay the request, not move the safe point. The
    /// tool runs between iterations, which is exactly where a save has to land
    /// for the next iteration to observe it.
    struct GateTool {
        released: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl yi_agent_core::Tool for GateTool {
        fn name(&self) -> &str {
            "noop"
        }

        fn schema(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {}, "additionalProperties": false})
        }

        fn description(&self) -> &str {
            "Holds the loop until the test releases it."
        }

        async fn call(&self, _args: serde_json::Value) -> yi_agent_core::ToolResult {
            while !self.released.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            yi_agent_core::ToolResult::text("ok")
        }
    }

    /// A save must reach an *already running* worker, not only the next one.
    ///
    /// The factory is the daemon's: `worker_factory_with_binding` hands the
    /// shared settings source to every worker it starts. Each turn re-reads it,
    /// so the second request after a save must carry the new system prompt --
    /// that is the difference between "the daemon sees the file" and "the worker
    /// the daemon already runs adopts the new value".
    #[tokio::test]
    async fn a_running_worker_adopts_a_settings_save_at_its_next_turn() {
        use yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding;
        use yi_agent_runtime::live_settings::sources::FrozenRuntimeSources;
        use yi_agent_runtime::settings::store::PatchMode;

        let directory = TempDir::new().unwrap();
        let settings_path = directory.path().join("settings.json");
        std::fs::write(
            &settings_path,
            r#"{"agent": {"system_prompt": "BEFORE_SAVE"}}"#,
        )
        .unwrap();

        let live = yi_agent_runtime::live_settings::LiveSettings::shared(settings_path);
        let binding = RuntimeSettingsBinding {
            live: Arc::clone(&live),
            sources: Arc::new(FrozenRuntimeSources::default()),
        };

        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let provider = Arc::new(LoopingProvider::default());
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(GateTool {
            released: Arc::clone(&released),
        }));
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(tools),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf())
        .with_live_settings(watcher_test_config(directory.path()), binding.clone());

        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Keep going.")
            .with_workspace(worker_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        wait_until(
            || !provider.requests.lock().unwrap().is_empty(),
            "the worker to issue its first request",
        )
        .await;
        let first_system = provider.requests.lock().unwrap()[0]
            .system
            .clone()
            .expect("the first request must carry a system prompt");
        assert!(
            first_system.contains("BEFORE_SAVE"),
            "the first turn must render the pre-save prompt: {first_system:?}"
        );

        live.commit(
            &serde_json::json!({"agent.system_prompt": "AFTER_SAVE"}),
            PatchMode::ReplaceProvided,
        )
        .expect("commit");
        released.store(true, std::sync::atomic::Ordering::SeqCst);

        wait_until(
            || provider.requests.lock().unwrap().len() >= 2,
            "the worker to issue a second request after the save",
        )
        .await;
        let second_system = provider.requests.lock().unwrap()[1]
            .system
            .clone()
            .expect("the second request must carry a system prompt");
        assert!(
            second_system.contains("AFTER_SAVE"),
            "a running worker must adopt the save on its next turn: {second_system:?}"
        );
        assert!(
            !second_system.contains("BEFORE_SAVE"),
            "the old prompt segment must be gone, not appended: {second_system:?}"
        );

        handle.cancel();
    }

    #[tokio::test]
    async fn daemon_worker_reports_consumption_after_preloaded_message_reaches_prompt_checkpoint() {
        let message_id = MessageId::new();
        let directory = TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(HangingProvider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Continue the delegated task.")
            .with_workspace(worker_workspace(directory.path()))
            .with_initial_user_messages(vec![WorkerMessage {
                id: message_id.clone(),
                body: "continue with the fix".into(),
            }]);
        let handle = factory.start(request).await.unwrap();

        let events = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let events = handle.take_events();
                if events
                    .iter()
                    .any(|event| matches!(event, WorkerEvent::MessageConsumed { message_id: id } if id == &message_id))
                {
                    return events;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should consume its preloaded override");
        assert!(events.iter().any(
            |event| matches!(event, WorkerEvent::MessageConsumed { message_id: id } if id == &message_id)
        ));
        handle.cancel();
    }

    #[tokio::test]
    async fn daemon_worker_requests_a_commit_for_a_dirty_delivery_before_reporting_failure() {
        let directory = TempDir::new().unwrap();
        let base_head = initialize_git_repository(directory.path());
        let root_path = directory.path().join(".worktrees/yi-root");
        assert!(
            Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    "feat/yi-agent-dirty-delivery",
                    root_path.to_str().unwrap(),
                ])
                .current_dir(directory.path())
                .status()
                .unwrap()
                .success()
        );
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.path().to_path_buf(),
            path: root_path.clone(),
            branch: "feat/yi-agent-dirty-delivery".into(),
            parent_branch: "main".into(),
            base_commit: base_head,
        };
        let provider = Arc::new(DirtyDeliveryProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let handle = factory
            .start(
                WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
                    .with_objective("Create and commit delivery.txt.")
                    .with_workspace_mode(ChildWriteMode::Coding)
                    .with_workspace(workspace.clone()),
            )
            .await
            .unwrap();

        let delivery = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let events = handle.take_events();
                if let Some(delivery) = events.into_iter().find_map(|event| match event {
                    WorkerEvent::Delivered(delivery) => Some(delivery),
                    WorkerEvent::Failed(error) => panic!(
                        "worker failed instead of requesting a commit: {error}; status={:?}; log={:?}",
                        git_output(&root_path, &["status", "--porcelain"]),
                        git_output(&root_path, &["log", "-1", "--format=%B"]),
                    ),
                    _ => None,
                }) {
                    return delivery;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should repair the dirty delivery and report it");

        assert_eq!(delivery.workspace, workspace.lease_id);
        assert_eq!(
            git_output(&root_path, &["status", "--porcelain"]),
            None,
            "committed delivery must leave the worktree clean",
        );
        let requests = provider.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            4,
            "the worker must continue through write, dirty inspection, recovery commit, and post-commit turns",
        );
        let recovery_prompt = requests[2]
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|content| match content {
                yi_agent_core::ContentBlock::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .find(|text| text.contains("git commit -m"));
        assert!(
            recovery_prompt.is_some(),
            "the commit turn must be prompted by dirty-delivery recovery: {:?}",
            requests[2].messages,
        );
    }

    #[tokio::test]
    async fn daemon_worker_reports_a_structured_delivery_when_it_completes_cleanly() {
        let directory = TempDir::new().unwrap();
        let base_head = initialize_git_repository(directory.path());
        let root_path = directory.path().join(".worktrees/yi-root");
        assert!(
            Command::new("git")
                .args([
                    "worktree",
                    "add",
                    "-b",
                    "feat/yi-agent-test-root",
                    root_path.to_str().unwrap(),
                ])
                .current_dir(directory.path())
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(root_path.join("delivery.txt"), "ready\n").unwrap();
        Command::new("git")
            .args(["add", "delivery.txt"])
            .current_dir(&root_path)
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "prepared delivery"])
            .current_dir(&root_path)
            .status()
            .unwrap();
        let head = git_output(&root_path, &["rev-parse", "HEAD"]).unwrap();
        let workspace = WorkerWorkspace {
            lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
            repository_root: directory.path().to_path_buf(),
            path: root_path.clone(),
            branch: "feat/yi-agent-test-root".into(),
            parent_branch: "main".into(),
            base_commit: base_head,
        };
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Return immediately after one clean provider turn.")
            .with_workspace(workspace.clone())
            .with_workspace_mode(ChildWriteMode::Coding);
        let handle = factory.start(request).await.unwrap();

        let delivery = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let events = handle.take_events();
                if let Some(delivery) = events.into_iter().find_map(|event| match event {
                    WorkerEvent::Delivered(delivery) => Some(delivery),
                    WorkerEvent::CompletedWithoutDelivery => {
                        panic!("worker completed without a structured delivery report")
                    }
                    _ => None,
                }) {
                    return delivery;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should complete and report a delivery");

        assert_eq!(delivery.commit, head);
        // The base ref is the workdir's own branch: a workdir the parent
        // prepared carries no separate parent branch.
        assert_eq!(delivery.base_ref, workspace.branch);
        assert_eq!(delivery.workspace, workspace.lease_id);
    }

    #[tokio::test]
    async fn daemon_worker_reports_provider_usage_to_the_watchdog() {
        let directory = TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(UsageReportingProvider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Complete the delegated task.")
            .with_workspace(worker_workspace(directory.path()));
        let handle = factory.start(request).await.unwrap();

        let events = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let events = handle.take_watchdog_events();
                if !events.is_empty() {
                    return events;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should report provider usage");
        assert_eq!(
            events,
            vec![WorkerWatchdogEvent::ProviderUsage {
                input_tokens: 11,
                output_tokens: 5,
                cache_creation_tokens: 3,
                cache_read_tokens: 7,
            }]
        );
    }

    #[tokio::test]
    async fn daemon_worker_reports_text_completion_without_a_workspace_delivery() {
        let directory = TempDir::new().unwrap();
        let base_commit = initialize_git_repository(directory.path());
        let branch = git_output(directory.path(), &["branch", "--show-current"])
            .unwrap()
            .trim()
            .to_string();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(TextAnswerProvider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.path().to_path_buf(),
            path: directory.path().to_path_buf(),
            branch,
            parent_branch: "main".into(),
            base_commit,
        };
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Report whether the sub-agent is healthy.")
            .with_workspace(workspace)
            .with_workspace_mode(ChildWriteMode::Coding);
        let handle = factory.start(request).await.unwrap();

        let report = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(report) = handle
                    .take_events()
                    .into_iter()
                    .find_map(|event| match event {
                        WorkerEvent::Completed { report } => Some(report),
                        WorkerEvent::CompletedWithoutDelivery => {
                            panic!("text-only completion should carry a report")
                        }
                        _ => None,
                    })
                {
                    return report;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should report text completion");

        assert_eq!(report, "sub-agent 正常完成，结果可读");
    }

    /// A fork is only worth requesting if the child actually starts from the
    /// parent's transcript: the very first provider request must carry the
    /// parent's history ahead of the objective, in that order.
    #[tokio::test]
    async fn a_forked_worker_seeds_its_first_request_with_the_parent_history() {
        let directory = TempDir::new().unwrap();
        let provider = Arc::new(RecordingProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("now continue the task")
            .with_workspace(worker_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly)
            .with_fork_messages(vec![yi_agent_core::Message::user(
                "earlier the user asked for X",
            )]);
        let handle = factory.start(request).await.unwrap();
        wait_until(
            || !provider.requests.lock().unwrap().is_empty(),
            "the forked worker to call the provider",
        )
        .await;

        let requests = provider.requests.lock().unwrap();
        let texts: Vec<&str> = requests[0]
            .messages
            .iter()
            .flat_map(|m| m.content.iter())
            .filter_map(|b| match b {
                yi_agent_core::ContentBlock::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect();
        let history = texts
            .iter()
            .position(|t| t.contains("earlier the user asked for X"))
            .expect("parent history must be seeded");
        let objective = texts
            .iter()
            .position(|t| t.contains("now continue the task"))
            .expect("objective must follow");
        assert!(
            history < objective,
            "parent history must be a prefix of the objective: {texts:?}"
        );
        handle.cancel();
    }

    /// The fork is opt-in: without `fork_messages` the child's first request is
    /// exactly the objective and nothing inherited.
    #[tokio::test]
    async fn an_unforked_worker_sends_only_its_objective_first() {
        let directory = TempDir::new().unwrap();
        let provider = Arc::new(RecordingProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("standalone objective")
            .with_workspace(worker_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();
        wait_until(
            || !provider.requests.lock().unwrap().is_empty(),
            "the worker to call the provider",
        )
        .await;

        let requests = provider.requests.lock().unwrap();
        assert_eq!(
            requests[0].messages.len(),
            1,
            "an unforked worker must send only its objective"
        );
        handle.cancel();
    }

    #[tokio::test]
    async fn daemon_read_only_worker_reports_text_completion() {
        let directory = TempDir::new().unwrap();
        let base_commit = initialize_git_repository(directory.path());
        let branch = git_output(directory.path(), &["branch", "--show-current"])
            .unwrap()
            .trim()
            .to_string();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(TextAnswerProvider),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let workspace = WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.path().to_path_buf(),
            path: directory.path().to_path_buf(),
            branch,
            parent_branch: "main".into(),
            base_commit,
        };
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Report whether the sub-agent is healthy.")
            .with_workspace(workspace)
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        let report = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if let Some(report) = handle
                    .take_events()
                    .into_iter()
                    .find_map(|event| match event {
                        WorkerEvent::Completed { report } => Some(report),
                        WorkerEvent::CompletedWithoutDelivery => {
                            panic!("read-only completion should carry a report")
                        }
                        _ => None,
                    })
                {
                    return report;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("read-only worker should report text completion");

        assert_eq!(report, "sub-agent 正常完成，结果可读");
    }

    #[tokio::test]
    async fn daemon_worker_retries_a_transient_provider_failure() {
        let directory = TempDir::new().unwrap();
        let provider = Arc::new(OneTransientFailureProvider::default());
        let factory = DaemonAgentWorkerFactory::new(
            provider.clone(),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        );
        let handle = factory
            .start(
                WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
                    .with_objective("Complete the delegated task.")
                    .with_workspace(worker_workspace(directory.path())),
            )
            .await
            .unwrap();

        let saw_retry = tokio::time::timeout(Duration::from_secs(3), async {
            let mut saw_retry = false;
            loop {
                let events = handle.take_watchdog_events();
                saw_retry |= events
                    .iter()
                    .any(|event| matches!(event, WorkerWatchdogEvent::ProviderRetry));
                if saw_retry && *provider.calls.lock().unwrap() == 2 {
                    return saw_retry;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("worker should retry a transient provider failure");
        assert!(saw_retry);
        assert_eq!(*provider.calls.lock().unwrap(), 2);
        assert_eq!(*provider.message_counts.lock().unwrap(), vec![1, 1]);
    }

    #[tokio::test]
    async fn unbound_worker_message_proxy_is_rejected_by_the_daemon() {
        let directory = TempDir::new().unwrap();
        let daemon = Daemon::start(
            directory.path().join("runtime"),
            directory.path().join("runtime.sqlite"),
        )
        .unwrap();
        let IpcResponse::SessionCreated {
            session_id,
            root_task_id,
        } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
        else {
            panic!("expected session");
        };
        let IpcResponse::TaskSpawned {
            task_id: child_task_id,
        } = send_request(
            daemon.socket_path(),
            IpcRequest::SpawnChild {
                workdir: None,
                session_id: session_id.clone(),
                parent_task_id: root_task_id.clone(),
                objective: "Inspect the target".into(),
                mode: None,
                model: None,
                sandbox: None,
                fork_token: None,
                subagent_role: None,
            },
        )
        .unwrap()
        else {
            panic!("expected child");
        };

        let tool = DaemonSendMessageTool {
            root: test_root(
                daemon.socket_path().to_path_buf(),
                session_id,
                child_task_id,
                "forged".into(),
            ),
        };
        let result = tool
            .call(json!({
                "recipient": root_task_id,
                "message": "Need clarification about the acceptance test."
            }))
            .await;

        assert!(result.is_error);
    }

    #[tokio::test]
    async fn worker_wait_proxy_rejects_unbound_capability() {
        let directory = TempDir::new().unwrap();
        let daemon = Daemon::start(
            directory.path().join("runtime"),
            directory.path().join("runtime.sqlite"),
        )
        .unwrap();
        let IpcResponse::SessionCreated {
            session_id,
            root_task_id,
        } = send_request(daemon.socket_path(), IpcRequest::CreateSession).unwrap()
        else {
            panic!("expected session");
        };
        let IpcResponse::TaskSpawned {
            task_id: child_task_id,
        } = send_request(
            daemon.socket_path(),
            IpcRequest::SpawnChild {
                workdir: None,
                session_id: session_id.clone(),
                parent_task_id: root_task_id.clone(),
                objective: "Inspect the target".into(),
                mode: None,
                model: None,
                sandbox: None,
                fork_token: None,
                subagent_role: None,
            },
        )
        .unwrap()
        else {
            panic!("expected child");
        };
        let IpcResponse::CancelPreview {
            confirmation_token, ..
        } = send_request(
            daemon.socket_path(),
            IpcRequest::PreviewCancel {
                task_id: child_task_id.clone(),
                recursive: false,
            },
        )
        .unwrap()
        else {
            panic!("expected cancel preview");
        };
        send_request(
            daemon.socket_path(),
            IpcRequest::ConfirmCancel {
                task_id: child_task_id.clone(),
                recursive: false,
                confirmation_token,
            },
        )
        .unwrap();

        let tool = DaemonWaitAgentTool {
            root: test_root(
                daemon.socket_path().to_path_buf(),
                session_id,
                root_task_id,
                "forged".into(),
            ),
        };
        let result = tool.call(json!({ "mode": "all" })).await;

        assert!(result.is_error);
        assert!(matches!(
            result.content.as_slice(),
            [yi_agent_core::ContentBlock::Text(text)] if text.contains("rejected") || text.contains("unavailable")
        ));
    }

    /// Runs one assistant turn with visible text, a real tool call through the
    /// production registry, and then a second turn that ends the run. Both
    /// turns are served immediately, so nothing here waits on a timer.
    struct TranscriptProvider {
        turns: Mutex<u8>,
    }

    #[async_trait]
    impl Provider for TranscriptProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut turns = self.turns.lock().unwrap();
            let events = match *turns {
                0 => vec![
                    ProviderEvent::TextDelta("reviewing ".into()),
                    ProviderEvent::TextDelta("the change".into()),
                    ProviderEvent::ToolUseStart {
                        id: "probe".into(),
                        name: "noop".into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "probe".into(),
                        partial_json: "{}".into(),
                    },
                    ProviderEvent::ToolUseEnd { id: "probe".into() },
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ],
                1 => vec![
                    ProviderEvent::TextDelta("done".into()),
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ],
                turn => {
                    return Err(ProviderError::InvalidRequest(format!(
                        "unexpected provider turn {turn}"
                    )));
                }
            };
            *turns += 1;
            Ok(futures::stream::iter(events).boxed())
        }
    }

    /// Drives the worker loop to a terminal outcome and returns every trace
    /// fact `reporter.report_trace` queued on the handle.
    async fn run_child_and_collect_trace() -> Vec<TraceFact> {
        let directory = TempDir::new().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(NoopTool));
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(TranscriptProvider {
                turns: Mutex::new(0),
            }),
            Arc::new(tools),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_workspace(directory.path().to_path_buf());
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Review the pending change.")
            .with_workspace(worker_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        // The worker runs on its own thread, so wait for the terminal event
        // before draining: a fact can only be observed after it is reported.
        let events = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let events = handle.take_events();
                if events.iter().any(|event| {
                    matches!(
                        event,
                        WorkerEvent::Completed { .. }
                            | WorkerEvent::BudgetExhausted { .. }
                            | WorkerEvent::CompletedWithoutDelivery
                            | WorkerEvent::Failed(_)
                    )
                }) {
                    return events;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the worker should report a terminal outcome");
        assert!(
            events
                .iter()
                .any(|event| matches!(event, WorkerEvent::Completed { .. })),
            "the fixture must reach a normal completion, got {events:?}"
        );

        handle.take_trace_events()
    }

    #[tokio::test]
    async fn a_child_transcript_reaches_the_trace_buffer() {
        let facts = run_child_and_collect_trace().await;

        assert!(
            facts
                .iter()
                .any(|fact| matches!(fact, TraceFact::AssistantText { .. })),
            "the child's visible text must become a trace fact, got {facts:?}"
        );
        assert!(
            facts
                .iter()
                .any(|fact| matches!(fact, TraceFact::ToolCall { .. })),
            "the child's tool call must become a trace fact, got {facts:?}"
        );
        assert!(
            facts
                .iter()
                .any(|fact| matches!(fact, TraceFact::ToolResult { .. })),
            "the child's tool result must become a trace fact, got {facts:?}"
        );
        // Two streamed deltas in one turn must merge instead of landing as one
        // row per fragment.
        assert!(
            facts
                .iter()
                .filter(|fact| matches!(fact, TraceFact::AssistantText { .. }))
                .count()
                < 3,
            "assistant text fragments must be merged, got {facts:?}"
        );
    }

    #[tokio::test]
    async fn a_terminal_state_always_ends_the_trace_with_a_note() {
        let facts = run_child_and_collect_trace().await;

        assert!(
            matches!(facts.last(), Some(TraceFact::StateNote { .. })),
            "the trace must explain why the child stopped, got {facts:?}"
        );
        // A note the reader cannot decode would not explain anything, so the
        // harness's normal completion must name its own terminal state.
        assert_eq!(
            facts.last(),
            Some(&TraceFact::StateNote {
                note: "completed".into()
            }),
            "a clean completion must be labelled as such, got {facts:?}"
        );
    }

    /// 角色路由的最小用例：一份清单配置 `subagent_role_models`，各角色槽位
    /// 各自解析、各自缓存，改文件后按角色热更新，坏配置只降级自己。
    fn route_entry(name: &str, model: &str) -> String {
        format!(
            r#"{{"name":"{name}","provider":"openai","api_url":"http://127.0.0.1:9/v1","model":"{model}","api_key":"k"}}"#
        )
    }

    fn write_role_catalog(path: &std::path::Path, explore: &str, review: Option<&str>) {
        let mut models = vec![
            route_entry("default", "default-model"),
            route_entry("sub", "sub-model"),
            route_entry(explore, "explore-model"),
        ];
        if let Some(review) = review {
            models.push(route_entry(review, "review-model"));
        }
        let mut document = format!(
            r#"{{"models":[{}],"default_model":"default","subagent_model":"sub","subagent_role_models":{{"explore":"{explore}""#,
            models.join(",")
        );
        if let Some(review) = review {
            document.push_str(&format!(r#","review":"{review}""#));
        }
        document.push_str("}}");
        std::fs::write(path, document).unwrap();
    }

    fn refresh_for(path: &std::path::Path) -> WorkerRefresh {
        WorkerRefresh {
            cfg: watcher_test_config(path.parent().unwrap()),
            watcher: yi_agent_runtime::models::CatalogWatcher::new(path.to_path_buf()),
            cache: Mutex::new(HashMap::new()),
        }
    }

    #[test]
    fn worker_refresh_routes_each_role_to_its_own_model() {
        use yi_agent_core::subagent::SubagentRole::{Explore, Review};

        let directory = TempDir::new().unwrap();
        let path = directory.path().join("models.json");
        write_role_catalog(&path, "explore_fast", None);
        let refresh = refresh_for(&path);

        assert_eq!(
            refresh.parts(Some(Explore)).unwrap().display_model,
            "explore_fast",
            "the explore slot must resolve its own role override"
        );
        assert_eq!(
            refresh.parts(Some(Review)).unwrap().display_model,
            "sub",
            "an unconfigured role falls back to the subagent entry, not explore's"
        );
        assert_eq!(
            refresh.parts(None).unwrap().display_model,
            "sub",
            "a generic child falls back to the subagent entry"
        );
    }

    /// Rebinding a role to a differently *named* entry whose connection fields are
    /// byte-identical must not keep serving the old display name: the cache key
    /// carries the resolved entry name for exactly this case.
    #[test]
    fn worker_refresh_rebuilds_when_only_the_entry_name_changes() {
        use yi_agent_core::subagent::SubagentRole::Explore;

        let directory = TempDir::new().unwrap();
        let path = directory.path().join("models.json");
        // Two entries with identical connection fields, different names/models.
        let document = format!(
            r#"{{"models":[{}],"default_model":"default","subagent_model":"sub","subagent_role_models":{{"explore":"explore_fast"}}}}"#,
            [
                route_entry("default", "default-model"),
                route_entry("sub", "sub-model"),
                route_entry("explore_fast", "same-model"),
                route_entry("explore_renamed", "same-model"),
            ]
            .join(",")
        );
        std::fs::write(&path, &document).unwrap();
        let refresh = refresh_for(&path);
        assert_eq!(
            refresh.parts(Some(Explore)).unwrap().display_model,
            "explore_fast"
        );

        // Same connection fields, only the bound entry name changes.
        std::fs::write(
            &path,
            document.replace(
                r#""explore":"explore_fast""#,
                r#""explore":"explore_renamed""#,
            ),
        )
        .unwrap();

        assert_eq!(
            refresh.parts(Some(Explore)).unwrap().display_model,
            "explore_renamed",
            "a rename with identical connection fields must still refresh the display name"
        );
    }

    /// A recorder that fails must never stop a worker from starting: the backfill
    /// is display metadata, not a precondition.
    #[tokio::test]
    async fn a_failing_model_recorder_does_not_block_the_start() {
        use yi_agent_core::subagent::SubagentRole::Explore;

        struct FailingRecorder;
        impl TaskModelRecorder for FailingRecorder {
            fn record(&self, _task: &TaskId, _model: &str) -> anyhow::Result<()> {
                anyhow::bail!("recorder is broken")
            }
        }

        let directory = TempDir::new().unwrap();
        let models_path = directory.path().join("models.json");
        write_role_catalog(&models_path, "explore_fast", None);
        let database = directory.path().join("runtime.sqlite");
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        initialize_git_repository(&workspace);

        let factory = Arc::new(
            DaemonAgentWorkerFactory::new(
                Arc::new(RecordingHangingProvider::default()),
                Arc::new(ToolRegistry::new()),
                AgentConfig::default(),
                directory.path().join("runtime.sock"),
            )
            .with_workspace(workspace)
            .with_catalog_watcher(
                watcher_test_config(directory.path()),
                yi_agent_runtime::models::CatalogWatcher::new(models_path),
            )
            .with_task_model_recorder(Arc::new(FailingRecorder)),
        );
        let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "Explore the codebase.".into(),
                yi_agent_core::subagent::task::ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                Some(Explore),
            )
            .await
            .unwrap();

        // A broken recorder must be swallowed into a warning: the start has to
        // succeed, because the backfill is display metadata only.
        coordinator.start_worker(&session, &child).await.unwrap();
    }

    #[test]
    fn worker_refresh_keeps_one_slot_per_role() {
        use yi_agent_core::subagent::SubagentRole::{Explore, Review};

        let directory = TempDir::new().unwrap();
        let path = directory.path().join("models.json");
        write_role_catalog(&path, "explore_fast", None);
        let refresh = refresh_for(&path);

        let explore = refresh.parts(Some(Explore)).unwrap();
        let review = refresh.parts(Some(Review)).unwrap();
        // Interleave: a single shared slot would evict one of them.
        assert!(Arc::ptr_eq(
            &explore,
            &refresh.parts(Some(Explore)).unwrap()
        ));
        assert!(Arc::ptr_eq(&review, &refresh.parts(Some(Review)).unwrap()));
    }

    #[test]
    fn worker_refresh_hot_reloads_each_role_slot() {
        use yi_agent_core::subagent::SubagentRole::Review;

        let directory = TempDir::new().unwrap();
        let path = directory.path().join("models.json");
        write_role_catalog(&path, "explore_fast", None);
        let refresh = refresh_for(&path);
        assert_eq!(refresh.parts(Some(Review)).unwrap().display_model, "sub");

        write_role_catalog(&path, "explore_fast", Some("review_fast"));
        assert_eq!(
            refresh.parts(Some(Review)).unwrap().display_model,
            "review_fast",
            "a changed role mapping must take effect without a new factory"
        );
    }

    #[test]
    fn worker_refresh_keeps_the_last_good_parts_per_role_slot() {
        use yi_agent_core::subagent::SubagentRole::{Explore, Review};

        let directory = TempDir::new().unwrap();
        let path = directory.path().join("models.json");
        write_role_catalog(&path, "explore_fast", Some("review_fast"));
        let refresh = refresh_for(&path);
        let explore_before = refresh.parts(Some(Explore)).unwrap();
        let review_before = refresh.parts(Some(Review)).unwrap();

        // Unreadable mid-edit: the watcher keeps the last good catalog, and each
        // role slot must keep serving its own previous parts rather than drop
        // every delegation over one bad save.
        std::fs::write(&path, "{ not json").unwrap();

        assert!(
            Arc::ptr_eq(&explore_before, &refresh.parts(Some(Explore)).unwrap()),
            "a corrupt catalog must keep the explore slot's parts"
        );
        assert!(
            Arc::ptr_eq(&review_before, &refresh.parts(Some(Review)).unwrap()),
            "a corrupt catalog must keep the review slot's parts"
        );
    }

    /// The rebuild-error branch is defensive depth: with a reachable catalog every
    /// role resolves to an entry the parser already validated, so this path is
    /// exercised directly instead of through a fake failure.
    #[test]
    fn rebuild_for_role_reports_an_unusable_model() {
        let directory = TempDir::new().unwrap();
        let mut cfg = watcher_test_config(directory.path());
        cfg.model = String::new();
        let error = match WorkerParts::rebuild_for_role(
            &cfg,
            &yi_agent_runtime::models::ModelCatalog::default(),
            Some(yi_agent_core::subagent::SubagentRole::Explore),
        ) {
            Ok(_) => panic!("an empty effective model must not rebuild parts"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("模型未配置"), "got {error}");
    }

    /// A role slot that never succeeded reports `None` so the factory falls back
    /// to the baseline parts, rather than panicking or borrowing another slot.
    #[test]
    fn worker_refresh_reports_no_parts_when_the_baseline_cannot_build() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("models.json");
        std::fs::write(&path, r#"{"models":[]}"#).unwrap();
        let mut refresh = refresh_for(&path);
        refresh.cfg.model = String::new();

        assert!(
            refresh
                .parts(Some(yi_agent_core::subagent::SubagentRole::Explore))
                .is_none(),
            "a failed first build has no last good parts to keep"
        );
    }

    #[test]
    fn spawn_role_accepts_omitted_null_and_each_valid_enum() {
        use yi_agent_core::subagent::SubagentRole;

        assert_eq!(spawn_role(&json!({})).unwrap(), None, "omitted is generic");
        assert_eq!(
            spawn_role(&json!({"role": null})).unwrap(),
            None,
            "null is generic"
        );
        for role in SubagentRole::ALL {
            assert_eq!(
                spawn_role(&json!({ "role": role.as_str() })).unwrap(),
                Some(role),
                "{} must be accepted",
                role.as_str()
            );
        }
    }

    #[test]
    fn spawn_role_rejects_invalid_values() {
        for invalid in [json!({"role": "architect"}), json!({"role": 3})] {
            let rejected = spawn_role(&invalid).expect_err("an invalid role must be rejected");
            assert!(
                format!("{rejected:?}").contains("role"),
                "the error must name the field: {rejected:?}"
            );
        }
        // An explicit model is still refused even alongside a valid role.
        assert!(spawn_model(&json!({"model": "small", "role": "explore"})).is_err());
    }

    #[test]
    fn spawn_agent_schema_and_description_include_chore_role() {
        let schema = spawn_agent_schema();
        assert_eq!(
            schema["properties"]["role"]["enum"],
            json!(["explore", "plan", "coding", "review", "chore"])
        );
        let role_desc = schema["properties"]["role"]["description"]
            .as_str()
            .expect("role description");
        assert!(
            role_desc.contains("'chore'"),
            "missing chore in role desc: {role_desc}"
        );
        let tool_desc = spawn_agent_description();
        assert!(
            tool_desc.contains("'chore'"),
            "missing chore in tool desc: {tool_desc}"
        );
    }

    /// A worker started with a role must record the model it actually resolved
    /// onto its task row *before* it executes, so the task list and child cards
    /// show the role's model immediately.
    #[tokio::test]
    async fn starting_a_roled_worker_backfills_the_resolved_model() {
        use yi_agent_core::subagent::SubagentRole::Explore;

        let directory = TempDir::new().unwrap();
        let models_path = directory.path().join("models.json");
        write_role_catalog(&models_path, "explore_fast", None);
        let database = directory.path().join("runtime.sqlite");
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        initialize_git_repository(&workspace);

        // The provider hangs, so the write can only be observed because it
        // happens before execution starts -- not because a turn finished.
        let provider = Arc::new(RecordingHangingProvider::default());
        let factory = Arc::new(
            DaemonAgentWorkerFactory::new(
                provider,
                Arc::new(ToolRegistry::new()),
                AgentConfig::default(),
                directory.path().join("runtime.sock"),
            )
            .with_workspace(workspace)
            .with_catalog_watcher(
                watcher_test_config(directory.path()),
                yi_agent_runtime::models::CatalogWatcher::new(models_path),
            )
            .with_task_model_recorder(Arc::new(SqliteTaskModelRecorder::new(database.clone()))),
        );
        let coordinator = RuntimeCoordinator::open(&database, factory).unwrap();
        let session = coordinator.create_session().unwrap();
        let root = coordinator.root_task_id(&session).unwrap();
        let child = coordinator
            .spawn_child_with_objective(
                &session,
                &root,
                "Explore the codebase.".into(),
                yi_agent_core::subagent::task::ChildWriteMode::ReadOnly,
                None,
                None,
                None,
                None,
                None,
                Some(Explore),
            )
            .await
            .unwrap();

        coordinator.start_worker(&session, &child).await.unwrap();

        wait_until(
            || coordinator.task_model(&child).ok().flatten().as_deref() == Some("explore_fast"),
            "the roled child's resolved model to be recorded",
        )
        .await;
        assert_eq!(
            coordinator.task_model(&child).unwrap().as_deref(),
            Some("explore_fast"),
            "the role's catalog entry name is what the task list shows"
        );
    }

    #[test]
    fn spawn_agent_schema_offers_a_closed_role_enum() {
        use yi_agent_core::subagent::SubagentRole;

        let schema = spawn_agent_schema();
        // Compared against the single source of truth, not a copied literal: if a
        // role is added to `ALL` and not to the schema (or vice versa), this fails.
        assert_eq!(
            schema["properties"]["role"]["enum"],
            json!(
                SubagentRole::ALL
                    .iter()
                    .map(|role| role.as_str())
                    .collect::<Vec<_>>()
            ),
            "the schema must offer exactly the roles `SubagentRole::ALL` declares"
        );
        assert_eq!(
            schema["required"],
            json!(["task"]),
            "role is optional, so the required set must not grow"
        );
        let description = spawn_agent_description();
        assert!(
            description.contains("role"),
            "the model must learn the role argument exists: {description}"
        );
    }
}

#[cfg(test)]
mod sandbox_inheritance_tests {
    use super::{
        DaemonAgentWorkerFactory, resolve_effective_sandbox, sandbox_mode_str, spawn_sandbox,
    };
    use serde_json::json;
    use std::sync::Arc;
    use yi_agent_core::ToolRegistry;
    use yi_agent_core::subagent::task::ChildWriteMode;
    use yi_agent_core::subagent::worker::WorkerWorkspace;

    fn factory_with_sandbox(mode: yi_agent_tools::SandboxMode) -> DaemonAgentWorkerFactory {
        let dir = std::env::temp_dir();
        DaemonAgentWorkerFactory::new(
            Arc::new(crate::tests::RecordingProvider::default()),
            Arc::new(ToolRegistry::new()),
            yi_agent_core::AgentConfig::default(),
            dir.join("runtime.sock"),
        )
        .with_sandbox(mode, Vec::new())
    }

    fn workspace() -> WorkerWorkspace {
        let dir = std::env::temp_dir();
        WorkerWorkspace {
            lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
            repository_root: dir.clone(),
            path: dir,
            branch: String::new(),
            parent_branch: String::new(),
            base_commit: String::new(),
        }
    }

    /// The user-facing contract: a coding child's registered `bash` sandbox is
    /// its inherited value clamped up to at least workspace-write, and a
    /// read-only child stays read-only regardless of inheritance.
    #[test]
    fn coding_child_bash_sandbox_tracks_the_inherited_value() {
        use yi_agent_core::InheritedSandbox;
        use yi_agent_tools::SandboxMode;

        let factory = factory_with_sandbox(SandboxMode::WorkspaceWrite);
        let workspace = workspace();

        // Inheriting danger-full-access (the YOLO case) reaches the child bash.
        let tools = factory.worker_tool_registry(
            &workspace,
            ChildWriteMode::Coding,
            Some(InheritedSandbox::DangerFullAccess),
            Vec::new(),
        );
        assert_eq!(
            tools.get("bash").unwrap().sandbox_mode(),
            Some("danger-full-access")
        );

        // A read-only inheritance cannot stop a coding child from delivering:
        // it is clamped up to workspace-write.
        let tools = factory.worker_tool_registry(
            &workspace,
            ChildWriteMode::Coding,
            Some(InheritedSandbox::ReadOnly),
            Vec::new(),
        );
        assert_eq!(
            tools.get("bash").unwrap().sandbox_mode(),
            Some("workspace-write")
        );

        // No inheritance: the factory's configured mode stands.
        let tools =
            factory.worker_tool_registry(&workspace, ChildWriteMode::Coding, None, Vec::new());
        assert_eq!(
            tools.get("bash").unwrap().sandbox_mode(),
            Some("workspace-write")
        );

        // A read-only child ignores inheritance entirely.
        let tools = factory.worker_tool_registry(
            &workspace,
            ChildWriteMode::ReadOnly,
            Some(InheritedSandbox::DangerFullAccess),
            Vec::new(),
        );
        assert_eq!(tools.get("bash").unwrap().sandbox_mode(), Some("read-only"));
    }

    /// 子代理的 `bash` 必须向子进程注入 `YI_AGENT_SUBAGENT=1`，以便卡片级
    /// 命令（如 `yi-agent kanban state`）硬拦截来自子代理的调用。
    #[tokio::test]
    async fn subagent_bash_injects_subagent_env_marker() {
        use yi_agent_tools::SandboxMode;

        let factory = factory_with_sandbox(SandboxMode::DangerFullAccess);
        let workspace = workspace();
        let tools =
            factory.worker_tool_registry(&workspace, ChildWriteMode::Coding, None, Vec::new());
        let bash = tools.get("bash").expect("bash tool registered");
        let result = bash
            .call(serde_json::json!({
                "command": "echo \"marker=${YI_AGENT_SUBAGENT:-unset}\""
            }))
            .await;
        assert!(!result.is_error, "bash failed: {:?}", result.content);
        let text = result
            .content
            .iter()
            .filter_map(|block| match block {
                yi_agent_core::ContentBlock::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("marker=1"),
            "subagent bash must inject YI_AGENT_SUBAGENT=1, got: {text}"
        );
    }

    #[test]
    fn effective_sandbox_clamps_read_only_up_to_workspace_write() {
        use yi_agent_core::InheritedSandbox;
        use yi_agent_tools::SandboxMode;
        assert_eq!(
            resolve_effective_sandbox(
                SandboxMode::WorkspaceWrite,
                Some(InheritedSandbox::ReadOnly)
            ),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_effective_sandbox(
                SandboxMode::WorkspaceWrite,
                Some(InheritedSandbox::DangerFullAccess)
            ),
            SandboxMode::DangerFullAccess
        );
        assert_eq!(
            resolve_effective_sandbox(SandboxMode::WorkspaceWrite, None),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_effective_sandbox(
                SandboxMode::DangerFullAccess,
                Some(InheritedSandbox::WorkspaceWrite)
            ),
            SandboxMode::WorkspaceWrite
        );
    }

    #[test]
    fn spawn_sandbox_only_carries_for_a_coding_child() {
        use yi_agent_tools::SandboxMode;
        assert_eq!(
            spawn_sandbox(&json!({"mode": "coding"}), SandboxMode::DangerFullAccess).unwrap(),
            Some("danger-full-access".to_string())
        );
        // Read-only children never carry a sandbox: the runtime pins them.
        assert_eq!(
            spawn_sandbox(&json!({"mode": "read_only"}), SandboxMode::DangerFullAccess).unwrap(),
            None
        );
        // An omitted mode defaults to read-only, so no sandbox travels.
        assert_eq!(
            spawn_sandbox(&json!({}), SandboxMode::DangerFullAccess).unwrap(),
            None
        );
        assert_eq!(
            sandbox_mode_str(SandboxMode::WorkspaceWrite),
            "workspace-write"
        );
    }
}

#[cfg(test)]
mod attached_root_debug_tests {
    use super::{AttachedRoot, WorkerWorkspace};

    fn a_root() -> AttachedRoot {
        AttachedRoot {
            session_id: "session-1".into(),
            task_id: "task-1".into(),
            capability: "rootcap1:super-secret-material".into(),
            workspace: WorkerWorkspace {
                lease_id: yi_agent_core::subagent::task::WorkspaceLeaseId::new(),
                repository_root: "/tmp/repo".into(),
                path: "/tmp/repo/.worktrees/root".into(),
                branch: "feat/root".into(),
                parent_branch: "main".into(),
                base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
            },
        }
    }

    /// The capability must never reach a diagnostic that can be shown to a user.
    ///
    /// The degraded-delegation warning forwards an attach cause verbatim, and a
    /// root value can end up inside one. Deriving `Debug` here would start
    /// printing the live credential the moment anyone formats it; the fields
    /// that make the message useful must survive the redaction.
    #[test]
    fn a_rendered_root_never_carries_the_capability() {
        let rendered = format!("{:?}", a_root());
        assert!(
            !rendered.contains("super-secret-material"),
            "the capability must be redacted in any rendering that can reach the UI: {rendered}"
        );
        assert!(
            rendered.contains("task-1"),
            "redaction must not cost the fields that make the message useful: {rendered}"
        );
    }
}

#[cfg(test)]
mod watchdog_heartbeat_tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use futures::StreamExt;
    use futures::stream::BoxStream;
    use tempfile::TempDir;
    use yi_agent_core::subagent::task::{
        AttemptId, ChildWriteMode, RootSessionId, TaskId, WorkspaceLeaseId,
    };
    use yi_agent_core::subagent::worker::{
        AgentWorkerFactory, WorkerEvent, WorkerStart, WorkerWatchdogEvent, WorkerWorkspace,
    };
    use yi_agent_core::{
        AgentConfig, Provider, ProviderError, ProviderEvent, ProviderRequest, Tool, ToolRegistry,
        ToolResult,
    };

    use super::DaemonAgentWorkerFactory;

    /// Short enough to observe several ticks in a test, far below the 300s
    /// production idle budget.
    const TEST_HEARTBEAT: Duration = Duration::from_millis(30);

    fn test_workspace(directory: &std::path::Path) -> WorkerWorkspace {
        WorkerWorkspace {
            lease_id: WorkspaceLeaseId::new(),
            repository_root: directory.to_path_buf(),
            path: directory.to_path_buf(),
            branch: "feat/yi-agent-test-root".into(),
            parent_branch: "main".into(),
            base_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        }
    }

    /// Emits one tool call on its first turn and a plain text answer afterwards,
    /// so a worker driven by it performs exactly one tool step.
    struct OneToolCallProvider {
        tool_name: &'static str,
        turns: Mutex<usize>,
    }

    impl OneToolCallProvider {
        fn new(tool_name: &'static str) -> Self {
            Self {
                tool_name,
                turns: Mutex::new(0),
            }
        }
    }

    #[async_trait]
    impl Provider for OneToolCallProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let turn = {
                let mut turns = self.turns.lock().unwrap();
                *turns += 1;
                *turns
            };
            let events = if turn == 1 {
                vec![
                    ProviderEvent::ToolUseStart {
                        id: "tool-1".into(),
                        name: self.tool_name.into(),
                    },
                    ProviderEvent::ToolUseDelta {
                        id: "tool-1".into(),
                        partial_json: "{}".into(),
                    },
                    ProviderEvent::ToolUseEnd {
                        id: "tool-1".into(),
                    },
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ]
            } else {
                vec![
                    ProviderEvent::TextDelta("answering after the tool".into()),
                    ProviderEvent::Stop {
                        reason: yi_agent_core::StopReason::EndTurn,
                    },
                ]
            };
            Ok(futures::stream::iter(events).boxed())
        }
    }

    /// Streams text in slow chunks and never issues a tool call.
    struct SlowTextProvider {
        chunks: usize,
        chunk_delay: Duration,
    }

    #[async_trait]
    impl Provider for SlowTextProvider {
        async fn call_stream(
            &self,
            _request: ProviderRequest,
        ) -> Result<BoxStream<'static, ProviderEvent>, ProviderError> {
            let mut events = (0..self.chunks)
                .map(|index| {
                    (
                        self.chunk_delay,
                        ProviderEvent::TextDelta(format!("chunk {index} ")),
                    )
                })
                .collect::<Vec<_>>();
            events.push((
                Duration::ZERO,
                ProviderEvent::Stop {
                    reason: yi_agent_core::StopReason::EndTurn,
                },
            ));
            Ok(futures::stream::iter(events)
                .then(|(delay, event)| async move {
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    event
                })
                .boxed())
        }
    }

    /// Sleeps before answering, standing in for a healthy but slow tool.
    struct SlowTool {
        delay: Duration,
    }

    #[async_trait]
    impl Tool for SlowTool {
        fn name(&self) -> &str {
            "slow"
        }

        fn schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false})
        }

        fn description(&self) -> &str {
            "Sleeps before answering."
        }

        async fn call(&self, _args: serde_json::Value) -> ToolResult {
            tokio::time::sleep(self.delay).await;
            ToolResult::text("ok")
        }
    }

    /// Runs the worker until it reports a terminal `WorkerEvent`, then drains
    /// every watchdog event it emitted. Watching for the terminal event makes
    /// the drain deterministic: the worker cannot report progress after it.
    async fn watchdog_events_until_terminal(
        handle: &yi_agent_core::subagent::worker::WorkerHandle,
    ) -> Vec<WorkerWatchdogEvent> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let events = handle.take_events();
                let terminal = events.iter().any(|event| {
                    matches!(
                        event,
                        WorkerEvent::Completed { .. }
                            | WorkerEvent::CompletedWithoutDelivery
                            | WorkerEvent::BudgetExhausted { .. }
                            | WorkerEvent::Failed(_)
                            | WorkerEvent::Cancelled
                    )
                });
                if terminal {
                    // One last drain: the terminal report and any heartbeat that
                    // preceded it share the same reporter, so this is complete.
                    return handle.take_watchdog_events();
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the worker should reach a terminal outcome")
    }

    fn meaningful_progress(events: &[WorkerWatchdogEvent]) -> usize {
        events
            .iter()
            .filter(|event| matches!(event, WorkerWatchdogEvent::MeaningfulProgress))
            .count()
    }

    /// A tool call is real work; a failed tool result is not on its own, and
    /// generated text never is. Exactly one `MeaningfulProgress` must come out
    /// of that sequence.
    #[tokio::test]
    async fn tool_call_reports_meaningful_progress_and_failed_tool_result_does_not() {
        let directory = TempDir::new().unwrap();
        // No tools registered: the agent answers the call with an error result
        // (`tool not found`), which must not add a second progress signal.
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(OneToolCallProvider::new("missing_tool")),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_tool_heartbeat_interval(TEST_HEARTBEAT);
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Call the missing tool once.")
            .with_workspace(test_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        let events = watchdog_events_until_terminal(&handle).await;
        assert_eq!(
            meaningful_progress(&events),
            1,
            "exactly the tool call start is progress: {events:?}"
        );
    }

    /// A single healthy long call must keep refreshing the idle clock, and the
    /// refreshes must stop once its result arrives.
    #[tokio::test]
    async fn in_flight_long_tool_emits_periodic_meaningful_progress_heartbeat() {
        let directory = TempDir::new().unwrap();
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(SlowTool {
            delay: Duration::from_millis(110),
        }));
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(OneToolCallProvider::new("slow")),
            Arc::new(tools),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_tool_heartbeat_interval(TEST_HEARTBEAT);
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Run the slow tool once.")
            .with_workspace(test_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        let events = watchdog_events_until_terminal(&handle).await;
        let progress = meaningful_progress(&events);
        assert!(
            progress >= 3,
            "a 110ms tool under a 30ms heartbeat must tick repeatedly: got {progress} in {events:?}"
        );
    }

    /// Anti-spin: slow assistant text with nothing in flight must never look
    /// like progress, even across many heartbeat intervals.
    #[tokio::test]
    async fn assistant_text_without_in_flight_tool_emits_no_heartbeat() {
        let directory = TempDir::new().unwrap();
        let factory = DaemonAgentWorkerFactory::new(
            Arc::new(SlowTextProvider {
                chunks: 5,
                chunk_delay: Duration::from_millis(20),
            }),
            Arc::new(ToolRegistry::new()),
            AgentConfig::default(),
            directory.path().join("runtime.sock"),
        )
        .with_tool_heartbeat_interval(TEST_HEARTBEAT);
        let request = WorkerStart::new(TaskId::new(), AttemptId::new(), RootSessionId::new())
            .with_objective("Answer in slow streaming text only.")
            .with_workspace(test_workspace(directory.path()))
            .with_workspace_mode(ChildWriteMode::ReadOnly);
        let handle = factory.start(request).await.unwrap();

        let events = watchdog_events_until_terminal(&handle).await;
        assert_eq!(
            meaningful_progress(&events),
            0,
            "generated text is never progress, even with a heartbeat armed: {events:?}"
        );
    }
}
