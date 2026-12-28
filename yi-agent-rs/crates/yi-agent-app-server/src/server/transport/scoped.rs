//! scoped / relay / stdio 三种 serve 入口。

use crate::pairing::PairingState;
use crate::protocol::Scope;
use crate::workspace_index::WorkspaceIndex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};
use yi_agent_runtime::config::RuntimeConfig;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::server::{
    BuiltAgent, ClientInitialized, ClientScopes, PERMISSION_TIMEOUT, ProjectRuntimes,
    RuntimeAttachments, ThreadRoots, cleanup_legacy_watchman_on_startup, install_device_registry,
    instance_home_dir, migrate_legacy_model_keys_on_startup,
    migrate_legacy_resident_requests_on_startup, production_factory_with_binding, pump_stdout,
    read_lines, serve, skills_home_dir, spawn_resident_watch_loop,
};

/// 退出收尾时等待 stdout 出口泵排空已入队帧的上限。
/// 正常 EOF 下毫秒级完成；仅当对端 stdout 管道卡死时触发超时强停，防止进程挂死。
const STDOUT_PUMP_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// 显式开启局域网直连（绑 `0.0.0.0`）的环境变量名。
///
/// 默认只绑 `127.0.0.1`：桌面与中继桥都走环回，无需对整个局域网开放入站口。
/// 仅当进程环境里显式设成真值（`1`/`true`/`yes`/`on`，大小写不敏感）时才恢复
/// `0.0.0.0` 监听，并让 `initialize` 下发 `lanUrls`。
const LAN_DIRECT_OPT_IN_ENV: &str = "YI_AGENT_LAN_DIRECT";

/// 解析 LAN 直连 opt-in 的原始值（纯函数，便于单测，不触碰进程环境）。
fn lan_direct_opt_in_value(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|value| value.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

/// 当前进程是否显式开启了 LAN 直连。
fn lan_direct_opt_in() -> bool {
    lan_direct_opt_in_value(std::env::var(LAN_DIRECT_OPT_IN_ENV).ok().as_deref())
}

/// 按 opt-in 状态绑定 WS 前端 listener：默认 `127.0.0.1:0`，显式开启 LAN 直连
/// 时才走既有的 `0.0.0.0` 绑定（默认端口 + 占用回退）。
async fn bind_ws_relay_listener(lan_direct: bool) -> std::io::Result<tokio::net::TcpListener> {
    if lan_direct {
        crate::lan_direct::bind_lan_ws_listener(crate::lan_direct::DEFAULT_LAN_WS_PORT).await
    } else {
        tokio::net::TcpListener::bind(("127.0.0.1", 0)).await
    }
}

/// 在有限预算内等待 stdout 出口泵排空并退出。
///
/// 返回 `true` 表示泵已正常结束（已入队帧全部写出）；`false` 表示预算内仍未
/// 结束，已 `abort()` 该任务——对端管道被卡死时不能让它拖住进程退出。
async fn drain_stdout_pump(mut pump: tokio::task::JoinHandle<()>, timeout: Duration) -> bool {
    if tokio::time::timeout(timeout, &mut pump).await.is_ok() {
        true
    } else {
        tracing::warn!(
            timeout_ms = timeout.as_millis() as u64,
            "stdout pump did not drain within shutdown budget; aborting"
        );
        pump.abort();
        false
    }
}

/// app-server 入口:在 stdio(或任意读写流)上跑 JSON-RPC 主循环。
///
/// `cfg` 同时用于 `config/read` 响应与(每个 thread 的)`bootstrap_agent`。
pub async fn run<R, W>(reader: R, writer: W, cfg: RuntimeConfig) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    run_with_binding(reader, writer, cfg, None).await
}

/// [`run`]，并把进程级运行期设置绑定交给该进程创建的每个会话。
///
/// 生产入口用它：`None` 与历史行为逐字一致（静态装配），`Some` 则让保存后的
/// 运行参数对**已存在**的会话在下一次安全执行点生效。
pub async fn run_with_binding<R, W>(
    reader: R,
    writer: W,
    cfg: RuntimeConfig,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let workspaces = Arc::new(WorkspaceIndex::new(crate::workspace_index::default_path()));
    // 配对状态(配对码 + 设备表)与 workspace 索引同位构造:主循环持有同一个
    // `Arc`,故 `pair/create` 铸出的码与 `device/list` / `device/revoke` 读写的
    // 是**同一张**设备表。`run` 的公开签名不因此改变。
    let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
        crate::device_store::default_path(),
    )));
    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let thread_roots: ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
    // A fallback, not a policy: resolution failing (unset HOME) would otherwise
    // make the whole server fail to start. Resident RPCs then register into a
    // directory nobody lists from, which is the same as having no resident need
    // — better than losing every unrelated RPC.
    let resident_dir = yi_agent_store::resident::default_dir().unwrap_or_default();
    // 会话期自愈:app 打开期间后台每 ~30s 重新确保每个登记项目都有活着的 daemon。
    // 只在生产入口启动;`serve_stdio`/`serve_scoped` 不装,故单元测试永远不会拉起
    // 真实进程。传入已算好的 `resident_dir`,循环内不重读 HOME。
    spawn_resident_watch_loop(resident_dir.clone());
    // 主题句柄:`ui/settings/read|write` 与每个 thread 的 `set_theme` 工具共用。
    // 工厂闭包 `'static`,拿不到主循环里的 `theme`;先克隆一份专供工厂。
    let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
    let theme_for_factory = theme.clone();
    crate::translate::set_inference_telemetry_enabled(
        crate::settings_store::load_inference_telemetry_enabled(&cfg.workdir),
    );
    crate::preview_gate::set_live_preview_enabled(crate::settings_store::load_live_stage_enabled(
        &cfg.workdir,
    ));
    crate::ces_demo_gate::set_ces_demo_enabled(crate::settings_store::load_ces_demo_enabled(
        &cfg.workdir,
    ));
    // 清单按指纹跟随 `models.json`:运行期改条目,新建 thread 立刻用上新值。
    let catalog =
        yi_agent_runtime::models::CatalogWatcher::new(yi_agent_runtime::models::models_path());
    // 启动期把存量 `.env` 模型键收边进清单（一次性、幂等）。
    migrate_legacy_model_keys_on_startup();
    // 启动期把旧登记表导入通用常驻登记（一次性、幂等；失败只 warn）。
    migrate_legacy_resident_requests_on_startup(&resident_dir);
    // 启动期静默清理历史后台值守 LaunchAgent（一次性、幂等；非阻塞；失败只 warn）。
    cleanup_legacy_watchman_on_startup();
    serve_stdio(
        reader,
        writer,
        cfg.clone(),
        PERMISSION_TIMEOUT,
        workspaces,
        pairing,
        Arc::new(crate::broadcast::Broadcaster::new()),
        RuntimeAttachments {
            runtimes,
            thread_roots,
            models_path: yi_agent_runtime::models::models_path(),
            websearch_path: yi_agent_tools::websearch_path(),
            settings_path: yi_agent_runtime::settings::settings_path(),
            // 本进程的绑定:内嵌项目 daemon 的 worker 工厂据此跟随保存。
            live_settings: binding.clone(),
            // 开关。生产构造点共用同一个入口，避免各写一份「怎么算」。
            lead_gate: crate::lead_gate::from_process_environment(),
            peer_inbox: crate::peer_messaging::PeerInbox::new(),
            peer_gate: crate::peer_gate::from_process_environment(),
            persistent_gate: crate::persistent_gate::from_process_environment(),
            side_gate: Arc::new(crate::side_gate::from_process_environment),
            kanban_gate: Arc::new(crate::kanban_gate::from_process_environment),
            // 引导读写的全局文件。生产 = 真实的 `~/.yi-agent`;测试由 harness
            // 注入隔离 tempdir。HOME 缺失回退空路径,与 `resident_dir` 同一策略。
            onboarding_preferences_path: instance_home_dir().join("preferences.json"),
            resident_dir,
            skills_home: skills_home_dir(),
            live_side_parents: None,
            side_bridge: None,
            theme,
            git_diff: crate::git_diff_tool::GitDiffHandle::new(),
            view_frames: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            // 进程一条组长信箱,由 `serve` 的主循环消费。
            lead_inbox: crate::lead::LeadInbox::new(),
            lead_action_inbox: crate::lead::LeadActionInbox::new(),
        },
        production_factory_with_binding(cfg, theme_for_factory, catalog, binding),
    )
    .await
}
/// 合并入口:`app-server --listen stdio:// --relay <url>` 用。
///
/// 与 [`run`] 同构(自建 workspaces/pairing/attachments/factory —— `RuntimeAttachments`
/// 与 `production_factory` 是 crate 私有的,故本函数**自包含**,供二进制 crate
/// 直接调用),差别只在多接一条环回 ws 前端 + 中继客户端:
///
/// - stdio 客户端仍是 `ClientId = local`、`Scope::Admin`(桌面 GUI,全权);
/// - 经环回 ws 接入的手机是 `ws-<uuid>`、`Control`(与直连 ws 时行为一致);
/// - 二者**共用同一个** `serve()` 与同一套 hub / `threads` / `client_scopes`,故
///   任一侧的 turn 事件、审批请求、状态通知都扇出到双方(spec §2.1)。
///
/// 环回 listener 绑 `127.0.0.1:0`,中继客户端是**出站**连接,故网络路径上没有
/// 新增暴露面;环回 ws 仍需 token(本函数用共享 `pairing` 取一枚
/// `seed_local_device("relay-bridge")` 凭据交中继客户端;该取法按名字**幂等**,
/// 重启不会重复落表)。stdio EOF(桌面退出)⇒
/// `serve()` 返回 ⇒ 整个合并会话优雅退出(spec §3.2 不变量 4)。
pub async fn serve_stdio_with_relay<R, W>(
    reader: R,
    writer: W,
    cfg: RuntimeConfig,
    relay_url: String,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    serve_stdio_with_relay_and_binding(reader, writer, cfg, relay_url, None).await
}

/// [`serve_stdio_with_relay`]，并把进程级运行期设置绑定交给每个会话。
///
/// `None` 与历史行为逐字一致；生产入口传 `Some`，使保存的运行参数对已存在的
/// 会话也生效（与 [`run_with_binding`] 同一契约，只是这一条路径还多接一条环回
/// ws 前端）。
pub async fn serve_stdio_with_relay_and_binding<R, W>(
    reader: R,
    writer: W,
    cfg: RuntimeConfig,
    relay_url: String,
    binding: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let workspaces = Arc::new(WorkspaceIndex::new(crate::workspace_index::default_path()));
    let pairing = Arc::new(PairingState::new(crate::device_store::DeviceStore::new(
        crate::device_store::default_path(),
    )));
    let runtimes: ProjectRuntimes = Arc::new(StdMutex::new(HashMap::new()));
    let thread_roots: ThreadRoots = Arc::new(StdMutex::new(HashMap::new()));
    let resident_dir = yi_agent_store::resident::default_dir().unwrap_or_default();
    // 与 `run` 一致:本函数是合一模式的生产入口,故同样在会话期自愈地确保
    // 各登记项目有一枚活着的 daemon(桌面经 `--relay` 启动时不应丢掉该保障)。
    spawn_resident_watch_loop(resident_dir.clone());
    let theme = crate::theme_tool::ThemeHandle::new(cfg.workdir.clone());
    let theme_for_factory = theme.clone();
    crate::translate::set_inference_telemetry_enabled(
        crate::settings_store::load_inference_telemetry_enabled(&cfg.workdir),
    );
    crate::preview_gate::set_live_preview_enabled(crate::settings_store::load_live_stage_enabled(
        &cfg.workdir,
    ));
    crate::ces_demo_gate::set_ces_demo_enabled(crate::settings_store::load_ces_demo_enabled(
        &cfg.workdir,
    ));
    // 与 `run` 一致:清单按指纹跟随 `models.json`,工厂逐会话取当前值。
    let catalog =
        yi_agent_runtime::models::CatalogWatcher::new(yi_agent_runtime::models::models_path());
    // 与 `run` 一致:启动期做一次性 `.env` → 清单迁移。
    migrate_legacy_model_keys_on_startup();
    // 与 `run` 一致:启动期把旧登记表导入通用常驻登记(一次性、幂等)。
    migrate_legacy_resident_requests_on_startup(&resident_dir);
    // 与 `run` 一致:启动期静默清理历史后台值守 LaunchAgent(非阻塞、幂等)。
    cleanup_legacy_watchman_on_startup();
    // 默认只监听 `127.0.0.1`：同一个前端服务中继桥的环回连接即可，无需把入站
    // 口暴露给整个局域网。只有显式 opt-in（[`LAN_DIRECT_OPT_IN_ENV`]）才恢复
    // `0.0.0.0` 监听并由 `initialize` 下发 `lanUrls`。准入不变——每条入站连接
    // 照样过 `PairingState::authenticate`。
    let listener = bind_ws_relay_listener(lan_direct_opt_in()).await?;
    serve_scoped_core(
        reader,
        writer,
        cfg.clone(),
        PERMISSION_TIMEOUT,
        workspaces,
        pairing,
        Arc::new(crate::broadcast::Broadcaster::new()),
        RuntimeAttachments {
            runtimes,
            thread_roots,
            models_path: yi_agent_runtime::models::models_path(),
            websearch_path: yi_agent_tools::websearch_path(),
            settings_path: yi_agent_runtime::settings::settings_path(),
            // 本进程的绑定:内嵌项目 daemon 的 worker 工厂据此跟随保存。
            live_settings: binding.clone(),
            // 开关。生产构造点共用同一个入口，避免各写一份「怎么算」。
            lead_gate: crate::lead_gate::from_process_environment(),
            peer_inbox: crate::peer_messaging::PeerInbox::new(),
            peer_gate: crate::peer_gate::from_process_environment(),
            persistent_gate: crate::persistent_gate::from_process_environment(),
            side_gate: Arc::new(crate::side_gate::from_process_environment),
            kanban_gate: Arc::new(crate::kanban_gate::from_process_environment),
            // 引导读写的全局文件。生产 = 真实的 `~/.yi-agent`;测试由 harness
            // 注入隔离 tempdir。HOME 缺失回退空路径,与 `resident_dir` 同一策略。
            onboarding_preferences_path: instance_home_dir().join("preferences.json"),
            resident_dir,
            skills_home: skills_home_dir(),
            live_side_parents: None,
            side_bridge: None,
            theme,
            git_diff: crate::git_diff_tool::GitDiffHandle::new(),
            view_frames: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            // 进程一条组长信箱,由 `serve` 的主循环消费。
            lead_inbox: crate::lead::LeadInbox::new(),
            lead_action_inbox: crate::lead::LeadActionInbox::new(),
        },
        production_factory_with_binding(cfg, theme_for_factory, catalog, binding),
        // 桌面 = Admin(与 `run`/`serve_stdio` 的 stdio 注册完全一致)。
        Scope::Admin,
        Some(listener),
        Some(relay_url),
    )
    .await
}
/// stdio 传输的接线:注册唯一 `local` 客户端,起读写泵,再进传输无关的 `serve`。
///
/// 主循环不再持有 reader/writer;`read_lines` 与 `pump_stdout` 各自独占一条流,
/// 只与主循环交换 channel 消息(均 cancel-safe)。退出前摘除 `local` 客户端并
/// 等待出口泵排空,保证最后一个响应总能写出。
///
/// stdio 就是桌面:注册为 `local` + `Scope::Admin`,保留全部能力。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_stdio<R, W, F>(
    reader: R,
    writer: W,
    cfg: RuntimeConfig,
    permission_timeout: Duration,
    workspaces: Arc<WorkspaceIndex>,
    pairing: Arc<PairingState>,
    hub: Arc<crate::broadcast::Broadcaster>,
    attachments: RuntimeAttachments,
    build_agent: F,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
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
    serve_scoped(
        reader,
        writer,
        cfg,
        permission_timeout,
        workspaces,
        pairing,
        hub,
        attachments,
        build_agent,
        // 桌面 stdio 是 Admin:所有既有 RPC 行为不变。
        Scope::Admin,
    )
    .await
}

pub(crate) fn parse_relay_url(relay_url: &str) -> anyhow::Result<(String, String)> {
    yi_agent_relay::parse_relay_parts(relay_url)
}
/// 与 [`serve_stdio`] 逐字节相同,只多一个 `client_scope`。
///
/// 存在的唯一理由是让"低权客户端的门禁"可测:测试经 `Harness::with_scope`
/// 以 `Control` 注册那个 `local` 客户端。生产路径上 `serve_stdio` 传
/// `Scope::Admin`,`run` 与 `serve_stdio` 的公开签名都不因此改变。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_scoped<R, W, F>(
    reader: R,
    writer: W,
    cfg: RuntimeConfig,
    permission_timeout: Duration,
    workspaces: Arc<WorkspaceIndex>,
    pairing: Arc<PairingState>,
    hub: Arc<crate::broadcast::Broadcaster>,
    attachments: RuntimeAttachments,
    build_agent: F,
    client_scope: Scope,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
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
    // `None` = 纯 stdio:不挂 ws 前端、不起中继,行为与改造前**逐字节一致**。
    serve_scoped_core(
        reader,
        writer,
        cfg,
        permission_timeout,
        workspaces,
        pairing,
        hub,
        attachments,
        build_agent,
        client_scope,
        None,
        None,
    )
    .await
}
/// stdio(+ 可选环回 ws / 中继)的共享实现。
///
/// `listener` 为 `None` 时就是纯 stdio([`serve_scoped`] / [`serve_stdio`]),此时
/// 不建任何 ws/中继接线,行为与改造前逐字节一致;为 `Some` 时,stdio 的 `local`
/// 与每条环回 ws 连接**共用同一个** `serve()`、同一套 hub/scopes/threads。
///
/// 本节点的唯一不变量:**恰好一个 `serve(...)` 调用**。两条前端都只是往同一个
/// `inbound_tx` 灌帧、把出站登记进同一个 hub。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn serve_scoped_core<R, W, F>(
    reader: R,
    writer: W,
    cfg: RuntimeConfig,
    permission_timeout: Duration,
    workspaces: Arc<WorkspaceIndex>,
    pairing: Arc<PairingState>,
    hub: Arc<crate::broadcast::Broadcaster>,
    attachments: RuntimeAttachments,
    build_agent: F,
    client_scope: Scope,
    listener: Option<tokio::net::TcpListener>,
    relay_url: Option<String>,
) -> anyhow::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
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
    let local = crate::broadcast::ClientId::local();
    // 可靠登记:stdio 只有这一条出站流,广播的背压**不得**摘除它。桌面 host
    // 一旦来不及读 stdout,旧的 lossy `broadcast` 会把它当慢消费者摘掉,主循环
    // 随即写响应失败、sidecar 以错误退出——用户看到的就是「打开很多页面后
    // broken pipe (os error 32)」。真正断连由 `pump_stdout` 写失败时显式摘除。
    let outbound = hub.register_reliable(local.clone());
    // channel 里携带 `Result`,区分「读到一行」「EOF(channel 关闭)」与
    // 「读/传输错误」。若不区分,超大帧或 broken pipe 会被误当成干净 EOF。
    let (inbound_tx, inbound_rx) =
        mpsc::channel::<(crate::broadcast::ClientId, anyhow::Result<String>)>(64);
    let pump = tokio::spawn(pump_stdout(
        outbound,
        writer,
        Arc::clone(&hub),
        local.clone(),
    ));
    // stdio EOF 的观察者(仅合并模式需要,理由见下方 oneshot 的注释)。
    let merged = listener.is_some();
    let (stdio_eof_tx, stdio_eof_rx) = tokio::sync::oneshot::channel::<()>();
    // `read_lines` 独占 reader,并把 stdio 读端「结束」经 oneshot 转成主循环可
    // `select!` 的事件(纯 stdio 下传 `None`,行为与改造前一致)。
    tokio::spawn(read_lines(
        reader,
        local.clone(),
        inbound_tx.clone(),
        if merged { Some(stdio_eof_tx) } else { None },
        Arc::clone(&hub),
    ));
    // scope 随连接登记一次;主循环按 `client` id 查它。stdio 会话只此一条,故
    // 传入的表就是一张只装 `local` 的注册表(与 ws 的动态注册同型,便于共享)。
    let client_scopes: ClientScopes =
        Arc::new(Mutex::new(HashMap::from([(local.clone(), client_scope)])));
    let client_initialized: ClientInitialized = Arc::new(Mutex::new(HashMap::new()));

    // ---------- 合并模式:把一条环回 ws 前端(与可选的中继客户端)接到同一个
    // `serve()` 上。`listener` 为 `None` 时以下整块都跳过,纯 stdio 因此与改造前
    // 一致。 ----------
    //
    // stdio EOF 的观察者:合并后入站 channel 至少还有 ws 前端一只 sender,单靠
    // `recv() == None` 已无法感知 stdio 读端关闭。桌面关闭(EOF)必须整进程退出
    // ——spec §3.2 不变量 4「桌面关了,手机没东西可控」。故 `read_lines` 结束时
    // 经 oneshot 通知主循环,后者据此 `break`;`serve` 返回后 `inbound_rx` 被丢弃,
    // 仍在灌帧的前端(ws / 中继)随之收尾。纯 stdio 下 `stdio_eof_rx` 为 `None`,
    // `select!` 该分支 `pending`,EOF 仍由 channel 关闭感知(与改造前一致)。
    let mut stdio_eof_rx = if merged {
        Some(Box::pin(stdio_eof_rx))
    } else {
        None
    };
    let mut frontend: Option<tokio::task::JoinHandle<anyhow::Result<()>>> = None;
    let mut relay_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>> = None;
    // 只有监听在非环回地址上时才有「同局域网可直连」这回事；纯环回监听（测试、
    // 旧的 stdio-only 路径）保持 `None`，`initialize` 因此不下发 `lanUrls`。
    let mut lan_ws_port: Option<u16> = None;
    if let Some(listener) = listener {
        // 监听地址:中继客户端要用它的**端口**拼本地 ws URL。listener 随后被 move
        // 进前端,故先取地址。
        let addr = listener.local_addr()?;
        if !addr.ip().is_loopback() {
            lan_ws_port = Some(addr.port());
        }
        // 每进程一张「设备 id → ws ClientId」表。本进程只会有一条 ws 前端(stdio
        // 或纯 ws 二选一),故与 `serve_ws_inner` 一样经进程级句柄安装即可。
        let device_clients = install_device_registry(Arc::new(StdMutex::new(HashMap::new())));
        // axum 前端:握手鉴权、升级后把每条连接登记为 `ws-<uuid>`/Control,并把
        // 帧灌进**同一个** `inbound_tx`、把出站登记进**同一个** hub。
        // 浏览器入口默认开启同源校验：跨站页面不得驱动 `/ws` 的配对兑换与
        // token 认证握手。原生客户端不带 `Origin`，按同源放行。
        frontend = Some(crate::ws::attach_ws_frontend_with_options(
            listener,
            Arc::clone(&hub),
            inbound_tx.clone(),
            Arc::clone(&client_scopes),
            Arc::clone(&client_initialized),
            device_clients,
            Arc::clone(&pairing),
            crate::ws::WsFrontendOptions {
                require_same_origin: true,
            },
            None,
        ));
        // 中继客户端是 **outbound** 连接,不新增入站端口。仅在给了 `relay_url` 时
        // 才起(生产路径);单测传 `None`,自己用共享 `pairing` 铸出的 token 连前端。
        if let Some(relay_url) = relay_url.as_deref() {
            let (relay_base, session) = parse_relay_url(relay_url)?;
            let relay = url::Url::parse(&relay_base)
                .map_err(|e| anyhow::anyhow!("invalid relay url `{relay_base}`: {e}"))?;
            // 监听在 `0.0.0.0:<port>` 时 `addr.ip()` 是未指定地址，不能作为连接
            // 目标；本机中继桥一律拨 `127.0.0.1:<port>`。
            let app_server_ws = url::Url::parse(&format!("ws://127.0.0.1:{}/ws", addr.port()))
                .expect("loopback ws url");
            // 本机中继桥的凭据:与桌面共用同一个 `pairing`,取一枚 Control 设备
            // (等价于本机走一次正常配对),交中继客户端带进 `?token=`。**不**把环回
            // ws 改成免认证——那会削弱「准入即认证」。该取法按名字幂等:同名已铸过
            // 即复用同一台设备,故每次 `--relay` 启动不会新增永久凭据。
            let local_token = pairing.seed_local_device("relay-bridge");
            relay_task = Some(tokio::spawn(async move {
                yi_agent_relay::run_client(relay, app_server_ws, session, local_token).await
            }));
        }
    }

    // 原 `inbound_tx` 在这里就必须丢弃:此后入站 channel 的 sender 只剩
    // `read_lines`(及合并模式下的 ws 前端)。否则它一直被本函数持有,stdio EOF
    // 后 channel 永不关闭,主循环的 `recv()` 拿不到 `None`,优雅退出被拖住。
    drop(inbound_tx);

    let result = serve(
        inbound_rx,
        Arc::clone(&hub),
        cfg,
        permission_timeout,
        workspaces,
        pairing,
        attachments,
        build_agent,
        client_scopes,
        client_initialized,
        stdio_eof_rx.take(),
        lan_ws_port,
    )
    .await;
    // `serve` 返回(EOF 或传输错误)后主循环不再产出帧。摘除 `local` 客户端会
    // 关闭它的出站 channel;出口泵先把队列里已入队的帧全部写出、再因 channel
    // 关闭退出,故必须等它——否则 EOF 前刚入队的最后一个响应会随进程退出而丢失
    // (与改造前「写完才结束」的 stdio 语义不符)。等待有上限:对端 stdout 管道
    // 真被卡死时,超过 `STDOUT_PUMP_DRAIN_TIMEOUT` 就 abort 出口泵,保证
    // `serve_stdio*` 一定能返回,不拖死进程退出。
    hub.unregister(&local);
    let _ = drain_stdout_pump(pump, STDOUT_PUMP_DRAIN_TIMEOUT).await;
    // 合并模式收尾:stdio EOF(桌面退出)或前端出错后,前端监听任务与中继客户端
    // 都必须停——二者都是 spawn 出的**独立**任务(tokio 在 JoinHandle drop 时不
    // 取消),不显式 abort 就会继续 accept/重连。
    if let Some(frontend) = frontend {
        frontend.abort();
    }
    if let Some(relay_task) = relay_task {
        relay_task.abort();
    }
    result
}

#[cfg(test)]
mod drain_tests {
    use super::*;

    #[tokio::test]
    async fn drain_stdout_pump_completes_within_timeout() {
        let pump = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
        });
        assert!(
            drain_stdout_pump(pump, Duration::from_secs(1)).await,
            "normal stdout pump should finish cleanly within timeout"
        );
    }

    #[test]
    fn lan_direct_opt_in_only_accepts_explicit_truthy_values() {
        for raw in [
            Some("1"),
            Some("true"),
            Some(" TRUE "),
            Some("yes"),
            Some("On"),
        ] {
            assert!(
                lan_direct_opt_in_value(raw),
                "{raw:?} must enable LAN direct"
            );
        }
        for raw in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("off"),
            Some("nope"),
        ] {
            assert!(
                !lan_direct_opt_in_value(raw),
                "{raw:?} must stay loopback-only"
            );
        }
    }

    #[tokio::test]
    async fn default_ws_relay_listener_binds_loopback_only() {
        let listener = bind_ws_relay_listener(false).await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(
            addr.ip().is_loopback(),
            "default listener must be loopback, got {addr}"
        );
        assert_ne!(addr.port(), 0);
    }

    #[tokio::test]
    async fn drain_stdout_pump_aborts_stalled_pump_after_timeout() {
        let pump = tokio::spawn(async {
            std::future::pending::<()>().await;
        });
        let started = std::time::Instant::now();
        let drained = drain_stdout_pump(pump, Duration::from_millis(50)).await;
        assert!(!drained, "stalled stdout pump must time out and be aborted");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "drain_stdout_pump must return promptly after timeout"
        );
    }
}
