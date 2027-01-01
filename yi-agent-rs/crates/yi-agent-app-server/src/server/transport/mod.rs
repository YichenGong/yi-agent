//! 传输层：stdio / relay / scoped 的 serve 入口与后台 pump。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 8）。`serve()` 仍在本文件。

pub(crate) mod notifications;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, mpsc, oneshot};

use crate::pairing::PairingState;
use crate::protocol::{
    ClientResponse, Notification, PROTOCOL_VERSION, RequestEnvelope, RequestId, RpcError, Scope,
};
use crate::session::ThreadSession;
use crate::session_driver::DriverState;
use serde_json::json;
// `power_clock.now()` 是 `Clock` trait 的方法，trait 必须在作用域里。
use crate::workspace_index::WorkspaceIndex;
use yi_agent_power::clock::Clock as _;
use yi_agent_runtime::config::RuntimeConfig;
use yi_agent_subagent::thread_root::ThreadRoot;

// `serve()` 的签名与函数体用到的其余名字仍由 `server.rs` 提供。
use crate::server::driver::tick::{
    DriverPollOutcome, apply_driver_poll_results, finish_driver_tick, poll_driver_projects,
    prepare_driver_poll, try_begin_driver_tick,
};
use crate::server::{
    ApprovalDisconnectPolicy, BuiltAgent, ChildrenWatch, ClientInitialized, ClientScopes,
    DRIVER_TICK, EVICT_IDLE_AFTER, LeadActionCtx, POWER_TICK, PeerActionCtx, PendingApprovals,
    ProcessWatch, RuntimeAttachments, ServeLauncher, SyncAction, TraceWatch, TurnEvent,
    attached_runtimes, decision_label, err_response, evict_idle_runtimes, ok_response,
    parse_resume_hints, plan_sync_lazy, resolve_lead_target, route_client_response, store_lookup,
    write_notification, write_response,
};
use crate::thread_store::ThreadMeta;
pub(crate) mod scoped;
pub(crate) mod stdio;

#[allow(unused_imports)]
pub(crate) use notifications::{pump_settings_notifications, pump_theme_notifications};
// `run` 与 `serve_stdio_with_relay` 由 `lib.rs` 以 `pub use` 再导出给 CLI，故这里
// 必须同样是 `pub`；其余仅在 crate 内使用。
pub(crate) use scoped::{parse_relay_url, serve_scoped, serve_scoped_core, serve_stdio};
pub use scoped::{run, serve_stdio_with_relay};
#[allow(unused_imports)]
pub(crate) use stdio::{pump_stdout, read_lines};
/// 往 `initialize` 响应里补一条 `lanUrls`（同局域网直连地址）。
///
/// 只有**非本机**客户端才可能拿到：本机 stdio 走的是同一进程，多一份
/// `ws://<lan-ip>` 只会让桌面去绕一圈回环。`lan_ws_port` 为 `None`（监听在回环上
/// 或不起前端）或当前探测不到私网地址时同样不写——老客户端看不到这个键，行为
/// 与改造前逐字节一致。
///
/// `discover` 是入参而非直接调用，使「何时写、写什么」可被单测钉死，而不依赖
/// 跑测试那台机器此刻的网卡状态。
pub(crate) fn attach_lan_urls(
    response: &mut serde_json::Value,
    is_local: bool,
    lan_ws_port: Option<u16>,
    discover: impl FnOnce(u16) -> Vec<String>,
) {
    if is_local {
        return;
    }
    if let Some(port) = lan_ws_port {
        let urls = discover(port);
        if !urls.is_empty() {
            response["lanUrls"] = json!(urls);
        }
    }
}

/// 等待进程终止信号：Unix 上监听 `SIGINT`（Ctrl+C）与 `SIGTERM`（`kill`/supervisor），
/// Windows 上监听 `Ctrl+C`。收到一次即完成。
///
/// 注意 `tokio::signal` 注册的全局 handler 在进程存活期间不会卸载：首个信号之后
/// 这些信号的默认处置不会恢复，第二个 Ctrl+C 也不会立即强杀。退出收尾本身受
/// `TEARDOWN_TIMEOUT` 约束（等待在途 turn + 关闭 manager 共用 5 秒），因此不会
/// 被卡死的子进程无限拖住。
///
/// 放在 `serve()` 主循环的 `select!` 里：收到信号时 break 出循环、走完整的
/// 退出收尾（power guard / 设置租约 / `teardown_threads` / 旁支 / root detach），
/// 而不是被默认处置直接终止进程、把子进程留在背后。
pub(crate) async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut interrupt), Ok(mut terminate)) = (
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
        ) else {
            return std::future::pending().await;
        };
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(windows)]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::future::pending::<()>().await;
    }
}

/// 主循环的传输无关核心:agent 工厂由调用方注入(测试用 mock provider)。
///
/// **取消安全**:入站读取由传输层任务负责(`read_lines` / WS 读循环),主循环只在
/// 一个 channel 上 `recv`。
///
/// `client_scopes` 是**每连接一次**的 scope 登记(传输层注册客户端时确定):
/// stdio 的 `local` 是 `Admin`,WS 连接是它 token 的 scope。scope 不进 channel
/// 载荷——它不随单条消息变化,而客户端 id 已经是载荷的一部分,用一张表按 id
/// 查即可。
///
/// 这张表是**共享可增长**的注册表(`Arc<Mutex<..>>`)而非启动快照:ws 的
/// `ClientId` 在 upgrade 闭包里才铸造、且随连接动态来去,启动时的一份 `HashMap`
/// 根本无法按 id 命中它们。stdio 路径只装一个 `local` 条目,与快照等价。
///
/// `pairing` 与 `workspaces` 一样由调用方注入,因为 `pair/create` 的兑现必须
/// 落在**同一个**设备表上:注入使 `run`(生产)与测试 `Harness` 各自决定表在
/// 哪里,同时 `pair/create`、`device/list`、`device/revoke` 共享同一个 `Arc`。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve<F>(
    mut inbound: mpsc::Receiver<(crate::broadcast::ClientId, anyhow::Result<String>)>,
    hub: Arc<crate::broadcast::Broadcaster>,
    cfg: RuntimeConfig,
    permission_timeout: Duration,
    // 客户端断连 / 审批超时语义（见 `ApprovalDisconnectPolicy`）。`stdio` 与
    // `ws` 传 `AbortOnDisconnectWithTimeout`（既有行为），远端常驻 UDS 传
    // `PersistUntilResolved`。
    approval_policy: ApprovalDisconnectPolicy,
    workspaces: Arc<WorkspaceIndex>,
    pairing: Arc<PairingState>,
    attachments: RuntimeAttachments,
    build_agent: F,
    client_scopes: ClientScopes,
    // 每客户端 `initialize` 状态的共享表(见 [`ClientInitialized`]):放在主循环
    // 之外,传输层断连时才摘得掉键。主循环在此处插入/读取,不自己拥有它。
    client_initialized: ClientInitialized,
    // 合并模式下 stdio 读端关闭的信号(见 `serve_scoped_core` 里 `read_lines` 的
    // oneshot);纯 stdio / 纯 ws 传 `None`,该 `select!` 分支 `pending`。
    mut stdio_eof: Option<std::pin::Pin<Box<tokio::sync::oneshot::Receiver<()>>>>,
    // 本进程 WS 前端当前通告的局域网端口。`Some(port)` = 监听在非环回地址上，
    // 同局域网的手机可以直连 `ws://<lan-ip>:<port>/ws`；`None` = 监听在环回上
    //（纯 stdio / 测试）或根本不起前端，故不下发 `lanUrls`。
    lan_ws_port: Option<u16>,
) -> anyhow::Result<()>
where
    F: Fn(
            Option<yi_agent_core::Session>,
            &Path,
            crate::thread_store::ThreadMode,
            &crate::server::SessionAssembleContext,
        ) -> anyhow::Result<BuiltAgent>
        + Send
        + Sync
        + 'static,
{
    let RuntimeAttachments {
        runtimes,
        thread_roots,
        models_path,
        websearch_path,
        settings_path,
        onboarding_preferences_path,
        resident_dir,
        skills_home,
        theme,
        lead_inbox,
        lead_action_inbox,
        // 活跃父来源表:注入优先(测试可观察),否则本函数自建。
        live_side_parents,
        // 旁支桥接:注入优先(测试),否则本函数自建(生产)。
        side_bridge,
        // 进程级运行期设置绑定:只给本项目自己起的 daemon 的 worker 工厂用
        // (见 `attach_cwd_runtime`)。`None` = 历史静态行为。
        live_settings,
        // 组长与旁问开关。两者都是每请求重读的闭包：用户会在运行中拨它们
        // （spec §4.5 / §3.2），装配快照会让「关掉」在已运行的宿主上失效。
        lead_gate,
        side_gate,
        // 看板开关。同形状、同理由：用户拨完之后不该要求重启 sidecar。
        kanban_gate,
        // ChatGPT 订阅 OAuth 的实验开关与令牌管理器。开关同样是每请求现读的闭包；
        // 管理器就是推理侧用的那一份（同一实例目录 ⇒ 同一把刷新锁）。
        chatgpt_subscription_oauth_gate,
        chatgpt_token_manager,
        // 普通会话跨项目互聊的信箱与开关。开关每请求现读（同 `side_gate`），
        // 信箱的接收端在本函数取出、由 `peer_rx` 分支消费。
        peer_inbox,
        peer_gate,
        persistent_gate,
        // 重启自动续跑实验开关。每请求现读的闭包；运行期账本写盘与
        // `initialize` 能力位都经它。
        auto_resume_gate,
        // 桌面端中继：注入优先（测试要在主循环外断言 `peer-req-*` 的路由），
        // 否则下面按本循环的 `hub` 自建一份。
        peer_relay,
        // 测试注入的看板唤醒钩子：`Some` 时后台拉起不 spawn 真实 daemon。
        kanban_wake_override,
    } = attachments;
    // 活跃父来源表:一个进程一份。driver 在会话 attach / 每轮刷新后把发布器放进
    // 这里,resolver 优先读它;只有父不在本进程驱动时才冷读磁盘。
    let live_parents = live_side_parents
        .unwrap_or_else(|| std::sync::Arc::new(crate::side_conversation::LiveSideParents::new()));
    // 活会话登记表:一个进程一份。探测在独立 task 里跑,拿不到主循环私有的
    // `threads`(那是 `&mut HashMap`,借不进 `'static` task),故由会话在建立时
    // 往这里登记一个只读句柄。空表是正常状态(还没开会话),探测会因此找不到
    // 任何目标,不影响其它行为。
    let live_sessions = std::sync::Arc::new(crate::live_sessions::LiveSessions::new());
    // 桌面端在线标识：本进程活着的整段时间持有 `<instance_home>/app-server.lock`
    // 的排他锁。TUI 与 `kanban-host` 只非阻塞探测它，从不读别的信号——
    // 「谁在线」由内核回答，进程崩溃即释放，没有心跳、没有僵尸清理。
    //
    // 拿不到锁**不阻止** serve 启动：第二个 app-server 并用同一实例目录本来就是
    // 异常运行方式，但让它因此拒绝服务会把两件事捆在一起（标识失败 vs 服务失败）。
    // 锁是标识，不是闸门。
    //
    // `resident_dir` 为空是测试里「无磁盘」的哨兵（多处 `RuntimeAttachments` 夹具
    // 传 `PathBuf::new()`）。对它求路径会得到相对路径 `app-server.lock`,并在
    // 进程 cwd(即 crate 目录)里真建出这个文件——`FileLock` 不在 Drop 时 unlink,
    // 于是每跑一次测试就脏一个目录,并发测试还会争同一把锁。空目录即「没有实例
    // 目录可标识」,跳过获取而非退化到 cwd。
    let _app_server_lock = if resident_dir.as_os_str().is_empty() {
        None
    } else {
        match yi_agent_store::flock::try_acquire_exclusive(
            &yi_agent_store::flock::app_server_lock_path(&resident_dir),
        ) {
            Ok(lock) => lock,
            Err(error) => {
                // 与 `ensure_project_driver_lock` 同口径:磁盘/权限问题不能静默,
                // 否则「桌面端在线标识」会无声消失,而没人知道为什么。
                tracing::warn!(
                    resident_dir = %resident_dir.display(),
                    error = %error,
                    "cannot acquire app-server.lock; serving without an online marker"
                );
                None
            }
        }
    };
    // 实时运行态账本：一个进程一份。运行期 turn 状态变化同步落盘，重启后由下方
    // 的 `run_boot_auto_resume` 读取并投递续跑。
    let active_ledger = std::sync::Arc::new(
        crate::active_session_ledger::ActiveSessionLedger::new(&resident_dir),
    );
    // 每个项目一把 `session-driver.lock`，跨拍缓存：同一项目同一时刻至多一个宿主
    // 问 `driver/next`。与 `drivers` 一样只被主循环的 tick 分支读写。
    let mut driver_locks: HashMap<PathBuf, yi_agent_store::flock::FileLock> = HashMap::new();
    // 整机活动表的一行归宿主进程所有（不是每个项目一份）：探测期间随 `driver_locks`
    // 一起搬进阻塞线程，结果回来时放回。`None` = 尚未发布（或没有任何常驻项目）。
    let mut host_activity: Option<yi_agent_store::activity::LocalActivity> = None;
    // 旁支桥接:一个进程一份。注入的那份(测试)已经带好替身 resolver;生产在这里
    // 自建,resolver 走「活父优先,否则按 threadId 定位 store 后严格冷读」。
    let side_bridge = side_bridge.unwrap_or_else(|| {
        let resolver = crate::side_conversation::ParentResolver::new(std::sync::Arc::new(
            crate::side_conversation::WorkspaceResolver::new(
                std::sync::Arc::clone(&workspaces),
                cfg.clone(),
                std::sync::Arc::clone(&live_parents),
            ),
        ));
        // 冷父的 `ThreadStore` 要按 thread 定位;`serve()` 手里没有主循环私有的
        // `threads`,而索引定位已经包含在 `WorkspaceResolver` 里。桥接自己持有的
        // store 只用于诊断/测试(见 `SideAppBridge::store`)。
        let store = std::sync::Arc::new(crate::thread_store::ThreadStore::new(&cfg.workdir));
        crate::side_conversation::SideAppBridge::new(
            std::sync::Arc::clone(&hub),
            std::sync::Arc::clone(&live_parents),
            resolver,
            store,
        )
    });

    // 桌面端中继：一个进程一份，与 `hub` 同源（反向请求靠它广播给桌面端连接）。
    // `initialize` 的 `peerRelay` 字段写进它；`peer-req-*` 的响应在本循环按 id
    // 前缀路由回它；普通会话的互聊工具经它发 `peer/listRemoteSessions` /
    // `peer/forwardMessage`。注入优先（测试在主循环之外断言路由），否则自建。
    let peer_relay = peer_relay.unwrap_or_else(|| {
        std::sync::Arc::new(crate::peer_messaging::PeerRelayClient::new(
            std::sync::Arc::clone(&hub),
        ))
    });

    // 「连接没了 → 它开的旁支也销毁」必须在**每一条**拆连路径上成立,而 ws 的
    // 收尾发生在 `ws.rs` 自己的 task 里,拿不到这里的桥接。故把钩子挂到扇出
    // 中心上:任何 `hub.unregister(&client)` 都会走到它。用 `Weak` 持有桥接,
    // 避免 `hub → 钩子 → 桥接 → hub` 成环。
    {
        let weak_bridge = std::sync::Arc::downgrade(&side_bridge);
        hub.on_unregister(std::sync::Arc::new(
            move |client: crate::broadcast::ClientId| {
                let Some(bridge) = weak_bridge.upgrade() else {
                    return;
                };
                let owner = client;
                // 收尾要等 runner 收敛,不能占着拆连方的线程。
                tokio::spawn(async move {
                    bridge
                        .close_for_owner(
                            owner.as_str(),
                            yi_agent_runtime::side_conversation::CloseReason::ClientDisconnected,
                        )
                        .await;
                });
            },
        ));
    }

    // 在途旁支任务。见 `AppState::side_tasks`:任务自己把结果写回客户端,
    // 主循环只负责在收尾时把它们取消掉。
    let mut side_tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();

    // 进程级探测去重表：整个主循环共用一份，`model/probe` 与 `model/upsert`
    // 的后台探测都从这里 `try_begin`。只活在内存里，重启即清空。
    let probes = crate::rpc::model::ProbeRegistry::default();
    let kanban_wakes =
        crate::kanban_wake::KanbanWakeRegistry::with_wake_override(kanban_wake_override);
    // driver task 会 clone 该 sender 上报 turn 完成事件;主循环持有它,
    // 保证 `turn_rx` 不会提前关闭。
    let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(64);

    // 反向权限请求的等待登记表:key 为 `perm-<seq>`,value 为向 driver
    // 回传决定的 oneshot 端 + 重放所需的会话与原始帧。主循环在读到客户端响应
    // 时据此路由,重连的客户端在 `initialize` / `thread/subscribe` 后据此重放。
    let pending: PendingApprovals = Arc::new(Mutex::new(HashMap::new()));
    // 审批 id 必须跨 thread 全局唯一:每个 thread 的 PermissionChecker 都从
    // request_id=1 开始,若用 request_id 直接做 key 会跨 thread 碰撞。
    let perm_seq = Arc::new(AtomicU64::new(1));

    // 每客户端 `initialized` 与 scope 登记。Tier 0 只有一个客户端时
    // `initialized` 等价于一个 bool;Tier 1 起 stdio 与多台 ws 设备共享本主
    // 循环,「谁 initialize 过了」「谁是什么 scope」都必须按 ClientId 记账,
    // 否则一台设备握手会替另一台解锁、或低权设备的请求被当成高权。
    // scope 由传输层在注册时给定(`client_scopes` 参数);这里补一条兜底,
    // 未登记的客户端按最低权 `Observe` 处理(fail-closed)。
    // `initialized` 由调用方传入(共享表),理由同 `client_scopes`:断连时传输层
    // 要能摘键,主循环持有私有 `HashMap` 就够不着它。
    let initialized = client_initialized;
    let mut threads: HashMap<String, ThreadSession> = HashMap::new();

    // 保活。**唯一持有断言的进程**就是这里（spec「为什么是单一持有者」）。
    //
    // 整条 tick 在独立线程里跑（见 `power_guard` 的模块注释）：一拍含
    // `getifaddrs`、电源来源与可能的 IOKit 调用，放主循环会和 RPC 抢时间片。
    // 只读一次盘：初值来自同一份 `Settings`，不会互相错位。
    let initial_settings = yi_agent_runtime::settings::load_from(&settings_path);
    let initial_enabled = yi_agent_runtime::settings::prevent_idle_sleep_enabled(&initial_settings);
    let (initial_grace_min, _initial_remote_min) =
        yi_agent_runtime::settings::power_windows_minutes(&initial_settings);
    let power_guard =
        crate::power_guard::PowerGuard::spawn(initial_enabled, initial_grace_min * 60);
    // daemon 侧的 busy 另由 `BusySampler` 采（同样是阻塞 IPC，同样不能进主循环）。
    let busy_sampler = crate::power_busy::BusySampler::spawn(Arc::clone(&runtimes));
    // 全局运行中 subagent 数的变化泵：采样线程发现计数变化就经 `watch` 唤醒这里，
    // 由 async 上下文调用 `write_notification` 广播，避免在 `spawn_blocking` 线程里
    // `block_on`。`watch` 自动把高频抖动合并到最新值。
    {
        let mut running_subagents_rx = busy_sampler.subscribe_running_subagents();
        let running_hub = Arc::clone(&hub);
        tokio::spawn(async move {
            while running_subagents_rx.changed().await.is_ok() {
                let count = *running_subagents_rx.borrow_and_update();
                let notification =
                    crate::protocol::Notification::AgentRunningCountUpdated { count };
                if crate::server::write_notification(&running_hub, &notification)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
    }
    // 远端最后一次发来请求的时刻。**只**由非 local 客户端刷新：桌面壳用 stdio
    // 连的，若不排除，「本地桌面每发一条消息」都会把它刷成真，于是 busy 恒真、
    // 电池下永不释放。
    //
    // 时钟与 `power_guard` 线程里那条**是同一种读数**（睡眠感知单调钟）。它是
    // 系统级读数，不随实例变化，所以两边各建一个 `SystemClock` 得到的是同一口径。
    // 反之若这里改用 `Instant::now()`，睡 8 小时后它会说「刚交互过、还在 5 分钟内」，
    // 而 policy 说「超过 15 分钟」——两个判据打架，`ok` 恒为真。
    let power_clock = yi_agent_power::clock::SystemClock::new();
    let mut last_remote_touch: Option<yi_agent_power::clock::Stamp> = None;

    // 该 thread 首个 turn 要激活的 runtime。驱动里做激活(不在请求循环里)以免一个
    // thread 的 socket 调用卡住所有 thread;这里只暂存 attach 的产物。
    let mut pending_activation: HashMap<String, Option<Arc<ThreadRoot>>> = HashMap::new();
    // 分片上传的会话登记表（iOS 客户端）。与 `threads` 同属主循环局部量，串行
    // 访问故无需加锁；每轮循环开头 `sweep_expired()` 收走超时会话。
    let mut uploads = crate::image_upload::UploadRegistry::new();
    // 每个 thread 至多一条被关注的轨迹流。换任务即替换(不并存),thread 删除即收尾。
    let mut trace_watches: HashMap<String, TraceWatch> = HashMap::new();
    // 每个 thread 至多一个子任务列表守望者,首次 agent/children/list 时建立。
    let mut children_watches: HashMap<String, ChildrenWatch> = HashMap::new();
    // 每个 thread 一个进程状态守望者,建立 thread 时拉起。
    let mut process_watches: HashMap<String, ProcessWatch> = HashMap::new();

    // 会话驱动状态:每个 (项目, 插件) 一份驱动记账(该插件起过的会话 + 待回报的
    // 动作结果)。只被主循环的 tick 分支读写,与 `threads` 同属主循环局部量。
    let mut drivers: HashMap<(PathBuf, String), DriverState> = HashMap::new();
    // 驱动 tick:3s 一次。`interval` 的第一个 tick **立即就绪**——若就这么进
    // 循环,任何在 3s 门限前到达的请求都会先被一整轮阻塞式插件 I/O 排队。这里把
    // 首个 tick 推到 3s 之后:启动瞬间「驱动立刻动起来」的收益,不值得让第一个
    // 请求等一轮 tick。
    let mut driver_ticker =
        tokio::time::interval_at(tokio::time::Instant::now() + DRIVER_TICK, DRIVER_TICK);
    // 驱动探测的防重入守卫：上一拍的**阻塞探测**（`spawn_blocking` 里的
    // `resident::list` / `driver_plugins` / `query_client::query`）还没回来时，
    // 本拍 3s tick 直接跳过，避免慢 daemon 让阻塞线程堆积。守卫由后台任务在
    // 主循环收下结果后才放开（见 `select!` 的 `driver_poll_rx` 分支），因此
    // 「探测在途」期间 `driver_locks` 暂时是空表——只有 tick 分支会用它，且
    // 探测线程带回的结果里原样归还锁表。
    let driver_tick_in_flight: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
    // 探测结果回传通道：后台 task 完成 `spawn_blocking` 探测后把 `DriverPollOutcome`
    // 送回主循环，由主循环执行 `ServeLauncher` 写操作（不跨 `await` 借 `&mut threads`）。
    let (driver_poll_tx, mut driver_poll_rx) = mpsc::channel::<DriverPollOutcome>(1);
    // 设置变化的唤醒端：本地保存与观察到的外部改动都会推进它。用它把电源三参数
    // 的生效点从「下一拍 tick」提前到「变化到达」，否则用户把保活关掉后机器仍会
    // 被按住最多一个 `POWER_TICK`。
    let mut settings_wake = live_settings
        .as_ref()
        .map(|binding| binding.live.subscribe());
    // 主循环侧的保活拍：只做「读设置 + 算 activity + 写两个原子」。
    // 真正的探测与断言在线程里（`power_guard`），这里不碰任何 I/O，
    // 所以用 `interval` 而不是 `interval_at`——立刻跑一次也无害。
    let mut power_ticker = tokio::time::interval(POWER_TICK);

    // 主题变化 → ui/settings/updated(全局一条流,与 thread 无关)。经 hub 广播:
    // stdio 的 `local` 与任意 ws 设备都能收到并切 `data-theme`。
    tokio::spawn(pump_theme_notifications(
        theme.subscribe(),
        Arc::clone(&hub),
    ));
    // 写路径仍需 theme 句柄;`set` 会落盘 + 广播,由上面的 watcher 推通知。
    let theme_handle = theme.clone();
    // 运行期设置的主动观察:本宿主存活期间一直持租约。
    //
    // 为什么必须由「真正持有宿主生命周期」的这一层持有:观察线程要跨进程看见
    // 别的进程（桌面设置页、另一个 app-server、CLI）改了文件,而本进程自己只有
    // 保存那一刻才会读到新值。租约一 drop 线程就停,所以它不能挂在某个会话或
    // 某次请求上。
    //
    // `None` = 历史静态装配，既不观察也不发通知（老客户端不会收到从没见过的帧）。
    let mut settings_lease = live_settings
        .as_ref()
        .map(|binding| binding.live.start_observing());
    // 观察到的变化 → `settings/changed`。与上面那条租约同时存在：没有观察者
    // 就没有外部变化可播。
    let mut settings_changes = live_settings.as_ref().map(|binding| {
        tokio::spawn(crate::server::pump_settings_notifications(
            std::sync::Arc::clone(&binding.live),
            Arc::clone(&hub),
        ))
    });
    // 组长信箱的消费端。接收端**在这里**取出、而不是在 RPC 分支里懒取:取出者一旦
    // 晚于投递建立,那条消息就永远收不到(见 `LeadInbox::deliver`)。主循环是唯一
    // 消费者,故一条 `mpsc` 通道即可——每条消息还带一条一次性回执(见
    // `LeadEnvelope::reply`)。
    //
    // 消费必须留在本循环的 `select!` 里:`threads` 是本函数独占的 `&mut`,投放
    // 到 `tokio::spawn` 需要 `'static` 或共享可变状态,两者都会拆掉「一个主循环
    // 串行拥有 threads」这条前提(与通用会话驱动器同一约束)。
    let mut lead_rx = lead_inbox.take_receiver();
    // 组长动作信箱的消费端:四个编排工具经 `LeadActionInbox::send_and_wait` 投递,
    // 主循环在这里串行执行(改动 `threads`/磁盘)。接收端只能取一次。
    let mut lead_action_rx = lead_action_inbox.take_receiver();
    // 普通会话跨项目互聊信箱的消费端:与 `lead_action_rx` 同一手法,接收端只能
    // 取一次,且必须留在本循环的 `select!` 里(投递路径要 `&mut` 借 `threads`)。
    let mut peer_rx = peer_inbox.take_receiver();
    // 互聊的「连续自动交互」计数表:与组长那张刻意分开,主循环独占。
    let mut peer_exchange_guard = crate::peer_messaging::PeerExchangeGuard::default();
    // 「连续自动双向交互」计数表:普通会话的 `ask_lead` 与组长的 `lead_send_message`
    // 共用同一张,主循环独占。
    let mut lead_exchange_guard = crate::server::driver::lead::LeadExchangeGuard::default();

    // 电源三参数的唯一来源。三个值必须来自**同一份**设置快照：拆成三次读取时，
    // 主循环可能读到「新开关 + 旧宽限」，那一拍策略输入从未真实存在过。live 宿主
    // 用共享实例（与各会话读到的是同一份），静态宿主沿用直接读盘。
    fn power_settings(
        live: Option<&yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
        path: &Path,
    ) -> yi_agent_runtime::settings::Settings {
        match live {
            Some(binding) => binding.live.refresh().settings.clone(),
            None => yi_agent_runtime::settings::load_from(path),
        }
    }

    // 提交一次电源输入。定时拍与「设置变化」两条路径共用它，保证两边算的是
    // 同一套业务值，不会出现「tick 用旧口径、唤醒用新口径」。
    macro_rules! commit_power_inputs {
        () => {{
            let settings = power_settings(live_settings.as_ref(), &settings_path);
            // 三个值从这一份快照里一次算完：分开读三次会让这一拍拿到
            // 「新开关 + 旧宽限」这种从未存在过的组合。
            let inputs = crate::power_busy::power_inputs(&settings);
            let (enabled, grace_secs, remote_secs) =
                (inputs.enabled, inputs.grace_secs, inputs.remote_secs);

            // 本进程侧：本地会话 ∪ 远端近期交互。两项都是纯内存判断，
            // 放主循环里是安全的（不碰 I/O，也不起子进程）。
            let local = crate::power_busy::local_busy(&threads);
            let remote = crate::power_busy::remote_touch_busy(
                last_remote_touch,
                &power_clock,
                Duration::from_secs(remote_secs),
            );
            // `latest()` 永远立刻返回（上一拍的结果），绝不等待。
            let daemon = busy_sampler.latest();

            // 一次提交一致的三个业务值：探测与 IOKit 都在供电线程里，
            // 这里只持锁写字段、放锁后唤醒，绝不阻塞。值没变就不唤醒，
            // 避免每 10 秒一次无意义的 tick。
            power_guard.update(local || remote || daemon, enabled, grace_secs);
        }};
    }

    // 一次性清理改造前的残留：那时候清单是「开关一开就批量部署」的派生物，
    // 没有用户的显式添加记录。按新规则它们必须表现为「未添加」。
    //
    // 只删清单，数据一律不动（用户重新添加就全回来）。失败不致命：清理不成功
    // 最多是某个项目多一个没人读的清单，界面判据仍是 `added.json`。
    //
    // 放在进入请求循环之前：`workspaces` 此刻已就绪，且一次启动只跑一次。清单
    // 的删除**不做原子性或重试**——它是幂等的，下次启动再扫一遍即可。
    let orphan_projects = crate::rpc::kanban::ops::sweep_targets(
        workspaces.list().into_iter().map(std::path::PathBuf::from),
        &cfg.workdir,
    );
    let swept = crate::rpc::kanban::ops::sweep_orphan_manifests(&orphan_projects);
    if !swept.is_empty() {
        tracing::info!(
            count = swept.len(),
            projects = ?swept,
            "swept orphan kanban manifests"
        );
    }

    // 接着把**已添加**项目的旧清单原地升级到 `yi-agent kanban run`。顺序有讲究：
    // 先 sweep 再 upgrade。sweep 删掉的是「清单在、`added.json` 不在」的批量残留；
    // 若反过来，upgrade 会先把那些残留改写成一份合法的新清单，sweep 再删——多一次
    // 无谓写盘之外，两段逻辑对「谁拥有这个项目」的判断就重叠了。先 sweep 保证
    // 到 upgrade 这一步时，`added.json` 在的项目才是用户真的添加过看板的项目。
    //
    // 升级失败不致命：清单会停在旧格式，下次启动再试；它不影响启动本身。
    if let Some(kanban_bin) = crate::rpc::kanban::ops::resolve_kanban_binary() {
        let upgraded =
            crate::rpc::kanban::ops::upgrade_added_manifests(&orphan_projects, &kanban_bin);
        if !upgraded.is_empty() {
            tracing::info!(
                count = upgraded.len(),
                projects = ?upgraded,
                "upgraded kanban supervisor manifests to the built-in cli"
            );
        }
    }

    // 存量自愈：已有 `added.json` 但历史上漏登 `resident-daemons.json` 的项目，
    // 在这里补登记，用户升级后无需手工改 JSON。幂等、失败不阻断启动。
    let repaired =
        crate::rpc::kanban::reconcile_added_resident_registrations(&orphan_projects, &resident_dir);
    if repaired > 0 {
        tracing::info!(
            count = repaired,
            "backfilled missing resident registrations for added kanban projects"
        );
    }

    // 启动自动续跑（Spec §3.3.1）：在所有共享状态就绪后、进入 `select!` 主循环与
    // 首次 `driver_tick` 之前执行。看板实现卡在 `driver_tick` 观测前就已进入
    // `threads` 并处于 `Running`，不会被误判为 stale；手工会话也立刻可被
    // `thread/listAll` 看到 `status: "running"`。开关关闭时该调用零副作用。
    let boot_report = crate::server::auto_resume::run_boot_auto_resume(
        crate::server::auto_resume::BootAutoResumeCtx {
            threads: &mut threads,
            pending_activation: &mut pending_activation,
            process_watches: &mut process_watches,
            children_watches: &mut children_watches,
            uploads: &mut uploads,
            runtimes: &runtimes,
            thread_roots: &thread_roots,
            models_path: &models_path,
            live_settings: live_settings.as_ref(),
            cfg: &cfg,
            hub: &hub,
            turn_tx: &turn_tx,
            pending: &pending,
            permission_timeout,
            approval_policy,
            perm_seq: &perm_seq,
            theme: &theme_handle,
            workspaces: &workspaces,
            live_side_parents: Some(&live_parents),
            live_sessions: Some(&live_sessions),
            peer_relay: Some(&peer_relay),
            build_agent: &build_agent,
            lead_inbox: &lead_inbox,
            lead_action_inbox: &lead_action_inbox,
            lead_gate: &lead_gate,
            peer_inbox: &peer_inbox,
            peer_gate: &peer_gate,
            persistent_gate: &persistent_gate,
            active_ledger: &active_ledger,
            auto_resume_gate: &auto_resume_gate,
        },
    )
    .await;
    if boot_report.resumed > 0 || boot_report.failed > 0 || !boot_report.deferred.is_empty() {
        eprintln!(
            "[app-server] auto-resume on restart: resumed={}, skipped={}, failed={}, deferred={}",
            boot_report.resumed,
            boot_report.skipped,
            boot_report.failed,
            boot_report.deferred.len()
        );
    }
    // 启动阶段因 `thread.lock` 瞬时占用而延后的条目：交主循环按
    // `DEFERRED_RESUME_INTERVAL` 定时重试，绝不提前删账本。
    let mut deferred_resumes = boot_report.deferred;
    let mut deferred_resume_ticker = tokio::time::interval_at(
        tokio::time::Instant::now() + crate::server::auto_resume::DEFERRED_RESUME_INTERVAL,
        crate::server::auto_resume::DEFERRED_RESUME_INTERVAL,
    );
    deferred_resume_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let local_required = hub.is_connected(&crate::broadcast::ClientId::local());
    let mut local_health = tokio::time::interval(Duration::from_millis(200));
    // 终止信号(`SIGINT` / `SIGTERM` / Ctrl+C):在主循环里选中即 break,走下面
    // 与 EOF 完全相同的退出收尾,不再被默认处置直接终止进程。
    let mut signal = Box::pin(shutdown_signal());
    // 把主循环包进 async block:循环里的 `return Err(...)`(本地输出断连、传输
    // 错误)也汇到同一处收尾,而不是绕过会话拆除直接离开 `serve()`。
    let outcome: anyhow::Result<()> = async {
    loop {
        // 上传登记表的 TTL 清理：每轮循环开头收走超时的 staging 会话。放在这里
        // 而不是另起定时器，理由同通用会话驱动器——登记表是主循环局部量，`&mut`
        // 借用必须串行。
        uploads.sweep_expired();
        tokio::select! {
            _ = &mut signal => break,
            _ = local_health.tick(), if local_required => {
                if !hub.is_connected(&crate::broadcast::ClientId::local()) {
                    return Err(anyhow::anyhow!("local output disconnected; reconnect to recover final material"));
                }
            }
            // 合并模式:stdio 读端 EOF → 结束整个循环(并丢弃 `inbound`),故
            // 桌面关闭即整进程优雅退出(spec §3.2 不变量 4)。纯 stdio / 纯 ws
            // 下该 future 为 `pending`(或 `None` 分支永不就绪)。
            _ = async {
                match stdio_eof.as_mut() {
                    Some(rx) => { let _ = rx.await; }
                    None => std::future::pending::<()>().await,
                }
            } => break,
            line = inbound.recv() => {
                let Some((client, item)) = line else { break }; // EOF → graceful exit
                // 远端交互时间戳：**只**记非 local 客户端。
                // `ClientId::ws(..)` 是唯一一种「远端」，而 relay 不是独立入口
                // （`--relay` 的环回桥走同一个 `serve_ws_body`），所以这一个判据
                // 同时覆盖手机直连与经 relay 连接，不需要按传输方式分支。
                // 注意：畸形帧也刷新——它同样证明「有人正在指挥我」。
                if client != crate::broadcast::ClientId::local()
                    && let Some(stamp) = power_clock.now() {
                    last_remote_touch = Some(stamp);
                }
                // 早退守卫:某客户端(如被 `device/revoke` 踢掉、或被广播背压
                // 摘除)在断连后仍可能有一帧已在 channel 里排队。它已经不在 hub
                // 上,任何按它寻址的响应都写不出去;在主循环里处理它只会走到
                // `write_response` 的 `Closed` 分支。这里直接丢弃,别再费事。
                //
                // 只管**非本地**客户端:stdio 的 `local` 若已注销(出口泵写失败),
                // 仍要走 `write_response` 的致命分支退出会话——那是改造前的语义
                // (`oversized_frame_returns_err` / `driver_reports_finished_when_writer_fails`
                // 钉死的),不能因为这个守卫被悄悄改成优雅退出。
                if client != crate::broadcast::ClientId::local() && !hub.is_connected(&client) {
                    continue;
                }
                let line = match item {
                    Ok(l) => l,
                    Err(e) => {
                        // 尽力告知客户端我们为何退出。
                        let _ = write_response(
                            &hub, &client,
                            err_response(
                                RequestId::Num(0),
                                RpcError::invalid_request(format!("transport error: {e}")),
                            ),
                        )
                        .await;
                        // stdio 只有 `local` 一个客户端,其读端出错即整个会话结束:
                        // 把失败向上抛出,避免被伪装成干净退出(`oversized_frame_returns_err`)。
                        // WS 传输是**多客户端共享**一条主循环,单个连接的传输错误只
                        // 能摘除该 ClientId(spec §6),连接与服务器都必须存活。
                        if client == crate::broadcast::ClientId::local() {
                            return Err(e);
                        }
                        // 旁支是单端私有的:连接没了,它开过的旁支随之销毁。
                        // 这条由扇出中心的注销钩子统一处理(见上方
                        // `hub.on_unregister`),此处无须再写一遍。
                        hub.unregister(&client);
                        continue;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                let value: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!("app-server parse error: {e}");
                        // 畸形帧里没有可用的 id。JSON-RPC 2.0 要求此时响应
                        // 的 id 为 `null`,但 `RequestId` 目前没有 Null 变体,
                        // 故暂以 id 0 代替(见 docs/bug-list.md)。
                        write_response(
                            &hub, &client,
                            err_response(RequestId::Num(0), RpcError::parse_error(e.to_string())),
                        )
                        .await?;
                        continue;
                    }
                };
                let req: RequestEnvelope = match serde_json::from_value(value.clone()) {
                    Ok(r) => r,
                    Err(_) => {
                        // 没有 `method`:可能是客户端对反向请求的响应。必须带
                        // `result` 或 `error` 才算响应,否则视为畸形帧报错。
                        match serde_json::from_value::<ClientResponse>(value) {
                            Ok(resp) if resp.result.is_some() || resp.error.is_some() => {
                                // 中继的反向请求（`peer-req-*`）先查自己的等待表：
                                // 它的响应**不是**审批应答，不广播
                                // `ToolCallApprovalResolved`，也不碰审批表（`perm-*`）
                                // 的路径。前缀由 `PeerRelayClient::request` 铸造，
                                // 故未开启中继的宿主永远进不到这里。
                                // 中继反向请求的 id 由 `PeerRelayClient::request`
                                // 铸成 `peer-req-<seq>` 字符串；数字 id 与其余字符串 id
                                // 一律不属于它，逐字走下面的审批路径。
                                if let RequestId::Str(req_id) = &resp.id
                                    && req_id.starts_with(crate::peer_messaging::PEER_REQ_PREFIX)
                                {
                                    let outcome = match &resp.error {
                                        Some(error) => Err(error
                                            .get("message")
                                            .and_then(|message| message.as_str())
                                            .map(str::to_string)
                                            .unwrap_or_else(|| error.to_string())),
                                        None => Ok(resp
                                            .result
                                            .clone()
                                            .unwrap_or(serde_json::Value::Null)),
                                    };
                                    // 未知 id（超时后的迟到响应）是 no-op：等待表里
                                    // 已没有对应表项。
                                    peer_relay.try_resolve(req_id, outcome).await;
                                    continue;
                                }
                                // 首次命中才广播:第二次应答(另一台设备也点了
                                // "允许")是 no-op 成功,不再产生广播,也就不会
                                // 来回弹提示。
                                if let Some((perm_id, decision)) =
                                    route_client_response(resp, &pending).await
                                {
                                    write_notification(
                                        &hub,
                                        &Notification::ToolCallApprovalResolved {
                                            perm_id,
                                            by: client.as_str().to_string(),
                                            decision: decision_label(&decision),
                                        },
                                    )
                                    .await?;
                                }
                            }
                            _ => {
                                write_response(
                                    &hub, &client,
                                    err_response(
                                        RequestId::Num(0),
                                        RpcError::parse_error("malformed frame"),
                                    ),
                                )
                                .await?;
                            }
                        }
                        continue;
                    }
                };
                let id = req.id.clone();
                let method = req.method.clone();

                // 未 initialize 前,除 `initialize` 外的请求一律拒绝。按客户端
                // 判断,而非全局一个 bool。
                let client_initialized = initialized
                    .lock()
                    .await
                    .get(&client)
                    .copied()
                    .unwrap_or(false);
                if !client_initialized && method != "initialize" {
                    write_response(&hub, &client, err_response(id, RpcError::not_initialized())).await?;
                    continue;
                }

                // admin 类方法:control/observe 客户端一律拒绝。放在
                // `!initialized` 检查之后,故未握手的客户端仍先得到
                // `not_initialized`;scope 缺失按 fail-closed 的 `Observe` 处理。
                //
                // `pair/create`(铸出可换设备 token 的配对码)与 `device/revoke`
                // (踢设备、废 token)是特权桌面操作,一并入闸:低权客户端若能铸
                // 凭据或踢设备,scope 体系形同虚设。`device/list` 只暴露设备名/
                // scope/时间戳(无秘密),任何已握手客户端可读,故**不**入闸。
                //
                // 注:`thread/setPermissionMode` 原在此列,现按 `Control` 放行
                // （见下方方法分支内的门禁）。设计
                // （2026-10-02-mobile-remote-access-design.md §5.4）承诺的「引导去
                // 桌面端授权」入口在代码里并不存在,admin-only 使手机端的 YOLO 切换
                // 结构性不可用。它与 `thread/setModel` 同档:Control 客户端本就能
                // `turn/start` 并在 YOLO 会话上批准任意工具,单开此门不扩大既有能力面。
                //
                // 注:`thread/delete` 原在此列,现同样按 `Control` 放行（见下方分支
                // 内的门禁,2026-10-11 修订）。手机端「长按 = 右键」菜单的「删除」
                // 对齐桌面右键/悬停删除按钮,admin-only 使它必然 `-32014`、与 YOLO
                // 同一死路。它属与 `thread/rename` 同级的会话管理,Control 本就能
                // `thread/start`/`turn/start`,单开此门不扩大既有能力面。`process/kill`
                // (杀进程)仍严格 admin。
                const ADMIN_METHODS: [&str; 3] = ["process/kill", "pair/create", "device/revoke"];
                let client_scope = client_scopes
                    .lock()
                    .await
                    .get(&client)
                    .copied()
                    .unwrap_or(Scope::Observe);
                if ADMIN_METHODS.contains(&method.as_str()) && client_scope < Scope::Admin {
                    write_response(
                        &hub,
                        &client,
                        err_response(id, RpcError::insufficient_scope(Scope::Admin)),
                    )
                    .await?;
                    continue;
                }

                // 域 handler 需要主循环的局部量;每个域臂按需构造一次
                // [`crate::rpc::AppState`],借用到臂末(通常 `continue`)为止,故主循环
                // 各局部量的所有权与借用关系与搬移前完全一致。
                macro_rules! app_state {
                    () => {
                        // 字段名逐项写出(而非位置参数):`models_path` /
                        // `onboarding_preferences_path` 相邻且同为 `&Path`,位置
                        // 一旦写错照样编译通过、却会静默把机器级路径接错。
                        crate::rpc::AppState {
                            hub: &hub,
                            client: &client,
                            client_scope,
                            running_subagents: busy_sampler.running_subagents(),
                            cfg: &cfg,
                            theme_handle: &theme_handle,
                            models_path: &models_path,
                            websearch_path: &websearch_path,
                            settings_path: &settings_path,
                            live_settings: live_settings.as_ref(),
                            probes: &probes,
                            kanban_wakes: &kanban_wakes,
                            onboarding_preferences_path: &onboarding_preferences_path,
                            resident_dir: &resident_dir,
                            uploads: &mut uploads,
                            threads: &mut threads,
                            workspaces: &workspaces,
                            pairing: &pairing,
                            pending_activation: &mut pending_activation,
                            runtimes: &runtimes,
                            thread_roots: &thread_roots,
                            process_watches: &mut process_watches,
                            trace_watches: &mut trace_watches,
                            children_watches: &mut children_watches,
                            pending: &pending,
                            perm_seq: &perm_seq,
                            permission_timeout,
                            approval_policy,
                            turn_rx: &mut turn_rx,
                            turn_tx: &turn_tx,
                            build_agent: &build_agent,
                            skills_home: &skills_home,
                            lead_inbox: &lead_inbox,
                            lead_action_inbox: &lead_action_inbox,
                            lead_gate: &lead_gate,
                            lead_exchange_guard: &mut lead_exchange_guard,
                            peer_exchange_guard: &mut peer_exchange_guard,
                            peer_inbox: &peer_inbox,
                            peer_gate: &peer_gate,
                            peer_relay: &peer_relay,
                            persistent_gate: &persistent_gate,
                            active_ledger: &active_ledger,
                            side_gate: &side_gate,
                            kanban_gate: &kanban_gate,
                            chatgpt_subscription_oauth_gate: &chatgpt_subscription_oauth_gate,
                            chatgpt_token_manager: &chatgpt_token_manager,
                            live_side_parents: Some(&live_parents),
                            live_sessions: Some(&live_sessions),
                            side_bridge: &side_bridge,
                            side_tasks: &mut side_tasks,
                        }
                    };
                }

                // 20 个域臂的差异只有域模块名，故用局部宏收敛成一行。
                // 不能抽成函数：`app_state!` 按名捕获 serve() 的局部量、
                // 且臂体内联 `continue`，两者都无法跨函数。
                macro_rules! dispatch_domain {
                    ($handler:path) => {{
                        let mut state = app_state!();
                        match $handler(&mut state, &req, id.clone()).await? {
                            crate::rpc::Flow::Continue => continue,
                            crate::rpc::Flow::Unknown => {}
                        }
                    }};
                }

                match crate::rpc::domain_for(method.as_str()) {
                    crate::rpc::Domain::Ui => dispatch_domain!(crate::rpc::ui::handle),
                    crate::rpc::Domain::Settings => dispatch_domain!(crate::rpc::settings::handle),
                    crate::rpc::Domain::Model => dispatch_domain!(crate::rpc::model::handle),
                    crate::rpc::Domain::Onboarding => dispatch_domain!(crate::rpc::onboarding::handle),
                    crate::rpc::Domain::Resident => dispatch_domain!(crate::rpc::resident::handle),
                    crate::rpc::Domain::Image => dispatch_domain!(crate::rpc::image::handle),
                    crate::rpc::Domain::Workspace => dispatch_domain!(crate::rpc::workspace::handle),
                    crate::rpc::Domain::Process => dispatch_domain!(crate::rpc::process::handle),
                    crate::rpc::Domain::Pair => dispatch_domain!(crate::rpc::pair::handle),
                    crate::rpc::Domain::Turn => dispatch_domain!(crate::rpc::turn::handle),
                    crate::rpc::Domain::Agent => dispatch_domain!(crate::rpc::agent::handle),
                    crate::rpc::Domain::Skill => dispatch_domain!(crate::rpc::skill::handle),
                    crate::rpc::Domain::Flags => dispatch_domain!(crate::rpc::flags::handle),
                    crate::rpc::Domain::ChatgptAuth => {
                        dispatch_domain!(crate::rpc::chatgpt_auth::handle)
                    }
                    crate::rpc::Domain::Fs => dispatch_domain!(crate::rpc::fs::handle),
                    crate::rpc::Domain::Mcp => dispatch_domain!(crate::rpc::mcp::handle),
                    crate::rpc::Domain::Kanban => dispatch_domain!(crate::rpc::kanban::handle),
                    crate::rpc::Domain::WebSearch => dispatch_domain!(crate::rpc::websearch::handle),
                    crate::rpc::Domain::Thread => dispatch_domain!(crate::rpc::thread::handle),
                    crate::rpc::Domain::Side => dispatch_domain!(crate::rpc::side::handle),
                    crate::rpc::Domain::Preview => dispatch_domain!(crate::rpc::preview::handle),
                    // `peer/*`：`peer/listSessions` 走域模块的共享片段；
                    // `peer/deliverMessage` 不能在那个只拿 `state` 的 handler 里做
                    // ——它要经 `PeerActionCtx` 在主循环上投递（读 `threads`、冷启动
                    // 目标会话），若在那里把请求重新投进 `peer_rx` 再等回执，主循环
                    // 就等自己消费那条分支＝死锁。故在本派发点直接构造同一份 ctx
                    // 并 `await`，与下面 `peer_rx` 分支逐字同一条实现。
                    crate::rpc::Domain::Peer => {
                        if method == "peer/deliverMessage" {
                            // 投递会把一条 `userMessage` 灌进任意普通会话（必要时冷
                            // 启动并起一轮 agent），能力面等同 `turn/start`，因此必须
                            // 与 `turn/*` 同门：只读配对客户端（`Scope::Observe`）不得
                            // 借这条 RPC 绕过 `turn/start` 的 Control 门。
                            if client_scope < Scope::Control {
                                write_response(
                                    &hub,
                                    &client,
                                    err_response(
                                        id,
                                        RpcError::insufficient_scope(Scope::Control),
                                    ),
                                )
                                .await?;
                                continue;
                            }
                            match crate::rpc::peer::parse_deliver_message(&req.params) {
                                Err(error) => {
                                    write_response(&hub, &client, err_response(id, error)).await?;
                                }
                                Ok(peer_req) => {
                                    let build_agent_fn = |session, cwd: &Path, mode, ctx: &crate::server::SessionAssembleContext| build_agent(session, cwd, mode, ctx);
                                    let mut ctx = PeerActionCtx {
                                        threads: &mut threads,
                                        pending_activation: &mut pending_activation,
                                        process_watches: &mut process_watches,
                                        children_watches: &mut children_watches,
                                        uploads: &mut uploads,
                                        runtimes: &runtimes,
                                        thread_roots: &thread_roots,
                                        models_path: &models_path,
                                        live_settings: live_settings.as_ref(),
                                        cfg: &cfg,
                                        hub: &hub,
                                        turn_tx: &turn_tx,
                                        pending: &pending,
                                        permission_timeout,
                                        approval_policy,
                                        perm_seq: &perm_seq,
                                        theme: &theme_handle,
                                        workspaces: &workspaces,
                                        live_side_parents: Some(&live_parents),
                                        live_sessions: Some(&live_sessions),
                                        peer_relay: Some(&peer_relay),
                                        build_agent: &build_agent_fn,
                                        lead_inbox: &lead_inbox,
                                        lead_action_inbox: &lead_action_inbox,
                                        lead_gate: &lead_gate,
                                        peer_gate: &peer_gate,
                                        persistent_gate: &persistent_gate,
                                        active_ledger: Some(&active_ledger),
                                        peer_exchange_guard: &mut peer_exchange_guard,
                                        peer_inbox: &peer_inbox,
                                    };
                                    match ctx.handle_peer_message(&peer_req).await {
                                        Ok(receipt) => {
                                            write_response(
                                                &hub,
                                                &client,
                                                ok_response(id, json!({ "receipt": receipt })),
                                            )
                                            .await?;
                                        }
                                        Err(message) => {
                                            // 业务失败（目标不存在 / 组长 /
                                            // 开关关闭 …）按 JSON-RPC error 回，
                                            // 与 spec §4.1 的 Result 约定一致。
                                            write_response(
                                                &hub,
                                                &client,
                                                err_response(
                                                    id,
                                                    RpcError::invalid_params(message),
                                                ),
                                            )
                                            .await?;
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        dispatch_domain!(crate::rpc::peer::handle)
                    }
                    // 所有域都已有自己的模块:只有 `Domain::Unknown`(即 `initialize`
                    // 与未识别前缀)会落到这里,再走原始 dispatch。
                    // `Domain` 已是穷尽匹配,这里必须显式写出唯一剩下的变体 —— 用
                    // `_` 会让「新加一个域却忘了加 dispatch 臂」重新变得静默可行。
                    crate::rpc::Domain::Unknown => {}
                }
                match method.as_str() {
                    "initialize" => {
                        initialized.lock().await.insert(client.clone(), true);
                        // 桌面端中继握手（spec §2.2）：`peerRelay: true` 声明本连接
                        // 能承接反向请求，`slotId` / `slotLabel` 是本槽位标识与
                        // 显示名。三个字段**全部可选**——老客户端与无头宿主不带
                        // 它们 ⇒ 保持 `false` / "local" / "local"（`PeerRelayConfig`
                        // 的默认值），于是本进程永不发起反向请求，线上行为与改动
                        // 前逐字一致。
                        //
                        // 只在**显式声明**且具备 Control 权限时才写：中继配置是
                        // 进程级的（一个 app-server 同时服务桌面 + 配对手机/CLI），
                        // 若把「没带字段」也当成声明去落定，后连上的手机端一次
                        // `initialize {}` 就会把桌面端已开好的中继静默关掉，跨环境
                        // 互聊当场失效；只读客户端也不该有权改它。
                        if client_scope >= Scope::Control
                            && req.params.get("peerRelay").is_some()
                        {
                            peer_relay.configure(
                                req.params
                                    .get("peerRelay")
                                    .and_then(|value| value.as_bool())
                                    .unwrap_or(false),
                                req.params
                                    .get("slotId")
                                    .and_then(|value| value.as_str())
                                    .unwrap_or("local")
                                    .to_string(),
                                req.params
                                    .get("slotLabel")
                                    .and_then(|value| value.as_str())
                                    .unwrap_or("local")
                                    .to_string(),
                            );
                        }
                        // 客户端在**第一帧**声明它手上有什么（spec §4.1）：这不需要
                        // 新增往返——initialize 是连上那一刻必发的帧。仅手机端会带
                        // `resumeHints`；桌面/老客户端不带 ⇒ 空 plan，零回归。
                        let hints = parse_resume_hints(req.params.get("resumeHints"));
                        // 定位每条 hint 的 store 必须在这里做：`threads` / `workspaces`
                        // / `cfg` 是主循环的借用，进不了 `spawn_blocking`。先快照成
                        // 拥有所有权的 `Arc<ThreadStore>`，之后整段对账就能整体挪出
                        // 主循环——20 条 hint 的磁盘 IO 不再堵住 `turn/interrupt`。
                        let stores_by_id: HashMap<String, Arc<crate::thread_store::ThreadStore>> =
                            hints
                                .iter()
                                .map(|h| {
                                    (
                                        h.thread_id.clone(),
                                        store_lookup(&threads, &workspaces, &cfg, &h.thread_id),
                                    )
                                })
                                .collect();
                        // 空 hints（桌面端、老客户端）不启动 task：省掉一次
                        // `spawn_blocking` 的调度与 await，握手帧形状也保持不变。
                        let plan = if hints.is_empty() {
                            Vec::new()
                        } else {
                            tokio::task::spawn_blocking(move || {
                                // 每条 thread 本轮只读一次 meta：`server_epoch` 与
                                // `has_anchor` 都要它，重复读等于白付一次盘。用
                                // `RefCell` 而不是 `let mut`：`plan_sync_lazy` 的两个
                                // 闭包是 `Fn`（不拿 `&mut`），共享缓存只能走内部可变性。
                                let metas: RefCell<HashMap<String, Option<ThreadMeta>>> =
                                    RefCell::new(HashMap::new());
                                let meta_of = |id: &str| -> Option<ThreadMeta> {
                                    if let Some(hit) = metas.borrow().get(id) {
                                        return hit.clone();
                                    }
                                    let read = stores_by_id
                                        .get(id)
                                        .and_then(|s| s.read_meta(id).ok().flatten());
                                    metas.borrow_mut().insert(id.to_string(), read.clone());
                                    read
                                };
                                plan_sync_lazy(
                                    &hints,
                                    // 有 meta ⇒ 它的 epoch 就是权威值（握手只读几百
                                    // 字节）。没有 meta 但日志还在 ⇒ 无 meta 的极老
                                    // 会话，按 epoch 0 处理，别误判成「已删除」。
                                    &|id| match meta_of(id) {
                                        Some(meta) => Some(meta.content_epoch),
                                        None => stores_by_id
                                            .get(id)
                                            .filter(|s| s.log_exists(id))
                                            .map(|_| 0),
                                    },
                                    // 锚点校验：`last_item_id` 由正常回合落盘维护，命中
                                    // 即说明锚点就是最新落盘项——直接判定「仍在」，
                                    // 这条快路径一个字节的 `.jsonl` 都不用读。**未命中则
                                    // 落到下面流式轻扫**（快路径省的是常见情形，不是全部）。
                                    // 读失败按「仍在」处理（与旧实现一致）：宁可让
                                    // 客户端少做一次全量，也不要因一次 IO 抖动误判失效。
                                    //
                                    // 注意本闭包只会在 hint 带非空锚点且 epoch 一致时被调用
                                    // （见 `plan_sync_lazy`），故这里无需再判 hint 的锚点是否
                                    // 为 `None`。
                                    &|id, anchor| {
                                        if meta_of(id).and_then(|m| m.last_item_id).as_deref()
                                            == Some(anchor)
                                        {
                                            return true;
                                        }
                                        stores_by_id
                                            .get(id)
                                            .map(|s| s.contains_item_id(id, anchor).unwrap_or(true))
                                            .unwrap_or(true)
                                    },
                                )
                            })
                            .await
                            // `JoinError` 有两种（task panic、task 被取消），都拿不到
                            // plan。握手绝不能因此失败，但**也不能静默**：空 plan 等于
                            // 「每条 hint 都 Keep」，客户端会悄悄保留过期缓存，而
                            // `initialize` 照样回成功。记一条 stderr 让失败可见。
                            .unwrap_or_else(|error| {
                                eprintln!(
                                    "[app-server] initialize syncPlan reconciliation failed: {error}"
                                );
                                Vec::new()
                            })
                        };
                        let sync_plan: Vec<serde_json::Value> = plan
                            .into_iter()
                            .map(|(thread_id, action, reason, epoch)| {
                                let action = match action {
                                    SyncAction::Full => "full",
                                    SyncAction::None => "none",
                                    SyncAction::Drop => "drop",
                                };
                                json!({
                                    "threadId": thread_id,
                                    "action": action,
                                    "epoch": epoch,
                                    "reason": reason,
                                })
                            })
                            .collect();
                        // 两边都改了这一帧，必须合并语义而不是二选一：
                        // - 本分支要通告旁支能力位与宿主 id（三端靠它决定是否
                        //   显示入口、靠 host id 判断「重连」还是「宿主换代」）；
                        // - main 要回答它刚认可的 shell 身份，让「shell 被识别」
                        //   成为可观测事实；被拒或没有该字段时就不出现，CLI 的
                        //   正常形状保持不变。
                        let mut response = json!({
                            "serverInfo": {
                                "name": "yi-agent-app-server",
                                "version": env!("CARGO_PKG_VERSION"),
                            },
                            "protocolVersion": PROTOCOL_VERSION,
                            // 旁支能力位与宿主 id 出自同一份宿主 resources:
                            // 同一个进程的所有连接(stdio、直连 ws、经 relay)
                            // 必须看到同一个 id,否则客户端会把「重连」当成
                            // 「宿主换代」而丢掉本地基线。
                            "capabilities": {
                                // 单一能力位：4 个 RPC + 3 条定向通知。旧的两个
                                // 能力位(分页契约、票据/退出契约)已随实现一并删除，
                                // 前端只认这一个位。
                                "side_conversation_v2": (side_gate)(),
                                "persistent_mode": (persistent_gate)(),
                                "auto_resume_on_restart": (auto_resume_gate)(),
                            },
                            "syncPlan": sync_plan,
                        });
                        // 出站帧压缩协商（spec §3.1.2）：只认 WS 客户端显式声明的
                        // `compression: ["gzip"]`。桌面 stdio 与老客户端不带该字段，
                        // 下面 `wants_gzip` 随之恒为 false，线上帧形状逐字节不变。
                        //
                        // 为什么是 `initialize` 参数而不是 URL query：中继把「手机 ↔
                        // 中继」和「电脑 ↔ 中继」桥接成一条本地回环 WS，电脑端根本
                        // 看不到手机那侧的 URL，只有 JSON-RPC 载荷能穿过中继。
                        let wants_gzip = client != crate::broadcast::ClientId::local()
                            && req
                                .params
                                .get("compression")
                                .and_then(|v| v.as_array())
                                .is_some_and(|list| {
                                    list.iter().any(|v| v.as_str() == Some("gzip"))
                                });
                        if wants_gzip {
                            response["capabilities"]["frame_compression_gzip"] = json!(true);
                        }
                        // 同局域网直连地址只在**这次**握手时实时算：电脑换 Wi-Fi /
                        // DHCP 换 IP 后，手机下一次经中继握手即可拿到新地址，无需
                        // 任何额外的刷新通道。本机 stdio 永不下发（桌面直连本进程，
                        // 绕回环没有收益）。
                        attach_lan_urls(
                            &mut response,
                            client == crate::broadcast::ClientId::local(),
                            lan_ws_port,
                            crate::lan_direct::discover_lan_ws_urls,
                        );
                        // **先发响应、后改压缩状态**。`write_response` 只是把 `Value`
                        // 入队，出口泵此刻查到的仍是 `None`；即便顺序颠倒也不会压坏
                        // 这一帧（响应约 300 B < `GZIP_MIN_BYTES`），但显式保持
                        // 「initialize 的应答永远是纯文本」这条不变量更清楚。
                        write_response(&hub, &client, ok_response(id, response)).await?;
                        if wants_gzip {
                            hub.set_compression(
                                &client,
                                crate::broadcast::OutboundCompression::Gzip,
                            );
                        }
                        // 重连恢复（spec §4.2.2）：把仍然悬着的审批请求重放给这条
                        // 刚握手的连接。常驻 UDS 模式下 0 客户端期间的审批不中断、
                        // 不超时，用户重连后必须重新看到弹窗并作答，否则回合永久
                        // 停在 `AwaitingApproval`。
                        //
                        // 只给 `Feed::All`（桌面 / UDS 默认全收）：已收窄订阅的
                        // 客户端要等 `thread/subscribe` 命中对应会话才拿得到
                        // （见 rpc/thread/content 的 subscribe 臂）。
                        if hub.feed_is_all(&client) {
                            hub.replay_pending_approvals(&client, &pending, None).await;
                        }
                    }
                    // 前台切回的**轻量探活**：零磁盘 IO、零锁竞争、不碰
                    // `threads` / `workspaces`。手机端每次从后台切回都先发它，
                    // 活着的连接因此**不必**被销毁重连（省掉一轮建连与握手）。
                    //
                    // 刻意放在 `!client_initialized` 闸（本函数上方）之后而不是
                    // 自己再判一次：闸先跑，未握手的连接拿到 `-32010`，前端据此
                    // 判定「该重新握手」——这正是它要的重连触发条件。老电脑端没有
                    // 这个 method，会回 `-32601`，前端同样视为「连接活着」。
                    "ping" => {
                        write_response(&hub, &client, ok_response(id, json!({ "ok": true }))).await?;
                    }
                    _ => {
                        write_response(&hub, &client, err_response(id, RpcError::method_not_found(&method)))
                            .await?;
                    }
                }
            }
            ev = turn_rx.recv() => {
                match ev {
                    Some(TurnEvent::Finished { thread_id, turn_id }) => {
                        // `complete_session_turn_async` 而不是只清占位：发 `finished_event`
                        // 的站点里有一半是 driver 中途放弃本轮（写帧失败/断连/清理失败），
                        // 它们不经过 `persist_and_finish_turn`，状态不会被置回 Idle。
                        complete_session_turn_async(&mut threads, &hub, &thread_id, &turn_id).await;
                    }
                    Some(TurnEvent::FallbackPrompt { thread_id, text }) => {
                        // driver 本轮未能消费的组长插话：本轮已 `Finished`（同一 FIFO
                        // 通道先发），此刻会话应已回到 Idle。按热空闲路径自动新开一轮，
                        // 让这条消息不会被静默丢弃（spec §3.3 竞态点 B/C 的最终兜底）。
                        // 失败只记日志：一条投递落空不该拖垮主循环。
                        //
                        // cwd 取自会话自身（`ThreadSession.cwd`），而不是主循环的某个
                        // 全局路径——会话可能仍加载着、也可能已被拆掉，但 `cwd` 是会话
                        // 属性；拿不到就如实记日志，不猜一个目录去起轮。
                        let Some(cwd) = threads
                            .get(&thread_id)
                            .map(|s| std::path::PathBuf::from(&s.cwd))
                        else {
                            eprintln!(
                                "[app-server] fallback prompt dropped: thread {thread_id} is no longer loaded"
                            );
                            continue;
                        };
                        let mut launcher = ServeLauncher {
                            threads: &mut threads,
                            pending_activation: &mut pending_activation,
                            process_watches: &mut process_watches,
                            children_watches: &mut children_watches,
                            uploads: &mut uploads,
                            runtimes: &runtimes,
                            thread_roots: &thread_roots,
                            models_path: &models_path,
                            live_settings: live_settings.as_ref(),
                            lead_gate: &lead_gate,
                            cfg: &cfg,
                            hub: &hub,
                            turn_tx: &turn_tx,
                            pending: &pending,
                            permission_timeout,
                            approval_policy,
                            perm_seq: &perm_seq,
                            theme: &theme,
                            workspaces: &workspaces,
                            live_side_parents: Some(&live_parents),
                            live_sessions: Some(&live_sessions),
                            peer_relay: Some(&peer_relay),
                            build_agent: &build_agent,
                            lead_inbox: &lead_inbox,
                            lead_action_inbox: &lead_action_inbox,
                            peer_inbox: &peer_inbox,
                            peer_gate: &peer_gate,
                            persistent_gate: &persistent_gate,
                            active_ledger: Some(&active_ledger),
                            // 本动作是「把已投递的消息补开一轮」而非组长唤醒：
                            // 目标由事件给定，不需要解析，也不需要落盘组长 meta。
                            lead_target: None,
                            #[cfg(test)]
                            before_prompt_send: None,
                        };
                        if let Err(error) = launcher
                            .deliver_prompt_to_thread(&build_agent, &cwd, &thread_id, false, text)
                            .await
                        {
                            eprintln!(
                                "[app-server] fallback prompt delivery failed for {thread_id}: {error}"
                            );
                        }
                    }
                    None => {}
                }
            }
            // 旁支任务只在该集合被 poll 时推进(它持有 spawn 出去的 future)。
            // 这一臂不能省:少了它,所有 `side/open` 都会永远挂着不回。
            Some(joined) = side_tasks.join_next(), if !side_tasks.is_empty() => {
                // 任务自己负责把结果写回客户端;这里只剩「panic 也要留个痕」。
                if let Err(error) = joined
                    && error.is_panic() {
                    eprintln!("[app-server] side task panicked: {error}");
                }
            }
            _ = power_ticker.tick() => {
                // 保活拍仍然保留：`local_busy` 随会话状态变化、`remote_touch_busy`
                // 随时间流逝过期，这两件事都不会产生设置事件，必须靠周期性重算。
                commit_power_inputs!();
            }
            // 设置变化即刻重算：把「关掉保活 / 缩短宽限」的生效点提前到变化到达，
            // 而不是等下一拍。不删上面的定时拍——它覆盖的是时间驱动的变化。
            _ = async {
                match settings_wake.as_mut() {
                    Some(wake) => { let _ = wake.changed().await; }
                    None => std::future::pending::<()>().await,
                }
            } => {
                commit_power_inputs!();
            }
            // 启动阶段延后的自动续跑重试：只在有延后条目时激活定时拍。
            // 每拍只做单发尝试（不 sleep），不会卡住主循环的其它 RPC。
            _ = deferred_resume_ticker.tick(), if !deferred_resumes.is_empty() => {
                let mut resume_ctx = crate::server::auto_resume::BootAutoResumeCtx {
                    threads: &mut threads,
                    pending_activation: &mut pending_activation,
                    process_watches: &mut process_watches,
                    children_watches: &mut children_watches,
                    uploads: &mut uploads,
                    runtimes: &runtimes,
                    thread_roots: &thread_roots,
                    models_path: &models_path,
                    live_settings: live_settings.as_ref(),
                    cfg: &cfg,
                    hub: &hub,
                    turn_tx: &turn_tx,
                    pending: &pending,
                    permission_timeout,
                    approval_policy,
                    perm_seq: &perm_seq,
                    theme: &theme_handle,
                    workspaces: &workspaces,
                    live_side_parents: Some(&live_parents),
                    live_sessions: Some(&live_sessions),
                    peer_relay: Some(&peer_relay),
                    build_agent: &build_agent,
                    lead_inbox: &lead_inbox,
                    lead_action_inbox: &lead_action_inbox,
                    lead_gate: &lead_gate,
                    peer_inbox: &peer_inbox,
                    peer_gate: &peer_gate,
                    persistent_gate: &persistent_gate,
                    active_ledger: &active_ledger,
                    auto_resume_gate: &auto_resume_gate,
                };
                let retry_report = crate::server::auto_resume::retry_deferred_auto_resume(
                    &mut resume_ctx,
                    &mut deferred_resumes,
                )
                .await;
                if retry_report.resumed > 0 || retry_report.failed > 0 {
                    eprintln!(
                        "[app-server] deferred auto-resume tick: resumed={}, skipped={}, failed={}, remaining={}",
                        retry_report.resumed,
                        retry_report.skipped,
                        retry_report.failed,
                        deferred_resumes.len()
                    );
                }
            }
            _ = driver_ticker.tick() => {
                // 通用会话驱动器：3s 一拍。**阻塞探测**（读常驻登记表、扫描插件
                // 清单、对每个插件发一条带 3s 超时的同步 `driver/next` 查询）整体
                // 搬进 `spawn_blocking` 的后台 task，主循环不 await 它——一次慢
                // daemon 会占据阻塞线程而不是卡住整个 `select!`。
                //
                // 防重入守卫：上一拍探测尚未回传时本拍直接跳过（见
                // `driver_tick_in_flight`）。探测所需快照（热表、`driven.alive`）
                // 在启动后台任务前一次性采集为 owned 数据，探测期间不借 `threads`。
                if try_begin_driver_tick(&driver_tick_in_flight) {
                    let input = prepare_driver_poll(
                        None,
                        &resident_dir,
                        &mut driver_locks,
                        &mut host_activity,
                        &mut drivers,
                        &threads,
                    );
                    let tx = driver_poll_tx.clone();
                    let in_flight = Arc::clone(&driver_tick_in_flight);
                    tokio::spawn(async move {
                        let outcome = poll_driver_projects(input).await;
                        if tx.send(outcome).await.is_err() {
                            // 主循环已退出（接收端 gone）：无人会再收结果，放开守卫
                            // 让其它路径不会永久看到「在途」。
                            finish_driver_tick(&in_flight);
                        }
                    });
                }

                // 回收空闲项目的 runtime。放在 tick 里跑而不是定时任务里：
                // `threads` 是主循环独占的局部量，判「有没有回合在跑」必须读它，
                // 另起任务就得把它改成共享结构，改动面会扩散到全部 RPC 分支。
                // 回收只是从表里摘条目，真正的停机由 Drop 链完成，不阻塞主循环。
                let evicted = evict_idle_runtimes(
                    &runtimes,
                    &threads,
                    &resident_dir,
                    Instant::now(),
                    EVICT_IDLE_AFTER,
                );
                for project in evicted {
                    // 记一行就够：这是正常的生命周期事件，不是错误。
                    eprintln!(
                        "[app-server] reclaimed idle runtime for {}",
                        project.display()
                    );
                }
            }
            // 驱动探测的结果回传：在**主循环**上执行 `ServeLauncher` 写操作
            // （起会话 / 续跑 / 恢复），落盘状态与 `results` 记账都在这里。
            // 探测线程只读、只发 socket 查询，不碰 `threads`。
            Some(outcome) = driver_poll_rx.recv() => {
                let DriverPollOutcome {
                    driver_locks: restored_locks,
                    host_activity: restored_host_activity,
                    results,
                    loaded_threads,
                    sessions_running,
                } = outcome;
                driver_locks = restored_locks;
                host_activity = restored_host_activity;
                apply_driver_poll_results(
                    results,
                    &loaded_threads,
                    sessions_running,
                    &mut drivers,
                    &mut threads,
                    &mut pending_activation,
                    &mut process_watches,
                    &mut children_watches,
                    &mut uploads,
                    &runtimes,
                    &thread_roots,
                    &models_path,
                    &cfg,
                    &hub,
                    &turn_tx,
                    &pending,
                    permission_timeout,
                    approval_policy,
                    &perm_seq,
                    &theme,
                    &workspaces,
                    &build_agent,
                    live_settings.as_ref(),
                    &lead_inbox,
                    &lead_action_inbox,
                    &lead_gate,
                    Some(&live_parents),
                    Some(&live_sessions),
                    Some(&peer_relay),
                    &peer_inbox,
                    &peer_gate,
                    &persistent_gate,
                    Some(&active_ledger),
                )
                .await;
                finish_driver_tick(&driver_tick_in_flight);
            }
            // 普通会话跨项目互聊:由 `send_to_session` 经 `PeerInbox` 投放,主循环
            // 串行执行(目标定位读 `threads`、投递要 `&mut` 借宿主局部量)。接收端
            // 为 `None` 时该分支 `pending`,不消耗 CPU。
            Some(req) = async {
                match peer_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                // 动作在主循环里串行执行。与 `lead_actions` 同一约束:不另起任务。
                let build_agent_fn = |session, cwd: &Path, mode, ctx: &crate::server::SessionAssembleContext| build_agent(session, cwd, mode, ctx);
                let mut ctx = PeerActionCtx {
                    threads: &mut threads,
                    pending_activation: &mut pending_activation,
                    process_watches: &mut process_watches,
                    children_watches: &mut children_watches,
                    uploads: &mut uploads,
                    runtimes: &runtimes,
                    thread_roots: &thread_roots,
                    models_path: &models_path,
                    live_settings: live_settings.as_ref(),
                    cfg: &cfg,
                    hub: &hub,
                    turn_tx: &turn_tx,
                    pending: &pending,
                    permission_timeout,
                    approval_policy,
                    perm_seq: &perm_seq,
                    theme: &theme_handle,
                    workspaces: &workspaces,
                    live_side_parents: Some(&live_parents),
                    live_sessions: Some(&live_sessions),
                    peer_relay: Some(&peer_relay),
                    build_agent: &build_agent_fn,
                    lead_inbox: &lead_inbox,
                    lead_action_inbox: &lead_action_inbox,
                    lead_gate: &lead_gate,
                    peer_gate: &peer_gate,
                    persistent_gate: &persistent_gate,
                    active_ledger: Some(&active_ledger),
                    peer_exchange_guard: &mut peer_exchange_guard,
                    peer_inbox: &peer_inbox,
                };
                let reply = ctx.handle_peer_message(&req).await;
                // 每条提前返回路径都必须回包:工具侧正等在这条回执上,漏回
                // 只能等到 15 秒超时。
                let _ = req.reply.send(reply);
            }
            // 组长动作:由编排工具(lead_create_thread 等)投放,主循环串行执行。
            // `lead_action_rx` 为 `None`(接收端已被取走或未接)时该分支 `pending`,
            // 不消耗 CPU。
            Some(req) = async {
                match lead_action_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                // 实时门控:与 `ask_lead` 同一判定,运行期关掉开关后旧会话也不能
                // 再让组长动手。
                if !crate::feature_gates::is_enabled(Some(&lead_gate)) {
                    let _ = req
                        .reply
                        .send(Err("lead_agent 开关已关闭，操作已拒绝。".to_string()));
                    continue;
                }
                // 动作在主循环里串行执行:它要改 `threads` / 磁盘,而这两样都是
                // 本循环独占的局部量。执行器只借用它们,不另起任务。
                let build_agent_fn = |session, cwd: &Path, mode, ctx: &crate::server::SessionAssembleContext| build_agent(session, cwd, mode, ctx);
                let mut ctx = LeadActionCtx {
                    project_key: req.project_key.clone(),
                    from_lead_thread_id: req.from_lead_thread_id.clone(),
                    threads: &mut threads,
                    pending_activation: &mut pending_activation,
                    process_watches: &mut process_watches,
                    children_watches: &mut children_watches,
                    trace_watches: &mut trace_watches,
                    runtimes: &runtimes,
                    thread_roots: &thread_roots,
                    turn_rx: &mut turn_rx,
                    uploads: &mut uploads,
                    workspaces: &workspaces,
                    live_side_parents: Some(&live_parents),
                    live_sessions: Some(&live_sessions),
                    peer_relay: Some(&peer_relay),
                    side_bridge: &side_bridge,
                    cfg: &cfg,
                    models_path: &models_path,
                    hub: &hub,
                    turn_tx: &turn_tx,
                    pending: &pending,
                    permission_timeout,
                    approval_policy,
                    perm_seq: &perm_seq,
                    theme: &theme_handle,
                    lead_inbox: &lead_inbox,
                    lead_action_inbox: &lead_action_inbox,
                    lead_gate: &lead_gate,
                    lead_exchange_guard: &mut lead_exchange_guard,
                    peer_inbox: &peer_inbox,
                    peer_gate: &peer_gate,
                    persistent_gate: &persistent_gate,
                    active_ledger: Some(&active_ledger),
                    peer_exchange_guard: &mut peer_exchange_guard,
                    live_settings: live_settings.as_ref(),
                    build_agent: &build_agent_fn,
                };
                let reply = ctx.dispatch(req.kind).await;
                let _ = req.reply.send(reply);
            }
            Some(envelope) = async {
                match lead_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                // 回执只能兑现一次;每个提前返回处都必须回包,否则 `ask_lead`
                // 只能等到 15 秒超时——那会把「被拒绝」伪装成「没响应」。
                // `take` 只挖走 `reply` 字段,`envelope` 其余部分仍可 `&` 借用给
                // `deliver_to_lead`。必须在这里就取走:门控 / 熔断 / 解析失败的
                // 提前返回路径也要能回包。
                let mut envelope = envelope;
                let reply = envelope.reply.take();
                let reject = |reply: Option<oneshot::Sender<Result<(), String>>>, message: &str| {
                    if let Some(tx) = reply {
                        let _ = tx.send(Err(message.to_string()));
                    }
                };
                // 实时门控(spec §4.5):开关在运行期关闭后,已打开的旧普通会话若再调用
                // `ask_lead`,主循环不再懒建组长也不再投递,避免绕过关闭语义。
                if !crate::feature_gates::is_enabled(Some(&lead_gate)) {
                    reject(reply, "lead_agent 开关已关闭，投递已拒绝。");
                    continue;
                }
                // 双向联防:普通会话经 `ask_lead` 向组长发消息也计入同一张表。
                // 上限从配置读,配置坏了回落默认值(函数本身已兜底)。
                let limit =
                    crate::settings_store::load_lead_max_auto_exchanges(theme_handle.workdir());
                if let Err(message) = lead_exchange_guard.check(
                    &envelope.project_key,
                    &envelope.from_thread_id,
                    limit,
                ) {
                    reject(reply, &message);
                    continue;
                }
                // 按 project_key 找到该项目的组长。找不到就跳过并记日志:
                // 一条投递失效不该影响主循环处理其它请求。
                // 懒建时写下这份配置的默认基线：不写的话，新组长在下一次激活
                // 时会被当成「历史无证据」而退回只读。
                let baseline = crate::session_sandbox::SandboxBaseline::from_parts(
                    cfg.sandbox,
                    cfg.sandbox_promotable,
                );
                let target = match resolve_lead_target(&envelope.project_key, Some(baseline)) {
                    Ok(target) => target,
                    Err(error) => {
                        let message =
                            format!("could not resolve a lead for {}: {error}", envelope.project_key);
                        eprintln!("[app-server] {message}");
                        reject(reply, &message);
                        continue;
                    }
                };
                let mut launcher = ServeLauncher {
                    threads: &mut threads,
                    pending_activation: &mut pending_activation,
                    process_watches: &mut process_watches,
                    children_watches: &mut children_watches,
                    uploads: &mut uploads,
                    runtimes: &runtimes,
                    thread_roots: &thread_roots,
                    models_path: &models_path,
                    live_settings: live_settings.as_ref(),
                    lead_gate: &lead_gate,
                    cfg: &cfg,
                    hub: &hub,
                    turn_tx: &turn_tx,
                    pending: &pending,
                    permission_timeout,
                    approval_policy,
                    perm_seq: &perm_seq,
                    theme: &theme,
                    workspaces: &workspaces,
                    live_side_parents: Some(&live_parents),
                    live_sessions: Some(&live_sessions),
                    peer_relay: Some(&peer_relay),
                    build_agent: &build_agent,
                    lead_inbox: &lead_inbox,
                    lead_action_inbox: &lead_action_inbox,
                    peer_inbox: &peer_inbox,
                    peer_gate: &peer_gate,
                    persistent_gate: &persistent_gate,
                    active_ledger: Some(&active_ledger),
                    lead_target: Some(target),
                    // 组长路径：不绑插件、不落绑定。
                    #[cfg(test)]
                    before_prompt_send: None,
                };
                let from_thread_id = envelope.from_thread_id.clone();
                match launcher.deliver_to_lead(&envelope).await {
                    Ok(_) => {
                        // 成功才记一次:先记再投会把「队列满而根本没送达」也算进
                        // 配额,违背熔断的本意(与 `lead_send_message` 同口径)。
                        lead_exchange_guard.increment(&envelope.project_key, &from_thread_id);
                        if let Some(tx) = reply {
                            let _ = tx.send(Ok(()));
                        }
                    }
                    Err(error) => {
                        eprintln!("[app-server] lead delivery failed: {error}");
                        reject(reply, &error.to_string());
                    }
                }
            }
        }
    }
    Ok(())
    }
    .await;

    // 进程即将退出：在 `teardown_threads` 主动取消在途 turn 之前冻结账本，
    // 避免 `persist_and_finish_turn` 把因关停被打断的运行中会话从
    // `active-sessions.json` 中误删，导致重启后无法自动续跑。
    active_ledger.freeze_for_teardown();

    // 显式释放断言，再拆项目 root。
    //
    // 顺序有讲究：`detach()` 会停掉本进程起的 daemon，那是「本进程还在干活」的
    // 最后证据。若断言在 detach 之后才由 `Drop` 释放，中间这段时间系统可能已经
    // 开始休眠流程。显式先 drop 让断言立刻消失。
    //
    // `PowerGuard::drop` 会置 `stop` 并 `join`；`join` 最长等 50ms（分段轮询，
    // 见 `power_guard::sleep_until_stop`），不会拖慢退出。
    drop(power_guard);
    drop(busy_sampler);

    // 设置观察收口：先停泵（它只读已发布快照），再让租约等线程真的退出。
    // 顺序反过来会让泵在租约释放后仍被唤醒一次，读到的是最后一个快照。
    if let Some(pump) = settings_changes.take() {
        pump.abort();
    }
    if let Some(lease) = settings_lease.take() {
        lease.shutdown().await;
    }

    // 会话收口:取消在途 turn 并等待它们收尾,再显式关闭每个会话去重后的
    // ProcessManager 与 McpManager（总耗时受 `TEARDOWN_TIMEOUT` 5 秒约束）。
    // 必须放在 `side_bridge` 与 `binding.detach()` 之前:旁支 runner 里的工具
    // 可能还握着项目 root 的资源,而 `Keep` 进程与 detached daemon 由 manager
    // 自身语义保留。
    teardown_threads(&mut threads, &mut turn_rx).await;

    // 旁支收口:先取消在途 RPC 任务,再让管理器把每个 runner 停干净(它要等
    // 核心任务真正 quiescent,所以必须 await)。顺序不能反——一个卡在父来源
    // 解析里的 `open` 若在收口之后才落地,会对着已经排空的管理器写一帧
    // 「打开成功」。放在 detached runtime 之前:runner 里的工具可能还握着项目
    // root 的资源。
    side_tasks.abort_all();
    while side_tasks.join_next().await.is_some() {}
    side_bridge.shutdown().await;

    // 进程退出前断开所有项目 root。同步调用:已经不在热路径上,而进程即将结束。
    for binding in attached_runtimes(&runtimes) {
        binding.detach();
    }

    outcome
}

/// 退出收尾里等待在途 turn 发出 `TurnEvent::Finished` 的独立上限。
///
/// 整个收尾（等 active turn + 关闭 manager）共用 [`crate::session::TEARDOWN_TIMEOUT`]；
/// 这里给等待 turn 阶段单独设上限，保证即使某个 turn 卡死不收尾，manager
/// 关闭仍至少保有 3 秒预算，不会被饿死成 `Duration::ZERO`。
const ACTIVE_TURN_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// app-server 退出时拆除活会话表。
///
/// drain `threads`,请求每个会话的 driver 取消在途 turn（使在途 `bash` future
/// 被 drop、其进程组随 `ProcessGroupGuard::drop` 收掉），并在
/// [`ACTIVE_TURN_WAIT_TIMEOUT`] 内等待这些 turn 的 `TurnEvent::Finished`
/// （driver 观测到取消、unwind 并 drop 工具 future 后才会发出——只发中断而不等，
/// driver 可能还没被 poll 到，`serve()` 就已返回），随后在
/// [`crate::session::TEARDOWN_TIMEOUT`] 的剩余预算内关闭会话去重后的
/// `ProcessManager` / `McpManager`。
/// `OnExitPolicy::Keep` 进程与 detached daemon 按设计保留。
pub(crate) async fn teardown_threads(
    threads: &mut HashMap<String, ThreadSession>,
    turn_rx: &mut mpsc::Receiver<TurnEvent>,
) {
    teardown_threads_within(
        threads,
        turn_rx,
        crate::session::TEARDOWN_TIMEOUT,
        ACTIVE_TURN_WAIT_TIMEOUT,
    )
    .await;
}

/// [`teardown_threads`] 的可调预算版本：`total` 是整段收尾上限，`turn_wait`
/// 是等待 active turn 收尾的子预算（调用方保证 `turn_wait <= total`）。
async fn teardown_threads_within(
    threads: &mut HashMap<String, ThreadSession>,
    turn_rx: &mut mpsc::Receiver<TurnEvent>,
    total: Duration,
    turn_wait: Duration,
) {
    let started = Instant::now();
    let deadline = started + total;
    let turn_deadline = started + turn_wait.min(total);
    let drained: Vec<(String, ThreadSession)> = threads.drain().collect();

    struct PendingTurn {
        thread_id: String,
        turn_id: String,
        interrupt_tx: mpsc::Sender<String>,
        sent: bool,
    }
    let mut pending: Vec<PendingTurn> = drained
        .iter()
        .filter_map(|(_, session)| {
            session.active_turn_id.clone().map(|turn_id| PendingTurn {
                thread_id: session.thread_id.clone(),
                turn_id,
                interrupt_tx: session.interrupt_tx.clone(),
                sent: false,
            })
        })
        .collect();

    let mut process_managers = Vec::new();
    let mut mcp_managers = Vec::new();
    for (_, session) in &drained {
        process_managers.push(Arc::clone(&session.process_manager));
        if let Some(mcp) = &session.mcp {
            mcp_managers.push(Arc::clone(mcp));
        }
    }

    // 等每个 active turn 发出 `Finished`，总耗时受共享预算约束。中断通道 `Full`
    // 时下一轮重试；`Closed` 说明 driver task 已经结束，没有在途 turn 可等。
    loop {
        pending.retain_mut(|turn| {
            if turn.sent {
                return true;
            }
            match turn.interrupt_tx.try_send(turn.turn_id.clone()) {
                Ok(()) => {
                    turn.sent = true;
                    true
                }
                Err(mpsc::error::TrySendError::Full(_)) => true,
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        if pending.is_empty() {
            break;
        }
        let remaining = turn_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            tracing::warn!(
                pending_turns = pending.len(),
                "timed out waiting for active turns to finish during teardown"
            );
            break;
        }
        // 短切片轮询：`Full` 的中断通道即使 driver 还没发 `Finished` 也能被重试。
        let slice = remaining.min(Duration::from_millis(50));
        match tokio::time::timeout(slice, turn_rx.recv()).await {
            Ok(Some(TurnEvent::Finished { thread_id, turn_id })) => {
                pending.retain(|turn| !(turn.thread_id == thread_id && turn.turn_id == turn_id));
            }
            Ok(Some(TurnEvent::FallbackPrompt { .. })) => {}
            Ok(None) => break,
            Err(_) => {}
        }
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    crate::session::close_managers_within(process_managers, mcp_managers, remaining).await;
    // 让 `drained` 活到 close 完成:中断发送端保持打开,driver 才看得到取消
    // 信号,而不是与关闭的通道赛跑。
    drop(drained);
}

/// 收口一个**由 driver 自行放弃**的 turn：清占位，并把状态恢复为 `Idle`。
///
/// 为什么不能只调 [`ThreadSession::finish_turn`]：driver 有四个「中途放弃本轮」的
/// 站点（写帧失败、反向请求序列化失败、发起客户端断连、checkpoint 清理失败），
/// 它们在发完 `finished_event` 后直接 `return`，**不经过**
/// `persist_and_finish_turn`（后者才是正常路径上置 Idle 的地方，
/// 见 `turn/persist.rs`）。只清 `active_turn_id` 会让状态停在 `Running` /
/// `AwaitingApproval`，而 `driver/mod.rs` 的 `busy_projects` 判据是
/// `active_turn_id.is_some() || status != Idle`——于是该会话被**永久**判定为忙：
/// `driver_tick` 不再认领它，空闲 runtime 回收永远等不到它，界面停在「运行中」。
///
/// 按身份回滚：占位仍属于 `turn_id` 才动状态，否则宁可什么都不做——另一个
/// 正在跑的 turn 不该被这一轮的收尾改成 Idle。
pub(crate) async fn complete_session_turn_async(
    threads: &mut std::collections::HashMap<String, crate::session::ThreadSession>,
    hub: &crate::broadcast::Broadcaster,
    thread_id: &str,
    turn_id: &str,
) -> bool {
    crate::server::turn::failure::rollback_turn(threads, hub, thread_id, turn_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::tests::{Harness, initialize};

    #[cfg(unix)]
    fn unix_pid_alive(pid: u32) -> bool {
        let rc = unsafe { libc::kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }

    /// `teardown_threads` 必须先等 active turn 发出 `TurnEvent::Finished`（即
    /// driver 观测到取消并 unwind 完），再关闭 manager；只发中断不等会让
    /// `serve()` 在 driver 被 poll 之前就返回。
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn teardown_threads_waits_for_active_turn_before_closing_managers() {
        use std::time::Instant;

        let project = tempfile::tempdir().unwrap();
        let held: Arc<yi_agent_tools::ProcessManager> =
            yi_agent_tools::ProcessManager::new(std::env::temp_dir());
        let mut session = crate::server::tests::tick_test_session(
            project.path(),
            "thread-a",
            crate::protocol::ThreadStatus::Running,
        );
        session.process_manager = Arc::clone(&held);
        session.active_turn_id = Some("turn-a".into());
        let (interrupt_tx, mut interrupt_rx) = mpsc::channel::<String>(8);
        session.interrupt_tx = interrupt_tx;
        let mut threads: HashMap<String, ThreadSession> = HashMap::new();
        threads.insert("thread-a".into(), session);

        let started = held
            .start(yi_agent_tools::ProcessStartOptions {
                command: "sleep 30".into(),
                name: None,
                cwd: None,
                env: Default::default(),
                on_exit: yi_agent_tools::OnExitPolicy::Kill,
                ready_pattern: None,
                ready_timeout_sec: None,
                prevent_idle_sleep: false,
            })
            .await
            .expect("start probe");
        let pid = started.pid.expect("probe pid");

        let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
        let teardown = tokio::spawn(async move {
            teardown_threads(&mut threads, &mut turn_rx).await;
        });

        // Simulate a driver that observes the interrupt but has not finished
        // unwinding yet.
        let (seen_tx, seen_rx) = oneshot::channel::<String>();
        let (release_tx, release_rx) = oneshot::channel::<()>();
        let driver = tokio::spawn(async move {
            let target = interrupt_rx.recv().await.expect("interrupt must arrive");
            let _ = seen_tx.send(target.clone());
            let _ = release_rx.await;
            let _ = turn_tx
                .send(TurnEvent::Finished {
                    thread_id: "thread-a".into(),
                    turn_id: target,
                })
                .await;
        });

        let target = tokio::time::timeout(crate::test_support::EVENT_WAIT, seen_rx)
            .await
            .expect("teardown must interrupt the active turn")
            .unwrap();
        assert_eq!(target, "turn-a");
        // Give the teardown task a bounded window to (wrongly) close the
        // manager while the turn has not reported `Finished` yet: the Kill
        // process must still be alive.
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            unix_pid_alive(pid),
            "manager must not be closed before the active turn finishes"
        );

        let _ = release_tx.send(());
        tokio::time::timeout(crate::test_support::EVENT_WAIT, teardown)
            .await
            .expect("teardown must finish once the turn reports Finished")
            .expect("teardown must not panic");
        driver.await.unwrap();

        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && unix_pid_alive(pid) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let alive = unix_pid_alive(pid);
        if alive {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
        let _ = held.shutdown().await;
        assert!(!alive, "manager must be closed after teardown completes");
    }

    /// 等待 active turn 的预算必须是独立的：某个 turn 卡死不收尾时，也不能
    /// 吃光整段收尾预算，导致 manager 拿不到关闭时间而留下 `Kill` 进程。
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn teardown_threads_keeps_manager_budget_when_a_turn_never_finishes() {
        let project = tempfile::tempdir().unwrap();
        let held: Arc<yi_agent_tools::ProcessManager> =
            yi_agent_tools::ProcessManager::new(std::env::temp_dir());
        let mut session = crate::server::tests::tick_test_session(
            project.path(),
            "thread-a",
            crate::protocol::ThreadStatus::Running,
        );
        session.process_manager = Arc::clone(&held);
        session.active_turn_id = Some("turn-a".into());
        let (interrupt_tx, mut interrupt_rx) = mpsc::channel::<String>(8);
        session.interrupt_tx = interrupt_tx;
        let mut threads: HashMap<String, ThreadSession> = HashMap::new();
        threads.insert("thread-a".into(), session);

        let started = held
            .start(yi_agent_tools::ProcessStartOptions {
                command: "sleep 30".into(),
                name: None,
                cwd: None,
                env: Default::default(),
                on_exit: yi_agent_tools::OnExitPolicy::Kill,
                ready_pattern: None,
                ready_timeout_sec: None,
                prevent_idle_sleep: false,
            })
            .await
            .expect("start probe");
        let pid = started.pid.expect("probe pid");

        let (turn_tx, mut turn_rx) = mpsc::channel::<TurnEvent>(8);
        // A driver that observes the interrupt but never reports `Finished`.
        let (seen_tx, seen_rx) = oneshot::channel::<String>();
        let driver = tokio::spawn(async move {
            let target = interrupt_rx.recv().await.expect("interrupt must arrive");
            let _ = seen_tx.send(target);
            let _hold = turn_tx;
            std::future::pending::<()>().await;
        });

        let teardown = tokio::spawn(async move {
            teardown_threads_within(
                &mut threads,
                &mut turn_rx,
                Duration::from_millis(800),
                Duration::from_millis(150),
            )
            .await;
        });
        tokio::time::timeout(crate::test_support::EVENT_WAIT, seen_rx)
            .await
            .expect("teardown must interrupt the active turn")
            .unwrap();

        // The turn waits only its own sub-budget, so the manager still gets
        // closed inside the total budget.
        tokio::time::timeout(Duration::from_secs(3), teardown)
            .await
            .expect("teardown must return within its total budget")
            .expect("teardown must not panic");

        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline && unix_pid_alive(pid) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let alive = unix_pid_alive(pid);
        if alive {
            unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        }
        let _ = held.shutdown().await;
        driver.abort();
        assert!(
            !alive,
            "manager must still be closed even when an active turn never finishes"
        );
    }

    /// 阻塞的 driver 探测（这里的假插件收到 `driver/next` 后故意不立刻应答）
    /// 绝不能把主循环卡住：探测在途时发一条 `ping`，响应必须在 3s 查询超时
    /// **之前**回来。
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn blocking_driver_probe_does_not_stall_concurrent_rpc_responses() {
        use std::io::{BufRead, BufReader, Write};

        let project = tempfile::tempdir().unwrap();
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(project.path());
        let manifests = layout.manifests_dir();
        std::fs::create_dir_all(&manifests).unwrap();
        let state_dir = layout.state_dir("slow-driver");
        std::fs::create_dir_all(&state_dir).unwrap();
        let document = json!({
            "name": "slow-driver",
            "command": "/nonexistent/slow-driver",
            "args": [],
            "switch_key": "slow_driver",
            "session_driver": true,
            "query_socket": "{state_dir}/slow-driver.sock",
        });
        let encoded = serde_json::to_string_pretty(&document).unwrap();
        std::fs::write(manifests.join("slow-driver.json"), &encoded).unwrap();
        let socket = yi_agent_supervisors::manifest::SupervisorManifest::parse(&encoded)
            .unwrap()
            .query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir)
            .unwrap()
            .unwrap();
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            accepted_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(10));
            let _ = stream.write_all(b"{\"type\":\"plugin.result\",\"value\":{\"action\":null}}\n");
        });

        let mut h = Harness::new();
        yi_agent_store::resident::require(h.resident_dir.path(), project.path(), "test-driver")
            .unwrap();
        initialize(&mut h).await;

        let accepted = tokio::task::spawn_blocking(move || {
            accepted_rx.recv_timeout(crate::test_support::EVENT_WAIT)
        })
        .await
        .expect("waiting for the fake plugin must not panic");
        accepted.expect("the 3s driver tick must query the resident plugin");

        h.send(&json!({"jsonrpc":"2.0","id":2,"method":"ping","params":{}}).to_string())
            .await;
        let reply = tokio::time::timeout(
            Duration::from_secs(2),
            h.read_matching(64, |v| v.get("id") == Some(&json!(2))),
        )
        .await
        .expect("the main loop must answer ping while the driver probe is blocked");
        assert_eq!(reply["result"], json!({ "ok": true }), "{reply}");

        release_tx.send(()).unwrap();
        server.join().unwrap();
        h.shutdown().await;
    }
}
