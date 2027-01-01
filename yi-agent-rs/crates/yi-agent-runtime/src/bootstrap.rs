//! Agent 装配:provider 构造、工具注册、权限通道。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;

use crate::config::RuntimeConfig;

/// 根据配置构造 LLM provider。
pub fn build_provider(cfg: &RuntimeConfig) -> Result<Arc<dyn yi_agent_core::Provider>> {
    build_provider_with_flag(
        cfg,
        yi_agent_flags::is_enabled(yi_agent_flags::registry::CHATGPT_SUBSCRIPTION_OAUTH_FLAG),
    )
}

/// 同 [`build_provider`]，但实验开关由调用方给定。
///
/// 开关读取收在这一层，装配逻辑本身因此可以在两条分支上被确定性测试，
/// 不必读写真实的功能开关文件。
fn build_provider_with_flag(
    cfg: &RuntimeConfig,
    chatgpt_oauth_enabled: bool,
) -> Result<Arc<dyn yi_agent_core::Provider>> {
    // 实例目录只在真正需要它的分支里解析（`resolve_instance_home` 以闭包形式
    // 传入，不在这里先求值）：开关关闭时用户该看到的是「去开开关」，
    // 而不是「配 YI_AGENT_HOME」。
    build_provider_with_flag_and_home(cfg, chatgpt_oauth_enabled, || {
        crate::chatgpt_oauth::resolve_instance_home()
    })
}

/// 装配主体：开关与「实例目录解析」都可注入。
///
/// 测试注入自己的解析器（临时目录 / 故意失败），因此既不依赖 `YI_AGENT_HOME`，
/// 也不需要在并行测试里改进程环境变量。
fn build_provider_with_flag_and_home(
    cfg: &RuntimeConfig,
    chatgpt_oauth_enabled: bool,
    resolve_home: impl FnOnce() -> Result<PathBuf>,
) -> Result<Arc<dyn yi_agent_core::Provider>> {
    // 模型名是唯一没有客观默认值的字段。放空串过去只会在第一次请求时变成
    // 一个难懂的 404/400，而且子 agent 会继承同一个空串——不如在这里就
    // 说清楚"还没配置"，让调用方把用户导向设置/引导。
    if cfg.model.trim().is_empty() {
        anyhow::bail!("模型未配置：请在设置中完成模型配置");
    }
    // CES Demo 闸门是进程级热切换开关：把读取函数（而非当前布尔值）交给
    // provider，后续请求与取消调用都会实时读取它。
    let server_abort_enabled: Option<yi_agent_llm::server_abort::ServerAbortGate> =
        Some(Arc::new(crate::ces_demo_gate::is_process_ces_demo_enabled));
    match cfg.provider.as_str() {
        "anthropic" => Ok(Arc::new(yi_agent_llm::AnthropicProvider::new(
            yi_agent_llm::AnthropicProviderOpts {
                base_url: Some(cfg.api_url.clone()),
                api_key: Some(cfg.api_key.clone()),
                server_abort_enabled,
                ..Default::default()
            },
        )?)),
        "openai" => Ok(Arc::new(yi_agent_llm::OpenaiProvider::new(
            yi_agent_llm::OpenaiProviderOpts {
                base_url: Some(cfg.api_url.clone()),
                api_key: Some(cfg.api_key.clone()),
                api_style: Some(cfg.api_style.as_str().to_string()),
                reasoning_effort: cfg.reasoning_effort.clone(),
                server_abort_enabled,
                ..Default::default()
            },
        )?)),
        // ChatGPT 订阅（OAuth）：凭证来自 `<实例目录>/chatgpt-oauth.json`，
        // `cfg.api_key` 不参与，因此这里不读它。
        "openai_chatgpt" => {
            if !chatgpt_oauth_enabled {
                anyhow::bail!(
                    "ChatGPT 订阅实验功能未开启：请在实验功能设置中开启 chatgpt_subscription_oauth"
                );
            }
            let home = resolve_home()?;
            // 进程内共享的 token manager：同一实例目录下的所有 provider 共用一个
            // 刷新闸门，避免并发刷新把彼此的新令牌作废（详见 chatgpt_oauth 模块）。
            // 构造本身不读盘、不联网；凭证在第一次请求时读取。
            let token_provider = crate::chatgpt_oauth::shared_token_manager(&home);
            Ok(Arc::new(yi_agent_llm::ChatgptProvider::new(
                yi_agent_llm::ChatgptProviderOpts {
                    // 空 `api_url` = 用 provider 默认地址（`None`）。
                    base_url: (!cfg.api_url.is_empty()).then(|| cfg.api_url.clone()),
                    token_provider,
                    reasoning_effort: cfg.reasoning_effort.clone(),
                    ..Default::default()
                },
            )?))
        }
        other => anyhow::bail!(
            "unknown provider '{}': expected 'anthropic', 'openai' or 'openai_chatgpt'",
            other
        ),
    }
}

/// 刷新 skills catalog 并重新拼装 system prompt 的句柄。
///
/// 持有启动时确定的 base prompt 与预算策略;`current_system_prompt()` 每次调用
/// 都重扫 skill 根目录并重渲染 catalog。catalog 未变化时输出逐字节相同,因此
/// 不会破坏 provider 的 prompt cache。
pub struct SkillsCatalogHandle {
    /// The single prompt-composition entry point. The handle deliberately keeps
    /// no second copy of the base prompt or the budget: two sources of truth is
    /// exactly how a refresh used to overwrite a just-saved value.
    composer: Arc<crate::live_settings::prompt::LivePromptComposer>,
    /// `None` = 不截断(启动时用户选择了"纳入全部")。
    budget: Option<usize>,
    /// The user segment the handle was assembled with, used when the caller has
    /// no live value to pass (static/test paths).
    user_prompt: Option<String>,
    /// The budget source the static assembly resolved; it is reported as-is so
    /// a caller that later adopts the live path keeps the same provenance.
    budget_source: crate::live_settings::sources::ValueSource,
}

impl SkillsCatalogHandle {
    /// Re-scan the skill roots and rebuild the system prompt.
    pub fn current_system_prompt(&self) -> Option<String> {
        self.render_with(self.user_prompt.as_deref(), self.budget_source)
    }

    /// Rebuild the prompt from caller-provided live values.
    ///
    /// This is what a host uses between turns: the composer owns the stable
    /// context and the catalog, so only the user segment and the budget travel
    /// through here. A render failure yields `None` rather than silently
    /// reusing the previous user segment.
    pub fn render_with(
        &self,
        user_prompt: Option<&str>,
        budget_source: crate::live_settings::sources::ValueSource,
    ) -> Option<String> {
        let budget = self.budget.unwrap_or(usize::MAX);
        match self.composer.render(user_prompt, budget, budget_source) {
            Ok(prompt) => prompt,
            Err(error) => {
                tracing::warn!(code = error.code, "prompt render failed");
                None
            }
        }
    }

    /// The composer this handle renders through.
    ///
    /// Hosts that must keep live settings attached pass this to
    /// `RuntimeSettingsBinding::agent_source` so the prompt and the other
    /// runtime fields are derived at one safe point.
    pub fn composer(&self) -> &Arc<crate::live_settings::prompt::LivePromptComposer> {
        &self.composer
    }

    #[cfg(test)]
    fn for_test(
        service: Arc<yi_agent_skills::SkillsService>,
        base_prompt: Option<String>,
        budget: Option<usize>,
    ) -> Self {
        let mut cfg = crate::config::sample_config();
        // The test fixture supplies the base prompt as the user segment; no
        // project instructions or catalog ordering surprises are wanted here.
        cfg.workdir = std::env::temp_dir();
        let composer = Arc::new(
            crate::live_settings::prompt::LivePromptComposer::new(
                &cfg,
                crate::live_settings::prompt::PromptRole::Normal,
                Some(service),
                crate::live_settings::prompt::InitialCatalogPolicy::Bounded,
            )
            .expect("composer"),
        );
        Self {
            composer,
            budget,
            user_prompt: base_prompt,
            budget_source: crate::live_settings::sources::ValueSource::Settings,
        }
    }
}

/// skills 服务 + 解析后的 system prompt 的装配结果。
pub struct PromptSetup {
    pub skills: Option<Arc<yi_agent_skills::SkillsService>>,
    pub catalog: Option<SkillsCatalogHandle>,
    pub system_prompt: Option<String>,
}

/// 装配 skills 服务并解析 system prompt(默认 prompt + 当前日期 + skills catalog)。
pub fn build_prompt_setup(cfg: &RuntimeConfig) -> Result<PromptSetup> {
    let skills = build_skills_service(cfg)?;
    let catalog = build_catalog_handle(cfg, &skills);
    let system_prompt = match &catalog {
        Some(handle) => handle.current_system_prompt(),
        None => resolve_system_prompt_with_role(cfg),
    };
    Ok(PromptSetup {
        skills,
        catalog,
        system_prompt,
    })
}

/// 工具集 + system prompt 的装配结果。
pub struct ToolSetup {
    pub tools: Arc<yi_agent_core::ToolRegistry>,
    pub catalog: Option<SkillsCatalogHandle>,
    pub system_prompt: Option<String>,
    /// MCP 管理器。非 naked 路径**恒为 `Some`**:配置缺失或损坏时交出的是一份
    /// 空快照的 manager(而不是 `None`),这样 `mcp_reload` 与 driver 共用同一个
    /// 实例,用户第一次在对话里加 MCP 也能生效。只有 naked 路径(空工具集)为
    /// `None`。返回它以便**负责生命周期的调用方**(headless / TUI)在退出前调用
    /// `shutdown()` 关闭 stdio 子进程;不负责生命周期的调用方可以丢弃它。
    pub mcp: Option<Arc<yi_agent_mcp::McpManager>>,
    /// 支撑 `process_start` / `process_list` / `process_read` / `process_kill`
    /// 四个工具的进程管理器。**必须与 `tools` 里的进程工具同行**：调用方要按
    /// 「哪个注册表生效」选中对应的 manager，否则会查到一个空列表而工具明明可用。
    pub process_manager: Arc<yi_agent_tools::ProcessManager>,
    /// The controller the builtin tools were given.
    ///
    /// Exposed so a caller that adds tools later (the per-turn delegation set)
    /// builds them from the same live YOLO switch the rest of the set reads.
    /// Re-deriving one from config would silently fork the policy.
    pub sandbox: yi_agent_tools::SandboxController,
}

/// 解析 system prompt(默认 prompt + 当前日期 + skills catalog)。
///
/// 非 naked 路径下 [`build_prompt_setup`] 恒返回 `Some`;若装配意外失败则返回空串。
pub fn build_system_prompt(cfg: &RuntimeConfig) -> String {
    build_prompt_setup(cfg)
        .map(|setup| setup.system_prompt.unwrap_or_default())
        .unwrap_or_default()
}

/// 装配工具集与 system prompt。
///
/// `naked = true` 返回空 registry + `None` prompt(供只读/无工具场景使用)。
///
/// 注意:`naked = false` 时**总是**注册 [`yi_agent_tools::ProcessManager`] 支撑的
/// 进程工具(`process_start` / `process_kill` 等),与 TUI 路径对齐——app-server
/// 需要这些工具。Phase B 之后 CLI 的无头路径若改走本函数,也会获得进程工具,
/// 这是计划明确认可的。
///
/// 另注意:非 naked 路径在 skills catalog 预算未显式指定、且 stdin 是 TTY 时,
/// **可能读取 stdin** 以询问是否纳入完整 catalog。stdin 非 TTY 的调用方(如
/// app-server sidecar,其 stdin 是管道)永远不会触发该询问。
pub fn build_tool_setup(cfg: &RuntimeConfig, naked: bool) -> Result<ToolSetup> {
    build_tool_setup_in(cfg, naked, std::slice::from_ref(&cfg.workdir))
}

/// 同 [`build_tool_setup`],但内置工具以 `roots` 为根集(`roots[0]` = 主根)。
///
/// app-server 的会话可携带关联根:FS 工具层收整集,shell 沙箱的额外可写根只收
/// `roots[1..]` 加 `cfg.sandbox_writable_roots`(见 [`build_tool_setup_with_controller`])。
///
/// 注意 `roots` 只影响内置工具与进程工具的根;skills 与 MCP 配置
/// (`.yi-agent/mcp.json`)的项目根仍取 `cfg.workdir`——这一不对称是有意保留的,
/// 与无头路径的历史行为一致。
pub fn build_tool_setup_in(
    cfg: &RuntimeConfig,
    naked: bool,
    roots: &[PathBuf],
) -> Result<ToolSetup> {
    build_tool_setup_with_switch(
        cfg,
        naked,
        roots,
        yi_agent_core::autonomy::YoloSwitch::new(cfg.yolo),
    )
}

/// 同 [`build_tool_setup_in`],但由调用方提供共享的 [`yi_agent_core::autonomy::YoloSwitch`]。
///
/// 本函数把传入的 `switch` 绑到沙箱 controller;与权限层(控制权限的
/// `PermissionChecker`)共用同一 switch 的**接线**发生在 [`bootstrap_agent`]
/// ——它建唯一一份 switch,clone 给沙箱与权限,翻转时两层同时生效。
///
/// `naked = true` 时忽略 `switch`(直接返回空工具集)。
fn build_tool_setup_with_switch(
    cfg: &RuntimeConfig,
    naked: bool,
    roots: &[PathBuf],
    switch: yi_agent_core::autonomy::YoloSwitch,
) -> Result<ToolSetup> {
    let controller =
        yi_agent_tools::SandboxController::new(switch, cfg.sandbox, cfg.sandbox_promotable)
            .with_windows_allow_unsandboxed(
                crate::config::windows_default_allow_unsandboxed() && !cfg.windows_strict_sandbox,
            );
    build_tool_setup_with_controller(cfg, naked, roots, controller, Vec::new())
}

/// Same as `build_tool_setup_with_switch`, but with an externally-owned
/// controller so the caller can share one controller with other tools (e.g.
/// the subagent spawn tools); this keeps the root's sandbox and the spawn
/// tools reading the same live YOLO switch.
///
/// `roots` 为空是配置错误:FS 工具层会退化成拒绝所有路径(Task 3 已定),这里直接
/// 报错,让「一个会话至少有一个工作区根」这条不变量在装配期就成立。
pub fn build_tool_setup_with_controller(
    cfg: &RuntimeConfig,
    naked: bool,
    roots: &[PathBuf],
    controller: yi_agent_tools::SandboxController,
    session_env: Vec<(String, String)>,
) -> Result<ToolSetup> {
    // `view_image detail: high` 的长边必须跟着本会话的 `max_image_dimension`
    // 走（CLI / env / settings > 默认 2048）。这里没有运行期绑定，故冻结编译
    // 进本次装配的值；需要热生效的调用方请改用
    // [`build_tool_setup_with_controller_and_image_dim`] 并传入绑定解析器。
    //
    // 曾经这里传 `None`，导致 `yi-agent run --max-image-dimension 512` 仍是
    // 2048：参数的解析与传递都正确，唯独最后一步没接上。
    let image_max_dim = image_dim_resolver(cfg, None);
    build_tool_setup_owned(
        cfg,
        naked,
        roots,
        controller,
        session_env,
        Some(image_max_dim),
    )
}

/// 同 [`build_tool_setup_with_controller`]，但给 `view_image` 挂一个**运行期**
/// 图片长边解析器。
///
/// 传 `None` 时 `view_image` 退回写死的默认长边；传
/// [`RuntimeSettingsBinding::max_image_dimension`] 的闭包则保存设置后的下一次
/// `view_image` 立即采用新长边，无需重建工具集。
///
/// 注意 `None` **不等于**上一个函数：`build_tool_setup_with_controller` 会把
/// `cfg.max_image_dimension` 冻结成解析器，这里传 `None` 反而是显式关掉。
pub fn build_tool_setup_with_controller_and_image_dim(
    cfg: &RuntimeConfig,
    naked: bool,
    roots: &[PathBuf],
    controller: yi_agent_tools::SandboxController,
    session_env: Vec<(String, String)>,
    image_max_dim: Option<yi_agent_tools::ImageMaxDimResolver>,
) -> Result<ToolSetup> {
    build_tool_setup_owned(cfg, naked, roots, controller, session_env, image_max_dim)
}

/// Assembles the tool set for one session.
///
/// Every tool — builtins, the process tools and MCP servers — spawns locally. There
/// is no owner-bound spawn path left to wire in.
pub fn build_tool_setup_owned(
    cfg: &RuntimeConfig,
    naked: bool,
    roots: &[PathBuf],
    controller: yi_agent_tools::SandboxController,
    session_env: Vec<(String, String)>,
    image_max_dim: Option<yi_agent_tools::ImageMaxDimResolver>,
) -> Result<ToolSetup> {
    if naked {
        // 空 root 的 manager:与空 registry 配套,保证结构体总是自洽。
        // naked 调用方只用 `tools`(空),不会起进程。
        let process_manager = yi_agent_tools::ProcessManager::new(std::env::temp_dir());
        return Ok(ToolSetup {
            tools: Arc::new(yi_agent_core::ToolRegistry::new()),
            catalog: None,
            system_prompt: None,
            mcp: None,
            process_manager,
            sandbox: controller,
        });
    }

    let primary = roots
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("a session needs at least one workspace root"))?;

    let mut registry = yi_agent_core::ToolRegistry::new();

    let prompt = build_prompt_setup(cfg)?;

    if let Some(svc) = &prompt.skills {
        registry.register(Arc::new(yi_agent_tools::SkillTool::new(svc.clone())));
    }

    // FS 根集含全部关联根;shell 沙箱的可写根只取「关联根 + cfg 配置的额外汇总项」,
    // 且规范化(排序 + 去重)后交给两条执行路径。
    let mut sandbox_writable = roots[1..].to_vec();
    sandbox_writable.extend(cfg.sandbox_writable_roots.iter().cloned());
    sandbox_writable.sort();
    sandbox_writable.dedup();

    // 先建 manager，再把它同时交给 `bash`（自动转后台需要它）与 `process_*`
    // 工具：两边必须是**同一个 `Arc`**，否则 `bash` 移交过来的进程在
    // `process_list` / `process_read` 里看不到。
    let process_manager = yi_agent_tools::ProcessManager::with_controller(
        primary,
        controller.clone(),
        sandbox_writable.clone(),
    );

    yi_agent_tools::register_builtin_tools_with_process_manager(
        &mut registry,
        roots.to_vec(),
        controller.clone(),
        sandbox_writable,
        session_env.clone(),
        image_max_dim,
        Some(Arc::clone(&process_manager)),
    );

    yi_agent_tools::register_process_tools(&mut registry, Arc::clone(&process_manager));

    // MCP 配置是项目级文件(`.yi-agent/mcp.json`,被 gitignore),固定在项目根
    // `cfg.workdir` 下读取——与 skills 的项目根一致,而非子 agent 的 worktree
    // `workspace`(新 worktree 里没有该文件,用它会让子 agent 静默丢失 MCP 工具)。
    //
    // MCP 是可选子系统:配置缺失/损坏或探测初始化失败都不应阻断 agent 启动
    // (单个 server 的问题已在 yi-agent-mcp 内部 warn 并跳过)。
    // 没有 `mcp.json` 时也要交出一份 manager(空快照),而不是 `None`。
    //
    // 这不是洁癖:driver 每轮开跑前靠这个 manager 判断「registry 是否要刷新」,
    // 而 `mcp_reload` 工具**也**用它写盘并探测。若这里返回 `None`,`mcp_reload`
    // 就会拿到一个只有它自己知道的一次性空 manager——用户第一次在对话里说
    // 「帮我加一个 MCP」时,配置确实写进盘了,但 driver 手上没有 manager,既不会
    // 重载也不会重建 registry,新工具在进程重启前永远不出现。
    //
    // 配置损坏(`Err`)同样退回空 manager:一份坏掉的 JSON 不该把「修好它」的
    // 唯一入口(`mcp_reload`)一起废掉。
    let mcp = match yi_agent_mcp::register_mcp_tools(&mut registry, &cfg.workdir) {
        Ok(Some(manager)) => manager,
        Ok(None) => yi_agent_mcp::McpManager::empty(),
        Err(err) => {
            tracing::warn!("MCP config unavailable; starting with an empty manager: {err:#}");
            yi_agent_mcp::McpManager::empty()
        }
    };

    // `mcp_reload` 无条件注册:还没有 mcp.json 时必须也有入口,否则"第一次
    // 加一个 MCP"就无从下手。它与上面探测用的 manager 是**同一个 Arc**,
    // 否则它改完配置后 driver 手上的那份快照不会跟着变,下一轮也就无从重建。
    {
        let blocklist_fn: yi_agent_core::permission::BlocklistFn =
            Arc::new(|cmd: &str| yi_agent_tools::blocklist::is_blocked(cmd).map(str::to_string));
        yi_agent_mcp::register_mcp_reload_tool(
            &mut registry,
            Arc::clone(&mcp),
            &cfg.workdir,
            Some(blocklist_fn),
        );
    }

    Ok(ToolSetup {
        tools: Arc::new(registry),
        catalog: prompt.catalog,
        system_prompt: prompt.system_prompt,
        mcp: Some(mcp),
        process_manager,
        sandbox: controller,
    })
}

/// 权限审批模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    /// 由外部(CLI / app-server)持有 receiver 并回传决定。
    Interactive,
    /// 自动放行(yolo),不暴露 receiver。
    AutoAllow,
}

/// app-server 持有的权限决定接收端(与 `Agent::with_permission` 期望的类型一致)。
pub type DecisionReceiver = Arc<
    tokio::sync::Mutex<tokio::sync::mpsc::Receiver<(u64, yi_agent_core::permission::Decision)>>,
>;

/// 一次 agent 装配的结果,含权限检查器与决定通道。
pub struct AgentBootstrap {
    pub agent: yi_agent_core::Agent,
    pub permission: Arc<yi_agent_core::permission::PermissionChecker>,
    /// The provider the agent runs on. Callers that rebuild the agent with a
    /// different tool set must reuse this instance rather than building a
    /// second one, so the credential and the client stay a single object.
    pub provider: Arc<dyn yi_agent_core::Provider>,
    /// The registry the agent was built with. Callers that need to add tools
    /// (for example the six delegation tools) rebuild from this instead of
    /// re-deriving a tool set of their own, which would drop the skills and
    /// MCP wiring only this constructor knows about.
    pub tools: Arc<yi_agent_core::ToolRegistry>,
    /// 本次装配的进程管理器;与 `tools` 里的进程工具是同一份。
    pub process_manager: Arc<yi_agent_tools::ProcessManager>,
    /// 交互模式下由调用方(CLI / app-server)用它回传权限决定;
    /// AutoAllow 模式下为 `None`(通道已关闭,黑名单命令解析为 Deny)。
    pub decision_tx: Option<tokio::sync::mpsc::Sender<(u64, yi_agent_core::permission::Decision)>>,
    /// app-server 持有 rx 以接收权限决定;AutoAllow 时返回 None。
    pub decision_rx: Option<DecisionReceiver>,
    /// 刷新 skills catalog 的句柄;无 skills 服务时为 `None`。
    pub catalog: Option<SkillsCatalogHandle>,
    /// 本次装配的共享 yolo 开关(clone 自沙箱与权限共用的同一 `Arc`)。
    pub yolo: yi_agent_core::autonomy::YoloSwitch,
    /// 本次装配的 MCP 管理器。`mcp_reload` 工具与每轮配置变更检查都靠它,
    /// 两者是**同一个 `Arc`**。非 naked 路径恒为 `Some`:配置缺失时是空快照的
    /// manager,`reload` 会把新建的配置读进来;只有 naked 路径为 `None`。
    pub mcp: Option<Arc<yi_agent_mcp::McpManager>>,
    /// The sandbox controller this bootstrap's tools were built with, so a caller
    /// rebuilding the agent can keep the same live policy.
    pub sandbox: yi_agent_tools::SandboxController,
}

/// 由运行时配置构造 [`yi_agent_core::AgentConfig`](集中一处,避免各调用点漂移)。
pub fn build_agent_config(
    cfg: &RuntimeConfig,
    system_prompt: Option<String>,
) -> yi_agent_core::AgentConfig {
    yi_agent_core::AgentConfig {
        model: cfg.model.clone(),
        system_prompt,
        max_turns: Some(cfg.max_turns),
        // 请求级的 effort 取自 cfg（`resolve_effective` 已把条目的默认值、
        // 或 app-server 注入的会话覆盖写进 `cfg.reasoning_effort`）。`None`
        // 表示不发该字段 ⇒ 零回归；precedence 由 `cfg` 单一权威。
        gen_params: yi_agent_core::GenParams {
            max_tokens: cfg.max_tokens,
            reasoning_effort: cfg.reasoning_effort.clone(),
            ..Default::default()
        },
        compact_threshold: Some(cfg.compact_threshold),
        compact_user_budget_tokens: cfg.compact_user_budget_tokens,
        compact_tool_budget_tokens: cfg.compact_tool_budget_tokens,
        // 请求体超限时的第 2 级降级：把超出「最近 N 张」的旧图缩到 1024 长边。
        // 不注入也能工作（直接退到占位），但那样旧图对模型彻底消失；注入后
        // 模型仍看得到缩略图。装配只此一处，各调用点不再各自设置。
        image_downscaler: Some(std::sync::Arc::new(
            yi_agent_tools::image_downscale::ImagePrepDownscaler::new(),
        )),
        // 张数上限是**协议**约束，与上面按字节的降级各自独立：探测到的值一路
        // 从条目带到这里，`None` = 未探测 ⇒ 不限（零回归）。
        request_max_images: cfg.model_max_images.map(|n| n as usize),
        // 用户配置的历史图片张数上限。与上面的 `request_max_images` 分开存：
        // core 在每次请求时取两者较小值，切模型与热改设置因此互不覆盖。
        user_max_history_images: cfg.max_history_images.map(|n| n as usize),
        // 图片长边在构建期取一次静态值；运行期改动经 `LiveAgentSnapshot` 到达
        // core（见 `RuntimeSettingsBinding::agent_source`）。
        max_image_dimension: cfg.max_image_dimension,
        // CES Demo stream-resilience: thresholds always present, but whether the
        // guard/corrective retry is active is decided live by the process gate
        // (same shape as `OpenaiProviderOpts::server_abort_enabled`), so a
        // settings hot-toggle takes effect on the next attempt without
        // rebuilding the session.
        stream_resilience: yi_agent_core::StreamResilienceConfig::ces_demo_default(),
        stream_resilience_gate: Some(yi_agent_core::StreamResilienceGate::new(
            crate::ces_demo_gate::is_process_ces_demo_enabled,
        )),
        // CES Demo-only runtime behaviors (stale tool screenshot eviction and
        // bounded dangling-promise retry) share the same live process gate.
        ces_demo_mode_gate: Some(yi_agent_core::CesDemoModeGate::new(
            crate::ces_demo_gate::is_process_ces_demo_enabled,
        )),
        ..Default::default()
    }
}

/// 组装 provider + 工具 + 权限通道,返回可运行的 agent(**静态**装配)。
///
/// 生产宿主应改用 [`bootstrap_agent_with_binding`]：本 facade 不挂运行期设置
/// 来源，因此会话一旦启动就固定在本次装配的取值上。它保留给只读测试与不关心
/// 热更新的调用方，行为与历史逐字一致。
pub fn bootstrap_agent(cfg: &RuntimeConfig, mode: PermissionMode) -> Result<AgentBootstrap> {
    bootstrap_agent_inner(cfg, mode, None, false)
}

/// 同 [`bootstrap_agent`]，但把每会话的运行期设置来源挂到 agent 上。
///
/// 这是生产入口：装配完成后，agent 会在每个安全执行点读取 `binding`，因此
/// 保存设置后的下一次语义操作就采用新值，无需重建 agent。提示词经同一个
/// [`crate::live_settings::prompt::LivePromptComposer`] 组合，稳定上下文（默认
/// 指令、`AGENTS.md`、日期）仍只在装配时取一次。
pub fn bootstrap_agent_with_binding(
    cfg: &RuntimeConfig,
    mode: PermissionMode,
    binding: crate::live_settings::binding::RuntimeSettingsBinding,
) -> Result<AgentBootstrap> {
    bootstrap_agent_inner(cfg, mode, Some(binding), false)
}

/// 同 [`bootstrap_agent_with_binding`]，但**跳过工具集装配**，交出一份临时的空
/// [`yi_agent_core::ToolRegistry`] 与占位的权限检查器。
///
/// # 为什么存在
///
/// 生产宿主(app-server 的 `start_thread_core` / `resume`)在装配出初始 agent 后
/// 紧接着要用 [`yi_agent_core::Agent::rebuild`] 换上含委派工具的真实工具集。若
/// 初始装配就跑一遍 [`build_tool_setup_owned`]（注册全部内置工具 + 启动 MCP 探测）
/// 而随后立刻被丢弃，启动耗时等于白付两份。
///
/// # 契约(调用方必须遵守)
///
/// - 返回的 `Agent.tools` / `AgentBootstrap.tools` 是**空**注册表,`process_manager`
///   是空根占位 manager(不可用于真实的进程工具)。
/// - `AgentConfig`、skills catalog(`catalog`)、`live_settings` 来源与 `sandbox` 控制器
///   与常规路径**逐字一致**,`provider` 也是同一类已构造的实例。
/// - `permission` 是不读盘的占位检查器(`PermissionsConfig::default()` + 共享
///   `YoloSwitch`);调用方**必须**在让会话进入运行期之前换上真实的权限检查器。
/// - `mcp` 是 `Some(McpManager::empty())`:保持「非 naked 路径恒为 `Some`」的结构
///   不变量;真正的 MCP manager 由后续工具装配(reload/重建)提供。
///
/// 因此这个函数**只**应传给「确认紧接着会重建工具集」的调用方;不允许空注册表
/// 泄漏到会话运行期。常规 facade([`bootstrap_agent`] /
/// [`bootstrap_agent_with_binding`])行为完全不变。
pub fn bootstrap_agent_with_binding_deferred_tools(
    cfg: &RuntimeConfig,
    mode: PermissionMode,
    binding: crate::live_settings::binding::RuntimeSettingsBinding,
) -> Result<AgentBootstrap> {
    bootstrap_agent_inner(cfg, mode, Some(binding), true)
}

/// Build the per-session live source from an already-assembled catalog handle.
///
/// Hosts that assemble their own agent (the CLI's TUI/headless paths do) must
/// bind through this instead of duplicating the composer choice: the prompt the
/// static assembly produced and the prompt a live refresh produces have to come
/// from the *same* composer, otherwise every save would silently change the
/// stable context too.
///
/// The composer is the catalog handle's own when skills are enabled; without
/// skills a skill-less composer still yields the identical stable context, so a
/// live user-segment change keeps working.
pub fn live_source_for(
    cfg: &RuntimeConfig,
    catalog: Option<&SkillsCatalogHandle>,
    binding: Option<&crate::live_settings::binding::RuntimeSettingsBinding>,
) -> Option<yi_agent_core::live_settings::SharedSettingsSource> {
    let binding = binding?;
    let prompt = composer_for(cfg, catalog);
    Some(
        binding.agent_source(crate::live_settings::binding::AgentSettingsContext {
            // The declared window when present; `None` lets `combine_context_length`
            // fall back to the same 200k the start-up threshold computation uses.
            model_context_length: cfg.model_context_length.filter(|&v| v > 0),
            prompt,
        }),
    )
}

/// Build the per-session live source for a naked session.
///
/// A naked session renders no system prompt at all, yet it still wants non-prompt
/// runtime settings (`max_turns`, compaction limits, image caps): the composer is
/// built with [`PromptRole::Naked`], so `snapshot().system_prompt` is always
/// `None` while the other fields flow through unchanged. Using the normal
/// composer here would silently re-inject a full prompt on the first turn and
/// break the naked contract, so `agent.system_prompt` and `append_system_prompt`
/// are both ignored for a naked session.
///
/// [`PromptRole::Naked`]: crate::live_settings::prompt::PromptRole::Naked
pub fn live_source_for_naked(
    cfg: &RuntimeConfig,
    binding: Option<&crate::live_settings::binding::RuntimeSettingsBinding>,
) -> Option<yi_agent_core::live_settings::SharedSettingsSource> {
    let binding = binding?;
    let prompt = Arc::new(
        crate::live_settings::prompt::LivePromptComposer::new(
            cfg,
            crate::live_settings::prompt::PromptRole::Naked,
            None,
            crate::live_settings::prompt::InitialCatalogPolicy::Bounded,
        )
        .expect("a naked composer without skills cannot fail"),
    );
    Some(
        binding.agent_source(crate::live_settings::binding::AgentSettingsContext {
            model_context_length: cfg.model_context_length.filter(|&v| v > 0),
            prompt,
        }),
    )
}

/// The composer a session's prompts are composed by.
///
/// A catalog handle already owns one (built with the skills service and the
/// static budget policy); without skills a skill-less composer still yields the
/// identical stable context, which is what keeps a live user-segment refresh
/// from also rewriting the default instructions or the project file.
pub fn composer_for(
    cfg: &RuntimeConfig,
    catalog: Option<&SkillsCatalogHandle>,
) -> Arc<crate::live_settings::prompt::LivePromptComposer> {
    match catalog {
        Some(handle) => Arc::clone(handle.composer()),
        None => Arc::new(
            crate::live_settings::prompt::LivePromptComposer::new(
                cfg,
                crate::live_settings::prompt::PromptRole::Normal,
                None,
                crate::live_settings::prompt::InitialCatalogPolicy::Bounded,
            )
            .expect("a composer without skills cannot fail"),
        ),
    }
}

/// Attach an assembled live source to an agent, if there is one.
///
/// A no-op for `None`, so static callers keep byte-identical behaviour.
pub fn attach_live_source(
    mut agent: yi_agent_core::Agent,
    source: Option<yi_agent_core::live_settings::SharedSettingsSource>,
) -> yi_agent_core::Agent {
    if let Some(source) = source {
        agent.set_live_settings(source);
    }
    agent
}

/// 本次装配的图片长边解析器。
///
/// 绑定存在时读运行期设置；否则冻结本次装配的静态值。两个分支都返回
/// `Arc<dyn Fn() -> u32 + Send + Sync>`，因此可以安全地随工具跨线程持有，
/// 绑定也能整份克隆进闭包。
pub fn image_dim_resolver(
    cfg: &RuntimeConfig,
    binding: Option<&crate::live_settings::binding::RuntimeSettingsBinding>,
) -> yi_agent_tools::ImageMaxDimResolver {
    match binding {
        Some(binding) => {
            let binding = binding.clone();
            std::sync::Arc::new(move || binding.max_image_dimension())
        }
        None => {
            let dimension = cfg.max_image_dimension;
            std::sync::Arc::new(move || dimension)
        }
    }
}

fn bootstrap_agent_inner(
    cfg: &RuntimeConfig,
    mode: PermissionMode,
    binding: Option<crate::live_settings::binding::RuntimeSettingsBinding>,
    defer_tool_setup: bool,
) -> Result<AgentBootstrap> {
    let provider = build_provider(cfg)?;

    // 唯一一份共享开关:同时交给沙箱与控制权限的 PermissionChecker,并由
    // AgentBootstrap 暴露出去(供后续 app-server 按线程切换模式)。
    let yolo_on = match mode {
        PermissionMode::Interactive => cfg.yolo,
        // AutoAllow 使该 switch 初值为 true,因此沙箱(若 `sandbox_promotable`)也会被
        // 提权到 `DangerFullAccess`——符合 design「yolo 即两层全开」;`ReadOnly` base
        // 由 `SandboxController::new` 兜底,不可提权。
        PermissionMode::AutoAllow => true,
    };
    let switch = yi_agent_core::autonomy::YoloSwitch::new(yolo_on);

    // 会话根集 = 主根 + `cfg.sandbox_writable_roots`。对主线程而言后者装的就是本次
    // 会话的关联根(app-server 由 `production_factory` 逐调用写进 `thread_cfg`);
    // 工具层与权限层必须拿到**同一份**根集,否则 `bash` 能进关联根而 `write` 不能。
    let mut roots = vec![cfg.workdir.clone()];
    roots.extend(cfg.sandbox_writable_roots.iter().cloned());

    // 图片长边解析器：有绑定时读运行期设置（每次 `view_image` 现取，已保存的
    // 补丁立即可见）；没有绑定时退回本次装配的静态值。
    let image_max_dim = image_dim_resolver(cfg, binding.as_ref());
    let controller =
        yi_agent_tools::SandboxController::new(switch.clone(), cfg.sandbox, cfg.sandbox_promotable)
            .with_windows_allow_unsandboxed(
                crate::config::windows_default_allow_unsandboxed() && !cfg.windows_strict_sandbox,
            );
    // 延迟工具装配：跳过全部内置工具注册与 MCP 启动，只保留 prompt/catalog 等
    // 与工具无关的装配，交出一份占位 `ToolSetup`（空注册表 + 空根进程管理器 +
    // 空 MCP manager + 不读盘的占位权限检查器）。调用方(见函数文档)必须在会话
    // 进入运行期前用真实工具集重建 agent。
    let (setup, checker) = if defer_tool_setup {
        let prompt = build_prompt_setup(cfg)?;
        let process_manager = yi_agent_tools::ProcessManager::new(std::env::temp_dir());
        let placeholder_checker =
            Arc::new(yi_agent_core::permission::PermissionChecker::with_roots(
                yi_agent_core::permission::PermissionsConfig::default(),
                switch.clone(),
                roots.clone(),
                Arc::new(|cmd: &str| {
                    yi_agent_tools::blocklist::is_blocked(cmd).map(|s| s.to_string())
                }),
            ));
        (
            ToolSetup {
                tools: Arc::new(yi_agent_core::ToolRegistry::new()),
                catalog: prompt.catalog,
                system_prompt: prompt.system_prompt,
                // 结构不变量：非 naked 路径 `mcp` 恒为 `Some`；这里给空 manager，
                // 真正的 MCP manager 由后续真实工具装配提供。
                mcp: Some(yi_agent_mcp::McpManager::empty()),
                process_manager,
                sandbox: controller,
            },
            placeholder_checker,
        )
    } else {
        let setup = build_tool_setup_with_controller_and_image_dim(
            cfg,
            false,
            &roots,
            controller,
            Vec::new(),
            Some(image_max_dim),
        )?;
        let checker = load_permission_checker_with_roots(&roots, switch.clone())?;
        (setup, checker)
    };

    let (decision_tx, decision_rx) =
        tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(16);
    let rx_arc = Arc::new(tokio::sync::Mutex::new(decision_rx));

    let agent_config = build_agent_config(cfg, setup.system_prompt);

    // The live source is built from the same composer the static prompt came
    // from, so a hot refresh replaces exactly the user segment and the catalog
    // segment and keeps every other block byte-identical.
    let live_source = live_source_for(cfg, setup.catalog.as_ref(), binding.as_ref());
    let attach_live = |agent: yi_agent_core::Agent| attach_live_source(agent, live_source.clone());

    let provider_handle = Arc::clone(&provider);
    let tools = Arc::clone(&setup.tools);
    let catalog_for_bootstrap = setup.catalog;
    let process_manager = Arc::clone(&setup.process_manager);
    match mode {
        PermissionMode::Interactive => {
            let agent = attach_live(
                yi_agent_core::Agent::new(provider, setup.tools, agent_config)
                    .with_permission(checker.clone(), rx_arc.clone()),
            );
            Ok(AgentBootstrap {
                agent,
                permission: checker,
                provider: provider_handle,
                tools,
                process_manager: Arc::clone(&process_manager),
                catalog: catalog_for_bootstrap,
                decision_tx: Some(decision_tx),
                decision_rx: Some(rx_arc),
                yolo: switch.clone(),
                mcp: setup.mcp,
                sandbox: setup.sandbox,
            })
        }
        PermissionMode::AutoAllow => {
            // AutoAllow 下没有 UI 读取决定。丢弃 sender 让通道关闭:agent 侧
            // `recv()` 会立即返回 `None`,黑名单命令据此解析为 Deny,而不是
            // 永久阻塞等待一个不会到来的决定。
            drop(decision_tx);
            let agent = attach_live(
                yi_agent_core::Agent::new(provider, setup.tools, agent_config)
                    .with_permission(checker.clone(), rx_arc),
            );
            Ok(AgentBootstrap {
                agent,
                permission: checker,
                provider: provider_handle,
                tools,
                process_manager: Arc::clone(&process_manager),
                catalog: catalog_for_bootstrap,
                decision_tx: None,
                decision_rx: None,
                yolo: switch.clone(),
                mcp: setup.mcp,
                sandbox: setup.sandbox,
            })
        }
    }
}

/// 加载权限检查器。
///
/// `PermissionChecker::load` 是 async,但 [`bootstrap_agent`] 是同步函数。
/// 当调用方本身已处于 Tokio runtime 内时,直接 `Runtime::block_on` 会 panic,
/// 因此在专用线程(无 runtime 上下文)上跑加载——无论调用方是否在 runtime 内都成立。
pub fn load_permission_checker(
    workdir: &Path,
    yolo: bool,
) -> Result<Arc<yi_agent_core::permission::PermissionChecker>> {
    load_permission_checker_with_switch(workdir, yi_agent_core::autonomy::YoloSwitch::new(yolo))
}

/// 加载权限检查器,使用调用方提供的共享 [`yi_agent_core::autonomy::YoloSwitch`]。
///
/// 与 [`load_permission_checker`] 的区别仅在于开关由外部传入,便于与沙箱层
/// (`build_tool_setup_with_switch`)共用同一份 `Arc`。
fn load_permission_checker_with_switch(
    workdir: &Path,
    switch: yi_agent_core::autonomy::YoloSwitch,
) -> Result<Arc<yi_agent_core::permission::PermissionChecker>> {
    load_permission_checker_with_roots(&[workdir.to_path_buf()], switch)
}

/// 加载权限检查器,前缀解析基点为本会话的**根集**(`roots[0]` = 主根)。
///
/// 相对路径白名单按命中的那个根解析(权限层已按根集实现),因此关联根里的 `src/**`
/// 与主根命中的是同一份白名单。权限配置文件仍只从主根读(与 `PermissionChecker::load`
/// 的既有口径一致);根集为空时退化为 `"."`,由调用方保证那一态不会出现
/// (装配期 [`build_tool_setup_with_controller`] 已对空根集报错)。
pub fn load_permission_checker_with_roots(
    roots: &[PathBuf],
    switch: yi_agent_core::autonomy::YoloSwitch,
) -> Result<Arc<yi_agent_core::permission::PermissionChecker>> {
    let roots = roots.to_vec();
    let permissions = std::thread::scope(|scope| {
        let probe = roots.clone();
        scope
            .spawn(move || {
                let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
                rt.block_on(yi_agent_core::permission::PermissionChecker::load(
                    probe
                        .first()
                        .map(PathBuf::as_path)
                        .unwrap_or(Path::new(".")),
                ))
            })
            .join()
    })
    .map_err(|_| anyhow::anyhow!("permission loader thread panicked"))?
    .map_err(|e| anyhow::anyhow!("failed to load permissions: {e}"))?;

    let blocklist_fn: yi_agent_core::permission::BlocklistFn =
        Arc::new(|cmd: &str| yi_agent_tools::blocklist::is_blocked(cmd).map(|s| s.to_string()));
    Ok(Arc::new(
        yi_agent_core::permission::PermissionChecker::with_roots(
            permissions,
            switch,
            roots,
            blocklist_fn,
        ),
    ))
}

/// Read the project instructions file at the workdir root.
///
/// Only `<workdir>/AGENTS.md` is read: parent directories are deliberately not
/// searched, so a nested workdir never silently inherits an unrelated project's
/// rules. A missing file is the normal case (non-git directories, projects that
/// never wrote instructions) and yields `None`; any other I/O failure is logged
/// and treated as absent, because project instructions must never be able to
/// take down the agent.
pub(crate) fn load_project_instructions(workdir: &Path) -> Option<String> {
    let path = workdir.join("AGENTS.md");
    match std::fs::read_to_string(&path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(path = %path.display(), "failed to read project instructions: {error}");
            None
        }
    }
}

/// Resolve the effective system prompt: fall back to the built-in default when
/// the user did not provide one (`system_prompt`, when non-blank, replaces the
/// default). Project instructions from `<workdir>/AGENTS.md` follow, then the
/// current local date at the tail so the model knows today's date without
/// disrupting the cached prefix.
///
/// Order is deliberate and test-pinned: base (default or replacement) →
/// optional append → project → environment → date.
///
/// Regression note: this loading was silently dropped when
/// `34c63d2c merge: integrate subagent runtime` resolved the prompt helper in
/// favour of a side that never carried it, so every later caller compiled
/// without a `workdir` argument and the feature stayed gone. The tests below
/// exist to make that loss impossible to repeat unnoticed.
#[cfg(test)]
fn resolve_system_prompt(user: Option<String>, workdir: &Path) -> Option<String> {
    resolve_system_prompt_with_append(user, None, workdir)
}

/// [`resolve_system_prompt`] with an optional `append_system_prompt` segment.
#[cfg(test)]
fn resolve_system_prompt_with_append(
    user: Option<String>,
    append: Option<String>,
    workdir: &Path,
) -> Option<String> {
    // One implementation lives in the composer; this keeps the historical
    // name for the tests that pin the order without a live source.
    Some(crate::live_settings::prompt::base_prompt_with_role(
        user.as_deref(),
        append.as_deref(),
        workdir,
        None,
    ))
}

/// [`resolve_system_prompt`] with the role-specific suffix appended last.
///
/// Used by the static assembly path when no composer exists; the composer path
/// carries the same segment inside the prompt identity (see
/// `LivePromptComposer::new`), so a live settings refresh re-renders it rather
/// than dropping it.
fn resolve_system_prompt_with_role(cfg: &RuntimeConfig) -> Option<String> {
    Some(crate::live_settings::prompt::base_prompt_with_role(
        cfg.system_prompt.as_deref(),
        cfg.append_system_prompt.as_deref(),
        &cfg.workdir,
        cfg.role_prompt.as_deref(),
    ))
}

/// Set up the skills service: install bundled system skills, build roots, snapshot.
/// Returns None on hard failure (and logs a warning); the agent runs without skills.
fn build_skills_service(
    cfg: &RuntimeConfig,
) -> Result<Option<Arc<yi_agent_skills::SkillsService>>> {
    let Some(roots) = resolve_skills_roots(cfg) else {
        tracing::warn!("skills: could not determine the skills directory, skipping");
        return Ok(None);
    };
    let system_root = roots
        .iter()
        .find(|(_, scope)| *scope == yi_agent_skills::SkillScope::System)
        .map(|(path, _)| path.clone())
        .expect("resolve_skills_roots always includes the system root");

    // Install bundled skills; failure is non-fatal. This is the *only* place
    // that writes: read-only callers use `resolve_side_prompt`, which goes
    // through `SkillsService` without installing anything.
    if let Err(e) = yi_agent_skills::install_system_skills(&system_root) {
        tracing::warn!("failed to install bundled skills: {e}");
    }

    let service = Arc::new(yi_agent_skills::SkillsService::new(roots));
    match service.snapshot() {
        Ok(skills) => {
            tracing::info!("skills: {} discovered", skills.len());
            Ok(Some(service))
        }
        Err(e) => {
            tracing::warn!("skills discovery failed: {e}");
            Ok(None)
        }
    }
}

/// 构造 catalog 刷新句柄。无 skills service 时返回 None。
fn build_catalog_handle(
    cfg: &RuntimeConfig,
    skills: &Option<Arc<yi_agent_skills::SkillsService>>,
) -> Option<SkillsCatalogHandle> {
    let service = skills.as_ref()?.clone();
    let total = service.full_catalog_size();
    let budget = resolve_catalog_budget_policy(
        total,
        cfg.skills_catalog_budget,
        cfg.skills_catalog_budget_explicit,
    );
    // This handle is the **static** assembly path: it has no live budget, so an
    // "include all" choice degenerates to an unlimited bounded render and there
    // is nothing to revoke. The live path (a per-session `AgentSettingsSource`)
    // owns the selection-time binding described in the spec.
    let composer = crate::live_settings::prompt::LivePromptComposer::new(
        cfg,
        crate::live_settings::prompt::PromptRole::Normal,
        Some(service),
        crate::live_settings::prompt::InitialCatalogPolicy::Bounded,
    )
    .ok()?;
    Some(SkillsCatalogHandle {
        composer: Arc::new(composer),
        budget,
        user_prompt: cfg.system_prompt.clone(),
        budget_source: if cfg.skills_catalog_budget_explicit {
            // An explicit CLI flag is a real fixed source, not a settings value.
            crate::live_settings::sources::ValueSource::Override
        } else {
            crate::live_settings::sources::ValueSource::Settings
        },
    })
}

/// 启动时把预算决策固化为策略:`Some(n)` 截断到 n 字节,`None` 不截断。
///
/// 仅在交互式且 catalog 超预算且未显式指定预算时才询问;刷新路径不调用本函数,
/// 因此不会在会话中途打断用户。
fn resolve_catalog_budget_policy(total: usize, budget: usize, explicit: bool) -> Option<usize> {
    if explicit || total <= budget || !is_interactive() {
        return Some(budget);
    }
    if prompt_include_all(total, budget) {
        None
    } else {
        Some(budget)
    }
}

/// The skill roots a session scans: project, user, system (`roots[2]`).
///
/// Pure resolution shared by the normal assembly and by the side-conversation
/// prompt: it reads the instance layout only, so a cold parent can resolve the
/// same roots without re-guessing a path from the real home directory.
fn resolve_skills_roots(
    cfg: &RuntimeConfig,
) -> Option<Vec<(PathBuf, yi_agent_skills::SkillScope)>> {
    let skills_root = yi_agent_store::paths::skills_dir()?;
    let system_root = skills_root.join(".system");
    Some(vec![
        (
            cfg.workdir.join(".yi-agent/skills"),
            yi_agent_skills::SkillScope::Project,
        ),
        (skills_root, yi_agent_skills::SkillScope::User),
        (system_root, yi_agent_skills::SkillScope::System),
    ])
}

/// Resolve the effective configuration for a side conversation.
///
/// This is the same, side-effect-free resolution the normal assembly performs
/// for model/effort/compact settings, so a side inherits what its parent would
/// use *right now* rather than a global default:
///
/// - `model_override` / `effort_override` are the parent's effective values
///   (`None` = inherit the base configuration);
/// - `preserve_thinking` is part of the effective config (a side keeps the
///   parent's choice, so inherited thinking credentials round-trip);
/// - thinking-effort and compaction settings come from `base` unchanged.
///
/// Nothing here touches the network, the filesystem or a provider.
pub fn resolve_side_config(
    base: &RuntimeConfig,
    cwd: &Path,
    model_override: Option<&str>,
    effort_override: Option<&str>,
    preserve_thinking: bool,
) -> Result<RuntimeConfig> {
    let _ = preserve_thinking;
    let mut cfg = base.clone();
    if let Some(model) = model_override {
        if model.trim().is_empty() {
            anyhow::bail!("模型未覆盖为空：旁支必须继承父的有效模型");
        }
        cfg.model = model.to_string();
    }
    if let Some(effort) = effort_override {
        cfg.reasoning_effort = Some(effort.to_string());
    }
    cfg.workdir = cwd.to_path_buf();
    Ok(cfg)
}

/// Resolve the side conversation's system prompt: inherited prompt, then the
/// fixed side policy at the very end.
///
/// The inherited part goes through the same [`LivePromptComposer`] as a normal
/// session, so the segment order (base → optional append → project AGENTS.md →
/// environment → date → catalog) and the catalog rendering have exactly one
/// implementation. The catalog is resolved **read-only**: `SkillsService` scans
/// and renders, but this path never calls `install_system_skills`, never asks
/// the user, never installs a refresh handle and never executes a skill.
///
/// The side policy is appended by the composer as the very last block and is
/// therefore not displaceable by a later skills refresh.
///
/// [`LivePromptComposer`]: crate::live_settings::prompt::LivePromptComposer
pub fn resolve_side_prompt(cfg: &RuntimeConfig) -> Result<Option<String>> {
    let skills =
        resolve_skills_roots(cfg).map(|roots| Arc::new(yi_agent_skills::SkillsService::new(roots)));
    let composer = crate::live_settings::prompt::LivePromptComposer::new(
        cfg,
        crate::live_settings::prompt::PromptRole::Side,
        skills,
        // A side never inherits another role's "include all" decision; the
        // composer enforces that too, but pass the honest policy here.
        crate::live_settings::prompt::InitialCatalogPolicy::Bounded,
    )?;
    let prompt = composer.render(
        cfg.system_prompt.as_deref(),
        cfg.skills_catalog_budget,
        crate::live_settings::sources::ValueSource::Settings,
    )?;
    Ok(prompt)
}

fn is_interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

fn prompt_include_all(total: usize, default: usize) -> bool {
    let total_kb = total / 1024;
    let default_kb = default / 1024;
    eprintln!(
        "Skills catalog is {total_kb} KB, exceeds default {default_kb} KB budget.\n\
         Include all skills? [Y/n]"
    );
    let mut input = String::new();
    if std::io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_lowercase().as_str(), "" | "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::sample_config;

    #[test]
    fn build_provider_rejects_an_empty_model() {
        let mut cfg = sample_config();
        cfg.model = String::new();
        let err = match build_provider(&cfg) {
            Ok(_) => panic!("an empty model must not build a provider"),
            Err(error) => error.to_string(),
        };
        assert!(err.contains("模型未配置"), "got {err}");
    }

    /// CES Demo 闸门必须在 provider 每次请求 / 取消时实时读取，而不是在
    /// `build_provider` 时快照：设置里热切换后，同一个 provider 实例要能
    /// 立刻开始附带 `X-Request-Id` 并派发服务端取消。
    #[tokio::test]
    // The CES Demo gate is process-global (and the capability cache is keyed by
    // base_url): hold the serialisation lock across the awaits for the whole
    // test, otherwise a sibling test flipping the gate would race this one.
    #[allow(clippy::await_holding_lock)]
    async fn build_provider_enables_server_abort_only_when_ces_demo_gate_is_on() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::ces_demo_gate::set_ces_demo_enabled(false);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string("data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n"),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/abort_requests"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let mut cfg = sample_config();
        cfg.provider = "openai".to_string();
        cfg.api_style = yi_agent_core::ApiStyle::Chat;
        cfg.api_url = format!("{}/v1", server.uri());
        cfg.model = "test-model".to_string();
        cfg.api_key = "k".to_string();
        let provider = build_provider(&cfg).expect("provider builds");

        let request = |request_id: &str| yi_agent_core::ProviderRequest {
            model: "test-model".to_string(),
            system: None,
            messages: vec![yi_agent_core::Message::user("hi")],
            tools: vec![],
            params: yi_agent_core::GenParams::default(),
            request_id: Some(request_id.to_string()),
        };

        // 1. 闸门关闭：不带 X-Request-Id，取消直接返回 false 且不派发。
        let _off_stream = provider
            .call_stream(request("rt-1"))
            .await
            .expect("gate-off stream ok");
        assert!(
            !provider.abort_request("rt-1").await,
            "gate-off abort must return false"
        );
        let received = server.received_requests().await.expect("received requests");
        let chat = received
            .iter()
            .filter(|r| r.url.path() == "/v1/chat/completions")
            .collect::<Vec<_>>();
        assert_eq!(chat.len(), 1, "one chat request so far");
        assert!(
            chat[0].headers.get("x-request-id").is_none(),
            "gate-off chat request must not carry X-Request-Id: {:?}",
            chat[0].headers
        );
        assert!(
            received.iter().all(|r| r.url.path() != "/abort_requests"),
            "gate-off abort must not hit /abort_requests"
        );

        // 2. 热切换为开启，**不重建 provider**：同一实例立即生效。
        let _guard = crate::ces_demo_gate::CesDemoGateGuard::set(true);
        let _on_stream = provider
            .call_stream(request("rt-2"))
            .await
            .expect("gate-on stream ok");
        let received = server.received_requests().await.expect("received requests");
        let chat = received
            .iter()
            .filter(|r| r.url.path() == "/v1/chat/completions")
            .collect::<Vec<_>>();
        assert_eq!(chat.len(), 2, "a second chat request was sent");
        assert_eq!(
            chat[1]
                .headers
                .get("x-request-id")
                .and_then(|v| v.to_str().ok()),
            Some("rt-2"),
            "gate-on chat request must carry X-Request-Id: rt-2"
        );
        assert!(
            provider.abort_request("rt-2").await,
            "gate-on abort must be acknowledged (204) and return true"
        );
        let aborts = server
            .received_requests()
            .await
            .expect("received requests")
            .into_iter()
            .filter(|r| r.url.path() == "/abort_requests")
            .count();
        assert_eq!(aborts, 1, "exactly one abort request must be dispatched");
    }

    fn write_skills(dir: &std::path::Path, count: usize, desc_len: usize) {
        for i in 0..count {
            let d = dir.join(format!("s{i:02}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("SKILL.md"),
                format!(
                    "---\nname: s{i:02}\ndescription: {}\n---\nbody",
                    "x".repeat(desc_len)
                ),
            )
            .unwrap();
        }
    }

    /// The app-server rebuilds a thread's agent with a different tool set once
    /// the project runtime is attached. It can only do that if the bootstrap
    /// hands back the registry it built — re-deriving one would silently drop
    /// the skills and MCP wiring — and the provider, so no second provider is
    /// constructed (which would re-read the credential).
    #[test]
    fn bootstrap_exposes_the_provider_registry_and_catalog_handle() {
        let mut cfg = sample_config();
        cfg.workdir = tempfile::TempDir::new().unwrap().path().to_path_buf();
        let built = bootstrap_agent(&cfg, PermissionMode::Interactive).expect("bootstrap");

        let names = built.tools.names();
        assert!(
            names.contains(&"bash".to_string()),
            "the bootstrap must expose the registry it built, got {names:?}"
        );
        assert!(
            built.catalog.is_some(),
            "the bootstrap must expose the skills catalog handle it built"
        );
        // The provider is exposed so a rebuilding caller reuses this instance
        // instead of constructing a second one. Identity cannot be compared
        // from outside the struct (a fresh `build_provider` is a different
        // allocation by definition), so assert the handle is live and shared:
        // the agent holds the other reference.
        assert!(
            Arc::strong_count(&built.provider) >= 2,
            "the exposed provider must be the instance the agent runs on"
        );
    }

    /// `build_agent_config` 把 `cfg.reasoning_effort` 搬进请求级的
    /// `gen_params.reasoning_effort`。这是 precedence 的落点：`resolve_effective`
    /// 已把「条目默认」写进 cfg，app-server 的会话覆盖又写在 cfg 之上，故 agent
    /// 主循环取 `config.gen_params` 时读到的正是最终生效档位。
    #[test]
    fn build_agent_config_carries_the_effort_into_gen_params() {
        let mut cfg = sample_config();
        cfg.reasoning_effort = Some("high".into());
        let ac = build_agent_config(&cfg, None);
        assert_eq!(ac.gen_params.reasoning_effort.as_deref(), Some("high"));
    }

    /// 探测到的图片张数上限必须一路传到 `AgentConfig`。
    ///
    /// 这条是整条配置链的最后一环：`resolve_effective` 从条目取到值、`build_agent_config`
    /// 转成 core 的类型。任一处漏掉，上限就静默失效 —— 而失效的表现是「请求照旧被
    /// 400 拒绝」，从日志里几乎看不出是哪一环断的。
    #[test]
    fn build_agent_config_carries_the_image_limit() {
        let mut cfg = sample_config();
        cfg.model_max_images = Some(7);
        let ac = build_agent_config(&cfg, None);
        assert_eq!(ac.request_max_images, Some(7));
    }

    /// 未探测 ⇒ `None` ⇒ 不做张数裁剪（零回归）。
    ///
    /// 与 effort 那条同一个契约：缺省绝不能被变成某个「合理默认值」。猜小了会
    /// 无端丢图，猜大了照样 400。
    #[test]
    fn unset_image_limit_stays_none() {
        let mut cfg = sample_config();
        cfg.model_max_images = None;
        let ac = build_agent_config(&cfg, None);
        assert_eq!(ac.request_max_images, None);
    }

    /// `cfg.max_tokens` 必须原样进 `gen_params.max_tokens`：`None` 保持 `None`
    /// （绝不变成某个「合理默认值」），`Some` 精确透传。
    #[test]
    fn build_agent_config_forwards_optional_max_tokens() {
        let mut cfg = sample_config();
        cfg.max_tokens = None;
        let ac = build_agent_config(&cfg, None);
        assert_eq!(
            ac.gen_params.max_tokens, None,
            "unset max_tokens must stay None (no hardcoded default)"
        );

        cfg.max_tokens = Some(4096);
        let ac = build_agent_config(&cfg, None);
        assert_eq!(ac.gen_params.max_tokens, Some(4096));
    }

    /// 未设置 effort ⇒ `None` ⇒ provider 不发该字段（零回归）。这条钉住的是
    /// 「缺省即不发」的核心契约，任何把 `None` 变成默认档位的改动都会让它失败。
    #[test]
    fn unset_reasoning_effort_stays_none() {
        let mut cfg = sample_config();
        cfg.reasoning_effort = None;
        let ac = build_agent_config(&cfg, None);
        assert_eq!(ac.gen_params.reasoning_effort, None);
    }

    #[test]
    fn agent_bootstrap_exposes_the_process_manager() {
        let mut cfg = sample_config();
        // TempDir 必须绑到具名变量(同 Task 1):匿名的临时值在本行末即被 drop,
        // 目录随之删除,manager 以 workdir 为根时会在 canonicalize 上失败。
        let tmp = tempfile::TempDir::new().unwrap();
        cfg.workdir = tmp.path().to_path_buf();
        let boot = bootstrap_agent(&cfg, PermissionMode::AutoAllow).expect("bootstrap");
        // 与 AgentBootstrap.tools 同理:调用方重建 agent 时要能沿用同一份
        // manager,否则进程列表会跟实际生效的工具集脱钩。
        assert!(boot.tools.get("process_start").is_some());
        assert_eq!(boot.process_manager.list().len(), 0);
    }

    /// Pins the invariant the test above only *names*, at the `AgentBootstrap`
    /// layer: the manager exposed as `boot.process_manager` must be the very
    /// same `Arc` the returned registry's `process_start` tool drives. The test
    /// above starts nothing and merely lists the exposed manager, so it stays
    /// green even if `bootstrap_agent` handed back a *second, independent*
    /// manager while registering the tools against the real one — precisely the
    /// forbidden refactor (a fresh manager also lists zero processes). Here the
    /// probe is started *through the registry's own tool* and must then be
    /// visible via `boot.process_manager.list()`; that can only hold while both
    /// hold one manager.
    #[test]
    fn agent_bootstrap_process_start_tool_shares_the_returned_manager() {
        let mut cfg = sample_config();
        // Same fixture rule as the test above: a *named* `TempDir` must outlive
        // the test, because the manager canonicalizes this root on `start`.
        let tmp = tempfile::TempDir::new().unwrap();
        cfg.workdir = tmp.path().to_path_buf();
        let boot = bootstrap_agent(&cfg, PermissionMode::AutoAllow).expect("bootstrap");

        let tool = boot.tools.get("process_start").expect("registered");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(tool.call(serde_json::json!({
            "command": "sleep 30",
            "name": "t2-arc-probe",
        })));
        assert!(
            !result.is_error,
            "process_start through the registry failed: {:?}",
            result.content
        );
        // The registry tool started the process in *its* manager; finding it
        // here proves that manager is the one `AgentBootstrap` returned.
        assert!(
            boot.process_manager
                .list()
                .iter()
                .any(|p| p.name.as_deref() == Some("t2-arc-probe")),
            "the manager on AgentBootstrap is not the one backing the registry's process_start"
        );
        // Teardown on the SAME runtime (the reader/waiter tasks live on it):
        // `on_exit` defaults to Kill, so `shutdown()` reaps the `sleep 30`.
        let _ = rt.block_on(boot.process_manager.shutdown());
    }

    #[test]
    fn build_tool_setup_wires_the_windows_unsandboxed_opt_in_from_config() {
        let default_cfg = sample_config();
        let setup = build_tool_setup(&default_cfg, false).expect("setup");
        assert!(
            setup.sandbox.windows_allow_unsandboxed(),
            "production assembly must opt Windows into running restricted modes unsandboxed by default"
        );

        let mut strict_cfg = sample_config();
        strict_cfg.windows_strict_sandbox = true;
        let strict = build_tool_setup(&strict_cfg, false).expect("setup");
        assert!(
            !strict.sandbox.windows_allow_unsandboxed(),
            "windows_strict_sandbox must flip the opt-in off"
        );
    }

    #[test]
    fn build_tool_setup_with_controller_tracks_the_live_switch() {
        let cfg = sample_config();
        let switch = yi_agent_core::autonomy::YoloSwitch::new(false);
        let controller = yi_agent_tools::SandboxController::new(
            switch.clone(),
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        );
        let setup = build_tool_setup_with_controller(
            &cfg,
            false,
            std::slice::from_ref(&cfg.workdir),
            controller,
            Vec::new(),
        )
        .expect("setup");
        let bash = setup.tools.get("bash").expect("bash is registered");
        assert_eq!(
            bash.sandbox_mode(),
            Some("workspace-write"),
            "the controller's base mode must drive the root bash sandbox"
        );
        // The registry reads the same live switch, so a flip after build must
        // be visible without rebuilding the tool set.
        switch.set(true);
        assert_eq!(
            bash.sandbox_mode(),
            Some("danger-full-access"),
            "a live YOLO flip must escalate the root bash sandbox"
        );
    }

    #[test]
    fn build_tool_setup_threads_the_session_env_into_bash() {
        let mut cfg = sample_config();
        // `sample_config` 的 workdir 是 `/tmp/test-workdir`,不一定存在;
        // 真实调用 bash 要求 cwd 可进,故就地给一个临时工作区。
        let workdir = tempfile::TempDir::new().unwrap();
        cfg.workdir = workdir.path().to_path_buf();
        let switch = yi_agent_core::autonomy::YoloSwitch::new(false);
        let controller = yi_agent_tools::SandboxController::new(
            switch,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        );
        let setup = build_tool_setup_with_controller(
            &cfg,
            false,
            std::slice::from_ref(&cfg.workdir),
            controller,
            vec![("YI_AGENT_THREAD_ID".to_string(), "thread-abc".to_string())],
        )
        .expect("setup");
        // bash 拿到该 env：用一次真实调用验证（沿用本文件既有 `rt.block_on(tool.call(...))` 范式）。
        let bash = setup.tools.get("bash").expect("bash is registered");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(bash.call(serde_json::json!({
            "command": "echo $YI_AGENT_THREAD_ID",
        })));
        assert!(
            !result.is_error,
            "bash through the registry failed: {:?}",
            result.content
        );
        if let yi_agent_core::ContentBlock::Text(s) = &result.content[0] {
            assert!(s.contains("thread-abc"), "env must reach the child: {s}");
        } else {
            panic!("expected text block");
        }
    }

    #[test]
    fn build_provider_rejects_unknown_name() {
        let mut cfg = sample_config();
        cfg.provider = "gemini".into();
        // `Arc<dyn Provider>` 不是 Debug,不能用 unwrap_err();改用 match 取错误。
        let err = match build_provider(&cfg) {
            Ok(_) => panic!("unknown provider should be rejected"),
            Err(err) => err,
        };
        assert!(format!("{err}").contains("unknown provider"));
    }

    #[test]
    fn build_provider_accepts_anthropic_and_openai() {
        for name in ["anthropic", "openai"] {
            let mut cfg = sample_config();
            cfg.provider = name.into();
            assert!(build_provider(&cfg).is_ok(), "provider {name} should build");
        }
    }

    /// 实验功能关闭时 `openai_chatgpt` 必须被挡在装配期，错误文案要能指向那个开关
    /// ——否则用户只看到「provider 不支持」，不知道去哪打开。
    #[test]
    fn build_provider_rejects_openai_chatgpt_when_flag_disabled() {
        let mut cfg = sample_config();
        cfg.provider = "openai_chatgpt".into();
        cfg.model = "gpt-5.3-codex".into();
        // `Arc<dyn Provider>` 不是 Debug，不能用 unwrap_err()（同 unknown_name 那条）。
        let err = match build_provider_with_flag(&cfg, false) {
            Ok(_) => panic!("openai_chatgpt must not build while the flag is off"),
            Err(err) => err.to_string(),
        };
        assert!(err.contains("chatgpt_subscription_oauth"), "got {err}");
    }

    /// 开关关闭时先报「开关未开启」：实例目录解析器**一次都不该被调用**（否则
    /// 用户会在「去开开关」和「配 YI_AGENT_HOME」之间拿到错误的提示）。
    #[test]
    fn build_provider_reports_the_flag_before_the_instance_home() {
        let mut cfg = sample_config();
        cfg.provider = "openai_chatgpt".into();
        cfg.model = "gpt-5.3-codex".into();
        let err = match build_provider_with_flag_and_home(&cfg, false, || {
            panic!("the instance home must not be resolved while the flag is off")
        }) {
            Ok(_) => panic!("openai_chatgpt must not build while the flag is off"),
            Err(err) => err.to_string(),
        };
        assert!(
            err.contains("chatgpt_subscription_oauth"),
            "the flag gate must come first, got {err}"
        );
    }

    /// 开关开启时 `openai_chatgpt` 真正装配出 provider。
    ///
    /// 实例目录解析走可注入参数，测试既不依赖 `YI_AGENT_HOME`，也不在并行测试里
    /// 改进程环境变量。构造 provider 不做任何网络 IO，也不写凭证文件（那要等用户
    /// 登录）。
    #[test]
    fn build_provider_builds_openai_chatgpt_when_flag_enabled() {
        let home = tempfile::TempDir::new().unwrap();
        let mut cfg = sample_config();
        cfg.provider = "openai_chatgpt".into();
        cfg.model = "gpt-5.3-codex".into();
        // ChatGPT 订阅不使用 API Key；空 api_url = 用 provider 默认地址。
        cfg.api_key = String::new();
        cfg.api_url = String::new();
        let provider =
            build_provider_with_flag_and_home(&cfg, true, || Ok(home.path().to_path_buf()))
                .expect("openai_chatgpt must build while the flag is on");
        assert!(
            !home.path().join("chatgpt-oauth.json").exists(),
            "constructing the provider must not create (or touch) the credentials file"
        );
        // 返回的确实是可用的 `Arc<dyn Provider>`：句柄至少被本变量持有。
        assert!(Arc::strong_count(&provider) >= 1);
    }

    /// 开关开着但定位不到实例目录：凭证无处可读，装配期就把解析器的错误原样报出。
    #[test]
    fn build_provider_propagates_an_unresolved_instance_home() {
        let mut cfg = sample_config();
        cfg.provider = "openai_chatgpt".into();
        cfg.model = "gpt-5.3-codex".into();
        let err = match build_provider_with_flag_and_home(&cfg, true, || {
            anyhow::bail!("无法定位 yi-agent 实例目录：请设置 YI_AGENT_HOME 或 HOME 环境变量")
        }) {
            Ok(_) => panic!("without an instance home the credentials path is unknown"),
            Err(err) => err.to_string(),
        };
        assert!(
            err.contains("YI_AGENT_HOME"),
            "the error must say how to fix the home location, got {err}"
        );
    }

    #[test]
    fn build_tools_registers_fs_and_shell() {
        let cfg = sample_config();
        let registry = build_tool_setup(&cfg, false)
            .expect("build tool setup")
            .tools;
        for name in ["bash", "read", "write"] {
            assert!(
                registry.get(name).is_some(),
                "tool `{name}` must be registered"
            );
        }
        // Locks in the TUI-aligned decision: `build_tool_setup` includes the
        // ProcessManager-backed process tools (the app-server needs them).
        assert!(
            registry.get("process_start").is_some(),
            "process tools must be registered"
        );
    }

    #[test]
    fn tool_setup_exposes_the_process_manager_it_registered() {
        let mut cfg = sample_config();
        // workdir 指向临时目录:测试不许往仓库根写进程运行时目录。
        // TempDir 必须绑到具名变量——匿名的临时值在本行末即被 drop,目录随之
        // 删除,后续 `start`(manager 以 workdir 为根,并 canonicalize 它)会因
        // cwd 不存在而失败。
        let tmp = tempfile::TempDir::new().unwrap();
        cfg.workdir = tmp.path().to_path_buf();
        let setup = build_tool_setup(&cfg, false).expect("build setup");
        // manager 必须与注册表同行:注册表里有 process_start,就必须有对应的
        // manager 可查——否则 app-server 拿不到句柄,进程面板会是空的。
        assert!(setup.tools.get("process_start").is_some());
        // 起一个真实后台进程,断言它出现在同一份 manager 的 list 里。
        let rt = tokio::runtime::Runtime::new().unwrap();
        let started = rt
            .block_on(
                setup
                    .process_manager
                    .start(yi_agent_tools::ProcessStartOptions {
                        command: "sleep 30".into(),
                        name: Some("t1-probe".into()),
                        cwd: None,
                        env: Default::default(),
                        on_exit: Default::default(),
                        ready_pattern: None,
                        ready_timeout_sec: None,
                        prevent_idle_sleep: false,
                    }),
            )
            .expect("start");
        assert_eq!(started.name.as_deref(), Some("t1-probe"));
        assert!(
            setup
                .process_manager
                .list()
                .iter()
                .any(|p| p.name.as_deref() == Some("t1-probe"))
        );
        // 收尾:on_exit 默认 Kill,shutdown 会杀掉它(不留孤儿 sleep 30)。
        // 必须在同一个 runtime 上 block_on —— 进程的 reader/waiter task 挂在
        // 那个 runtime 上,换一个 runtime 收尾是无效的。
        let _ = rt.block_on(setup.process_manager.shutdown());
    }

    /// Pins the invariant the test above only *names*: the manager exposed as
    /// `setup.process_manager` must be the very same `Arc` the registry's
    /// `process_start` tool drives. The previous test starts a process through
    /// `setup.process_manager` and then lists that same instance, so it stays
    /// green even if `build_tool_setup` registered a *second, independent*
    /// manager while returning a different one — precisely the forbidden
    /// refactor. Here the probe is started *through the registry's own tool*
    /// and must then be visible via `setup.process_manager.list()`; that can
    /// only hold while both hold one manager.
    #[test]
    fn tool_setup_process_start_tool_shares_the_returned_manager() {
        let mut cfg = sample_config();
        // Same fixture rule as the test above: a *named* `TempDir` must outlive
        // the test, because the manager canonicalizes this root on `start`.
        let tmp = tempfile::TempDir::new().unwrap();
        cfg.workdir = tmp.path().to_path_buf();
        let setup = build_tool_setup(&cfg, false).expect("build setup");

        let tool = setup.tools.get("process_start").expect("registered");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(tool.call(serde_json::json!({
            "command": "sleep 30",
            "name": "t1-arc-probe",
        })));
        assert!(
            !result.is_error,
            "process_start through the registry failed: {:?}",
            result.content
        );
        // The registry tool started the process in *its* manager; finding it
        // here proves that manager is the one `ToolSetup` returned.
        assert!(
            setup
                .process_manager
                .list()
                .iter()
                .any(|p| p.name.as_deref() == Some("t1-arc-probe")),
            "the manager returned by ToolSetup is not the one backing the registry's process_start"
        );
        // Teardown on the SAME runtime (the reader/waiter tasks live on it):
        // `on_exit` defaults to Kill, so `shutdown()` reaps the `sleep 30`.
        let _ = rt.block_on(setup.process_manager.shutdown());
    }

    #[test]
    fn build_tool_setup_naked_is_empty() {
        let cfg = sample_config();
        let setup = build_tool_setup(&cfg, true).expect("build naked setup");
        assert!(setup.tools.is_empty());
        assert!(setup.catalog.is_none());
        assert!(setup.system_prompt.is_none());
    }

    #[test]
    fn catalog_handle_none_budget_does_not_truncate() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 20 skills x ~600-char descriptions => full catalog well over 8192 bytes,
        // so only an effectively-unlimited budget can include the last skill.
        write_skills(tmp.path(), 20, 600);
        let svc = Arc::new(yi_agent_skills::SkillsService::new(vec![(
            tmp.path().to_path_buf(),
            yi_agent_skills::SkillScope::User,
        )]));

        let unlimited = SkillsCatalogHandle::for_test(svc.clone(), Some("BASE".into()), None);
        let all = unlimited.current_system_prompt().unwrap();
        assert!(
            all.len() > 8192,
            "fixture must exceed the default budget to be a meaningful test"
        );
        assert!(all.contains("s19"), "None budget must include every skill");

        let limited = SkillsCatalogHandle::for_test(svc, Some("BASE".into()), Some(400));
        let truncated = limited.current_system_prompt().unwrap();
        assert!(
            !truncated.contains("s19"),
            "a small Some budget must truncate the catalog"
        );
    }

    #[test]
    fn catalog_handle_none_budget_survives_refresh() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_skills(tmp.path(), 20, 600);
        let svc = Arc::new(yi_agent_skills::SkillsService::new(vec![(
            tmp.path().to_path_buf(),
            yi_agent_skills::SkillScope::User,
        )]));
        let handle = SkillsCatalogHandle::for_test(svc, Some("BASE".into()), None);
        assert!(
            handle.current_system_prompt().unwrap().contains("s19"),
            "None budget must include every skill before refresh"
        );

        // Add one more skill, then confirm refresh picks it up with no truncation.
        write_skills(tmp.path(), 21, 600);
        assert!(
            handle.current_system_prompt().unwrap().contains("s20"),
            "newly added skill must appear under a None budget"
        );
    }

    #[test]
    fn build_system_prompt_includes_current_date() {
        let cfg = sample_config();
        let prompt = build_system_prompt(&cfg);
        assert!(prompt.contains("Current date:"), "prompt was: {prompt}");
    }

    #[test]
    fn resolve_system_prompt_none_uses_default() {
        // 用一个没有 AGENTS.md 的临时目录,隔离掉项目指令,以免宿主仓库的
        // AGENTS.md 混进断言。
        let project = tempfile::TempDir::new().unwrap();
        let resolved = resolve_system_prompt(None, project.path());
        let default = yi_agent_core::AgentConfig::default_system_prompt();
        // The resolved prompt should start with the default prompt and have
        // the current date appended at the end.
        assert!(
            resolved.as_deref().is_some_and(|r| r.starts_with(&default)),
            "resolved should start with default prompt"
        );
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(
            resolved.as_deref().is_some_and(|r| r.ends_with(&today)),
            "resolved should end with today's date: {resolved:?}"
        );
    }

    #[test]
    fn resolve_system_prompt_custom_replaces_default_instructions() {
        let project = tempfile::TempDir::new().unwrap();
        std::fs::write(
            project.path().join("AGENTS.md"),
            "Always run focused tests.",
        )
        .expect("write AGENTS.md");
        let resolved = resolve_system_prompt(Some("custom".into()), project.path());
        let default = yi_agent_core::AgentConfig::default_system_prompt();
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let prompt = resolved.expect("normal mode should have a system prompt");
        assert!(
            prompt.starts_with("custom"),
            "resolved should start with custom prompt: {prompt:?}"
        );
        assert!(
            !prompt.contains(&default),
            "custom prompt must replace the default instructions: {prompt:?}"
        );
        assert!(
            prompt.contains("Project instructions (AGENTS.md):\nAlways run focused tests."),
            "project instructions still apply: {prompt:?}"
        );
        assert!(
            prompt.contains("## Environment"),
            "environment section still applies: {prompt:?}"
        );
        assert!(
            prompt.ends_with(&today),
            "resolved should end with today's date: {prompt:?}"
        );
    }

    #[test]
    fn resolve_system_prompt_append_keeps_default_instructions() {
        let project = tempfile::TempDir::new().unwrap();
        std::fs::write(
            project.path().join("AGENTS.md"),
            "Always run focused tests.",
        )
        .expect("write AGENTS.md");
        let resolved =
            resolve_system_prompt_with_append(None, Some("extra".into()), project.path());
        let default = yi_agent_core::AgentConfig::default_system_prompt();
        let prompt = resolved.expect("normal mode should have a system prompt");
        assert!(
            prompt.starts_with(&default),
            "default instructions still start the output: {prompt:?}"
        );
        let append_at = prompt
            .find("User-provided instructions:\nextra")
            .expect("append segment");
        let project_at = prompt
            .find("Project instructions (AGENTS.md):")
            .expect("project instructions");
        let date_at = prompt.find("Current date:").expect("date");
        assert_eq!(
            append_at,
            default.len() + "\n\n".len(),
            "append follows the default head directly"
        );
        assert!(append_at < project_at, "append before project: {prompt:?}");
        assert!(project_at < date_at, "project before date: {prompt:?}");
    }

    #[test]
    fn resolve_system_prompt_custom_and_append_compose_in_order() {
        let project = tempfile::TempDir::new().unwrap();
        std::fs::write(
            project.path().join("AGENTS.md"),
            "Always run focused tests.",
        )
        .expect("write AGENTS.md");
        let resolved = resolve_system_prompt_with_append(
            Some("CUSTOM".into()),
            Some("extra".into()),
            project.path(),
        );
        let default = yi_agent_core::AgentConfig::default_system_prompt();
        let prompt = resolved.expect("normal mode should have a system prompt");
        assert!(
            prompt.starts_with("CUSTOM\n\nUser-provided instructions:\nextra"),
            "custom head followed by append: {prompt:?}"
        );
        assert!(
            !prompt.contains(&default),
            "custom prompt must replace the default instructions: {prompt:?}"
        );
        let append_at = prompt
            .find("User-provided instructions:\nextra")
            .expect("append segment");
        let project_at = prompt
            .find("Project instructions (AGENTS.md):")
            .expect("project instructions");
        let date_at = prompt.find("Current date:").expect("date");
        assert!(append_at < project_at, "append before project: {prompt:?}");
        assert!(project_at < date_at, "project before date: {prompt:?}");
    }

    #[test]
    fn live_source_for_naked_always_yields_none_system_prompt() {
        use crate::live_settings::LiveSettings;
        use crate::live_settings::binding::RuntimeSettingsBinding;
        use crate::live_settings::sources::FrozenRuntimeSources;
        use crate::settings::store::PatchMode;

        let project = tempfile::TempDir::new().unwrap();
        let live = LiveSettings::shared(project.path().join("settings.json"));
        live.commit(
            &serde_json::json!({
                "agent.system_prompt": "SHOULD-NOT-APPEAR",
                "agent.max_turns": 7,
            }),
            PatchMode::ReplaceProvided,
        )
        .unwrap();
        let binding = RuntimeSettingsBinding {
            live: Arc::clone(&live),
            sources: Arc::new(FrozenRuntimeSources::default()),
        };
        let mut cfg = sample_config();
        cfg.workdir = project.path().to_path_buf();
        cfg.append_system_prompt = Some("ALSO-IGNORED".into());

        let source = live_source_for_naked(&cfg, Some(&binding)).expect("live source");
        let snapshot = source.snapshot().expect("snapshot");
        assert!(
            snapshot.system_prompt.is_none(),
            "a naked session must never receive a system prompt: {:?}",
            snapshot.system_prompt
        );
        assert_eq!(
            snapshot.max_turns,
            Some(7),
            "non-prompt live settings still flow through"
        );
    }

    /// 项目指令注入：`<workdir>/AGENTS.md` 必须在追加的 user 指令之后、日期之前
    /// 进入 system prompt。这条行为曾在 2026-08-15 的一次整合
    /// （`34c63d2c merge: integrate subagent runtime`）中被静默丢弃，本测试
    /// 钉住恢复后的顺序契约，防止再次被 merge 悄悄吃掉。
    #[test]
    fn resolve_system_prompt_appends_root_agents_md_after_custom_instructions() {
        let project = tempfile::TempDir::new().unwrap();
        std::fs::write(
            project.path().join("AGENTS.md"),
            "Always run focused tests.",
        )
        .expect("write AGENTS.md");

        let resolved = resolve_system_prompt_with_append(
            None,
            Some("Use concise output.".into()),
            project.path(),
        );
        let prompt = resolved.expect("normal mode should have a system prompt");

        assert!(prompt.contains("User-provided instructions:\nUse concise output."));
        assert!(prompt.contains("Project instructions (AGENTS.md):\nAlways run focused tests."));
        assert!(
            prompt.find("User-provided instructions:").unwrap()
                < prompt.find("Project instructions (AGENTS.md):").unwrap(),
            "project instructions come after the user prompt"
        );
        assert!(
            prompt.find("Project instructions (AGENTS.md):").unwrap()
                < prompt.find("Current date:").unwrap(),
            "project instructions come before the date"
        );
    }

    #[test]
    fn resolve_system_prompt_states_the_working_directory() {
        let project = tempfile::TempDir::new().unwrap();
        // 不 canonicalize：`resolve_system_prompt` 用 `workdir.display()` 原样输出，
        // macOS 上 TempDir 的 `/var/folders/...` 与 `/private/var/...` 字符串不同。
        let workdir = project.path().to_path_buf();

        let prompt = resolve_system_prompt(None, &workdir).expect("prompt");

        assert!(
            prompt.contains("## Environment"),
            "prompt must name the environment section, got: {prompt}"
        );
        assert!(
            prompt.contains(&format!("Working directory: {}", workdir.display())),
            "prompt must state the absolute working directory, got: {prompt}"
        );
    }

    /// 顺序契约：环境段在项目指令之后、日期之前。
    #[test]
    fn environment_section_sits_between_project_instructions_and_the_date() {
        let project = tempfile::TempDir::new().unwrap();
        std::fs::write(
            project.path().join("AGENTS.md"),
            "Always run focused tests.",
        )
        .expect("write AGENTS.md");

        let prompt =
            resolve_system_prompt_with_append(None, Some("Be brief.".into()), project.path())
                .expect("prompt");

        let custom = prompt.find("User-provided instructions:").unwrap();
        let project_rules = prompt.find("Project instructions (AGENTS.md):").unwrap();
        let environment = prompt.find("## Environment").unwrap();
        let date = prompt.find("Current date:").unwrap();

        assert!(custom < project_rules, "got: {prompt}");
        assert!(
            project_rules < environment,
            "environment follows project rules, got: {prompt}"
        );
        assert!(
            environment < date,
            "environment precedes the date, got: {prompt}"
        );
    }

    /// 没有 AGENTS.md 时环境段照常出现。
    #[test]
    fn environment_section_appears_without_project_instructions() {
        let project = tempfile::TempDir::new().unwrap();
        let prompt = resolve_system_prompt(None, project.path()).expect("prompt");

        assert!(prompt.contains("## Environment"));
        assert!(!prompt.contains("Project instructions"));
    }

    /// 缺失时不得注入任何标记，也不得报错（非 git / 无 AGENTS.md 的项目照常工作）。
    #[test]
    fn resolve_system_prompt_ignores_missing_root_agents_md() {
        let project = tempfile::TempDir::new().unwrap();
        let prompt = resolve_system_prompt(None, project.path())
            .expect("normal mode should have a system prompt");

        assert!(!prompt.contains("Project instructions"));
    }

    /// 只读项目根的 `AGENTS.md`：不得向上搜索父目录的 AGENTS.md。
    #[test]
    fn resolve_system_prompt_does_not_search_parent_directories() {
        let parent = tempfile::TempDir::new().unwrap();
        std::fs::write(parent.path().join("AGENTS.md"), "parent rules").unwrap();
        let child = parent.path().join("nested");
        std::fs::create_dir_all(&child).unwrap();

        // 子目录没有自己的 AGENTS.md，父目录的不得被采用。
        // 注意：TempDir 的路径可能经过符号链接（macOS 的 /var -> /private/var），
        // 因此用 canonicalize 后的 child 作 workdir。
        let workdir = child.canonicalize().unwrap();
        let prompt =
            resolve_system_prompt(None, &workdir).expect("normal mode should have a prompt");
        assert!(
            !prompt.contains("parent rules"),
            "only the workdir's own AGENTS.md may be loaded, got: {prompt}"
        );
    }

    /// workdir 下的 AGENTS.md 读取失败（如它是目录）必须降级为非致命：
    /// 只记警告，prompt 照常生成。
    #[test]
    fn resolve_system_prompt_survives_an_unreadable_agents_md() {
        let project = tempfile::TempDir::new().unwrap();
        // 把 AGENTS.md 建成目录：`read_to_string` 会以非 NotFound 的错误失败。
        std::fs::create_dir_all(project.path().join("AGENTS.md")).unwrap();

        let prompt = resolve_system_prompt(None, project.path())
            .expect("an unreadable AGENTS.md must not remove the system prompt");
        assert!(prompt.contains("Current date:"));
        assert!(!prompt.contains("Project instructions"));
    }

    #[test]
    fn resolve_catalog_budget_policy_matrix() {
        // Explicit budget always wins.
        assert_eq!(
            resolve_catalog_budget_policy(100_000, 8192, true),
            Some(8192)
        );
        assert_eq!(resolve_catalog_budget_policy(0, 8192, true), Some(8192));
        // Under (or equal to) budget: allow the full catalog.
        assert_eq!(resolve_catalog_budget_policy(4096, 8192, false), Some(8192));
        assert_eq!(resolve_catalog_budget_policy(8192, 8192, false), Some(8192));
        assert_eq!(resolve_catalog_budget_policy(0, 8192, false), Some(8192));
        // Tests run non-interactive (stdin is not a TTY), so even when
        // total > budget and explicit=false, return the budget without prompting.
        assert_eq!(
            resolve_catalog_budget_policy(100_000, 8192, false),
            Some(8192)
        );
    }

    #[test]
    fn catalog_handle_no_skills_returns_none() {
        let cfg = sample_config();
        assert!(build_catalog_handle(&cfg, &None).is_none());
    }

    /// catalog 路径（几乎所有正常启动都走它）必须同样带上项目指令：
    /// `build_catalog_handle` 把 `resolve_system_prompt(workdir)` 的结果作为
    /// `base_prompt`，catalog 非空时拼在它后面。这条测试钉住「项目指令在
    /// catalog 路径下不丢」，因为只修 `build_prompt_setup` 是修不到这里的。
    #[test]
    fn catalog_handle_carries_project_instructions_into_the_catalog_prompt() {
        let mut cfg = sample_config();
        let project = tempfile::TempDir::new().unwrap();
        std::fs::write(
            project.path().join("AGENTS.md"),
            "MAGIC-PROJECT-RULE: always cite evidence.",
        )
        .unwrap();
        cfg.workdir = project.path().to_path_buf();

        // 一个非空的 skills service,迫使 prompt 走 catalog 拼接分支。
        let skills_dir = project.path().join(".yi-agent/skills");
        write_skills(&skills_dir, 1, 20);
        let svc = Arc::new(yi_agent_skills::SkillsService::new(vec![(
            skills_dir,
            yi_agent_skills::SkillScope::Project,
        )]));
        let handle = build_catalog_handle(&cfg, &Some(svc)).expect("handle");

        let prompt = handle.current_system_prompt().expect("prompt");
        assert!(
            prompt.contains(
                "Project instructions (AGENTS.md):\nMAGIC-PROJECT-RULE: always cite evidence."
            ),
            "project instructions must survive the catalog path, got: {prompt}"
        );
        assert!(prompt.contains("## Skills"), "catalog is still appended");
    }

    #[test]
    fn catalog_handle_empty_catalog_returns_base_prompt() {
        let cfg = sample_config();
        let svc = Arc::new(yi_agent_skills::SkillsService::new(vec![]));
        let handle = build_catalog_handle(&cfg, &Some(svc)).expect("handle");
        assert_eq!(
            handle.current_system_prompt(),
            resolve_system_prompt(None, &cfg.workdir)
        );
    }

    #[test]
    fn catalog_handle_is_byte_stable_when_unchanged() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("foo")).unwrap();
        std::fs::write(
            tmp.path().join("foo/SKILL.md"),
            "---\nname: foo\ndescription: x\n---\nbody",
        )
        .unwrap();
        let svc = Arc::new(yi_agent_skills::SkillsService::new(vec![(
            tmp.path().to_path_buf(),
            yi_agent_skills::SkillScope::User,
        )]));
        let cfg = sample_config();
        let handle = build_catalog_handle(&cfg, &Some(svc)).expect("handle");

        let first = handle.current_system_prompt();
        let second = handle.current_system_prompt();
        assert_eq!(first, second, "unchanged catalog must render identically");
        assert!(first.unwrap().contains("foo"));
    }

    #[test]
    fn catalog_handle_picks_up_new_skill_after_refresh() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("foo")).unwrap();
        std::fs::write(
            tmp.path().join("foo/SKILL.md"),
            "---\nname: foo\ndescription: x\n---\nbody",
        )
        .unwrap();
        let svc = Arc::new(yi_agent_skills::SkillsService::new(vec![(
            tmp.path().to_path_buf(),
            yi_agent_skills::SkillScope::User,
        )]));
        let cfg = sample_config();
        let handle = build_catalog_handle(&cfg, &Some(svc)).expect("handle");

        let before = handle.current_system_prompt().unwrap();
        assert!(!before.contains("bar"));

        std::fs::create_dir_all(tmp.path().join("bar")).unwrap();
        std::fs::write(
            tmp.path().join("bar/SKILL.md"),
            "---\nname: bar\ndescription: y\n---\nbody",
        )
        .unwrap();

        let after = handle.current_system_prompt().unwrap();
        assert!(after.contains("bar"), "new skill must appear after refresh");
    }

    /// CES Demo stream-resilience wiring: `build_agent_config` must attach
    /// the CES demo defaults plus the live process gate, so flipping the CES
    /// Demo flag takes effect on the next attempt without rebuilding a session.
    #[test]
    fn build_agent_config_wires_ces_demo_stream_resilience_gate() {
        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::ces_demo_gate::set_ces_demo_enabled(false);

        let cfg = sample_config();
        let ac = build_agent_config(&cfg, None);

        assert_eq!(
            ac.stream_resilience,
            yi_agent_core::StreamResilienceConfig::ces_demo_default(),
            "the CES demo defaults must be injected"
        );
        assert!(
            ac.stream_resilience_gate.is_some(),
            "the live CES demo gate must be attached"
        );
        assert!(
            !ac.effective_stream_resilience().enabled,
            "gate off must disable resilience even though the defaults are enabled"
        );
        {
            let _guard = crate::ces_demo_gate::CesDemoGateGuard::set(true);
            assert!(
                ac.effective_stream_resilience().enabled,
                "flipping the process gate on must enable resilience live"
            );
        }
        assert!(
            !ac.effective_stream_resilience().enabled,
            "flipping the gate back off must disable it again"
        );
    }

    /// CES Demo mode gate wiring: `build_agent_config` must attach the live
    /// process gate so flipping the flag toggles stale-screenshot eviction and
    /// the dangling-promise retry on the next safe point without a rebuild.
    #[test]
    fn bootstrap_agent_config_wires_ces_demo_mode_gate_to_process_switch() {
        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::ces_demo_gate::set_ces_demo_enabled(false);

        let cfg = sample_config();
        let ac = build_agent_config(&cfg, None);

        let gate = ac
            .ces_demo_mode_gate
            .as_ref()
            .expect("the live CES demo mode gate must be attached");
        assert!(
            !gate.is_enabled(),
            "gate off while the process CES demo switch is false"
        );
        {
            let _guard = crate::ces_demo_gate::CesDemoGateGuard::set(true);
            assert!(
                gate.is_enabled(),
                "flipping the process gate on must enable the mode live"
            );
        }
        assert!(
            !gate.is_enabled(),
            "flipping the gate back off must disable it again"
        );
    }

    #[test]
    fn build_agent_config_maps_all_fields() {
        let mut cfg = sample_config();
        cfg.model = "mapped-model".into();
        cfg.max_turns = 7;
        cfg.compact_threshold = 42_000;
        cfg.compact_user_budget_tokens = 1_234;
        cfg.compact_tool_budget_tokens = 5_678;

        let agent_config = build_agent_config(&cfg, Some("sys".into()));

        assert_eq!(agent_config.model, "mapped-model");
        assert_eq!(agent_config.system_prompt.as_deref(), Some("sys"));
        assert_eq!(agent_config.max_turns, Some(7));
        assert_eq!(agent_config.compact_threshold, Some(42_000));
        assert_eq!(agent_config.compact_user_budget_tokens, 1_234);
        assert_eq!(agent_config.compact_tool_budget_tokens, 5_678);
    }

    #[test]
    fn build_tool_setup_in_uses_workspace() {
        let cfg = sample_config();
        let workspace = std::path::Path::new("/tmp/other-workspace");

        let setup = build_tool_setup_in(&cfg, false, &[workspace.to_path_buf()])
            .expect("build setup in workspace");
        assert!(
            !setup.tools.is_empty(),
            "non-naked setup registers builtin tools"
        );
        assert!(
            setup.system_prompt.is_some(),
            "non-naked setup resolves a system prompt"
        );

        let naked =
            build_tool_setup_in(&cfg, true, &[workspace.to_path_buf()]).expect("build naked setup");
        assert!(naked.tools.is_empty());
        assert!(naked.system_prompt.is_none());
    }

    /// 无 `.yi-agent/mcp.json` 时 MCP 装配**仍要交出一份空 manager**,且不注册
    /// 任何 MCP 工具。
    ///
    /// 这里刻意不写「no config => None」:driver 每轮开跑前靠 manager 判断
    /// registry 是否要刷新,`mcp_reload` 也用它写盘与探测。返回 `None` 会让
    /// 「用户第一次在对话里说『帮我加一个 MCP』」这条链路断掉——配置确实写进了
    /// 盘,但 driver 手上没有 manager,既不会重载也不会重建 registry。
    #[test]
    fn build_tool_setup_without_mcp_config_still_yields_a_manager() {
        // 用全新 TempDir 而非 `sample_config()` 的固定 `/tmp/test-workdir`:后者若
        // 意外存在 `.yi-agent/mcp.json`(如被其他测试遗落)会让本测试失真。
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = sample_config();
        cfg.workdir = tmp.path().to_path_buf();

        let setup = build_tool_setup(&cfg, false).expect("build setup");
        let manager = setup
            .mcp
            .as_ref()
            .expect("no mcp.json must still yield an empty manager for the driver");
        assert!(
            manager.server_names().is_empty(),
            "the empty manager must have no servers; got {:?}",
            manager.server_names()
        );
        assert!(
            setup.tools.names().iter().all(|n| !n.starts_with("mcp__")),
            "no MCP tools should be registered without config; got {:?}",
            setup.tools.names()
        );

        // `mcp_reload` 是个例外:没有配置时它**仍然**要在,否则用户没法从
        // 对话里添加第一个 server。
        assert!(
            setup.tools.names().iter().any(|n| n == "mcp_reload"),
            "mcp_reload must be registered even without mcp.json; got {:?}",
            setup.tools.names()
        );

        // naked(子 agent 精简集)刻意返回空工具集,`mcp_reload` 也不例外:
        // 那个入口属于根 agent,子 agent 不该改写用户的 MCP 配置。
        let naked = build_tool_setup(&cfg, true).expect("build naked setup");
        assert!(naked.mcp.is_none(), "naked setup never has a manager");
        assert!(naked.tools.is_empty());
    }

    /// 没有 `mcp.json` 时,`mcp_reload` 改完配置之后,**driver 手上那份 manager
    /// 必须能看到它**。
    ///
    /// 这是「第一次加 MCP」链路的完整闭环:工具写盘 + 探测 → 同一份 manager 的
    /// 快照更新 → 下一轮 driver 的 `needs_registry_refresh` 才会返回 true 并重建
    /// registry。若两处各拿一个空 manager,配好也永远不生效——这正是修复前的情形。
    #[tokio::test]
    async fn mcp_reload_writes_into_the_same_manager_the_driver_gets() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = sample_config();
        cfg.workdir = tmp.path().to_path_buf();

        let setup = build_tool_setup(&cfg, false).expect("build setup");
        let manager = setup.mcp.clone().expect("empty manager must be handed out");
        assert!(manager.server_names().is_empty(), "starts empty");

        let tool = setup
            .tools
            .get("mcp_reload")
            .expect("mcp_reload must be registered");
        // command 用 `true`:它不触发黑名单/路径校验,进程启动后立刻退出,
        // 探测会当场失败——但配置**已经写盘**,快照也照样记录了这个 server。
        let result = tool
            .call(serde_json::json!({
                "action": "add",
                "name": "fs",
                "kind": "stdio",
                "command": "true"
            }))
            .await;
        assert!(
            !result.is_error,
            "writing the config must succeed; got {result:?}"
        );

        assert!(
            manager.server_names().iter().any(|n| n == "fs"),
            "the manager handed to the driver must see the new server; got {:?}",
            manager.server_names()
        );
    }

    /// 与上一条互补的正向用例:`.yi-agent/mcp.json` 存在时必须返回 `Some(manager)`。
    /// 同时覆盖顶层路径(`workspace == cfg.workdir`)与子 agent 路径
    /// (`workspace != cfg.workdir`)——后者正是 Fix 1 存在的场景:若把 MCP 根
    /// 退回 `workspace`,子 agent 会找不到配置而返回 `None`,本测试据此守住回归。
    ///
    /// server 的 `command` 故意指向不存在的路径:探测失败只 warn 并跳过该 server,
    /// `register_mcp_tools` 仍返回 manager。此处不断言具体工具名——制造 cache hit
    /// 需复刻 yi-agent-mcp 私有的 SHA-256 指纹格式,过于脆弱,该路径已由
    /// `crates/yi-agent-mcp/src/lib.rs` 的测试覆盖。
    #[test]
    fn build_tool_setup_returns_manager_when_mcp_config_present() {
        // cfg.workdir 放项目级 mcp.json;另一个 worktree(子 agent 场景)必须仍从
        // cfg.workdir 解析 MCP 配置,而不是从 `workspace`。
        let project = tempfile::TempDir::new().unwrap();
        let worktree = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(project.path().join(".yi-agent")).unwrap();
        std::fs::write(
            project.path().join(".yi-agent/mcp.json"),
            r#"{"mcpServers":{"fs":{"command":"/nonexistent/definitely-not-here"}}}"#,
        )
        .unwrap();

        let mut cfg = sample_config();
        cfg.workdir = project.path().to_path_buf();

        // 顶层路径(workspace == cfg.workdir)。
        let top = build_tool_setup(&cfg, false).expect("build setup");
        assert!(top.mcp.is_some(), "MCP config present -> manager returned");

        // 子 agent 路径:workspace 与 cfg.workdir 不同。把 MCP 根退回 `workspace`
        // 会在此处找不到配置并返回 None。
        let sub = build_tool_setup_in(&cfg, false, &[worktree.path().to_path_buf()])
            .expect("build setup in worktree");
        assert!(
            sub.mcp.is_some(),
            "MCP root must be cfg.workdir, not workspace"
        );
    }

    /// 本测试只覆盖 switch↔权限共享;沙箱路径由 tools 的 sandbox 单测覆盖,
    /// `BashTool`/`ProcessManager` 的 sandbox 字段非公开,此处无法直接观测。
    #[test]
    fn bootstrap_exposes_switch_shared_with_permission_checker() {
        let cfg = sample_config();
        let b = bootstrap_agent(&cfg, PermissionMode::Interactive).expect("bootstrap");
        // Interactive + cfg.yolo=false → 开关初始关闭
        assert!(!b.yolo.get());
        // 打开共享开关:权限检查器必须立即看到(证明两者共享同一 Arc)
        b.yolo.set(true);
        assert!(b.yolo.get());
        assert!(
            b.permission.is_yolo(),
            "permission checker must share the switch"
        );
    }

    /// Interactive 模式下 `cfg.yolo=true` 必须把共享开关的初值置为开:这是
    /// app-server 工厂「mode==Yolo → thread_cfg.yolo=true → Interactive bootstrap」
    /// 映射的落点(见 `yi-agent-app-server` 的 `resume_passes_persisted_mode_to_factory`)。
    #[test]
    fn interactive_yolo_config_starts_switch_on() {
        let mut cfg = sample_config();
        cfg.yolo = true;
        let b = bootstrap_agent(&cfg, PermissionMode::Interactive).expect("bootstrap");
        assert!(b.yolo.get(), "cfg.yolo=true must seed the shared switch on");
        assert!(b.permission.is_yolo());
    }

    #[test]
    fn bootstrap_auto_allow_starts_with_switch_on_and_closes_the_decision_channel() {
        let cfg = sample_config();
        let b = bootstrap_agent(&cfg, PermissionMode::AutoAllow).expect("bootstrap");
        assert!(b.yolo.get(), "auto-allow starts with yolo on");
        assert!(b.permission.is_yolo());
        assert!(b.decision_rx.is_none(), "auto-allow exposes no receiver");
        // The sender is dropped inside `bootstrap_agent`, closing the channel so
        // blacklisted commands resolve as Deny instead of blocking forever.
        assert!(b.decision_tx.is_none(), "auto-allow exposes no sender");
    }

    #[test]
    fn bootstrap_interactive_keeps_decision_channel_open() {
        let cfg = sample_config();
        let b = bootstrap_agent(&cfg, PermissionMode::Interactive).expect("bootstrap");
        assert!(b.decision_rx.is_some(), "interactive keeps the receiver");
        assert!(
            b.decision_tx
                .as_ref()
                .expect("interactive exposes the sender")
                .try_send((0, yi_agent_core::permission::Decision::Deny))
                .is_ok(),
            "interactive sender must stay live"
        );
    }

    /// 回归锁定（非 RED→GREEN）：`max_tokens` 是 Anthropic Messages API 的**必填**
    /// 字段，缺席会被判 400。Task 4 已在 `From<GenParams> for AnthropicGenParams`
    /// 里用 `DEFAULT_ANTHROPIC_MAX_TOKENS` 兜底，本测试只是钉住该不变量，防止日后
    /// 有人把兜底误改回直接透传 `None`。故此处没有失败阶段，也没有生产代码改动。
    #[test]
    fn anthropic_gen_params_always_carry_max_tokens() {
        let params = yi_agent_core::GenParams::default();
        let anthropic: yi_agent_llm::anthropic::types::AnthropicGenParams = params.into();
        assert!(
            anthropic.max_tokens.is_some(),
            "max_tokens 是 Anthropic 必填字段，转换后绝不为 None"
        );
    }

    /// 生产入口必须把运行期设置来源挂到 agent 上；静态 facade 必须不挂。
    ///
    /// 这条钉住的是「接线是否存在」：一个装配了 binding 却没有把来源交给
    /// `Agent` 的宿主，其会话会静默地停在启动值上，任何设置界面都看不出异常。
    #[test]
    fn bootstrap_with_binding_attaches_the_shared_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let settings_path = dir.path().join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::json!({"agent": {"max_turns": 7}}).to_string(),
        )
        .unwrap();
        // The overrides pin provider/model/key so the assembly is independent of
        // the developer's own environment; they contain no FIELDS key, so the
        // frozen source table stays empty and settings remain authoritative.
        let overrides = crate::config::ConfigOverrides {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            model: Some("test-model".to_string()),
            workdir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let (cfg, binding) =
            crate::config::RuntimeConfig::load_lenient_with_binding(&overrides, &settings_path)
                .unwrap();

        let live = bootstrap_agent_with_binding(&cfg, PermissionMode::AutoAllow, binding.clone())
            .expect("bootstrap");
        assert!(
            live.agent.live_settings_source().is_some(),
            "binding 入口必须把来源挂到 agent 上"
        );
        let snapshot = live
            .agent
            .live_settings_source()
            .unwrap()
            .snapshot()
            .expect("snapshot");
        assert_eq!(snapshot.max_turns, Some(7), "来源必须读到共享设置");

        let stat = bootstrap_agent(&cfg, PermissionMode::AutoAllow).expect("bootstrap");
        assert!(
            stat.agent.live_settings_source().is_none(),
            "静态 facade 不得挂来源（旧测试与无热更新调用方的行为必须不变）"
        );

        // The same binding is meant to be cloned to every session: a second
        // save must be visible without rebuilding anything.
        binding
            .live
            .commit(
                &serde_json::json!({"agent.max_turns": 9}),
                crate::settings::store::PatchMode::ReplaceProvided,
            )
            .expect("commit");
        let snapshot = live
            .agent
            .live_settings_source()
            .unwrap()
            .snapshot()
            .expect("snapshot");
        assert_eq!(snapshot.max_turns, Some(9), "保存后同一 agent 应读到新值");
    }

    /// 延迟工具装配：初始 `Agent` 必须携带空 `ToolRegistry`（未注册内置/MCP
    /// 工具），但 `AgentConfig`、skills catalog 与 live settings 来源的装配结果
    /// 必须与常规 `bootstrap_agent_with_binding` 完全一致——否则「先延迟、随后
    /// 用真实工具集重建」会在重建时悄悄换掉提示词或运行期设置。
    #[test]
    fn deferred_tools_bootstrap_skips_tool_setup_and_keeps_provider_and_catalog() {
        let dir = tempfile::TempDir::new().unwrap();
        let settings_path = dir.path().join("settings.json");
        std::fs::write(
            &settings_path,
            serde_json::json!({"agent": {"max_turns": 7}}).to_string(),
        )
        .unwrap();
        let overrides = crate::config::ConfigOverrides {
            provider: Some("anthropic".to_string()),
            api_key: Some("sk-test".to_string()),
            model: Some("test-model".to_string()),
            workdir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let (cfg, binding) =
            crate::config::RuntimeConfig::load_lenient_with_binding(&overrides, &settings_path)
                .unwrap();

        let normal = bootstrap_agent_with_binding(&cfg, PermissionMode::AutoAllow, binding.clone())
            .expect("normal bootstrap");
        let deferred = bootstrap_agent_with_binding_deferred_tools(
            &cfg,
            PermissionMode::AutoAllow,
            binding.clone(),
        )
        .expect("deferred bootstrap");

        // 1. 工具集为空：内置工具与 MCP 都不得被注册。
        assert!(
            !normal.agent.tools().is_empty(),
            "常规路径必须注册了工具（precondition）"
        );
        assert_eq!(
            deferred.agent.tools().len(),
            0,
            "延迟路径不得注册任何工具（内置或 MCP）"
        );
        assert_eq!(deferred.tools.len(), 0, "暴露的 tools 句柄同为空注册表");
        assert_eq!(
            deferred.agent.tools().len(),
            deferred.tools.len(),
            "agent 与 AgentBootstrap 必须暴露同一份空注册表"
        );

        // 2. AgentConfig 与常规路径一致。
        let normal_cfg = normal.agent.config();
        let deferred_cfg = deferred.agent.config();
        assert_eq!(deferred_cfg.model, normal_cfg.model);
        assert_eq!(deferred_cfg.system_prompt, normal_cfg.system_prompt);
        assert!(
            deferred_cfg.system_prompt.is_some(),
            "非 naked 路径的 system prompt 不得为空"
        );
        assert_eq!(deferred_cfg.max_turns, normal_cfg.max_turns);
        assert_eq!(deferred_cfg.gen_params, normal_cfg.gen_params);
        assert_eq!(deferred_cfg.compact_threshold, normal_cfg.compact_threshold);
        assert_eq!(
            deferred_cfg.compact_user_budget_tokens,
            normal_cfg.compact_user_budget_tokens
        );
        assert_eq!(
            deferred_cfg.compact_tool_budget_tokens,
            normal_cfg.compact_tool_budget_tokens
        );
        assert_eq!(
            deferred_cfg.user_max_history_images,
            normal_cfg.user_max_history_images
        );
        assert_eq!(
            deferred_cfg.max_image_dimension,
            normal_cfg.max_image_dimension
        );

        // 3. skills catalog 与常规路径一致（存在性、渲染出的 prompt）。
        assert_eq!(
            deferred.catalog.is_some(),
            normal.catalog.is_some(),
            "catalog 的存在性必须一致"
        );
        match (&normal.catalog, &deferred.catalog) {
            (Some(normal_catalog), Some(deferred_catalog)) => {
                assert_eq!(
                    deferred_catalog.current_system_prompt(),
                    normal_catalog.current_system_prompt(),
                    "静态系统提示词必须逐字节一致"
                );
            }
            (None, None) => {}
            _ => panic!("catalog 存在性不一致"),
        }

        // 4. live settings 来源挂载且快照与常规路径一致。
        let normal_snapshot = normal
            .agent
            .live_settings_source()
            .expect("常规路径必须挂来源")
            .snapshot()
            .expect("normal snapshot");
        let deferred_snapshot = deferred
            .agent
            .live_settings_source()
            .expect("延迟路径必须挂来源")
            .snapshot()
            .expect("deferred snapshot");
        assert_eq!(deferred_snapshot, normal_snapshot);
        assert_eq!(
            deferred_snapshot.system_prompt, deferred_cfg.system_prompt,
            "live 来源的系统提示词必须与静态装配一致"
        );
        assert_eq!(deferred_snapshot.max_turns, Some(7), "来源必须读到共享设置");

        // 5. Provider 已构造（通过 config 间接证明；provider 是同一类实例，无法
        // 直接比较 trait 对象，这里用非空配置 + model 一致性作为可验证代理）。
        assert_eq!(deferred.agent.config().model, "test-model");
    }

    /// 上一条只钉住「不为 `None`」，这条钉住「缺席时落到哪个值」：`GenParams` 显式
    /// 给 `None` 时，转换后必须是 `DEFAULT_ANTHROPIC_MAX_TOKENS`，而不是任意>0 的
    /// 数字。定值断言比 `is_some()` 更紧，能挡住「兜底名存实亡、换了个魔法数」的
    /// 回归。
    #[test]
    fn anthropic_gen_params_fallback_to_default_max_tokens() {
        let params = yi_agent_core::GenParams {
            max_tokens: None,
            ..Default::default()
        };
        let anthropic: yi_agent_llm::anthropic::types::AnthropicGenParams = params.into();
        assert_eq!(
            anthropic.max_tokens,
            Some(yi_agent_llm::anthropic::types::DEFAULT_ANTHROPIC_MAX_TOKENS),
            "未指定 max_tokens 时必须落到 DEFAULT_ANTHROPIC_MAX_TOKENS"
        );
    }
}

#[cfg(test)]
mod vision_bootstrap_tests {
    use std::sync::Arc;

    use super::*;
    use crate::config::{MAX_IMAGE_DIMENSION_DEFAULT, sample_config};
    use crate::live_settings::LiveSettings;
    use crate::live_settings::binding::RuntimeSettingsBinding;
    use crate::live_settings::sources::FrozenRuntimeSources;
    use crate::settings::store::PatchMode;

    /// `build_agent_config` 必须把两个新字段接到 core。
    #[test]
    fn build_agent_config_threads_the_vision_fields() {
        let mut cfg = sample_config();
        cfg.max_history_images = Some(13);
        cfg.max_image_dimension = 1024;

        let agent_config = build_agent_config(&cfg, None);
        assert_eq!(agent_config.user_max_history_images, Some(13));
        assert_eq!(agent_config.max_image_dimension, 1024);

        // 缺省值也必须原样透传，而不是被 `Default::default()` 吞掉。
        let default_cfg = sample_config();
        let agent_config = build_agent_config(&default_cfg, None);
        assert_eq!(agent_config.user_max_history_images, None);
        assert_eq!(
            agent_config.max_image_dimension,
            MAX_IMAGE_DIMENSION_DEFAULT
        );
    }

    /// 有绑定时，`view_image` 的长边解析器读的是**活**设置。
    ///
    /// 用一个超大图（长边 900，超过提交的 700 上限）触发缩放，再对比两次
    /// 提交后的解码尺寸：同一个工具实例，两次结果不同即证明解析器没有被
    /// 在装配期固化。
    #[test]
    fn view_image_reads_the_live_max_image_dimension() {
        let dir = tempfile::TempDir::new().unwrap();
        let live = LiveSettings::shared(dir.path().join("settings.json"));
        live.commit(
            &serde_json::json!({"vision.max_image_dimension": 700}),
            PatchMode::ReplaceProvided,
        )
        .unwrap();
        let binding = RuntimeSettingsBinding {
            live: Arc::clone(&live),
            sources: Arc::new(FrozenRuntimeSources::default()),
        };
        let image_dim = image_dim_resolver(&sample_config(), Some(&binding));
        assert_eq!(
            image_dim(),
            700,
            "the resolver must read the committed live value"
        );

        live.commit(
            &serde_json::json!({"vision.max_image_dimension": 900}),
            PatchMode::ReplaceProvided,
        )
        .unwrap();
        assert_eq!(
            image_dim(),
            900,
            "a later commit must be visible through the same resolver"
        );

        // 无绑定：冻结本次装配的静态值。

        let mut cfg = sample_config();
        cfg.max_image_dimension = 1234;
        let static_dim = image_dim_resolver(&cfg, None);
        assert_eq!(static_dim(), 1234);
    }

    /// 装配出的工具确实拿到了注入的解析器：真跑一次 `view_image`。
    ///
    /// 解析器在解码**之前**被调用（见 `view_image::call`），所以即便文件不是
    /// 合法图片，也能用调用计数证明接线成立；断言里同时要求失败原因来自图片
    /// 管线本身，以排除「工具根本没执行到那一步」这种假通过。
    #[test]
    fn the_registered_view_image_tool_calls_the_injected_resolver() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("not-really.png"), b"not an image").unwrap();

        let cfg = sample_config();
        let switch = yi_agent_core::autonomy::YoloSwitch::new(false);
        let controller = yi_agent_tools::SandboxController::new(
            switch,
            yi_agent_tools::SandboxMode::WorkspaceWrite,
            true,
        );
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let probe = Arc::clone(&calls);
        let resolver: yi_agent_tools::ImageMaxDimResolver = Arc::new(move || {
            probe.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            MAX_IMAGE_DIMENSION_DEFAULT
        });

        let setup = build_tool_setup_with_controller_and_image_dim(
            &cfg,
            false,
            std::slice::from_ref(&dir.path().to_path_buf()),
            controller,
            Vec::new(),
            Some(resolver),
        )
        .expect("setup");
        let tool = setup
            .tools
            .get("view_image")
            .expect("view_image is registered");

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(tool.call(serde_json::json!({"path": "not-really.png"})));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the injected resolver must be the one the tool calls"
        );
        let rendered = format!("{:?}", result.content);
        assert!(
            rendered.contains("decode"),
            "the tool must reach the image pipeline (a wiring failure would \
             fail earlier): {rendered}"
        );
    }

    /// headless 装配路径（`build_tool_setup_in` / `build_tool_setup_with_switch`
    /// / `build_tool_setup_with_controller`）也必须把 `cfg.max_image_dimension`
    /// 冻结进 `view_image`。
    ///
    /// 回归用例：这三条路径曾经给 `view_image` 传 `None`，于是
    /// `yi-agent run --max-image-dimension 512`（以及同源的 env / settings）
    /// 在查看图片时仍按写死的 2048 处理——参数解析与传递都对，唯独最后一步
    /// 没接上。
    ///
    /// 判据取工具返回的文本标签 `viewed <path> (<w>x<h>, ...)`：那是**缩放后**
    /// 的真实尺寸，比断言「某个参数被传下去」更能抓到「传了但没用」。
    #[test]
    fn headless_tool_setup_freezes_the_configured_max_image_dimension() {
        let dir = tempfile::TempDir::new().unwrap();
        let img = image::RgbImage::from_fn(1200, 600, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 253) as u8, ((x ^ y) % 255) as u8])
        });
        img.save_with_format(dir.path().join("wide.png"), image::ImageFormat::Png)
            .unwrap();

        let mut cfg = sample_config();
        cfg.max_image_dimension = 512;

        // `build_tool_setup_in` 正是 `yi-agent run` 的入口。
        let setup = build_tool_setup_in(&cfg, false, &[dir.path().to_path_buf()])
            .expect("headless setup must succeed");
        let tool = setup
            .tools
            .get("view_image")
            .expect("view_image is registered");

        let rt = tokio::runtime::Runtime::new().unwrap();
        let result = rt.block_on(tool.call(serde_json::json!({"path": "wide.png"})));
        let rendered = format!("{:?}", result.content);
        assert!(
            rendered.contains("512x256"),
            "a 1200x600 image must be scaled to the configured 512 edge, not \
             the hardcoded 2048 (which would keep 1200x600): {rendered}"
        );
    }
}
