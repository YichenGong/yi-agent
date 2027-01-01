//! 起轮入口：建立 thread 的运行时、装配 agent、然后委托给 `start_turn_core`。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 6）。单独成片是因为 `turn/mod.rs`
//! 加上它后超过 700 行。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::protocol::SubagentTotals;
use crate::server::{
    BuiltAgent, DriverChannels, DriverRuntime, DriverServices, ProcessWatch, ProjectRuntimes,
    SessionDriverCtx, ThreadRoots, TurnEvent, attach_delegation_async, ensure_children_watch,
    run_thread_driver, watch_processes,
};
use crate::session::{InterjectionRequest, SessionCommand, ThreadSession, TurnPrompt};
use crate::workspace_index::WorkspaceIndex;
use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

/// 起一个 thread 的内核:attach_delegation → 建 driver 通道 → 登记进 `threads`
/// → spawn 进程守望者与 driver task。
///
/// `built` 由调用方先经 `build_agent` 造好(工厂在 `serve`/驱动器里同步调用,不在
/// 本内核内),这样内核不必把 `&F` 跨 await 持有——否则会强加 `F: Sync` 并波及
/// `serve` 的 Send 边界。只负责「得到一个已登记、driver 已 spawn 的 thread_id」
/// 这件事;RPC 层的事(`resolve_thread_cwd` 的错误响应、`thread/started` 通知与
/// 最终响应)留在调用方,以便驱动器复用同一内核而不发 RPC 帧。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn start_thread_core(
    threads: &mut HashMap<String, ThreadSession>,
    pending_activation: &mut HashMap<String, Option<Arc<ThreadRoot>>>,
    process_watches: &mut HashMap<String, ProcessWatch>,
    // 子 agent 列表守望者。与进程守望者同址：新会话登记进 `threads` 后立刻
    // 建一次，否则一个新会话的子 agent 在右栏永远不出现（客户端从不主动拉，
    // 只等 `agent/children/updated`）。
    children_watches: &mut HashMap<String, crate::server::ChildrenWatch>,
    runtimes: &ProjectRuntimes,
    thread_roots: &ThreadRoots,
    models_path: &Path,
    cfg: &RuntimeConfig,
    cwd: &str,
    mode: crate::thread_store::ThreadMode,
    thread_id: String,
    // 本会话的关联根（主根之外的附属根），由调用方随显式装配上下文传入：既写进
    // meta（快照），也交给 `attach_delegation` 供委派路径构造多根工具集。
    // **不在此处读线程局部槽位**（已删除），否则调用点一旦漏传就会静默拿到空集。
    extra_roots: Vec<PathBuf>,
    built: BuiltAgent,
    hub: &Arc<crate::broadcast::Broadcaster>,
    client: &crate::broadcast::ClientId,
    turn_tx: &mpsc::Sender<TurnEvent>,
    pending: &crate::server::PendingApprovals,
    permission_timeout: Duration,
    approval_policy: crate::server::ApprovalDisconnectPolicy,
    perm_seq: &Arc<AtomicU64>,
    theme: &crate::theme_tool::ThemeHandle,
    workspaces: &Arc<WorkspaceIndex>,
    // 该会话的生效模型串与覆盖名(由调用方按清单解析后传入),落进 ThreadMeta
    // 并写进 ThreadSession,与 `thread/start`/`thread/resume` 同一来源。
    model: String,
    model_ref: Option<String>,
    // 本会话的推理档位覆盖（已过白名单与能力过滤）。`thread/start` 消费它，
    // 并原样落进 meta；`None` 表示跟随模型默认。resume/委派路径传 `None`
    // 或自身的恢复值。
    reasoning_effort_override: Option<String>,
    // 被驱动会话的所属项目根与驱动方给的不透明句柄(通用名;旧名见
    // `ThreadMeta` 的 `serde(alias)`)。两者都只为 worktree 判定与侧栏归组落盘。
    driver_project: Option<&str>,
    driver_ref: Option<&str>,
    // 进程的组长信箱:转交 `attach_delegation`,使本会话的 `ask_lead` 能投递。
    lead_inbox: &crate::lead::LeadInbox,
    // 组长动作信箱:转交 `attach_delegation`,使组长会话拿到四个编排工具。
    lead_action_inbox: &crate::lead::LeadActionInbox,
    // 组长开关的判定函数。由调用方从实例状态取好后传入（见 `lead_gate` 的模块
    // 文档：不在这里读全局量，那在并行测试里会互相污染）。装配这一刻现调一次，
    // 于是新会话与 `thread/resume` 立即按当前值生效（spec §4.5）。
    lead_gate: Option<&crate::feature_gates::FeatureGate>,
    // 调用方额外注入给本会话 shell 的环境变量。被驱动的会话用它带插件给的卡片
    // 句柄；RPC 起的会话传空集（与改动前逐字一致）。
    extra_session_env: Vec<(String, String)>,
    // 进程级运行期设置绑定。只影响本进程自起的项目 daemon 的 worker 工厂；
    // `None` 与历史行为逐字一致。
    live_settings: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    // 宿主级「本进程正在驱动的父会话」表。`None` = 该宿主没有旁问能力(测试里
    // 的裸装配、开关关闭的宿主)；那时既不发布也不登记，与旁问不存在时逐字一致。
    live_side_parents: Option<&Arc<crate::side_conversation::LiveSideParents>>,
    // 宿主级活会话表。`None` = 该宿主不支持探测热生效（裸装配的测试）；那时
    // 不登记，探测只广播不投递，与热生效上线前逐字一致。
    live_sessions: Option<&Arc<crate::live_sessions::LiveSessions>>,
    // 桌面端中继：转交 `attach_delegation`，使新会话的互聊工具能发反向请求
    // （spec §4.2）。`None` = 该宿主没有中继，行为与改动前逐字一致。
    peer_relay: Option<&Arc<crate::peer_messaging::PeerRelayClient>>,
    // 普通会话跨项目互聊的信箱与开关：转交 `attach_delegation`，使新会话的
    // 工具集与主循环共享同一个信箱、且开关按当前值现读。
    peer_inbox: &crate::peer_messaging::PeerInbox,
    peer_gate: &crate::feature_gates::FeatureGate,
    // 主会话持久模式总开关：交给 attach_persistent_mode，使新会话拿到独立的
    // 关闭态 controller，并在关闭总开关时自动退场。
    persistent_gate: &crate::feature_gates::FeatureGate,
    // 实时运行态账本：交给 driver，turn 生命周期钩子据此记 Running / 移除。
    // `None` = 该宿主不接账本。
    active_ledger: Option<Arc<crate::active_session_ledger::ActiveSessionLedger>>,
) -> anyhow::Result<Option<String>> {
    let thread_store = Arc::new(crate::thread_store::ThreadStore::new(Path::new(cwd)));

    // The baseline is computed once and used twice: recorded in the meta below,
    // and applied to the tool surface via `attach_delegation`. Two separate
    // derivations could disagree if configuration changed between them.
    let sandbox_baseline =
        crate::session_sandbox::SandboxBaseline::from_parts(cfg.sandbox, cfg.sandbox_promotable);

    // 委派是可选能力:项目 runtime 起不来就保留原 agent,只记 trace。
    // 接线刻意放在这里(而非 `threads` 守卫之内),避免与其可变借用冲突。
    let runtime_dir = yi_agent_subagent::attach::project_runtime_directory(Path::new(cwd));
    // `attach_delegation_async` 按值消费 `extra_session_env`；先留存一份给 driver 写账本。
    let driver_extra_session_env = extra_session_env.clone();
    // 生产工厂只有在持有进程级运行期设置绑定时才走延迟工具装配（与
    // `production_factory_with_binding` 的判据一致）；此时若委派降级，
    // `attach_delegation_async` 会在返回前补回完整工具集。
    let defer_tool_setup = live_settings.is_some();
    let activation = attach_delegation_async(
        runtimes,
        thread_roots,
        &runtime_dir,
        models_path,
        cfg,
        cwd,
        &thread_id,
        theme,
        // 调用方捕获的同一根集：落进 meta 的与交给委派路径的必须是同一个值，
        // 否则「meta 说有一根、实际工具集里没有」这类不一致无从察觉。
        extra_roots.clone(),
        lead_inbox,
        lead_action_inbox,
        lead_gate,
        extra_session_env,
        workspaces,
        live_settings,
        Some(sandbox_baseline),
        peer_inbox,
        peer_gate,
        live_sessions,
        peer_relay,
        defer_tool_setup,
        built,
    )
    .await
    .map_err(|error| anyhow::anyhow!(error))?;
    // A degraded attach is no longer fatal: the conversation opens, and the
    // caller announces the missing capability. Only the cold driver path can
    // still refuse (when it was promised an injected environment).
    let delegation_error = activation.tooling_error;
    // 根会话专属：挂 persistent_mode controller + SleepTool；subagent 与 side 不挂。
    let (built, persistent_mode) =
        crate::server::attach_persistent_mode(activation.built, persistent_gate);
    let driver_persistent_mode = persistent_mode.clone();
    let BuiltAgent {
        agent,
        provider,
        config,
        decision_tx,
        catalog,
        yolo,
        process_manager,
        mcp,
        ..
    } = built;
    pending_activation.insert(thread_id.clone(), activation.runtime);
    // MCP 配置固定在 thread cwd 下(不是 daemon 回传的 toplevel):与
    // `build_runtime_tooling` 里 `ThreadStore::new(&cfg.workdir)` 同一口径。
    let mcp_workdir = std::path::PathBuf::from(cwd);

    let (prompt_tx, prompt_rx) = mpsc::channel::<TurnPrompt>(8);
    let (interrupt_tx, interrupt_rx) = mpsc::channel::<String>(8);
    let (interject_tx, interject_rx) = mpsc::channel::<InterjectionRequest>(16);
    let (session_tx, session_rx) = mpsc::channel::<SessionCommand>(8);

    let now = crate::thread_store::now_millis();
    let meta = crate::thread_store::ThreadMeta {
        thread_id: thread_id.clone(),
        cwd: cwd.to_string(),
        model: model.clone(),
        created_at: now,
        updated_at: now,
        title: None,
        permission_mode: mode,
        pin_seq: None,
        driver_project: driver_project.map(str::to_string),
        driver_ref: driver_ref.map(str::to_string),
        model_ref: model_ref.clone(),
        reasoning_effort: reasoning_effort_override,
        tag: None,
        avatar: None,
        // 新会话默认开启跨轮保留(与 `ThreadMeta` 的缺省语义一致)。
        preserve_thinking: true,
        // 从索引快照下来的关联根：运行期不变（后续改索引不追改本会话）。
        extra_roots: extra_roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
        role: None,
        // The sandbox this conversation is being created under, recorded now
        // because the very same values also configure the tool surface and the
        // delegation child budget a few lines below. Persisting them here keeps
        // "what this conversation may do" and "what the meta says it may do"
        // from drifting apart, and gives a later resume an authority that does
        // not depend on whatever the settings happen to say that day.
        sandbox_baseline: Some(sandbox_baseline),
        content_epoch: 0,
        last_item_id: None,
        // 新会话：从未被读过、也从未完成过回合 ⇒ 0/0，不亮蓝点。
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
    };
    // 组长 meta 可能已由 `ensure_lead_meta` 落盘:此时**不得覆盖**,否则会把它
    // 的 `role: "lead"` 抹掉(本函数的 meta 不带 role),懒创建出来的组长就
    // 成了一个普通会话。先探测再建:纯一次 `stat`(不打开 SQLite、不读 JSON),
    // 故不会为新 uuid 开出空的 `threads.db`;`thread/start` 每次都用新铸的
    // uuid,故该路径行为不变(仍然是建)。
    let already_persisted = thread_store.meta_exists(&thread_id);
    let persisted_ok = if already_persisted {
        true
    } else {
        match thread_store.create(&meta) {
            Ok(()) => true,
            // 持久化是尽力而为:写失败不阻断 thread 创建。
            Err(e) => {
                eprintln!("[app-server] failed to create thread meta for {thread_id}: {e}");
                false
            }
        }
    };
    // 记录到全局「最近目录」索引,供 thread/listAll 与侧栏复用。
    // 索引键统一为 canonical,与 workspace/remove 的规范化对齐;
    // thread 的 cwd / meta 仍保持 `resolve_thread_cwd` 的原样。
    let index_path = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    if let Err(e) = workspaces.add(&index_path) {
        eprintln!(
            "[app-server] failed to record workspace {}: {e}",
            index_path.display()
        );
    }
    if persisted_ok {
        // 反向索引:sid -> canonical 工作区目录,后续冷定位 O(1) 命中。
        // 键与 `workspaces.add` 同一个 `index_path`,这样慢路径扫到的目录与
        // 索引里的目录一致(都是 canonical),不会因 /var 与 /private/var 之类的
        // 符号链接差出两份。
        crate::server::thread_index::register_thread_dir(&thread_id, &index_path);
    }

    // 先建句柄:同一 `Arc` 既存进 session 供 `thread/list` 读,
    // 也交给 driver 供其推送 `thread/status/updated`。
    let store_status = ThreadSession::new_status();
    // driver 与 children watch 之间唯一的通道：watch 侧只送最新汇总，
    // driver 侧据此生成完整的 TokenUsage（它才拿得到 total_*）。
    let (subagent_tx, subagent_rx) = tokio::sync::watch::channel(SubagentTotals::default());
    // 新会话同样要成为 writer，同样要取锁。`thread/start` 刚生成的 id 理论上
    // 不会与别人撞，但锁的意义是「同一路径只有一个 writer」，不是「防撞 id」：
    // 落盘后用同一 id 另开一个进程 resume 时，这把锁就是唯一屏障。
    // 只有 `Busy` 才拒绝；`Io`（锁文件建不出来）退化为无锁，与加锁前行为一致。
    let writer_lock =
        match crate::thread_store::acquire_thread_lock(thread_store.root(), &thread_id) {
            Ok(lock) => Some(lock),
            Err(crate::thread_store::ThreadLockError::Busy(busy)) => {
                return Err(anyhow::anyhow!(busy.to_string()));
            }
            Err(e @ crate::thread_store::ThreadLockError::Io(_)) => {
                tracing::warn!(%e, thread_id = %thread_id, "会话写锁不可用，退化为无锁");
                None
            }
        };
    // 发布本会话作为父会话的旁问来源。放在 `insert` 之前：`threads` 一出现，
    // `thread/start` 的响应就返回了，用户可能立刻敲 `/side`——此刻表里必须已有
    // 真实来源，否则会退化成冷读磁盘，读到一个还没落盘的旧会话。
    //
    // 失败(父还没有可继承的历史)不是错误：会话本身照建，来源留空，下一次
    // 刷新(首轮落盘后)再装上。`LiveParentSource::drop` 负责在 driver 退出时
    // 摘除，所以这里不需要任何清理路径。
    let side_source = live_side_parents.and_then(|parents| {
        crate::side_conversation::LiveParentSource::install(
            Arc::clone(parents),
            thread_id.clone(),
            &agent,
            cwd,
        )
    });

    // 登记到活会话表，供后台探测把新探测出的图片上限投递进来。放在
    // `insert` 之前与 `side_source` 同理：表一出现，`thread/start` 的响应就
    // 返回了，此刻探测就可能命中本会话。`LiveSessionRegistration::drop` 负责
    // 在会话退出时摘除，故这里不需要任何清理路径。
    let live_session = live_sessions.map(|sessions| {
        crate::live_sessions::LiveSessionRegistration::install_with_status(
            Arc::clone(sessions),
            thread_id.clone(),
            model_ref.clone(),
            session_tx.clone(),
            Some(Arc::clone(&store_status)),
        )
    });

    // `/context` 的共享快照：必须在 `agent` 被移交给 driver 之前建好（要读
    // `session_handle` / `config` / `tools`）。同一份 `Arc` 既存进 `ThreadSession`
    // 供 RPC 读，又交给 driver 在命令成功后同步元数据。
    // 按本会话的 `model_ref` 解析生效配置，避免非默认模型会话首帧错用默认窗口。
    let effective_for_context = {
        let catalog = yi_agent_runtime::models::load_catalog_from(models_path);
        yi_agent_runtime::models::resolve_effective(cfg, &catalog, model_ref.as_deref())
    };
    let context_inspector = Arc::new(yi_agent_core::ContextInspector::new(
        agent.session_handle(),
        super::command::build_context_metadata(&effective_for_context, &agent),
    ));

    // dev server URL 缓存：watcher 增量写入、`process/list` 读取，两处必须共享
    // 同一份 `Arc`，否则后端缓存与 RPC 响应各说各话。
    let detected_urls = crate::session::DetectedUrls::default();

    let in_flight_interjections = Arc::new(std::sync::atomic::AtomicUsize::new(0));

    let replaced_session = threads.insert(
        thread_id.clone(),
        ThreadSession {
            thread_id: thread_id.clone(),
            cwd: cwd.to_string(),
            model: model.clone(),
            active_turn_id: None,
            yolo,
            persistent_mode,
            detected_urls: Arc::clone(&detected_urls),
            process_manager: Arc::clone(&process_manager),
            mcp: mcp.clone(),
            prompt_tx,
            interrupt_tx,
            interject_tx,
            in_flight_interjections: Arc::clone(&in_flight_interjections),
            session_tx,
            store: Arc::clone(&thread_store),
            status: Arc::clone(&store_status),
            subagent_tx,
            writer_lock,
            side_source: side_source.clone(),
            live_session,
            context_inspector: Arc::clone(&context_inspector),
        },
    );

    // 先停旧守望者、再订阅本次生效的 manager。`thread/start` 通常没有
    // 旧守望者(remove 得到 None,no-op),但 `thread/resume` 恢复一个
    // 仍在内存的活 thread 时会换掉生效的 manager:旧守望者若被
    // `contains_key` 守卫留下,就仍订阅那份已被丢弃的 manager,与
    // `process/list` 用的新 manager 脱节,`process/updated` 静默失联。
    if let Some(previous) = process_watches.remove(&thread_id) {
        previous.stop().await;
    }
    // 覆盖了旧活会话时：旧 manager 若不再被任何活会话共享，显式关闭。
    if let Some(previous_session) = replaced_session {
        previous_session.request_cancel_active_turn();
        crate::session::close_removed_session(&previous_session, threads).await;
    }
    let rx = process_manager.subscribe();
    let handle = tokio::spawn(watch_processes(
        Arc::clone(hub),
        thread_id.clone(),
        Arc::clone(&process_manager),
        rx,
        Arc::clone(&detected_urls),
    ));
    process_watches.insert(thread_id.clone(), ProcessWatch { task: handle });

    // 子 agent 列表守望者：与上面同一理由（登记之后立刻建）。此刻 `threads`
    // 已有本会话，`socket_for_thread` 才解析得出项目 runtime。
    //
    // 起始快照给空：本路径没有同步回答过列表问题，首轮轮询得到的真表应当推出去；
    // 也不在起会话的热路径上多插一次阻塞 IPC。
    ensure_children_watch(
        hub,
        runtimes,
        threads,
        &thread_id,
        Vec::new(),
        children_watches,
    );

    // 每个 thread 一个 driver task:独占 agent 与两个 receiver,
    // 串行驱动 turn。
    let driver_hub = Arc::clone(hub);
    let driver_client = client.clone();
    let driver_turn_tx = turn_tx.clone();
    let driver_thread_id = thread_id.clone();
    tokio::spawn(run_thread_driver(SessionDriverCtx {
        thread_id: driver_thread_id,
        channels: DriverChannels {
            prompt_rx,
            interrupt_rx,
            interject_rx,
            in_flight_interjections: Arc::clone(&in_flight_interjections),
            session_rx,
            turn_tx: driver_turn_tx,
            decision_tx,
            subagent_rx,
        },
        services: DriverServices {
            hub: driver_hub,
            client: driver_client,
            pending: Arc::clone(pending),
            permission_timeout,
            approval_policy,
            perm_seq: Arc::clone(perm_seq),
            catalog,
            store: Arc::clone(&thread_store),
            status: Arc::clone(&store_status),
            mcp,
            mcp_workdir,
            side_source,
            // A degraded attach opens the conversation anyway; this is how a later turn
            // retries it once the cause (a startup lease race, a daemon still coming up)
            // is gone, instead of staying rootless until the process restarts.
            reattacher: Some(crate::server::thread_index::DelegationReattacher::new(
                runtimes,
                thread_roots,
                models_path,
                cfg,
                cwd,
                &thread_id,
                &extra_roots,
                live_settings,
                Some(sandbox_baseline),
            )),
            context_inspector,
            active_ledger,
            extra_session_env: driver_extra_session_env,
            persistent_mode: driver_persistent_mode,
            title_model_source: Some(crate::server::turn::TitleModelSource::new(
                models_path,
                cfg.clone(),
            )),
        },
        runtime: DriverRuntime {
            agent,
            provider,
            config,
        },
    }));

    Ok(delegation_error)
}
