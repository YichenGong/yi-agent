//! `peer/*` 域：跨环境普通会话互聊的普通 RPC（spec §4.1）。
//!
//! 本模块只承载**非阻塞、不碰主循环独占可变状态**的共享片段：
//!
//! - `peer/listSessions`：按 `peer_gate` 门控扫描本环境的普通会话（复用
//!   [`crate::peer_messaging::scan_local_sessions`]），返回 `{ "sessions": [...] }`。
//! - `peer/deliverMessage` 的参数解析与校验（[`parse_deliver_message`]）。
//!
//! `peer/deliverMessage` 本身**不**在这里派发：它要经 [`PeerActionCtx`] 在
//! 主循环上同步投递（读/改 `threads`、冷启动目标会话）。若在这里把它重新投进
//! `peer_rx` 再等回执，就会让主循环等自己消费那条分支——死锁。故由
//! `transport::serve` 的 `Domain::Peer` 派发点直接构造 `PeerActionCtx` 并
//! `await handle_peer_message(&req)`（与 `peer_rx` 分支同一份实现）。
//!
//! [`PeerActionCtx`]: crate::server::PeerActionCtx

use serde::Deserialize;
use serde_json::{Value, json};

use crate::peer_messaging::{LocalSessionRow, PeerMessageRequest, scan_local_sessions};
use crate::protocol::{RequestEnvelope, RequestId, RpcError};
use crate::rpc::{AppState, Flow};

/// `peer/listSessions` 的入参（spec §4.1：`{ "project"?: string, "limit"?: number }`）。
#[derive(Debug, Default, Deserialize)]
struct ListSessionsParams {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// `peer/deliverMessage` 的入参（spec §4.1）。
///
/// `from_environment_label` 由桌面端转发，用于展示；它**不**属于消息头格式
/// （spec §5.1 只认 `<from_environment>:<thread_id>`），故只接收以保持协议兼容，
/// 不进入投递前缀。
#[derive(Debug, Deserialize)]
pub(crate) struct DeliverMessageParams {
    pub(crate) from_environment: String,
    #[serde(default)]
    pub(crate) from_environment_label: Option<String>,
    pub(crate) from_thread_id: String,
    #[serde(default)]
    pub(crate) from_title: Option<String>,
    #[serde(default)]
    pub(crate) from_project: Option<String>,
    pub(crate) to_thread_id: String,
    pub(crate) message: String,
}

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示本域已应答；[`Flow::Unknown`] 表示方法不在本域内
/// （`peer/deliverMessage` 由 `transport::serve` 直接处理，不走这里）。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "peer/listSessions" => {
            let outcome = list_sessions(state, &req.params);
            state.respond(id, outcome).await?;
            Ok(Flow::Continue)
        }
        _ => Ok(Flow::Unknown),
    }
}

/// `peer/listSessions` 的决策体：门控 → 解析/夹取参数 → 扫描 → `{ sessions }`。
///
/// 门控关闭时的取舍（spec §4.1「返回空列表或明确错误」二选一）：**返回空列表**
/// `{ "sessions": [] }`。理由：该 RPC 由桌面端 Hub 汇总各槽位会话调用，空列表
/// 与「这个槽位没有可对话会话」等价，Hub 天然跳过；而返回错误会把一个仍可正常
/// 工作的槽位标记成失败槽位，且没有比 `method_not_found`（会被 Hub 当成旧版本）
/// 更贴切的错误码。`peer/deliverMessage` 的门控关闭仍返回明确错误（避免静默吞掉
/// 一条真实投递）。
///
/// `limit` 在这里夹到 `1..=100`（默认 30）：`scan_local_sessions` 只按给定值
/// `truncate`，不做区间约束。
pub(crate) fn list_sessions(state: &AppState<'_>, params: &Value) -> Result<Value, RpcError> {
    if !crate::feature_gates::is_enabled(Some(state.peer_gate)) {
        return Ok(json!({ "sessions": [] }));
    }
    let parsed: ListSessionsParams = if params.is_null() {
        ListSessionsParams::default()
    } else {
        serde_json::from_value(params.clone()).map_err(|error| {
            RpcError::invalid_params(format!("invalid peer/listSessions params: {error}"))
        })?
    };
    let limit = parsed.limit.unwrap_or(30).clamp(1, 100);
    let project_filter = parsed
        .project
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty());
    // `exclude_thread_id = None`：本 RPC 汇总的是「本环境可被其他环境对话的全部
    // 普通会话」，不存在调用方自身；组长与看板/驱动 worktree 的排除在
    // `scan_local_sessions` 内部。
    let rows = scan_local_sessions(
        state.workspaces,
        state.live_sessions.map(|sessions| sessions.as_ref()),
        None,
        project_filter,
        limit,
    );
    let sessions: Vec<Value> = rows.iter().map(LocalSessionRow::to_json).collect();
    Ok(json!({ "sessions": sessions }))
}

/// 解析并校验 `peer/deliverMessage` 的参数，构造交给 `PeerActionCtx` 的投递请求。
///
/// 必填字段（`from_environment` / `from_thread_id` / `to_thread_id` / `message`）
/// 缺省或空白一律返回 `invalid_params`——空消息不得静默成功。`from_cwd` 恒为空
/// 路径：跨环境来信的来源 cwd 本机不可知（与 `PeerInbox::send_remote_and_wait`
/// 同一口径）。`reply` 是一条无人等待的占位通道：调用方直接 `await`
/// `handle_peer_message`，不经 `peer_rx` 回执。
pub(crate) fn parse_deliver_message(params: &Value) -> Result<PeerMessageRequest, RpcError> {
    let parsed: DeliverMessageParams = if params.is_null() {
        serde_json::from_value(Value::Object(Default::default()))
    } else {
        serde_json::from_value(params.clone())
    }
    .map_err(|error| {
        RpcError::invalid_params(format!("invalid peer/deliverMessage params: {error}"))
    })?;

    let from_environment = parsed.from_environment.trim();
    if from_environment.is_empty() {
        return Err(RpcError::invalid_params(
            "from_environment must be a non-empty string",
        ));
    }
    let from_thread_id = parsed.from_thread_id.trim();
    if from_thread_id.is_empty() {
        return Err(RpcError::invalid_params(
            "from_thread_id must be a non-empty string",
        ));
    }
    let to_thread_id = parsed.to_thread_id.trim();
    if to_thread_id.is_empty() {
        return Err(RpcError::invalid_params(
            "to_thread_id must be a non-empty string",
        ));
    }
    if parsed.message.trim().is_empty() {
        return Err(RpcError::invalid_params(
            "message must be a non-empty string",
        ));
    }
    // 桌面端附带的显示名：接收以保持协议兼容，但不进入消息头（spec §5.1）。
    let _ = &parsed.from_environment_label;

    let (reply, _reply_rx) = tokio::sync::oneshot::channel();
    Ok(PeerMessageRequest {
        from_thread_id: from_thread_id.to_string(),
        from_cwd: std::path::PathBuf::new(),
        to_thread_id: to_thread_id.to_string(),
        message: parsed.message,
        from_environment: Some(from_environment.to_string()),
        from_title: parsed.from_title.filter(|title| !title.trim().is_empty()),
        from_project: parsed
            .from_project
            .filter(|project| !project.trim().is_empty()),
        reply,
    })
}
