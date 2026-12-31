//! agent 的装配：runtime tooling、按主题重建、委派包装，以及会话装配上下文。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 5）。会话装配的逐会话覆盖值
//! （model_ref / reasoning_effort / preserve_thinking / extra_roots / is_lead /
//! live_settings）集中在 [`SessionAssembleContext`]，由装配方显式构造并传参，
//! 不再经 `thread_local!` 隐式传递。
//!
//! 注意 `production_factory` **不在**本文件——它在 `runtime_binding.rs`。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::binding::RuntimeBinding;
use yi_agent_subagent::thread_root::ThreadRoot;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::{BuiltAgent, ProjectRuntimes, apply_session, project_key};

/// 一个 cwd 的工具集与其权限检查器。
pub(crate) struct RuntimeTooling {
    pub(crate) registry: Arc<yi_agent_core::ToolRegistry>,
    pub(crate) permission: Arc<yi_agent_core::permission::PermissionChecker>,
    /// 这一份注册表对应的 manager(与 registry 同源)。
    pub(crate) process_manager: Arc<yi_agent_tools::ProcessManager>,
    /// The live caller transcript shared with this registry's delegation tools.
    /// `build_runtime_tooling` hands a clone to the tools and keeps this one, so
    /// binding it here (see [`wrap_for_delegation`]) is visible to those tools.
    pub(crate) caller: yi_agent_subagent::CallerContext,
    /// MCP 管理器;与 `registry` 里的 `mcp_reload` 是同一份。
    pub(crate) mcp: Option<Arc<yi_agent_mcp::McpManager>>,
}
/// Own a usable runtime for `runtime_dir`: adopt a healthy daemon or start one.
///
/// Split out of [`attach_cwd_runtime_with`] so the conversion is testable in one
/// place. There is exactly one bring-up now -- a daemon this process starts and
/// owns -- so the four-argument `ensure_owned_runtime_with_binding` plus
/// [`RuntimeBinding::managed_with_live_settings`] is the whole of it. The
/// binding's self-healing repair uses the same constructor, so a replacement
/// daemon keeps the live-settings source the first bring-up used.
fn bring_up_with(
    cfg: &RuntimeConfig,
    runtime_dir: &Path,
    models_path: &Path,
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<Arc<RuntimeBinding>, yi_agent_subagent::attach::AttachFailure> {
    yi_agent_subagent::attach::ensure_owned_runtime_with_binding(
        cfg,
        runtime_dir.to_path_buf(),
        models_path,
        live_settings.cloned(),
    )
    .map(|attached| {
        RuntimeBinding::managed_with_live_settings(
            cfg,
            runtime_dir.to_path_buf(),
            models_path.to_path_buf(),
            Arc::new(attached),
            live_settings.cloned(),
        )
    })
}

/// 取出(或建立)该 cwd 的项目 runtime。
///
/// Test seam with no live-settings binding: the majority of the server's own
/// tests attach a runtime and never touch settings.
#[cfg(test)]
pub(crate) fn attach_cwd_runtime(
    runtimes: &ProjectRuntimes,
    runtime_dir: &Path,
    cfg: &RuntimeConfig,
    models_path: &Path,
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<Arc<RuntimeBinding>, String> {
    attach_cwd_runtime_with(runtimes, runtime_dir, cfg, models_path, live_settings)
}

/// 取出(或建立)该 cwd 的项目 runtime。
pub(crate) fn attach_cwd_runtime_with(
    runtimes: &ProjectRuntimes,
    runtime_dir: &Path,
    cfg: &RuntimeConfig,
    models_path: &Path,
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> Result<Arc<RuntimeBinding>, String> {
    let key = project_key(&cfg.workdir);
    // A project directory that no longer exists has nothing to bring up, and the
    // bring-up path creates the runtime directory -- which would resurrect
    // `.yi-agent/runtime` inside a worktree that was already reclaimed. Refuse
    // before consulting the cache, and *drop* any cached entry: the cache stores
    // failures on purpose so a doomed bring-up is not re-run on every thread, but
    // a missing directory is recoverable -- the project can come back -- and a
    // cached `Err` would lock that recovery out forever.
    if !cfg.workdir.exists() {
        runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
        return Err(format!(
            "the project directory {} no longer exists",
            cfg.workdir.display()
        ));
    }
    if let Some(existing) = runtimes.lock().unwrap_or_else(|p| p.into_inner()).get(&key) {
        match existing {
            Ok(binding) => return Ok(Arc::clone(binding)),
            // A failure that another attempt could fix must not be replayed: it
            // is only in the cache because the bring-up happened to run during
            // the daemon's startup window. Re-run it and let the outcome replace
            // this entry.
            Err(failure) if failure.retryable => {}
            Err(failure) => return Err(failure.to_string()),
        }
    }
    // Own a *usable* runtime: adopt a healthy daemon, replace a dead or wedged
    // one. The binding it returns heals itself on later calls, so a daemon that
    // dies after this point (e.g. its terminal closes) no longer strands the
    // thread's delegation tools.
    //
    // There is exactly one bring-up now: this process owns its embedded daemon.
    // The live-settings binding travels with the attach so the daemon this
    // process starts follows settings saves the same way the thread does.
    let outcome = bring_up_with(cfg, runtime_dir, models_path, live_settings);
    let mut cache = runtimes.lock().unwrap_or_else(|p| p.into_inner());
    match &outcome {
        // Only durable conclusions are worth remembering. A transient failure is
        // not one, and storing it is exactly the bug that lost `spawn_agent`
        // process-wide; leave the key absent so the next thread simply retries.
        Err(failure) if failure.retryable => {
            cache.remove(&key);
        }
        _ => {
            cache.insert(key, outcome.clone());
        }
    }
    drop(cache);
    outcome.map_err(|failure| failure.to_string())
}
/// 断开已 attach、但已无 thread 使用的项目 root。
///
/// 判据是「该项目目录下还有没有活着的 thread」,而不是「被删的 thread 属于哪个项目」:
/// `thread/delete` 靠 `store_lookup` 按 thread_id 定位,分支里拿不到 cwd。这样删掉某个
/// 项目里的**一个** thread 不会连带废掉同项目其它 thread 的委派(daemon 对重复 detach
/// 幂等,但被断开后那个 driver 不会再激活第二次,故不能多断)。
pub(crate) fn detach_unused_runtimes(runtimes: &ProjectRuntimes, live_cwds: &[String]) {
    for binding in attached_runtimes(runtimes) {
        if live_cwds
            .iter()
            .any(|cwd| project_key(Path::new(cwd)) == project_key(&binding.project_root()))
        {
            continue;
        }
        binding.detach();
    }
}
/// 本进程已 attach 的 runtime(只看成功项)。
pub(crate) fn attached_runtimes(runtimes: &ProjectRuntimes) -> Vec<Arc<RuntimeBinding>> {
    runtimes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .filter_map(|entry| entry.clone().ok())
        .collect()
}
/// 委派就绪的工具集。
///
/// 内置工具、权限根、skills 与 MCP 的项目根统一取 `cfg.workdir`（本会话的实际 cwd，
/// 与降级路径 `ensure_fallback_tools_attached` 同口径）；即使会话位于 git 仓库子目录，
/// 也不将 `roots[0]` 抬升到外层仓库根。`yolo` 必须是该 thread 自己的开关，否则运行期
/// 切 YOLO 时沙箱层与权限层会脱钩。
// 这些参数彼此独立(装配期各自注入),拆成结构体只会把同一批值再包一层。
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_runtime_tooling(
    cfg: &RuntimeConfig,
    root: &Arc<ThreadRoot>,
    thread_id: &str,
    yolo: yi_agent_core::autonomy::YoloSwitch,
    theme: crate::theme_tool::ThemeHandle,
    // 本次会话的装配上下文：`extra_roots` 决定 FS 根集与 shell 沙箱的额外可写根
    // （不得跨会话共享），`live_settings` 决定 `view_image` 的长边解析器。
    ctx: &SessionAssembleContext,
    // 本会话所属项目的键(见 `ThreadStore::project_key`)与该进程的组长信箱。
    // 两者绑在装配期,与下面的 thread marker 同一理由:模型看不到自己的
    // thread id,也不知道自己在哪个项目,只能由装配期注入。
    project_key: String,
    lead_inbox: crate::lead::LeadInbox,
    // 组长动作信箱(四个编排工具的投递端)。与 `lead_inbox` 同源注入:测试要能
    // 观察主循环是否被请求,组长会话本身则用 clone 投递。
    lead_action_inbox: crate::lead::LeadActionInbox,
    // 全局工作区索引。组长工具要用它发现本项目名下的看板卡片:卡片活在
    // `.worktrees/<ns>/<slug>` 里,不在项目根的 store 下,没有索引就完全看不见
    // (spec §5.1)。与 `thread/listAll` 用的是同一份实例。
    workspaces: &Arc<crate::workspace_index::WorkspaceIndex>,
    // 组长开关的判定函数。装配时现调一次，故新会话与 `thread/resume` 立即按
    // 当前值生效（spec §4.5）；`None` = 装配方漏传，按关处理（fail closed）。
    lead_gate: Option<&crate::feature_gates::FeatureGate>,
    // 调用方额外注入给本会话 shell 的环境变量（目前只有被驱动的会话用：插件
    // 在 `launch` 动作里给它自己起的那张卡一个句柄）。宿主不认识其中任何一个
    // 键名——它只是把插件给的东西转交给 bash。
    extra_session_env: Vec<(String, String)>,
    // 普通会话跨项目互聊的信箱与开关。与 `lead_inbox`/`lead_gate` 同一注入理由：
    // 共享主循环那一份实例，开关在装配这一刻现调一次（新会话与 resume 立即按
    // 当前值生效）；`None` = 装配方漏传，按关处理（fail closed）。会话互聊已是
    // 正式默认常开功能：生产注入 `feature_gates::always_on()`，无头单项目驱动与
    // 防御性测试注入 `constant(false)`。
    peer_inbox: crate::peer_messaging::PeerInbox,
    peer_gate: Option<&crate::feature_gates::FeatureGate>,
    // 宿主级活会话表（只读视图），给 `list_sessions` 报实时状态用。
    live_sessions: Option<Arc<crate::live_sessions::LiveSessions>>,
    // 桌面端中继的反向请求桥（`initialize` 握手写入，进程级唯一一份）。交给
    // `list_sessions` / `send_to_session`：`Some` 且配置 `enabled` 时，普通会话
    // 才能汇总其他环境的会话、把消息转发到其他环境（spec §4.2）。`None` = 该
    // 宿主没有中继（裸装配的测试、无头单项目驱动），行为与改动前逐字一致。
    peer_relay: Option<Arc<crate::peer_messaging::PeerRelayClient>>,
) -> Result<RuntimeTooling, String> {
    // The tools get the root handle itself, not its snapshot: they re-resolve
    // the live socket and this conversation's own root on every call.
    // Still validate that the root handle is available before assembling.
    let _ = root.handle()?;
    // FS 根集 = 主根（会话 cwd：`cfg.workdir`）+ 关联根。与降级路径
    // `ensure_fallback_tools_attached` 保持完全一致，绝不因外层存在 git 仓库而
    // 抬升主根或隐式扩大可写边界。shell 沙箱的额外可写根由
    // `build_tool_setup_with_controller` 内部按同一口径推导（`roots[1..]` +
    // `cfg.sandbox_writable_roots`），故此处不再单独拼一遍。
    let mut roots = vec![cfg.workdir.clone()];
    roots.extend(ctx.extra_roots.iter().cloned());
    // 本会话的 thread store，根取 `cfg.workdir`（即本会话的 cwd）。
    let store = crate::thread_store::ThreadStore::new(&cfg.workdir);
    // One controller, one truth: it backs the root's builtin tools AND the
    // subagent spawn tools, and it reads the thread's live YOLO switch.
    let controller =
        yi_agent_tools::SandboxController::new(yolo.clone(), cfg.sandbox, cfg.sandbox_promotable)
            .with_windows_allow_unsandboxed(
                yi_agent_runtime::config::windows_default_allow_unsandboxed()
                    && !cfg.windows_strict_sandbox,
            );
    // 本函数**替换**掉 `bootstrap_agent` 建的那份工具集，所以 `view_image` 的
    // 长边解析器必须在这里重新接上：漏接就让 `vision.max_image_dimension` 在
    // 委派/挂根之后退回写死的 2048。绑定经装配上下文逐调用传入
    // （`ctx.live_settings`），不再走线程局部槽位。
    let image_max_dim =
        yi_agent_runtime::bootstrap::image_dim_resolver(cfg, ctx.live_settings.as_ref());
    let setup = yi_agent_runtime::bootstrap::build_tool_setup_with_controller_and_image_dim(
        cfg,
        false,
        &roots,
        controller.clone(),
        std::iter::once(("YI_AGENT_THREAD_ID".to_string(), thread_id.to_string()))
            .chain(extra_session_env)
            .collect(),
        Some(image_max_dim),
    )
    .map_err(|error| error.to_string())?;
    let mut registry = (*setup.tools).clone();
    let process_manager = Arc::clone(&setup.process_manager);
    // One caller handle, shared with the delegation tools: the host binds it to
    // the thread's live session right after building the Agent, and the tools
    // re-read that session on every call.
    let caller = yi_agent_subagent::CallerContext::unbound();
    // The conversation marker is bound here, not inferred later: the model that
    // calls `spawn_agent` never sees a thread id, so each thread's tools carry
    // their own so every child they spawn is tagged with this conversation.
    yi_agent_subagent::register_application_subagent_tools_in_thread(
        &mut registry,
        Arc::clone(root),
        controller.clone(),
        Some(thread_id.to_string()),
        caller.clone(),
    );
    let permission = yi_agent_runtime::bootstrap::load_permission_checker_with_roots(&roots, yolo)
        .map_err(|error| error.to_string())?;
    register_theme_tool(&mut registry, theme);
    // 普通会话用它给组长留言。`from_thread_id` 绑在装配期,与
    // `register_application_subagent_tools_in_thread` 的 thread marker 同理由:
    // 模型看不到自己的 thread id,只能由装配期注入。
    //
    // 两类会话**不注册**:
    // - 卡片会话(项目键落在 `.worktrees/kanban/` 下):它所在的那个 worktree 不是
    //   项目、没有组长,`ask_lead` 只会把消息投进一个空邮箱,并在主循环里经
    //   `resolve_lead_target` 给 worktree 造一个假组长(真机已有 9 例)。与
    //   `find_lead`/`is_lead_meta` 同一判定来源(`project_key` 就是
    //   `<cwd>/.yi-agent` 的 canonical 串,去掉末段即 cwd)。
    // - 组长自己:它就是那个收件人(`resolve_lead_target(project_key)` 反查回来的
    //   正是它),注册了等于自问自答——单向时每轮往自己信箱塞一条「来自会话<自己>」,
    //   阻塞时登记一个只有自己能回填的 request_id,无人应答、白等满 120s 超时。
    //   判定复用下面的 `is_lead_thread`(落盘 `ThreadMeta.role`,唯一权威),与
    //   lead_memory 的注册同源;组长要影响自己直接写即可,不需要这个工具。
    let is_lead = crate::lead_memory::is_lead_thread(&store, thread_id);
    // 组长开关只做「与」运算：它能让组长能力消失，**不能**把一个普通会话变成
    // 组长（那条链路的唯一权威仍是落盘 `ThreadMeta.role`）。
    let lead_enabled = crate::feature_gates::is_enabled(lead_gate);
    let state_dir = Path::new(&project_key);
    let session_cwd = state_dir.parent().unwrap_or(state_dir);
    if lead_enabled && !is_lead && !crate::driver_worktree::is_driver_worktree(session_cwd) {
        registry.register(Arc::new(crate::lead::AskLeadTool::new(
            lead_inbox,
            project_key.clone(),
            thread_id.to_string(),
        )));
    }
    // 普通会话跨项目互聊（spec `session_messaging` §3）：正式默认常开功能（生产
    // 注入 `feature_gates::always_on()`，仅无头单项目驱动与防御性测试注入
    // `constant(false)`）。仅当实时开关为 `true`，且本会话是普通会话（不是组长、
    // 不在看板卡片 worktree 里）时注册。与 `ask_lead` 同一组排除条件——组长与
    // 卡片会话都不在互聊范围内。
    let peer_enabled = crate::feature_gates::is_enabled(peer_gate);
    if peer_enabled && !is_lead && !crate::driver_worktree::is_driver_worktree(session_cwd) {
        let live_gate = peer_gate
            .cloned()
            .unwrap_or_else(|| crate::feature_gates::constant(false));
        registry.register(Arc::new(
            crate::peer_messaging::ListSessionsTool::with_relay(
                thread_id.to_string(),
                Arc::clone(workspaces),
                live_sessions.clone(),
                Arc::clone(&live_gate),
                peer_relay.clone(),
            ),
        ));
        registry.register(Arc::new(
            crate::peer_messaging::SendToSessionTool::with_relay(
                peer_inbox,
                thread_id.to_string(),
                session_cwd.to_path_buf(),
                live_gate,
                peer_relay,
            ),
        ));
    }
    // lead_memory 只给组长:普通会话与子 worker 一律看不到(spec §7.5)。判定用
    // 落盘的 `ThreadMeta.role`(唯一权威),不靠标题/名字/cwd 猜——判定函数见
    // `lead_memory::is_lead_thread`(结论已在上面的 `is_lead` 里取过一次,此处复用)。
    //
    // `project_root` 取 `cfg.workdir`(= thread cwd),理由与上面的 store 同根:
    // ① meta 落在 `<cwd>/.yi-agent/threads`,故账本也必须落在 `<cwd>/.yi-agent`
    //    下,两者才是同一个「项目」;
    // ② 本功能其余部分对「组长的项目」的定义就是 cwd —— Task 6 的后台 tick 用
    //    `session.store.project_key()`(= `<cwd>/.yi-agent`)枚举组长,
    //    `project_root_of(project_key)` 即其 parent = cwd;
    // ③ 若留成 git toplevel,`<repo>` 与 `<repo>/sub` 两个不同 project_key(两个
    //    不同组长)会共用同一份 `<repo>/.yi-agent/lead_memory/memory.md`,跨项目
    //    账本串味。
    if lead_enabled && is_lead {
        let project_root = cfg.workdir.clone();
        registry.register(Arc::new(crate::lead_memory::LeadRememberTool::new(
            project_root.clone(),
        )));
        // 只读视野工具（P3-A）：同一份 `project_root`（= thread cwd），与账本
        // 工具同源。插在 `LeadRecallTool` 之前是因为后者 move 了 `project_root`。
        registry.register(Arc::new(crate::lead_index::LeadListThreadsTool::new(
            project_root.clone(),
            Arc::clone(workspaces),
        )));
        registry.register(Arc::new(crate::lead_index::LeadReadThreadTool::new(
            project_root.clone(),
            Arc::clone(workspaces),
        )));
        registry.register(Arc::new(crate::lead_memory::LeadRecallTool::new(
            project_root,
        )));
        // 四个编排工具:组长对**本项目的普通会话**建/关/删/投。它们只把动作投进
        // `lead_action_inbox`,真正改 `threads`/磁盘的是主循环(唯一串行拥有者)。
        // 与只读视野工具同一开关条件:`lead_enabled && is_lead`。
        registry.register(Arc::new(crate::lead::LeadCreateThreadTool::new(
            lead_action_inbox.clone(),
            project_key.clone(),
            thread_id.to_string(),
        )));
        registry.register(Arc::new(crate::lead::LeadCloseThreadTool::new(
            lead_action_inbox.clone(),
            project_key.clone(),
            thread_id.to_string(),
        )));
        registry.register(Arc::new(crate::lead::LeadDeleteThreadTool::new(
            lead_action_inbox.clone(),
            project_key.clone(),
            thread_id.to_string(),
        )));
        registry.register(Arc::new(crate::lead::LeadSendMessageTool::new(
            lead_action_inbox,
            project_key,
            thread_id.to_string(),
        )));
    }
    Ok(RuntimeTooling {
        registry: Arc::new(registry),
        permission,
        process_manager,
        caller,
        // `build_tool_setup_with_controller` 已经把 `mcp_reload` 注册进 registry，
        // 这里把同一份 manager 带出去，换根之后仍指向同一份状态。
        mcp: setup.mcp,
    })
}
/// 把主题工具注册进一个 thread 的工具集。
///
/// 委派可用时走 [`build_runtime_tooling`] 的 registry,不可用时走工厂里用
/// bootstrap `tools` 克隆出来的 registry——两条路径都必须注册,否则非 git
/// 目录下自然语言切主题会静默失效。
pub(crate) fn register_theme_tool(
    registry: &mut yi_agent_core::ToolRegistry,
    theme: crate::theme_tool::ThemeHandle,
) {
    registry.register(Arc::new(crate::theme_tool::SetThemeTool::new(theme)));
}
/// 克隆一份 bootstrap 工具集并补上主题工具。
///
/// 非委派路径(`Agent::new` + bootstrap 克隆)与委派路径共用同一段注册逻辑,
/// 避免两条路径漂移出「一边有 tool、一边没有」的缺口。
pub(crate) fn registry_with_theme_tool(
    tools: &Arc<yi_agent_core::ToolRegistry>,
    theme: crate::theme_tool::ThemeHandle,
) -> yi_agent_core::ToolRegistry {
    let mut registry = (**tools).clone();
    register_theme_tool(&mut registry, theme);
    registry
}
/// 用带主题工具的工具集重建 thread agent。
///
/// 走 [`Agent::rebuild`]：默认继承原 agent 的 session、审批路径
/// （`permission_checker` + `decision_rx`）、live-settings 来源与
/// `provider_turn_gate`，故不会漏搬审批路径（漏搬会让非 git 目录退化成不弹审批）
/// 或运行期设置来源。
///
/// provider 沿用 bootstrap 的同一个实例:再建一个会重读凭据、多一个 client。
pub(crate) fn rebuild_thread_agent_with_theme(
    built: yi_agent_runtime::bootstrap::AgentBootstrap,
    session: Option<yi_agent_core::Session>,
    theme: crate::theme_tool::ThemeHandle,
    ctx: &SessionAssembleContext,
) -> BuiltAgent {
    let yi_agent_runtime::bootstrap::AgentBootstrap {
        agent,
        provider,
        tools,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        process_manager,
        mcp,
        ..
    } = built;
    let mut config = agent.config().clone();
    // 让重建后的 agent 沿用本次会话的 `preserve_thinking`：`build_agent_config`
    // 只认 `RuntimeConfig`（无该字段），故值由装配上下文带到 `AgentConfig` 上
    // （镜像 effort 的做法）。未设定时按默认 `true`。
    config.preserve_thinking = ctx.preserve_thinking.unwrap_or(true);
    let registry = registry_with_theme_tool(&tools, theme);
    let mut rebuilt = agent
        .rebuild()
        .provider(provider.clone())
        .tools(Arc::new(registry))
        .config(config.clone())
        .build();
    apply_session(&mut rebuilt, session);
    BuiltAgent {
        agent: rebuilt,
        provider,
        config,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        process_manager,
        mcp,
    }
}
/// 把主会话持久模式（`persistent_mode`）挂到根会话的 agent 上。
///
/// 每个根会话持有一份**独立的** controller（初始 `enabled = false`），挂在
/// `AgentConfig.persistent_mode` 上，并把同一个 clone 交给注册进工具集的
/// `SleepTool`，使 RPC 翻转、工具校验与 `sleep` 唤醒看到的是同一状态。
///
/// 只在根会话调用：subagent worker 与 side conversation 不挂、不注册。
pub(crate) fn attach_persistent_mode(
    built: BuiltAgent,
    gate: &crate::feature_gates::FeatureGate,
) -> (BuiltAgent, yi_agent_core::PersistentModeController) {
    let BuiltAgent {
        agent,
        provider,
        mut config,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        process_manager,
        mcp,
    } = built;
    let controller = yi_agent_core::PersistentModeController::new(
        yi_agent_core::PersistentBudgetConfig::from_env(),
    );
    config.persistent_mode = Some(controller.clone());
    config.persistent_mode_gate = Some(Arc::clone(gate));
    let mut registry = (*agent.tools()).clone();
    yi_agent_tools::register_sleep_tool(&mut registry, controller.clone());
    let rebuilt = agent
        .rebuild()
        .provider(provider.clone())
        .tools(Arc::new(registry))
        .config(config.clone())
        .build();
    (
        BuiltAgent {
            agent: rebuilt,
            provider,
            config,
            decision_tx,
            decision_rx,
            catalog,
            yolo,
            process_manager,
            mcp,
        },
        controller,
    )
}

/// 一次「委派装配失败」后的兜底工具装配所需的全部输入。
///
/// 开启 `defer_tool_setup` 的 agent 在工厂阶段只登记了空注册表(+主题工具)与占位
/// 权限检查器；若随后的 `attach_delegation_async` 因 daemon 起不来或工具装配失败
/// 没能执行 `wrap_for_delegation`，必须用本结构描述的会话事实补跑一次
/// [`build_tool_setup_owned`]，否则空/占位工具集就会泄漏到运行期。
///
/// 字段全部是 owned/可克隆值，调用方在 `tokio::task::spawn_blocking` 中把它整个
/// 移入闭包（装配是阻塞 I/O）。
#[derive(Clone)]
pub(crate) struct FallbackToolingInput {
    /// 进程级默认配置；`workdir` 会被 `cwd` 覆盖，沙箱按 `sandbox_baseline` 覆盖。
    pub(crate) cfg: RuntimeConfig,
    /// 本会话的 cwd（`thread_cfg.workdir`，也是兜底工具集的主根）。
    pub(crate) cwd: String,
    /// 本会话的 thread id（写进 `YI_AGENT_THREAD_ID`）。
    pub(crate) thread_id: String,
    /// 本会话的关联根（主根之外），与委派工具集同一根集。
    pub(crate) extra_roots: Vec<PathBuf>,
    /// 主题工具句柄：兜底注册表也必须带 `set_theme`。
    pub(crate) theme: crate::theme_tool::ThemeHandle,
    /// 本会话恢复/创建时解析出的沙箱基线（不是 `cfg.sandbox`）。
    pub(crate) sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
    /// 进程级运行期设置绑定（`view_image` 长边解析器跟随设置保存）。
    pub(crate) live_settings:
        Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
}

/// 委派装配失败后，为 `defer_tool_setup` 建出的 agent 补回完整内置工具与真实权限
/// 检查器。
///
/// 只在 `attach_delegation_async` 未执行 `wrap_for_delegation` 时调用：它等价于
/// 走一遍「无委派」的工具装配——`build_tool_setup_owned`（内置工具 + 进程工具 +
/// MCP + skills）+ `load_permission_checker_with_roots`（读 `.yi-agent/permissions.toml`
/// 的真实检查器）+ 主题工具——再用 `Agent::rebuild()` 换到现有 agent 上，并同步
/// 更新 [`BuiltAgent`] 的 `process_manager` / `mcp`。
///
/// 注意：
/// - 兜底**不**重新注入调用方的 `extra_session_env`（驱动侧注入的卡片句柄）：
///   冷装配带了 env 时 `driver_resume` 的硬失败守卫必须先于本函数触发，把「拿不到
///   注入 env」的结论留给调用方；本函数只恢复内置工具面与 `YI_AGENT_THREAD_ID`。
/// - 主根取 `cwd`（无 daemon 时拿不到 git toplevel）；关联根照常加入根集。
/// - 权限检查器用 `.permission(checker, rx)` 显式重装（不依赖 `.permission_checker`
///   的 decision_rx 守卫），确保占位检查器一定被替换。
#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_fallback_tools_attached(
    built: BuiltAgent,
    input: &FallbackToolingInput,
) -> Result<BuiltAgent, String> {
    let mut thread_cfg = input.cfg.clone();
    thread_cfg.workdir = PathBuf::from(&input.cwd);
    // Overwrite the per-call copy only: `input.cfg` may be shared by every
    // conversation, so this conversation's baseline must not leak into it.
    if let Some(baseline) = input.sandbox_baseline {
        thread_cfg.sandbox = baseline.mode;
        thread_cfg.sandbox_promotable = baseline.promotable;
    }
    // 根集 = cwd + 关联根，与 `build_runtime_tooling` 同一口径（两者主根都取会话 cwd）。
    let mut roots = vec![thread_cfg.workdir.clone()];
    roots.extend(input.extra_roots.iter().cloned());
    let BuiltAgent {
        agent,
        provider,
        config,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        ..
    } = built;
    let controller = yi_agent_tools::SandboxController::new(
        yolo.clone(),
        thread_cfg.sandbox,
        thread_cfg.sandbox_promotable,
    )
    .with_windows_allow_unsandboxed(
        yi_agent_runtime::config::windows_default_allow_unsandboxed()
            && !thread_cfg.windows_strict_sandbox,
    );
    let image_max_dim =
        yi_agent_runtime::bootstrap::image_dim_resolver(&thread_cfg, input.live_settings.as_ref());
    // `YI_AGENT_THREAD_ID` 与 `build_runtime_tooling` 一致：shell 子进程据此知道
    // 自己属于哪个会话；调用方注入的 `extra_session_env` 刻意不带（见函数文档）。
    let session_env = vec![("YI_AGENT_THREAD_ID".to_string(), input.thread_id.clone())];
    let setup = yi_agent_runtime::bootstrap::build_tool_setup_owned(
        &thread_cfg,
        false,
        &roots,
        controller,
        session_env,
        Some(image_max_dim),
    )
    .map_err(|error| error.to_string())?;
    let permission =
        yi_agent_runtime::bootstrap::load_permission_checker_with_roots(&roots, yolo.clone())
            .map_err(|error| error.to_string())?;
    let mut registry = (*setup.tools).clone();
    register_theme_tool(&mut registry, input.theme.clone());
    let mut rebuild = agent.rebuild().tools(Arc::new(registry));
    // 显式 `permission(checker, rx)` 而不是 `permission_checker(...)`：后者在
    // decision_rx 为 None 时会静默保留占位检查器，这里要求「必须换成真实检查器」。
    rebuild = match decision_rx.clone() {
        Some(rx) => rebuild.permission(permission, rx),
        None => rebuild.permission_checker(permission),
    };
    let rebuilt = rebuild.build();
    Ok(BuiltAgent {
        agent: rebuilt,
        provider,
        config,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        // 注册表换了，manager 必须跟着换：否则面板查的是被丢弃的那一份。
        process_manager: setup.process_manager,
        // MCP 管理器跟着 registry 走，与 `wrap_for_delegation` 同一理由。
        mcp: setup.mcp,
    })
}

/// 把一个 thread 的工具集与权限根换成 attached runtime 的,其余部件沿用。
pub(crate) fn wrap_for_delegation(built: BuiltAgent, tooling: RuntimeTooling) -> BuiltAgent {
    let BuiltAgent {
        agent,
        provider,
        config,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        // 委派用的是新工具集自带的 manager，旧的 `mcp` / `process_manager` 随之丢弃。
        ..
    } = built;
    // Reuse the live session `Arc` so the delegation tools' `CallerContext`,
    // bound just below, survives the rebuild and keeps reading the thread's
    // current transcript rather than a snapshot taken here.
    let session_handle = agent.session_handle();
    // The runtime's checker only pairs with an inherited decision channel; when
    // the agent carries none the rebuild keeps the legacy "no approval pair".
    let rebuilt = agent
        .rebuild()
        .tools(tooling.registry.clone())
        .permission_checker(tooling.permission.clone())
        .build();
    // Bind the caller to the rebuilt agent's *live* session handle. `tooling`'s
    // `caller` and the registry's tool instances share one inner slot, so this
    // bind is what makes `fork: true` read this conversation.
    tooling.caller.bind(session_handle);
    BuiltAgent {
        agent: rebuilt,
        provider,
        config,
        decision_tx,
        decision_rx,
        catalog,
        yolo,
        // 注册表换了,manager 必须跟着换:否则面板查的是被丢弃的那一份。
        process_manager: tooling.process_manager,
        // MCP 管理器跟着 registry 走:换根目录后 `mcp_reload` 要改的是**新根**
        // 下的 `.yi-agent/mcp.json`。
        mcp: tooling.mcp,
    }
}
/// 单次会话装配的显式上下文：替代原先 6 个会话 `thread_local!` 槽位。
///
/// 会话工厂、按主题重建与委派工具装配各自直接读取本结构体的字段；装配方在调用
/// 处构造一次并显式传参，不再依赖线程局部状态。会话装配是同步调用，同一上下文
/// 只在本次调用内有效，故不会跨任务串会话。
#[derive(Default, Clone)]
pub(crate) struct SessionAssembleContext {
    /// 会话选中的清单显示名（`model_ref`），供工厂解析 provider/api_url/api_key/model。
    pub model_ref: Option<String>,
    /// 会话的 reasoning effort 覆盖；`None` = 跟随清单条目默认。
    pub reasoning_effort: Option<String>,
    /// 会话的跨轮 CoT 保留开关；`None` 按默认 `true` 解释。
    pub preserve_thinking: Option<bool>,
    /// 本会话的关联根（主根之外）。逐调用传入：同时决定 FS 根集与 shell 沙箱的
    /// 额外可写根，且不得跨会话共享。
    pub extra_roots: Vec<PathBuf>,
    /// 本次装配是否属于组长会话（决定是否注入角色提示词）。
    pub is_lead: bool,
    /// 本次装配所属会话的运行期设置绑定（`view_image` 长边解析器跟随设置保存）。
    pub live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    /// 是否跳过初始工具集装配（只应在本会话即将经 `attach_delegation_async`
    /// 换上真实工具集时置 `true`；`production_factory_with_binding` 仅在同时持有
    /// 运行期设置绑定时才走延迟路径）。默认 `false` = 历史行为。
    pub(crate) defer_tool_setup: bool,
}

impl SessionAssembleContext {
    /// 设置本次会话的清单显示名覆盖。
    pub(crate) fn with_model_ref(mut self, model_ref: Option<String>) -> Self {
        self.model_ref = model_ref;
        self
    }

    /// 设置本次会话的 effort 覆盖；`None` = 跟随条目默认。
    pub(crate) fn with_reasoning_effort(mut self, reasoning_effort: Option<String>) -> Self {
        self.reasoning_effort = reasoning_effort;
        self
    }

    /// 设置本次会话的 `preserve_thinking`；`None` 按默认 `true` 解释。
    pub(crate) fn with_preserve_thinking(mut self, preserve_thinking: Option<bool>) -> Self {
        self.preserve_thinking = preserve_thinking;
        self
    }

    /// 设置本次会话的关联根。
    pub(crate) fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
        self.extra_roots = extra_roots;
        self
    }

    /// 声明本次装配是否属于组长会话。
    pub(crate) fn with_is_lead(mut self, is_lead: bool) -> Self {
        self.is_lead = is_lead;
        self
    }

    /// 设置本次会话的运行期设置绑定。
    pub(crate) fn with_live_settings(
        mut self,
        live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    ) -> Self {
        self.live_settings = live_settings;
        self
    }

    /// 声明本次装配是否跳过初始工具集（由后续委派装配换上真实工具集）。
    pub(crate) fn with_defer_tool_setup(mut self, defer_tool_setup: bool) -> Self {
        self.defer_tool_setup = defer_tool_setup;
        self
    }
}
