//! RPC 方法到域 handler 的分派。每个域一个子模块,`server.rs` 只留 transport
//! 与主循环。
//!
//! 背景:`serve()` 里的 `match method.as_str()` 曾把 62 个域方法的内联臂全部
//! 堆在一个 3,000 余行的函数里,新 handler 无处可放。Task 3 把这些臂按域搬进
//! 本模块的子模块,**逐字搬移**(只改状态的取名路径),`serve()` 只保留
//! `initialize`、transport 与兜底 `_ =>`。
//!
//! 为什么 handler 不是纯 `-> Result<Value>` 函数:这些臂在应答时直接写传输层
//! (`write_response(&hub, &client, ...)` 在搬移前出现 189 次 —— 188 次在域臂内,
//! 第 189 次在兜底 `_ =>` 臂),并且靠 `continue` 结束本轮循环(125 次)。故每个
//! handler 收一份 [`AppState`],借到主循环的局部量与响应出口,并返回一个
//! [`Flow`] 告诉 `serve()` 该不该 `continue`。

// 域子模块:每个模块承载一个域,臂体逐字搬移自 `serve()` 的 dispatch。
pub(crate) mod agent;
pub(crate) mod chatgpt_auth;
pub(crate) mod flags;
pub(crate) mod fs;
pub(crate) mod image;
pub(crate) mod kanban;
pub(crate) mod mcp;
pub(crate) mod model;
pub(crate) mod onboarding;
pub(crate) mod pair;
pub(crate) mod peer;
pub(crate) mod preview;
pub(crate) mod process;
pub(crate) mod resident;
pub(crate) mod settings;
pub(crate) mod side;
pub(crate) mod skill;
pub(crate) mod thread;
pub(crate) mod turn;
pub(crate) mod ui;
pub(crate) mod websearch;
pub(crate) mod workspace;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use tokio::sync::mpsc;
use yi_agent_runtime::config::RuntimeConfig;

use crate::broadcast::{Broadcaster, ClientId};
use crate::pairing::PairingState;
use crate::protocol::{RequestId, RpcError, Scope};
use crate::session::ThreadSession;
use crate::theme_tool::ThemeHandle;
use crate::workspace_index::WorkspaceIndex;

/// 某个会话的生效配置的脱敏视图(`config/read` 带 `threadId` 时的响应)。
///
/// 解析顺序与建 agent 时一致:会话模型覆盖(活会话以 `ThreadSession.model` 为准,
/// 冷会话按 meta 的 `model_ref`)→ 整包注入 → 清单默认;`workdir` 取会话 cwd;
/// `yolo` 取会话的权限档(活会话看运行期开关,冷会话看落盘的 `permission_mode`)。
///
/// 这样卡片显示的 provider / model / api_url / workdir / yolo 就是该会话**实际
/// 会用**的那些,而不是 sidecar 启动快照。
pub(crate) fn thread_config_view(
    cfg: &RuntimeConfig,
    threads: &HashMap<String, ThreadSession>,
    workspaces: &WorkspaceIndex,
    models_path: &Path,
    thread_id: &str,
    cwd: &Path,
) -> serde_json::Value {
    let catalog = yi_agent_runtime::models::load_catalog_from(models_path);
    let store = crate::server::store_lookup(threads, workspaces, cfg, thread_id);
    // 只读 meta：这里不需要对话历史，`load` 会把整份 jsonl 解析一遍。
    let meta = store.read_meta(thread_id).ok().flatten();
    let session = threads.get(thread_id);

    let model_ref = meta.as_ref().and_then(|m| m.model_ref.clone());
    let mut effective =
        yi_agent_runtime::models::resolve_effective(cfg, &catalog, model_ref.as_deref());
    let live_model = session
        .map(|s| s.model.as_str())
        .filter(|model| !model.is_empty());

    // 活会话的 `model` 是**实际在跑**的串(`thread/start`/`thread/setModel` 都以
    // `agent.config().model` 回填)。它与按 meta 解析出的串不一致时,以实际模型
    // 为准并重新按「模型串匹配的条目」解析 provider / api_url,避免出现
    // 「model 是 A 家的、api_url 是 B 家的」这种自相矛盾的卡片。
    let model = match live_model {
        Some(model) => {
            if model != effective.model
                && let Some(entry) = catalog.models.iter().find(|entry| entry.model == model)
            {
                effective = yi_agent_runtime::models::resolve_effective(
                    cfg,
                    &catalog,
                    Some(entry.name.as_str()),
                );
            }
            model.to_string()
        }
        None if !effective.model.is_empty() => effective.model.clone(),
        None => meta.as_ref().map(|m| m.model.clone()).unwrap_or_default(),
    };

    let yolo = match session {
        Some(s) => s.yolo.get(),
        None => meta
            .as_ref()
            .is_some_and(|m| m.permission_mode == crate::thread_store::ThreadMode::Yolo),
    };

    effective.redacted_view_for_session(cwd, &model, yolo)
}

use yi_agent_subagent::thread_root::ThreadRoot;

/// 项目的共享 runtime 登记表(按 canonical cwd 键)。与 `server.rs` 里的私有
/// `type ProjectRuntimes` 是**同一个**类型(同一个 `Arc<StdMutex<HashMap<..>>>`),
/// 在对齐处互换无碍。`agent/*` 与 `thread/*` 的臂把它转发给 daemon 查询 helper
/// (`socket_for_thread` 等)。
pub(crate) type ProjectRuntimes = crate::server::ProjectRuntimes;

/// 每会话自身的 root 表(建在项目共享 binding 之上)。同 [`ProjectRuntimes`],
/// 与 `server.rs` 的同名私有别名是同一个类型。
pub(crate) type ThreadRoots = Arc<StdMutex<HashMap<String, Arc<ThreadRoot>>>>;

/// 会话 agent 工厂:`serve()` 的 `build_agent` 参数。`thread/start`(建新 agent)与
/// `thread/resume`(按历史重建)两个臂各调用一次。
///
/// 存的是**裸 trait 对象引用**而非 `&F`:AppState 刻意不带泛型参数(13 个域的
/// `handle` 签名必须一致),而 `&F` 恰好在 `app_state!()` 那一个调用点自动 unsize
/// 成 `&dyn Fn(..)` —— 同一个工厂、同一个调用,中间没有转接层。
pub(crate) type BuildAgent<'a> = &'a (
        dyn Fn(
    Option<yi_agent_core::Session>,
    &Path,
    crate::thread_store::ThreadMode,
    &crate::server::SessionAssembleContext,
) -> anyhow::Result<crate::server::BuiltAgent>
            + Send
            + Sync
    );

/// 一个域 handler 的返回值:是否已经处理完本轮请求。
///
/// 搬移前,域臂用 `continue` 结束本轮主循环。搬出后 handler 不能再影响外层
/// 循环,于是把这个意图变成显式的返回值,由 `serve()` 翻译回同一个动作:
///
/// - [`Flow::Continue`] —— 本域已应答/已处理,**主循环回下一轮**(= 搬移前的
///   `continue`)。已搬移的域在 `serve()` 里被无条件翻成 `continue`。
/// - [`Flow::Unknown`] —— 方法不在本域内(域内 `_` 兜底)。`serve()` 据此把请求
///   交回**原始** `_ =>` dispatch,`method_not_found` 的响应逐字节不变。
///
/// 域臂里没有 `break`;主循环体内仅有的 3 处 `break` 都在臂**内层**的 `for`
/// 循环里(如 `thread/resume` 的重放块),搬移后仍是内层循环的 `break`,故本
/// 信号无须 `Break` 变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    /// 本域已处理,主循环回下一轮(等价于搬移前的 `continue`)。
    Continue,
    /// 方法不属于本域,交回 `serve()` 的原始 dispatch。
    Unknown,
}

/// 写一条响应；写失败（仅 stdio `local` 会失败）经 `fatal_tx` 上报主循环。
///
/// 生产里唯一的调用点是插件域 handler 的 detach 任务（它无法用 `?` 把错误抛回
/// 主循环），已随插件平台删除。留作测试夹具：`server/tests/transport.rs` 用它在
/// 主循环之外验证「写失败必须上报，不能被吞掉」。
#[cfg(test)]
pub(crate) async fn write_or_fatal(
    hub: &std::sync::Arc<crate::broadcast::Broadcaster>,
    client: &crate::broadcast::ClientId,
    fatal_tx: &tokio::sync::mpsc::Sender<anyhow::Error>,
    resp: crate::protocol::ResponseEnvelope,
) {
    if let Err(error) = crate::server::write_response(hub, client, resp).await {
        let _ = fatal_tx.send(error).await;
    }
}

/// 一个 RPC 方法所属的域。`serve()` 先按它选模块,再由模块内的
/// `match req.method.as_str()` 挑具体方法。
///
/// [`Domain::Unknown`] 只覆盖 `initialize` 与未识别前缀,让它们照旧走
/// `serve()` 的原始 `match` —— `initialize` 要动 `serve()` 私有的 `initialized`
/// 表,不适合外移;而兜底 `_ =>` 必须留在原处才能保住原样的
/// `method_not_found` 响应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Domain {
    /// `ui/*` 与 `config/*`(config/read)。
    Ui,
    /// `settings/*`(运行期全局设置读写与热生效)。
    Settings,
    /// `model/*`。
    Model,
    /// `onboarding/*`。
    Onboarding,
    /// `resident/*`(通用常驻登记:哪些项目要常驻 daemon)。
    Resident,
    /// `image/*`(含分片上传)。
    Image,
    /// `workspace/*`。
    Workspace,
    /// `process/*`。
    Process,
    /// `pair/*` 与 `device/*`(共享同一 `Arc<PairingState>`,故同域)。
    Pair,
    /// `turn/*`。
    Turn,
    /// `skill/*`(技能面板:三层技能根枚举 + 按需读正文)。
    Skill,
    /// `mcp/*`(设置页 MCP 面板:项目级 mcp.json + 工具 schema 缓存的只读视图)。
    Mcp,
    /// `kanban/*`(会话页看板面板的只读取数，外加 `kanban/add`、
    /// `kanban/remove`、`kanban/settingsWrite` 三个 `Control` 域写入口)。
    Kanban,
    /// `websearch/*`(设置页「网页搜索」面板:机器级 websearch.json 的读写与
    /// 连通性测试)。
    WebSearch,
    /// `flags/*` 与 `build/*`（功能开关面板 + 构建类型查询）。
    Flags,
    /// `chatgptAuth/*`（ChatGPT 订阅 OAuth：登录/状态/模型目录；实验开关门控）。
    ChatgptAuth,
    /// `thread/*`(会话生命周期:列表、建/恢复、改名、模型档、置顶、删除、订阅)。
    Thread,
    /// `side/*`(旁支会话:开/列/读/发问/停止/关闭,spec §8.1)。
    Side,
    /// `agent/*`(子代理列表、轨迹读写、消息、两段式取消)。
    Agent,
    /// `fs/*`(只读文件系统枚举:`fs/listDir`,供远端槽位浏览服务器目录)。
    Fs,
    /// `preview/*`(实时预览台:读时间轴、检出倒带/LIVE、标记跳过;实验开关门控)。
    Preview,
    /// `peer/*`(跨环境普通会话互聊:列本环境会话 / 投递他环境来信,spec §4.1)。
    Peer,
    /// 未搬移者:只剩 `initialize` 与未识别前缀(全部域都已搬走)。
    Unknown,
}

/// 把一个 RPC 方法名映射到它的域。
///
/// 取方法名 `/` 之前的那一段作为域前缀:`ui/*`、`thread/*`、`agent/*` 等的前缀
/// 都是其首段。`config/read` 例外地并入 [`Domain::Ui`](机器级宿主偏好,与
/// `ui/settings/*` 同处一个 preferences.json)。所有尚未搬移的前缀一律落到
/// [`Domain::Unknown`],`serve()` 照旧处理。
pub(crate) fn domain_for(method: &str) -> Domain {
    match method.split_once('/').map(|(head, _)| head) {
        Some("ui") | Some("config") => Domain::Ui,
        Some("settings") => Domain::Settings,
        Some("model") => Domain::Model,
        Some("onboarding") => Domain::Onboarding,
        Some("resident") => Domain::Resident,
        Some("image") => Domain::Image,
        Some("workspace") => Domain::Workspace,
        Some("process") => Domain::Process,
        Some("pair") => Domain::Pair,
        Some("device") => Domain::Pair,
        Some("turn") => Domain::Turn,
        Some("skill") => Domain::Skill,
        Some("mcp") => Domain::Mcp,
        Some("kanban") => Domain::Kanban,
        Some("websearch") => Domain::WebSearch,
        Some("flags") | Some("build") => Domain::Flags,
        Some("chatgptAuth") => Domain::ChatgptAuth,
        Some("thread") => Domain::Thread,
        Some("side") => Domain::Side,
        Some("agent") => Domain::Agent,
        Some("fs") => Domain::Fs,
        Some("preview") => Domain::Preview,
        Some("peer") => Domain::Peer,
        _ => Domain::Unknown,
    }
}

/// 域 handler 需要的主循环局部量的**按请求借用**。
///
/// 在 `serve()` 里用 `app_state!()` 宏就地构造,只借用本轮 dispatch 需要的
/// 局部量,借到臂末(通常是 `continue`)为止 —— 故主循环各局部量的所有权与
/// 借用生命周期与搬移前完全一致,本结构**不**改变任何状态的所有权,也不引入
/// 新的共享状态。
///
/// 字段分三层:响应出口与调用方、路径与宿主偏好(共享只读)、注入句柄,外加
/// 主循环的可变局部量(按域分批搬入,见 `batch 3` 一节)与 `batch 4` 新增的
/// 宿主路径 / 组长信箱一组。三层里已全部有主:域 handler 需要的量都已在结构里
/// 就位。唯一的构造点是 `serve()` 里的 `app_state!()` 宏,它按**字段名**逐项写出
/// 50 个字段(见 [`AppState`] 各字段的注释),故加一个字段只需改该宏一处;同类型
/// 的相邻字段因逐名写出而不会错位 —— 四个相邻的 `&Path`(`models_path` 到
/// `onboarding_preferences_path`)尤其需要这条保证。
///
/// Task 4 把 `plugin/*` detach 出主循环后,该域不再经本结构借主循环局部量:
/// 原来只被它读的 `resident_dir` 已随处理搬进 [`PluginChannelState`],故从本结构
/// 移除(留着就是死字段)。
pub(crate) struct AppState<'a> {
    // ---- 响应出口与调用方 ----
    /// 广播出口:handler 用它定向回包(`write_response`)与做订阅
    /// (`hub.subscribe`)。搬移前臂里的 `hub`。
    pub(crate) hub: &'a Arc<Broadcaster>,
    /// 当前请求来自哪个客户端:所有定向应答的寻址目标。搬移前臂里的 `client`。
    pub(crate) client: &'a ClientId,
    /// 调用方已登记的权限级(`Observe < Control < Admin`)。`serve()` 在
    /// dispatch 前查好,handler 用它做臂内的门禁(如 `model/*` 的写操作)。
    /// 搬移前臂里的 `client_scope`。
    pub(crate) client_scope: Scope,
    /// 全局运行中的 subagent 总数快照（`BusySampler` 上一拍采到的值）。
    ///
    /// 廉价 `Copy`：`thread/listAll` 把它塞进响应顶层，供客户端冷启动/重连初始化。
    /// 实时变化另经 `agent/runningCount/updated` 推送；此值刻意**不进** ETag。
    pub(crate) running_subagents: usize,

    // ---- 路径与宿主偏好(共享只读) ----
    /// 生效的运行时配置。搬移前臂里的 `cfg`。
    pub(crate) cfg: &'a RuntimeConfig,
    /// 主题句柄:`ui/settings/*` 读写它,`plugin/*` 用它取 workdir。
    /// 搬移前臂里的 `theme_handle`。
    pub(crate) theme_handle: &'a ThemeHandle,
    /// 机器级模型清单路径(`~/.yi-agent/models.json`)。搬移前臂里的
    /// `models_path`。
    pub(crate) models_path: &'a Path,
    /// 网页搜索配置文件路径（`~/.yi-agent/websearch.json`）。可注入，让测试
    /// 不必改 `HOME` 这类进程全局量。搬移前臂里的 `websearch_path`。
    pub(crate) websearch_path: &'a Path,
    /// `settings.json` 路径。可注入，让测试不必改 `HOME`。
    pub(crate) settings_path: &'a Path,
    /// 进程级运行期设置绑定。`thread/start` 与 `thread/resume` 把它交给
    /// `attach_delegation`，使本进程自起的项目 daemon 的 worker 工厂也跟随
    /// 设置保存（`None` = 历史静态行为）。
    pub(crate) live_settings:
        Option<&'a yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>,
    /// 进程内「正在探测」的模型名登记表：`model/probe` 与 `model/upsert` 的
    /// 后台探测共用同一张表，保证同名条目的探测不会并发跑两轮。它只是内存态，
    /// 每个 app-server 进程一份（见 `serve()` 里的构造）。
    pub(crate) probes: &'a crate::rpc::model::ProbeRegistry,
    /// 进程内项目看板按需自愈的去重与退避登记表：`kanban/board` 与 `kanban/add`
    /// 共用同一张表，避免轮询并发拉起多个 daemon 或在故障时打爆宿主机。
    pub(crate) kanban_wakes: &'a crate::kanban_wake::KanbanWakeRegistry,
    /// 引导是否已关闭的标记文件路径。搬移前臂里的
    /// `onboarding_preferences_path`。
    pub(crate) onboarding_preferences_path: &'a Path,
    /// 通用常驻登记目录（`$HOME/.yi-agent`）。`resident/list` 的唯一输入，
    /// 属「路径与宿主偏好」这一层，按 `&` 借用。
    pub(crate) resident_dir: &'a Path,

    // ---- 主循环的可变局部量(按域逐批搬入) ----
    /// 分片上传登记表(`image/upload/*`)。搬移前臂里的 `uploads`,按 `&mut` 借用
    /// —— 臂内 `begin` / `append` / `commit` / `abort` 都要改它。
    pub(crate) uploads: &'a mut crate::image_upload::UploadRegistry,
    /// 内存中的会话表(`threads`)。`image/*` 经 `thread_cwd` 查 cwd,`turn/*` 读
    /// 会话并投递中断/追加,`process/*` 取该 thread 的进程管理器。搬移前臂里的
    /// `threads`,按 `&mut` 借用(`turn/start` 经 `start_turn_core` 要 `&mut`)。
    pub(crate) threads: &'a mut HashMap<String, ThreadSession>,
    /// 附加到 thread 的运行时登记(设备/工作区开关)。`image/*` 经 `thread_cwd`
    /// 冷回退时要用,`workspace/*` 直接增删。搬移前臂里的 `workspaces`。
    pub(crate) workspaces: &'a Arc<WorkspaceIndex>,
    /// 配对码与设备注册表:`pair/create` 铸码,`pair/redeem` 兑成设备 token,
    /// `device/list`/`device/revoke` 读写同一张表(与 ws 升级时的 `?pair=` 等价)。
    /// 搬移前臂里的 `pairing`,由调用方注入。
    pub(crate) pairing: &'a Arc<PairingState>,
    /// attach 产出、待该 thread 的首个 turn 激活的 runtime。`turn/start` 经
    /// `start_turn_core` 读取它。搬移前臂里的 `pending_activation`;batch 3 改为按
    /// `&mut` 借用——`thread/start` 经 `start_thread_core` 写入、`thread/resume`
    /// 直接 `insert`,两处都要独占(`turn/start` 那条只读路径由 `&mut` 自动重借)。
    pub(crate) pending_activation: &'a mut HashMap<String, Option<Arc<ThreadRoot>>>,

    // ---- batch 3:`thread/*` 与 `agent/*` 依赖的主循环局部量 ----
    /// 项目共享 runtime 登记表。`thread/*` 与 `agent/*` 都经 daemon IPC helper
    /// (`socket_for_thread` / `forward_to_daemon` / `detach_unused_runtimes`)查它;
    /// `thread/start`、`thread/resume` 还把它交给 `start_thread_core` /
    /// `attach_delegation`。搬移前臂里的 `runtimes`;只读借用(`Arc` 内部自锁)。
    pub(crate) runtimes: &'a ProjectRuntimes,
    /// 每会话自己的 root 表。`thread/resume` 经 `attach_delegation` 挂 root,
    /// `thread/delete` 摘掉该会话的 root 并 `detach`。搬移前臂里的 `thread_roots`。
    pub(crate) thread_roots: &'a ThreadRoots,
    /// 每 thread 一个进程状态守望者。`thread/start` 与 `thread/resume` 建立或
    /// 替换它(换掉生效 manager 时先停旧的,见 `server/turn/start.rs` 与
    /// `rpc/thread/lifecycle/resume.rs`),`thread/delete` 停它。
    /// `agent/trace/unwatch` **不**碰它:离开任务详情只该停轨迹流,后台进程状态
    /// 流仍属于这个会话。搬移前臂里的 `process_watches`,按 `&mut` 借用。
    pub(crate) process_watches: &'a mut HashMap<String, crate::server::ProcessWatch>,
    /// 每 thread 至多一条被关注的轨迹流。`agent/trace/watch` 换它,
    /// `agent/trace/unwatch`/`thread/delete` 停它(唯一的 unwatch 清理对象)。
    /// 搬移前臂里的 `trace_watches`。
    pub(crate) trace_watches: &'a mut HashMap<String, crate::server::TraceWatch>,
    /// 每 thread 至多一个子任务列表守望者。`agent/children/list` 建立它
    /// (已有则复用),`thread/delete` 停它。`agent/trace/unwatch` **不**碰它:
    /// 关闭任务详情不得让子 agent 列表停止更新。搬移前臂里的 `children_watches`。
    pub(crate) children_watches: &'a mut HashMap<String, crate::server::ChildrenWatch>,
    /// 反向权限请求的等待登记表。`thread/start`/`thread/resume` 交给
    /// `start_thread_core`/`run_thread_driver`。搬移前臂里的 `pending`。
    pub(crate) pending: &'a crate::server::PendingApprovals,
    /// 审批 id 的全局序号(跨 thread 唯一)。与 [`AppState::pending`] 同路交出去。
    /// 搬移前臂里的 `perm_seq`。
    pub(crate) perm_seq: &'a Arc<std::sync::atomic::AtomicU64>,
    /// 权限审批默认超时。与 [`AppState::pending`] 同路交出去。搬移前臂里的
    /// `permission_timeout`;按值拷贝(`Duration` 是 `Copy`)。
    pub(crate) permission_timeout: Duration,
    /// 审批断连 / 超时语义，与 [`AppState::pending`] 同路交出去（见
    /// [`crate::server::ApprovalDisconnectPolicy`]）。由 `serve()` 的
    /// `approval_policy` 参数给出。
    pub(crate) approval_policy: crate::server::ApprovalDisconnectPolicy,
    /// 主循环的 turn 完成事件接收端。`thread/resume` 与 `thread/delete` 经
    /// `interrupt_and_wait_for_persist` 用它等待 driver 落盘。搬移前臂里的
    /// `turn_rx`,按 `&mut` 借用。
    pub(crate) turn_rx: &'a mut mpsc::Receiver<crate::server::TurnEvent>,
    /// 主循环的 turn 完成事件发送端(driver task 用它上报)。`thread/start` /
    /// `thread/resume` 各 clone 一份给 driver。搬移前臂里的 `turn_tx`。
    pub(crate) turn_tx: &'a mpsc::Sender<crate::server::TurnEvent>,
    /// 会话 agent 工厂。`thread/start`(建新 agent)与 `thread/resume`(按历史
    /// 重建)各调用一次。搬移前臂里的 `build_agent`。
    pub(crate) build_agent: BuildAgent<'a>,

    // ---- batch 4:`skill/*` 与 `thread/*`(组长)新增的宿主路径与信箱 ----
    /// 技能根解析所针对的 home(生产为 `home_dir()`,`skills_home()` 可替身)。
    /// `skill/*` 经它枚举三层技能根,故与 [`AppState::cfg`] 同属宿主级只读输入;
    /// AppState 刻意不带泛型参数(13 个域的 `handle` 签名必须一致),故自带一份
    /// 引用而非依赖注入的 trait。搬移前臂里的 `skills_home`。
    pub(crate) skills_home: &'a Path,
    /// 组长信箱:会话给组长留言经 [`crate::lead::LeadInbox`] 投递。`thread/start`
    /// 与 `thread/resume` 各把它交给 `start_thread_core` / `attach_delegation`
    /// (后者转交给组长工具集),故与 [`AppState::runtimes`] 同路按 `&` 借用。
    /// 搬移前臂里的 `lead_inbox`。
    pub(crate) lead_inbox: &'a crate::lead::LeadInbox,
    /// 组长动作信箱:交给 `start_thread_core` / `attach_delegation`,使新起或
    /// resume 的组长会话拿到四个编排工具。与主循环共享同一实例。
    pub(crate) lead_action_inbox: &'a crate::lead::LeadActionInbox,
    /// 组长开关的判定函数。`thread/lead` 与 `thread/listAll` 每次请求现调一次，
    /// 决定「这个能力此刻存在不存在」。与 [`AppState::side_gate`] 同形状、同理由：
    /// 用户会在运行中拨开关，装配快照会让「关掉」在已运行的宿主上失效。
    pub(crate) lead_gate: &'a crate::feature_gates::FeatureGate,
    /// 「连续自动双向交互」计数表的唯一实例(主循环独占)。按 `&mut` 借用:
    /// `turn/start` 与 `thread/delete` 的用户动作要就地清理对应计数(见
    /// `crate::server::driver::lead::reset_for_user_turn`)。不另设第二份——
    /// 两份计数会让熔断在两个方向上各自失效。
    pub(crate) lead_exchange_guard: &'a mut crate::server::driver::lead::LeadExchangeGuard,
    /// 普通会话跨项目互聊的「连续自动交互」计数表(主循环独占,与组长那张分开)。
    /// `turn/start`(用户介入)与 `thread/delete` 要就地清理对应计数;不另设第二份
    /// ——两份计数会让熔断在互聊方向上各自失效。
    pub(crate) peer_exchange_guard: &'a mut crate::peer_messaging::PeerExchangeGuard,
    /// 互聊信箱与开关：`thread/start` / `thread/resume` 交给 `start_thread_core`
    /// / `attach_delegation`，使 RPC 起的会话与主循环共享同一份信箱、开关按
    /// 当前值现读（与 `lead_inbox` / `lead_gate` 同一注入理由）。
    pub(crate) peer_inbox: &'a crate::peer_messaging::PeerInbox,
    pub(crate) peer_gate: &'a crate::feature_gates::FeatureGate,
    /// 桌面端中继的反向请求桥（`initialize` 握手写入，进程级共享一份）。
    /// `thread/start` / `thread/resume` 经 `start_thread_core` / 冷装配把它交给
    /// 普通会话的互聊工具，使 `list_sessions` / `send_to_session` 能向桌面端发
    /// `peer/listRemoteSessions` / `peer/forwardMessage` 反向请求（spec §4.2）。
    pub(crate) peer_relay: &'a Arc<crate::peer_messaging::PeerRelayClient>,
    /// 主会话持久模式总开关（每请求现读）。`thread/setPersistentMode` 门控用它。
    /// 与 `peer_gate` 同形：宿主按 `&` 借用，测试可传 `constant(false)` 走关闭分支。
    pub(crate) persistent_gate: &'a crate::feature_gates::FeatureGate,
    /// 实时运行态账本（重启自动续跑）。`thread/start` / `thread/resume` 把它交给
    /// `start_thread_core` / driver；`thread/setPersistentMode` 用它同步
    /// `persistent_mode` 字段。
    pub(crate) active_ledger: &'a Arc<crate::active_session_ledger::ActiveSessionLedger>,
    /// 旁问开关的判定函数。每请求调一次，见 `RuntimeAttachments::side_gate`。
    pub(crate) side_gate: &'a crate::feature_gates::FeatureGate,
    /// 看板开关的判定函数。`kanban/board` 的读板臂、`kanban/add`、
    /// `kanban/mergeRequest` / `kanban/mergeCancel` 的转发臂共用这一个判定，
    /// 免得几处各自展开后给出互相矛盾的答案（生产恒为开；测试注入 `false`
    /// 走显式关闭的防御分支）。
    pub(crate) kanban_gate: &'a crate::feature_gates::FeatureGate,
    /// ChatGPT 订阅 OAuth 的实验开关（每请求现读）。
    ///
    /// 与其余闸门同形：闭包而非装配快照，用户拨开关后不必重启 sidecar。六个
    /// `chatgptAuth/*` 方法与 `model/upsert(openai_chatgpt)` 都靠它门控；关闭时
    /// 方法回 `-32601`（「不存在」），前端据此把整块能力藏掉。
    pub(crate) chatgpt_subscription_oauth_gate: &'a crate::feature_gates::FeatureGate,
    /// ChatGPT 订阅的令牌管理器（进程内按实例目录共享一份）。
    ///
    /// `chatgptAuth/*` 的全部读写都经它——令牌与 PKCE 只活在 runtime 里，
    /// app-server 拿到的永远是脱敏视图。`Arc` 是因为 `spawn` 出去的监听任务
    /// 也要握住同一份状态（同一把刷新锁、同一个待完成登录槽）。
    pub(crate) chatgpt_token_manager: &'a Arc<yi_agent_runtime::chatgpt_oauth::ChatgptTokenManager>,

    // ---- 旁支会话(spec §8) ----
    /// 本进程正在驱动的父会话表（旁问来源）。`thread/start` 与 `thread/resume`
    /// 把发布器登记在这里，resolver 优先读它；`None` = 宿主无旁问能力。
    pub(crate) live_side_parents: Option<&'a Arc<crate::side_conversation::LiveSideParents>>,
    /// 本进程正在驱动的会话表（只读视图），只给后台探测用。
    ///
    /// `threads` 本身是主循环私有的 `&mut HashMap`，借不进 `'static` 探测 task；
    /// 这张表是它的影子：会话建立时登记、退出时按指针比较摘除。`None` = 该宿主
    /// 不支持热生效（裸装配的测试、嵌入运行时），探测只广播不投递。
    pub(crate) live_sessions: Option<&'a Arc<crate::live_sessions::LiveSessions>>,
    /// 旁支桥接。`Arc` 是进程级唯一实例:`open` 必须让桌面与手机拿到**同一个**
    /// runner,按连接各建一份就会给同一个父开两条供应商流。
    pub(crate) side_bridge: &'a Arc<crate::side_conversation::SideAppBridge>,
    /// 在途的旁支任务(`open` / `turnStart` / `turnInterrupt` / `close`)。
    ///
    /// 四个方法都要等真活(解析父来源、等 runner 收敛),所以不能内联 `await`
    /// 在请求路径上;但「移出请求路径」不等于「没人管」——transport 收尾时必须
    /// 先取消它们,再去收口管理器,否则一个卡在解析里的 `open` 会在管理器已经
    /// 拒绝新旁支之后才把结果写回来。
    pub(crate) side_tasks: &'a mut tokio::task::JoinSet<()>,
}

impl AppState<'_> {
    /// 向当前客户端写入一条成功 JSON-RPC 响应。
    pub(crate) async fn ok(&self, id: RequestId, value: serde_json::Value) -> anyhow::Result<()> {
        crate::server::write_response(self.hub, self.client, crate::server::ok_response(id, value))
            .await
    }

    /// 向当前客户端写入一条错误 JSON-RPC 响应。
    pub(crate) async fn err(&self, id: RequestId, error: RpcError) -> anyhow::Result<()> {
        crate::server::write_response(
            self.hub,
            self.client,
            crate::server::err_response(id, error),
        )
        .await
    }

    /// 将 `Result<Value, RpcError>` 直接写为 JSON-RPC 成功或错误响应。
    pub(crate) async fn respond(
        &self,
        id: RequestId,
        result: Result<serde_json::Value, RpcError>,
    ) -> anyhow::Result<()> {
        match result {
            Ok(value) => self.ok(id, value).await,
            Err(error) => self.err(id, error).await,
        }
    }

    /// 检查当前客户端是否具备 `required` 权限。
    ///
    /// 权限满足时返回 `Ok(true)`（不消费 `id`）；权限不足时立即向客户端写入
    /// `RpcError::insufficient_scope(required)` 并返回 `Ok(false)`。
    pub(crate) async fn require_scope(
        &self,
        id: &RequestId,
        required: Scope,
    ) -> anyhow::Result<bool> {
        if self.client_scope < required {
            self.err(id.clone(), RpcError::insufficient_scope(required))
                .await?;
            return Ok(false);
        }
        Ok(true)
    }
}
