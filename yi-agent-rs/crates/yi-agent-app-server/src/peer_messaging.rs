//! 普通会话跨项目互聊的信箱、防循环熔断与模型工具。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, mpsc, oneshot};
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

use crate::broadcast::Broadcaster;
use crate::driver_worktree::is_driver_worktree;
use crate::feature_gates::{FeatureGate, is_enabled};
use crate::live_sessions::LiveSessions;
use crate::protocol::{JSONRPC_VERSION, ReverseRequest};
use crate::thread_store::{ThreadStore, is_lead_meta};
use crate::workspace_index::WorkspaceIndex;

pub const PEER_ACTION_TIMEOUT: Duration = Duration::from_secs(15);
/// 汇总其他环境会话的反向请求超时（超时即静默降级为仅当前环境）。
pub const PEER_LIST_REMOTE_TIMEOUT: Duration = Duration::from_secs(5);
/// 中继反向请求的 ID 前缀，与审批请求 `perm-` 前缀完全隔离。
pub const PEER_REQ_PREFIX: &str = "peer-req-";
pub const PEER_MAX_AUTO_EXCHANGES: u32 = 6;
const PEER_INBOX_CAPACITY: usize = 64;

#[derive(Debug)]
pub struct PeerMessageRequest {
    pub from_thread_id: String,
    pub from_cwd: PathBuf,
    pub to_thread_id: String,
    pub message: String,
    /// 跨环境来信的来源环境（`None`＝同环境，保持原有前缀格式）。
    pub from_environment: Option<String>,
    /// 跨环境来信的来源会话标题（同环境路径由主循环现读落盘 meta）。
    pub from_title: Option<String>,
    /// 跨环境来信的来源项目名（同环境路径由主循环取 `from_cwd` 末段目录名）。
    pub from_project: Option<String>,
    pub reply: oneshot::Sender<Result<String, String>>,
}

#[derive(Clone)]
pub struct PeerInbox {
    tx: mpsc::Sender<PeerMessageRequest>,
    rx: Arc<std::sync::Mutex<Option<mpsc::Receiver<PeerMessageRequest>>>>,
}

impl PeerInbox {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel(PEER_INBOX_CAPACITY);
        Self {
            tx,
            rx: Arc::new(std::sync::Mutex::new(Some(rx))),
        }
    }

    pub fn take_receiver(&self) -> Option<mpsc::Receiver<PeerMessageRequest>> {
        self.rx.lock().ok()?.take()
    }

    pub async fn send_and_wait(
        &self,
        from_thread_id: String,
        from_cwd: PathBuf,
        to_thread_id: String,
        message: String,
    ) -> Result<String, String> {
        self.send_and_wait_with_timeout(
            from_thread_id,
            from_cwd,
            to_thread_id,
            message,
            PEER_ACTION_TIMEOUT,
        )
        .await
    }

    /// 投递一条消息并等待主循环回执，超时可自定义（单测用它避免等满 15 秒）。
    ///
    /// 用 `try_send`：工具跑在会话的 turn 里，在满队列上 `await` 会把调用方钉住；
    /// 队列满立即返回明确错误。
    pub async fn send_and_wait_with_timeout(
        &self,
        from_thread_id: String,
        from_cwd: PathBuf,
        to_thread_id: String,
        message: String,
        timeout: Duration,
    ) -> Result<String, String> {
        let (reply, reply_rx) = oneshot::channel();
        let req = PeerMessageRequest {
            from_thread_id,
            from_cwd,
            to_thread_id,
            message,
            from_environment: None,
            from_title: None,
            from_project: None,
            reply,
        };
        self.deliver(req, reply_rx, timeout).await
    }

    /// 投递一条跨环境来信：与 [`Self::send_and_wait`] 同一条投递通道，额外带上
    /// 来源环境 / 标题 / 项目元数据（对方环境的 cwd 本机不可知，故 `from_cwd`
    /// 恒为空路径；主循环据 `from_environment` 拼 `<env>:<thread_id>` 前缀）。
    pub async fn send_remote_and_wait(
        &self,
        from_environment: String,
        from_thread_id: String,
        from_title: Option<String>,
        from_project: Option<String>,
        to_thread_id: String,
        message: String,
    ) -> Result<String, String> {
        let (reply, reply_rx) = oneshot::channel();
        let req = PeerMessageRequest {
            from_thread_id,
            from_cwd: PathBuf::new(),
            to_thread_id,
            message,
            from_environment: Some(from_environment),
            from_title,
            from_project,
            reply,
        };
        self.deliver(req, reply_rx, PEER_ACTION_TIMEOUT).await
    }

    /// 两条投递入口共用的入队 + 等回执逻辑（`try_send` + 有界等待）。
    async fn deliver(
        &self,
        req: PeerMessageRequest,
        reply_rx: oneshot::Receiver<Result<String, String>>,
        timeout: Duration,
    ) -> Result<String, String> {
        match self.tx.try_send(req) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                return Err("会话消息队列已满，请稍后重试。".to_string());
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err("会话消息通道未连接（服务已关闭）。".to_string());
            }
        }
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("会话消息投递中断，未收到主循环回执。".to_string()),
            Err(_) => Err(format!(
                "会话消息投递超时（超过 {} 秒未收到回执）。",
                timeout.as_secs()
            )),
        }
    }
}

impl Default for PeerInbox {
    fn default() -> Self {
        Self::new()
    }
}

/// 桌面端中继开关与本槽位标识（`initialize` 握手写入）。
///
/// 缺省全关：未声明 `peerRelay: true` 的旧客户端与无头模式因此不会收到任何
/// `peer/*` 反向请求，行为与改造前完全一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRelayConfig {
    pub enabled: bool,
    pub slot_id: String,
    pub slot_label: String,
}

impl Default for PeerRelayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            slot_id: "local".to_string(),
            slot_label: "local".to_string(),
        }
    }
}

/// 等待桌面端回响的反向请求表：`id -> 结果投递口`。
type PendingPeerReplies = Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>;

/// 服务端 → 桌面端中继的反向请求桥。
///
/// 与审批请求表（`perm-<seq>`）**完全隔离**：ID 一律带 [`PEER_REQ_PREFIX`] 前缀，
/// 主循环收到 `ClientResponse` 时先查本表，命中即完成对应 `oneshot`，不进入审批
/// 广播逻辑。克隆共享同一份等待表与配置（`Arc` 内部状态）。
#[derive(Clone)]
pub struct PeerRelayClient {
    hub: Arc<Broadcaster>,
    seq: Arc<AtomicU64>,
    pending: Arc<PendingPeerReplies>,
    config: Arc<std::sync::RwLock<PeerRelayConfig>>,
}

impl PeerRelayClient {
    pub fn new(hub: Arc<Broadcaster>) -> Self {
        Self {
            hub,
            seq: Arc::new(AtomicU64::new(0)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            config: Arc::new(std::sync::RwLock::new(PeerRelayConfig::default())),
        }
    }

    /// `initialize` 握手落定后写入：是否允许发反向请求，以及本槽位标识与显示名。
    pub fn configure(&self, enabled: bool, slot_id: String, slot_label: String) {
        let mut config = self.config.write().unwrap_or_else(|p| p.into_inner());
        *config = PeerRelayConfig {
            enabled,
            slot_id,
            slot_label,
        };
    }

    pub fn config(&self) -> PeerRelayConfig {
        self.config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// 向客户端发一次反向请求并等待响应（超时/中断都返回可读错误）。
    ///
    /// ID 取自进程内自增序号并带 [`PEER_REQ_PREFIX`] 前缀；超时后清掉自己的等待
    /// 表项，迟到的响应不会命中任何请求。
    pub async fn request(
        &self,
        method: &'static str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = format!(
            "{PEER_REQ_PREFIX}{}",
            self.seq.fetch_add(1, Ordering::Relaxed)
        );
        // 先编码再登记：编码失败时等待表里不留残项。
        let frame = match serde_json::to_value(ReverseRequest {
            jsonrpc: JSONRPC_VERSION,
            id: id.clone(),
            method,
            params,
        }) {
            Ok(frame) => frame,
            Err(e) => return Err(format!("跨环境中继请求编码失败（{method}）：{e}")),
        };
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.clone(), tx);
        self.hub.broadcast(frame);
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(format!(
                "跨环境中继请求被中断（{method} 未收到客户端响应）。"
            )),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!(
                    "跨环境中继请求超时（{method} 超过 {} 秒未收到客户端响应）。",
                    timeout.as_secs()
                ))
            }
        }
    }

    /// 主循环收到 `ClientResponse` 时调用：命中等待表即完成对应请求。
    ///
    /// 返回 `true` 表示该响应归中继所有（调用方不要再送进审批路由）。非
    /// [`PEER_REQ_PREFIX`] 前缀的 ID 一律立刻返回 `false`，绝不误吞审批响应。
    pub async fn try_resolve(&self, id: &str, result: Result<Value, String>) -> bool {
        if !id.starts_with(PEER_REQ_PREFIX) {
            return false;
        }
        let sender = self.pending.lock().await.remove(id);
        match sender {
            Some(tx) => {
                // 等待方已放弃（超时）时 `send` 会失败：该响应仍归中继所有，
                // 调用方不该把它当审批响应再处理一遍。
                let _ = tx.send(result);
                true
            }
            None => false,
        }
    }
}

#[derive(Default)]
pub struct PeerExchangeGuard {
    counts: HashMap<(String, String), u32>,
}

impl PeerExchangeGuard {
    /// 无序会话对键：`A -> B` 与 `B -> A` 共享同一计数。
    fn pair(a: &str, b: &str) -> (String, String) {
        if a <= b {
            (a.to_string(), b.to_string())
        } else {
            (b.to_string(), a.to_string())
        }
    }

    /// 投递前检查：当前计数达到上限即拒绝，防止两个会话陷入自动乒乓循环。
    pub fn check(&self, from: &str, to: &str, limit: u32) -> Result<(), String> {
        let count = self.counts.get(&Self::pair(from, to)).copied().unwrap_or(0);
        if count >= limit {
            return Err(format!(
                "已达到与会话 {to} 的连续自动交互上限（{limit} 次），为防止循环已暂停自动投递，请等待用户介入。"
            ));
        }
        Ok(())
    }

    /// 投递成功后计数一次（饱和累加）。
    pub fn increment(&mut self, from: &str, to: &str) {
        let entry = self.counts.entry(Self::pair(from, to)).or_insert(0);
        *entry = entry.saturating_add(1);
    }

    /// 清除所有包含 `thread_id` 的会话对计数（用户介入或会话删除时调用）。
    pub fn reset_thread(&mut self, thread_id: &str) {
        self.counts
            .retain(|(a, b), _| a != thread_id && b != thread_id);
    }
}

/// 给接收方会话拼装来源前缀：`[来自会话 <id> | <title> @ <project>] <message>`。
///
/// 标题缺失/空白时省略 ` | <title>`；`cwd` 没有末段目录名时省略 ` @ <project>`。
/// 跨环境来信（来源在其他 app-server）走
/// [`format_peer_message_with_env`]，本函数等价于 `from_environment = None`。
pub fn format_peer_message(
    from_thread_id: &str,
    from_title: Option<&str>,
    from_cwd: &Path,
    message: &str,
) -> String {
    let project = from_cwd.file_name().and_then(|s| s.to_str());
    format_peer_message_with_env(None, from_thread_id, from_title, project, message)
}

/// 拼装来源前缀，跨环境来信在首段加上 `<from_environment>:`：
///
/// - 同环境（`from_environment` 为 `None`/空白）：`[来自会话 <thread_id> | ...]`
/// - 跨环境（`Some(env)`）：`[来自会话 <env>:<thread_id> | ...]`
///
/// 标题/项目缺失或空白时各自整段省略。环境标识与 `thread_id` 都不含 `:`，
/// 故前端按首个 `:` 拆分零歧义。
pub fn format_peer_message_with_env(
    from_environment: Option<&str>,
    from_thread_id: &str,
    from_title: Option<&str>,
    from_project: Option<&str>,
    message: &str,
) -> String {
    let sender_id = match from_environment.map(str::trim).filter(|e| !e.is_empty()) {
        // 环境段在前：`[来自会话 <env>:<thread_id>`。
        Some(env) => format!("{env}:{from_thread_id}"),
        None => from_thread_id.to_string(),
    };
    let mut header = format!("[来自会话 {sender_id}");
    if let Some(title) = from_title.map(str::trim).filter(|t| !t.is_empty()) {
        header.push_str(&format!(" | {title}"));
    }
    if let Some(project) = from_project.map(str::trim).filter(|p| !p.is_empty()) {
        header.push_str(&format!(" @ {project}"));
    }
    header.push_str(&format!("] {message}"));
    header
}

/// 会话返回行的 `project` / 过滤比较用目录末段名。
fn project_name(cwd: &str) -> &str {
    Path::new(cwd)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
}

/// 一行本环境（当前 app-server）可对话的普通会话。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSessionRow {
    pub thread_id: String,
    pub title: Option<String>,
    pub cwd: String,
    pub project: String,
    pub status: &'static str,
    pub updated_at: i64,
}

impl LocalSessionRow {
    /// 线上行形状：`list_sessions` 与 `peer/listSessions` 共用同一份序列化。
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "thread_id": self.thread_id,
            "title": self.title,
            "cwd": self.cwd,
            "project": self.project,
            "status": self.status,
            "updated_at": self.updated_at,
        })
    }
}

/// 扫描本 app-server 工作区索引下的全部普通会话（不含组长与看板卡片）。
///
/// - `exclude_thread_id`：`list_sessions` 用它排除调用方自身；`peer/listSessions`
///   汇总本环境全部普通会话时传 `None`。
/// - `project_filter`：大小写不敏感的路径/目录名子串，两端空白忽略，空白即不过滤。
/// - `limit`：按 `updated_at` 倒序后截断的条数。
pub fn scan_local_sessions(
    workspaces: &WorkspaceIndex,
    live_sessions: Option<&LiveSessions>,
    exclude_thread_id: Option<&str>,
    project_filter: Option<&str>,
    limit: usize,
) -> Vec<LocalSessionRow> {
    let project_filter = project_filter
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty());

    let mut seen: HashSet<String> = HashSet::new();
    let mut rows: Vec<LocalSessionRow> = Vec::new();
    for dir in workspaces.picker_list() {
        let store = ThreadStore::new(Path::new(&dir));
        let metas = match store.list() {
            Ok(m) => m,
            Err(e) => {
                eprintln!("[app-server] list_sessions: cannot list {dir}: {e}");
                continue;
            }
        };
        for meta in metas {
            if exclude_thread_id == Some(meta.thread_id.as_str()) {
                continue;
            }
            if is_lead_meta(&meta) || is_driver_worktree(Path::new(&meta.cwd)) {
                continue;
            }
            if !seen.insert(meta.thread_id.clone()) {
                continue;
            }
            let project = project_name(&meta.cwd).to_string();
            if let Some(needle) = &project_filter {
                let matches = meta.cwd.to_lowercase().contains(needle)
                    || project.to_lowercase().contains(needle);
                if !matches {
                    continue;
                }
            }
            let status = live_sessions
                .map(|live| live.status_of(&meta.thread_id))
                .unwrap_or("cold");
            rows.push(LocalSessionRow {
                thread_id: meta.thread_id,
                title: meta.title,
                cwd: meta.cwd,
                project,
                status,
                updated_at: meta.updated_at,
            });
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at));
    rows.truncate(limit);
    rows
}

#[derive(Debug, Deserialize)]
struct ListSessionsArgs {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    environment: Option<String>,
}

/// `list_sessions` 返回行的环境标注：本机行带上自己的 `environment` /
/// `environment_label`，远端汇总行由桌面端补齐这两个键，这里只补
/// `is_current_environment = false`。
fn annotate_current_environment(row: &mut Value, slot_id: &str, slot_label: &str) {
    if let Some(obj) = row.as_object_mut() {
        obj.insert(
            "environment".to_string(),
            Value::String(slot_id.to_string()),
        );
        obj.insert(
            "environment_label".to_string(),
            Value::String(slot_label.to_string()),
        );
        obj.insert("is_current_environment".to_string(), Value::Bool(true));
    }
}

fn mark_remote_environment(row: &mut Value) {
    if let Some(obj) = row.as_object_mut() {
        obj.insert("is_current_environment".to_string(), Value::Bool(false));
    }
}

/// `environment` 过滤：大小写不敏感子串，匹配本槽位 id 或显示名；空白即不过滤。
fn environment_matches(filter: Option<&str>, slot_id: &str, slot_label: &str) -> bool {
    let Some(needle) = filter.map(str::trim).filter(|n| !n.is_empty()) else {
        return true;
    };
    let needle = needle.to_lowercase();
    slot_id.to_lowercase().contains(&needle) || slot_label.to_lowercase().contains(&needle)
}

/// 向桌面端中继汇总其他环境的普通会话（spec §3.1 / §4.2 `peer/listRemoteSessions`）。
///
/// 过滤条件与 `limit` 原样上送（桌面端按同一口径过滤目标槽位并并行汇总）；失败
/// 或超时只打 stderr 日志并返回空列表，使 `list_sessions` 静默降级为仅本环境。
async fn fetch_remote_sessions(
    relay: &PeerRelayClient,
    project_filter: Option<&str>,
    environment_filter: Option<&str>,
    limit: usize,
) -> Vec<Value> {
    let mut params = serde_json::Map::new();
    if let Some(project) = project_filter {
        params.insert("project".to_string(), Value::String(project.to_string()));
    }
    if let Some(environment) = environment_filter {
        params.insert(
            "environment".to_string(),
            Value::String(environment.to_string()),
        );
    }
    params.insert("limit".to_string(), serde_json::json!(limit));
    match relay
        .request(
            "peer/listRemoteSessions",
            Value::Object(params),
            PEER_LIST_REMOTE_TIMEOUT,
        )
        .await
    {
        Ok(value) => value["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row.is_object())
            .map(|row| {
                let mut row = row.clone();
                mark_remote_environment(&mut row);
                row
            })
            .collect(),
        Err(e) => {
            eprintln!("[app-server] list_sessions: 其他环境会话汇总失败，已降级为仅本环境：{e}");
            Vec::new()
        }
    }
}

pub struct ListSessionsTool {
    self_thread_id: String,
    workspaces: Arc<WorkspaceIndex>,
    live_sessions: Option<Arc<LiveSessions>>,
    peer_gate: FeatureGate,
    /// 桌面端中继。`None` 等价于中继未开启：只列本环境会话，绝不发反向请求。
    peer_relay: Option<Arc<PeerRelayClient>>,
}

impl ListSessionsTool {
    pub fn new(
        self_thread_id: String,
        workspaces: Arc<WorkspaceIndex>,
        live_sessions: Option<Arc<LiveSessions>>,
        peer_gate: FeatureGate,
    ) -> Self {
        Self::with_relay(self_thread_id, workspaces, live_sessions, peer_gate, None)
    }

    /// 接入桌面端中继：`peer_relay` 为 `Some` 且配置 `enabled` 时，额外汇总其他
    /// 环境的会话（spec §3.1）。
    pub fn with_relay(
        self_thread_id: String,
        workspaces: Arc<WorkspaceIndex>,
        live_sessions: Option<Arc<LiveSessions>>,
        peer_gate: FeatureGate,
        peer_relay: Option<Arc<PeerRelayClient>>,
    ) -> Self {
        Self {
            self_thread_id,
            workspaces,
            live_sessions,
            peer_gate,
            peer_relay,
        }
    }
}

#[async_trait::async_trait]
impl Tool for ListSessionsTool {
    fn name(&self) -> &str {
        "list_sessions"
    }

    fn description(&self) -> &str {
        "列出当前 app-server 下所有可对话的普通会话（不含组长与看板卡片会话），返回 thread_id、标题、项目路径与实时状态，用于发现可发送消息的目标会话。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "project": {
                    "type": "string",
                    "description": "Optional case-insensitive substring filter matched against project path or directory name."
                },
                "environment": {
                    "type": "string",
                    "description": "Optional case-insensitive substring filter matched against environment id or label (e.g. 'local' or server name)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Maximum number of sessions to return (default 30, max 100)."
                }
            },
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        if !is_enabled(Some(&self.peer_gate)) {
            return ToolResult::error("会话互聊功能未开启。");
        }
        let parsed: ListSessionsArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let limit = parsed.limit.unwrap_or(30).clamp(1, 100);
        // 中继未接入/未开启时用默认配置（`slot_id = "local"`）：本环境照旧可列，
        // 但绝不发任何反向请求（spec §7 旧客户端/无头模式零回归）。
        let cfg = self
            .peer_relay
            .as_ref()
            .map(|relay| relay.config())
            .unwrap_or_default();
        let project_filter = parsed
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        let environment_filter = parsed
            .environment
            .as_deref()
            .map(str::trim)
            .filter(|env| !env.is_empty());

        // 本环境：先按既有口径扫描（已倒序并截断到 limit，故合并后再截断不会
        // 缺行），再标上环境标识。environment 过滤只作用于本环境行——远端汇总
        // 由桌面端按同一子串过滤。
        let mut sessions: Vec<Value> = Vec::new();
        if environment_matches(environment_filter, &cfg.slot_id, &cfg.slot_label) {
            let rows = scan_local_sessions(
                &self.workspaces,
                self.live_sessions.as_deref(),
                Some(&self.self_thread_id),
                project_filter,
                limit,
            );
            sessions.extend(rows.iter().map(|row| {
                let mut value = row.to_json();
                annotate_current_environment(&mut value, &cfg.slot_id, &cfg.slot_label);
                value
            }));
        }

        // 其他环境：中继开启才发反向请求；失败/超时静默降级为仅本环境（spec §7）。
        if cfg.enabled
            && let Some(relay) = &self.peer_relay
        {
            sessions.extend(
                fetch_remote_sessions(relay, project_filter, environment_filter, limit).await,
            );
        }

        sessions.sort_by_key(|row| std::cmp::Reverse(row["updated_at"].as_i64().unwrap_or(0)));
        sessions.truncate(limit);
        ToolResult::text(serde_json::json!({ "sessions": sessions }).to_string())
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Extension {
                name: "session_messaging".to_string(),
            },
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct SendToSessionArgs {
    thread_id: String,
    message: String,
    #[serde(default)]
    environment: Option<String>,
}

/// 目标环境不是当前槽位、且客户端未开启跨环境中继时的固定提示（spec §3.2）。
const PEER_RELAY_UNSUPPORTED: &str =
    "当前客户端不支持跨环境会话互聊，仅支持向当前环境内的会话发送消息。";
/// 客户端返回 `{ ok: true }` 却没带回执时的兜底文案。
const PEER_FORWARD_FALLBACK_RECEIPT: &str = "消息已跨环境投递。";
/// 客户端返回 `{ ok: false }` 却又没给出原因的兜底文案。
const PEER_FORWARD_FALLBACK_ERROR: &str = "跨环境消息投递失败。";

pub struct SendToSessionTool {
    inbox: PeerInbox,
    from_thread_id: String,
    from_cwd: PathBuf,
    peer_gate: FeatureGate,
    /// 桌面端中继。`None` 等价于中继未开启：目标环境只能指向当前槽位。
    peer_relay: Option<Arc<PeerRelayClient>>,
}

impl SendToSessionTool {
    pub fn new(
        inbox: PeerInbox,
        from_thread_id: String,
        from_cwd: PathBuf,
        peer_gate: FeatureGate,
    ) -> Self {
        Self::with_relay(inbox, from_thread_id, from_cwd, peer_gate, None)
    }

    /// 接入桌面端中继：`peer_relay` 为 `Some` 且配置 `enabled` 时，目标
    /// `environment` 指向其他环境会经 `peer/forwardMessage` 反向请求转发（spec §3.2）。
    pub fn with_relay(
        inbox: PeerInbox,
        from_thread_id: String,
        from_cwd: PathBuf,
        peer_gate: FeatureGate,
        peer_relay: Option<Arc<PeerRelayClient>>,
    ) -> Self {
        Self {
            inbox,
            from_thread_id,
            from_cwd,
            peer_gate,
            peer_relay,
        }
    }
}

#[async_trait::async_trait]
impl Tool for SendToSessionTool {
    fn name(&self) -> &str {
        "send_to_session"
    }

    fn description(&self) -> &str {
        "向指定普通会话异步发送一条消息，入队或唤醒后立即返回，不等待对方回复。目标 thread_id 与环境可通过 list_sessions 获取；目标在其他环境时需传 environment。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "thread_id": {
                    "type": "string",
                    "description": "Target session thread_id (obtain via list_sessions)."
                },
                "message": {
                    "type": "string",
                    "description": "Non-empty message body to deliver asynchronously."
                },
                "environment": {
                    "type": "string",
                    "description": "Optional target environment id (from list_sessions, e.g. 'local' or remote server id). Omit or set to current environment for local delivery. When replying to a cross-environment message prefixed with '<env>:<thread_id>', pass '<env>' here."
                }
            },
            "required": ["thread_id", "message"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        if !is_enabled(Some(&self.peer_gate)) {
            return ToolResult::error("会话互聊功能未开启。");
        }
        let parsed: SendToSessionArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let thread_id = parsed.thread_id.trim().to_string();
        if thread_id.is_empty() {
            return ToolResult::error("目标会话 ID 不能为空。");
        }
        let message = parsed.message.trim().to_string();
        if message.is_empty() {
            return ToolResult::error("消息内容不能为空。");
        }
        let cfg = self
            .peer_relay
            .as_ref()
            .map(|relay| relay.config())
            .unwrap_or_default();
        // 空白 `environment` 等价于省略；与当前槽位相同即本地快路径（spec §3.2）。
        let target_env = parsed
            .environment
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let is_local = match target_env.as_deref() {
            None => true,
            Some(env) => env == cfg.slot_id,
        };
        if is_local {
            // 自发校验只在同环境成立：不同环境可能撞上同名 thread_id。
            if thread_id == self.from_thread_id {
                return ToolResult::error("不能向当前会话自身发送消息。");
            }
            return match self
                .inbox
                .send_and_wait(
                    self.from_thread_id.clone(),
                    self.from_cwd.clone(),
                    thread_id,
                    message,
                )
                .await
            {
                Ok(reply) => ToolResult::text(reply),
                Err(e) => ToolResult::error(e),
            };
        }
        // 跨环境：中继未接入或未开启时直接拒绝，绝不发反向请求也不回落本地信箱。
        let relay = match self.peer_relay.as_ref() {
            Some(relay) if cfg.enabled => relay,
            _ => return ToolResult::error(PEER_RELAY_UNSUPPORTED),
        };
        let to_environment = target_env.unwrap_or_default();
        // 发送方标题与项目名由本机现读（对方环境看不到本机落盘 meta）。读不到就
        // 整个键省略，避免给客户端送 `null`。
        let from_title = ThreadStore::new(&self.from_cwd)
            .read_meta(&self.from_thread_id)
            .ok()
            .flatten()
            .and_then(|meta| meta.title);
        let from_project = self
            .from_cwd
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string);
        let mut params = serde_json::Map::new();
        params.insert(
            "from_thread_id".to_string(),
            Value::String(self.from_thread_id.clone()),
        );
        if let Some(title) = from_title {
            params.insert("from_title".to_string(), Value::String(title));
        }
        if let Some(project) = from_project {
            params.insert("from_project".to_string(), Value::String(project));
        }
        params.insert("to_environment".to_string(), Value::String(to_environment));
        params.insert("to_thread_id".to_string(), Value::String(thread_id));
        params.insert("message".to_string(), Value::String(message));
        match relay
            .request(
                "peer/forwardMessage",
                Value::Object(params),
                PEER_ACTION_TIMEOUT,
            )
            .await
        {
            Ok(value) => {
                if value["ok"].as_bool() == Some(true) {
                    ToolResult::text(
                        value["receipt"]
                            .as_str()
                            .unwrap_or(PEER_FORWARD_FALLBACK_RECEIPT)
                            .to_string(),
                    )
                } else {
                    ToolResult::error(
                        value["error"]
                            .as_str()
                            .unwrap_or(PEER_FORWARD_FALLBACK_ERROR)
                            .to_string(),
                    )
                }
            }
            Err(e) => ToolResult::error(e),
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Extension {
                name: "session_messaging".to_string(),
            },
            requires_confirmation: false,
            read_only: false,
            version: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::feature_gates::constant;
    use crate::live_sessions::LiveSessionRegistration;
    use crate::protocol::ThreadStatus;
    use crate::thread_store::{LEAD_ROLE, ThreadMeta, ThreadMode, ThreadStore};

    fn text_of(result: &ToolResult) -> String {
        result
            .content
            .iter()
            .filter_map(|block| match block {
                yi_agent_core::ContentBlock::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn meta(id: &str, cwd: &Path, title: Option<&str>, updated_at: i64) -> ThreadMeta {
        ThreadMeta {
            thread_id: id.into(),
            cwd: cwd.display().to_string(),
            model: String::new(),
            created_at: updated_at,
            updated_at,
            title: title.map(str::to_string),
            permission_mode: ThreadMode::Normal,
            pin_seq: None,
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: None,
            content_epoch: 0,
            last_item_id: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            forked_from: None,
            sandbox_baseline: None,
        }
    }

    #[test]
    fn peer_exchange_guard_counts_bidirectionally_and_resets_per_thread() {
        assert_eq!(PEER_MAX_AUTO_EXCHANGES, 6);
        let mut guard = PeerExchangeGuard::default();
        assert!(guard.check("a", "b", 2).is_ok());
        guard.increment("a", "b");
        assert!(guard.check("b", "a", 2).is_ok());
        guard.increment("b", "a");
        let err = guard.check("a", "b", 2).unwrap_err();
        assert_eq!(
            err,
            "已达到与会话 b 的连续自动交互上限（2 次），为防止循环已暂停自动投递，请等待用户介入。"
        );
        assert!(guard.check("b", "a", 2).is_err());
        // An unrelated pair is unaffected.
        assert!(guard.check("a", "c", 2).is_ok());

        guard.reset_thread("b");
        assert!(guard.check("a", "b", 2).is_ok());
        assert!(guard.check("b", "a", 2).is_ok());
    }

    #[tokio::test]
    async fn peer_inbox_round_trip_and_full_and_closed_errors() {
        // Round trip: the receiver receives the request and its reply flows back.
        let inbox = PeerInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver must be available");
        assert!(
            inbox.take_receiver().is_none(),
            "receiver is taken only once"
        );
        let sender = inbox.clone();
        let task = tokio::spawn(async move {
            sender
                .send_and_wait_with_timeout(
                    "from".into(),
                    PathBuf::from("/p/from"),
                    "to".into(),
                    "hello".into(),
                    Duration::from_secs(2),
                )
                .await
        });
        let req = rx.recv().await.expect("request must arrive");
        assert_eq!(req.from_thread_id, "from");
        assert_eq!(req.from_cwd, PathBuf::from("/p/from"));
        assert_eq!(req.to_thread_id, "to");
        assert_eq!(req.message, "hello");
        req.reply.send(Ok("已投递".into())).unwrap();
        assert_eq!(task.await.unwrap(), Ok("已投递".to_string()));

        // Dropped reply channel reports an interrupted delivery.
        let sender = inbox.clone();
        let task = tokio::spawn(async move {
            sender
                .send_and_wait_with_timeout(
                    "from".into(),
                    PathBuf::from("/p/from"),
                    "to".into(),
                    "again".into(),
                    Duration::from_secs(2),
                )
                .await
        });
        let req = rx.recv().await.expect("request must arrive");
        drop(req);
        assert_eq!(
            task.await.unwrap(),
            Err("会话消息投递中断，未收到主循环回执。".to_string())
        );

        // Timeout uses the configured timeout.
        let err = inbox
            .send_and_wait_with_timeout(
                "from".into(),
                PathBuf::from("/p/from"),
                "to".into(),
                "silent".into(),
                Duration::from_millis(5),
            )
            .await
            .unwrap_err();
        assert!(err.contains("超时"), "expected a timeout error, got: {err}");
        // Drop the receiver without consuming the rest so the queue can fill.
        drop(rx);

        // Full queue: 64 pending requests fit, the 65th is rejected immediately.
        let inbox = PeerInbox::new();
        let _rx = inbox.take_receiver().expect("receiver");
        for i in 0..64 {
            let err = inbox
                .send_and_wait_with_timeout(
                    "from".into(),
                    PathBuf::from("/p/from"),
                    format!("to-{i}"),
                    "fill".into(),
                    Duration::from_millis(1),
                )
                .await
                .unwrap_err();
            assert!(
                err.contains("超时"),
                "unexpected error while filling: {err}"
            );
        }
        let err = inbox
            .send_and_wait_with_timeout(
                "from".into(),
                PathBuf::from("/p/from"),
                "to-full".into(),
                "overflow".into(),
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        assert_eq!(err, "会话消息队列已满，请稍后重试。");

        // Closed channel: the receiver is gone.
        let closed = PeerInbox::new();
        let rx = closed.take_receiver().expect("receiver");
        drop(rx);
        let err = closed
            .send_and_wait_with_timeout(
                "from".into(),
                PathBuf::from("/p/from"),
                "to".into(),
                "closed".into(),
                Duration::from_secs(1),
            )
            .await
            .unwrap_err();
        assert_eq!(err, "会话消息通道未连接（服务已关闭）。");
    }

    #[test]
    fn format_peer_message_handles_title_and_project() {
        assert_eq!(
            format_peer_message(
                "thread-1",
                Some("后端 API 调整"),
                Path::new("/repos/backend"),
                "你好"
            ),
            "[来自会话 thread-1 | 后端 API 调整 @ backend] 你好"
        );
        assert_eq!(
            format_peer_message("thread-1", None, Path::new("/repos/backend"), "hi"),
            "[来自会话 thread-1 @ backend] hi"
        );
        assert_eq!(
            format_peer_message("thread-1", Some("   "), Path::new("/repos/backend"), "hi"),
            "[来自会话 thread-1 @ backend] hi"
        );
        assert_eq!(
            format_peer_message("thread-1", Some("标题"), Path::new("/"), "hi"),
            "[来自会话 thread-1 | 标题] hi"
        );
    }

    #[tokio::test]
    async fn list_sessions_filters_self_lead_and_kanban_across_projects() {
        let root = tempfile::tempdir().unwrap();
        let frontend = root.path().join("frontend");
        let backend = root.path().join("backend");
        let worktree = frontend.join(".worktrees/kanban/card-1");
        std::fs::create_dir_all(&frontend).unwrap();
        std::fs::create_dir_all(&backend).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();

        let fe_store = ThreadStore::new(&frontend);
        let be_store = ThreadStore::new(&backend);
        let wt_store = ThreadStore::new(&worktree);

        // Self, lead, and kanban card sessions must never show up.
        fe_store
            .create(&meta("thread-self", &frontend, Some("self"), 999))
            .unwrap();
        let mut lead = meta("thread-lead", &frontend, Some("frontend 组长"), 999);
        lead.role = Some(LEAD_ROLE.to_string());
        fe_store.create(&lead).unwrap();
        let mut kanban_in_project_store = meta(
            "thread-kanban-misplaced",
            &worktree,
            Some("card misplaced"),
            999,
        );
        kanban_in_project_store.driver_project = Some(frontend.display().to_string());
        fe_store.create(&kanban_in_project_store).unwrap();
        wt_store
            .create(&meta(
                "thread-kanban",
                &worktree,
                Some("card in worktree"),
                998,
            ))
            .unwrap();

        // Normal sessions across two projects.
        fe_store
            .create(&meta("thread-fe-1", &frontend, Some("前端界面"), 100))
            .unwrap();
        fe_store
            .create(&meta("thread-fe-2", &frontend, None, 250))
            .unwrap();
        be_store
            .create(&meta("thread-be-1", &backend, Some("后端 API"), 300))
            .unwrap();
        be_store
            .create(&meta("thread-be-2", &backend, None, 400))
            .unwrap();
        be_store
            .create(&meta("thread-be-old", &backend, None, 50))
            .unwrap();

        // Duplicate thread id in two stores: the first scanned entry wins.
        fe_store
            .create(&meta("thread-dup", &frontend, Some("dup frontend"), 600))
            .unwrap();
        be_store
            .create(&meta("thread-dup", &backend, Some("dup backend"), 700))
            .unwrap();

        let index_path = root.path().join("workspaces.json");
        let index = WorkspaceIndex::new(index_path.clone());
        // `add` inserts at the front, so adding backend first makes frontend scan first.
        index.add(&backend).unwrap();
        index.add(&frontend).unwrap();
        index.add(&worktree).unwrap();
        let index = Arc::new(index);

        let live = Arc::new(LiveSessions::new());
        let status_of = |status: ThreadStatus| Arc::new(std::sync::Mutex::new(status));
        let (tx1, _rx1) = tokio::sync::mpsc::channel(8);
        let _r1 = LiveSessionRegistration::install_with_status(
            Arc::clone(&live),
            "thread-fe-1",
            None,
            tx1,
            Some(status_of(ThreadStatus::Running)),
        );
        let (tx2, _rx2) = tokio::sync::mpsc::channel(8);
        let _r2 = LiveSessionRegistration::install(Arc::clone(&live), "thread-fe-2", None, tx2);
        let (tx3, _rx3) = tokio::sync::mpsc::channel(8);
        let _r3 = LiveSessionRegistration::install_with_status(
            Arc::clone(&live),
            "thread-be-1",
            None,
            tx3,
            Some(status_of(ThreadStatus::Idle)),
        );
        let (tx4, _rx4) = tokio::sync::mpsc::channel(8);
        let _r4 = LiveSessionRegistration::install_with_status(
            Arc::clone(&live),
            "thread-be-2",
            None,
            tx4,
            Some(status_of(ThreadStatus::AwaitingApproval)),
        );

        let tool = ListSessionsTool::new(
            "thread-self".to_string(),
            Arc::clone(&index),
            Some(Arc::clone(&live)),
            constant(true),
        );

        let result = tool.call(serde_json::json!({})).await;
        assert!(!result.is_error, "unexpected error: {}", text_of(&result));
        let parsed: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let sessions = parsed["sessions"].as_array().unwrap();
        let ids: Vec<&str> = sessions
            .iter()
            .map(|s| s["thread_id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "thread-dup",
                "thread-be-2",
                "thread-be-1",
                "thread-fe-2",
                "thread-fe-1",
                "thread-be-old",
            ]
        );
        let row = |id: &str| {
            sessions
                .iter()
                .find(|s| s["thread_id"] == id)
                .cloned()
                .expect("row must exist")
        };
        assert_eq!(row("thread-fe-1")["status"], "running");
        assert_eq!(row("thread-fe-1")["project"], "frontend");
        assert_eq!(row("thread-fe-1")["title"], "前端界面");
        assert_eq!(row("thread-fe-2")["status"], "idle");
        assert!(row("thread-fe-2")["title"].is_null());
        assert_eq!(row("thread-be-1")["status"], "idle");
        assert_eq!(row("thread-be-2")["status"], "running");
        assert_eq!(row("thread-be-old")["status"], "cold");
        assert_eq!(row("thread-be-old")["project"], "backend");
        assert_eq!(row("thread-be-old")["updated_at"], 50);
        // Dedupe kept the first-scanned (frontend) copy.
        assert_eq!(row("thread-dup")["project"], "frontend");
        assert_eq!(
            sessions
                .iter()
                .filter(|s| s["thread_id"] == "thread-dup")
                .count(),
            1
        );
        assert_eq!(sessions.len(), 6);

        // Case-insensitive project filter on path / directory name.
        let filtered = tool.call(serde_json::json!({ "project": "BACK" })).await;
        assert!(!filtered.is_error);
        let parsed: Value = serde_json::from_str(&text_of(&filtered)).unwrap();
        let ids: Vec<&str> = parsed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["thread_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["thread-be-2", "thread-be-1", "thread-be-old"]);

        let filtered = tool
            .call(serde_json::json!({ "project": "FrOnTeNd" }))
            .await;
        let parsed: Value = serde_json::from_str(&text_of(&filtered)).unwrap();
        let ids: Vec<&str> = parsed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["thread_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["thread-dup", "thread-fe-2", "thread-fe-1"]);

        // Limit truncates after sorting; 0 is clamped up to 1, huge values clamp to 100.
        let limited = tool.call(serde_json::json!({ "limit": 2 })).await;
        let parsed: Value = serde_json::from_str(&text_of(&limited)).unwrap();
        let ids: Vec<&str> = parsed["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["thread_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["thread-dup", "thread-be-2"]);

        let limited = tool.call(serde_json::json!({ "limit": 0 })).await;
        let parsed: Value = serde_json::from_str(&text_of(&limited)).unwrap();
        assert_eq!(parsed["sessions"].as_array().unwrap().len(), 1);

        let limited = tool.call(serde_json::json!({ "limit": 1000 })).await;
        let parsed: Value = serde_json::from_str(&text_of(&limited)).unwrap();
        assert_eq!(parsed["sessions"].as_array().unwrap().len(), 6);

        // Without a live-sessions view, every session is cold.
        let tool_no_live = ListSessionsTool::new(
            "thread-self".to_string(),
            Arc::clone(&index),
            None,
            constant(true),
        );
        let result = tool_no_live.call(serde_json::json!({})).await;
        let parsed: Value = serde_json::from_str(&text_of(&result)).unwrap();
        assert!(
            parsed["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["status"] == "cold")
        );
    }

    #[tokio::test]
    async fn tools_reject_when_gate_flipped_off_at_runtime() {
        let flag = Arc::new(AtomicBool::new(true));
        let flag_read = Arc::clone(&flag);
        let gate: FeatureGate = Arc::new(move || flag_read.load(Ordering::Relaxed));

        let root = tempfile::tempdir().unwrap();
        let index = Arc::new(WorkspaceIndex::new(root.path().join("workspaces.json")));
        let list_tool = ListSessionsTool::new("self".to_string(), index, None, Arc::clone(&gate));
        let inbox = PeerInbox::new();
        let send_tool = SendToSessionTool::new(
            inbox,
            "self".to_string(),
            PathBuf::from("/repos/here"),
            Arc::clone(&gate),
        );

        // Gate on: list_sessions works.
        let ok = list_tool.call(serde_json::json!({})).await;
        assert!(!ok.is_error, "unexpected error: {}", text_of(&ok));

        // Flip the gate off at runtime: both tools reject immediately.
        flag.store(false, Ordering::Relaxed);

        let list_res = list_tool.call(serde_json::json!({})).await;
        assert!(list_res.is_error);
        assert!(
            text_of(&list_res).contains("会话互聊功能未开启"),
            "got: {}",
            text_of(&list_res)
        );

        let send_res = send_tool
            .call(serde_json::json!({ "thread_id": "other", "message": "hi" }))
            .await;
        assert!(send_res.is_error);
        assert!(
            text_of(&send_res).contains("会话互聊功能未开启"),
            "got: {}",
            text_of(&send_res)
        );
    }

    #[tokio::test]
    async fn send_to_session_tool_validates_and_round_trips() {
        let inbox = PeerInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver");
        let tool = SendToSessionTool::new(
            inbox.clone(),
            "self-thread".to_string(),
            PathBuf::from("/repos/sender"),
            constant(true),
        );

        let res = tool
            .call(serde_json::json!({ "thread_id": "  ", "message": "hi" }))
            .await;
        assert!(res.is_error);
        assert!(text_of(&res).contains("目标会话 ID 不能为空"));

        let res = tool
            .call(serde_json::json!({ "thread_id": "other", "message": "   " }))
            .await;
        assert!(res.is_error);
        assert!(text_of(&res).contains("消息内容不能为空"));

        let res = tool
            .call(serde_json::json!({ "thread_id": "self-thread", "message": "hi" }))
            .await;
        assert!(res.is_error);
        assert!(text_of(&res).contains("不能向当前会话自身发送消息"));

        let call_task = tokio::spawn({
            let tool = SendToSessionTool::new(
                inbox,
                "self-thread".to_string(),
                PathBuf::from("/repos/sender"),
                constant(true),
            );
            async move {
                tool.call(serde_json::json!({ "thread_id": " target ", "message": "  hello  " }))
                    .await
            }
        });
        let req = rx.recv().await.expect("request must arrive");
        assert_eq!(req.from_thread_id, "self-thread");
        assert_eq!(req.from_cwd, PathBuf::from("/repos/sender"));
        assert_eq!(req.to_thread_id, "target");
        assert_eq!(req.message, "hello");
        req.reply
            .send(Ok("消息已异步投递至会话 target。".into()))
            .unwrap();
        let res = call_task.await.unwrap();
        assert!(!res.is_error, "unexpected error: {}", text_of(&res));
        assert_eq!(text_of(&res), "消息已异步投递至会话 target。");

        // The main loop's rejection is surfaced as a tool error.
        let rejecting_inbox = PeerInbox::new();
        let mut rejecting_rx = rejecting_inbox.take_receiver().expect("receiver");
        let rejecting_tool = SendToSessionTool::new(
            rejecting_inbox,
            "self-thread".to_string(),
            PathBuf::from("/repos/sender"),
            constant(true),
        );
        let reject_task = tokio::spawn(async move {
            rejecting_tool
                .call(serde_json::json!({ "thread_id": "gone", "message": "hello" }))
                .await
        });
        let req = rejecting_rx.recv().await.expect("request must arrive");
        req.reply
            .send(Err("未找到目标会话 gone。".to_string()))
            .unwrap();
        let res = reject_task.await.unwrap();
        assert!(res.is_error);
        assert!(text_of(&res).contains("未找到目标会话 gone"));

        // Schema and metadata contracts.
        let fresh_tool = SendToSessionTool::new(
            PeerInbox::new(),
            "self-thread".to_string(),
            PathBuf::from("/repos/sender"),
            constant(true),
        );
        assert_eq!(fresh_tool.name(), "send_to_session");
        assert_eq!(fresh_tool.schema()["additionalProperties"], false);
        assert_eq!(
            fresh_tool.schema()["required"],
            serde_json::json!(["thread_id", "message"])
        );
        let meta = fresh_tool.metadata();
        assert_eq!(
            meta.source,
            ToolSource::Extension {
                name: "session_messaging".to_string()
            }
        );
        assert!(!meta.requires_confirmation);
        assert!(!meta.read_only);

        // List tool schema / metadata.
        let root = tempfile::tempdir().unwrap();
        let list_tool = ListSessionsTool::new(
            "self".into(),
            Arc::new(WorkspaceIndex::new(root.path().join("workspaces.json"))),
            None,
            constant(true),
        );
        assert_eq!(list_tool.name(), "list_sessions");
        assert_eq!(list_tool.schema()["additionalProperties"], false);
        assert_eq!(list_tool.schema()["properties"]["limit"]["minimum"], 1);
        assert_eq!(list_tool.schema()["properties"]["limit"]["maximum"], 100);
        let meta = list_tool.metadata();
        assert_eq!(
            meta.source,
            ToolSource::Extension {
                name: "session_messaging".to_string()
            }
        );
        assert!(!meta.requires_confirmation);
        assert!(meta.read_only);
    }

    #[test]
    fn format_peer_message_with_env_prefixes_remote_environment() {
        let msg = format_peer_message_with_env(
            Some("prod-gpu"),
            "thread-123",
            Some("训练任务"),
            Some("trainer"),
            "loss 已收敛",
        );
        assert_eq!(
            msg,
            "[来自会话 prod-gpu:thread-123 | 训练任务 @ trainer] loss 已收敛"
        );
    }

    #[test]
    fn format_peer_message_with_env_matches_legacy_when_local() {
        let msg =
            format_peer_message_with_env(None, "thread-123", Some("后端"), Some("api"), "改好了");
        assert_eq!(msg, "[来自会话 thread-123 | 后端 @ api] 改好了");
    }

    #[tokio::test]
    async fn peer_relay_client_resolves_matching_request_id() {
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let mut rx = hub.register(crate::broadcast::ClientId::local());
        let relay = PeerRelayClient::new(hub);
        relay.configure(true, "local".into(), "本机".into());

        let relay_bg = relay.clone();
        let handle = tokio::spawn(async move {
            relay_bg
                .request(
                    "peer/listRemoteSessions",
                    serde_json::json!({"limit": 10}),
                    Duration::from_secs(2),
                )
                .await
        });

        let frame = rx.recv().await.expect("reverse request frame");
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(
            id.starts_with(PEER_REQ_PREFIX),
            "id must carry the prefix: {id}"
        );
        assert_eq!(frame["jsonrpc"], crate::protocol::JSONRPC_VERSION);
        assert_eq!(frame["method"], "peer/listRemoteSessions");
        assert_eq!(frame["params"], serde_json::json!({"limit": 10}));

        assert!(
            relay
                .try_resolve(&id, Ok(serde_json::json!({"sessions": []})))
                .await
        );
        assert!(!relay.try_resolve("perm-1", Ok(serde_json::json!({}))).await);

        let res = handle.await.unwrap().expect("resolved ok");
        assert_eq!(res, serde_json::json!({"sessions": []}));
    }

    #[test]
    fn peer_relay_config_defaults_to_disabled_and_local() {
        assert_eq!(PEER_LIST_REMOTE_TIMEOUT, Duration::from_secs(5));
        assert_eq!(PEER_REQ_PREFIX, "peer-req-");

        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let relay = PeerRelayClient::new(hub);
        let cfg = relay.config();
        assert!(!cfg.enabled, "relay must start disabled for old clients");
        assert_eq!(cfg.slot_id, "local");
        assert_eq!(cfg.slot_label, "local");

        relay.configure(true, "prod-gpu".into(), "GPU 服务器".into());
        let cfg = relay.config();
        assert!(cfg.enabled);
        assert_eq!(cfg.slot_id, "prod-gpu");
        assert_eq!(cfg.slot_label, "GPU 服务器");
    }

    #[tokio::test]
    async fn peer_relay_client_times_out_and_drops_the_pending_entry() {
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let _rx = hub.register(crate::broadcast::ClientId::local());
        let relay = PeerRelayClient::new(hub);

        let err = relay
            .request(
                "peer/forwardMessage",
                serde_json::json!({}),
                Duration::from_millis(10),
            )
            .await
            .unwrap_err();
        assert!(err.contains("超时"), "expected a timeout error, got: {err}");

        // 超时后等待表已清空：迟到的响应不会再命中任何请求。
        assert!(
            !relay
                .try_resolve(&format!("{PEER_REQ_PREFIX}0"), Ok(serde_json::json!({})))
                .await
        );
    }

    #[test]
    fn scan_local_sessions_excludes_filters_and_limits() {
        let root = tempfile::tempdir().unwrap();
        let frontend = root.path().join("frontend");
        let backend = root.path().join("backend");
        std::fs::create_dir_all(&frontend).unwrap();
        std::fs::create_dir_all(&backend).unwrap();
        let fe_store = ThreadStore::new(&frontend);
        let be_store = ThreadStore::new(&backend);
        fe_store
            .create(&meta("thread-fe", &frontend, Some("前端"), 100))
            .unwrap();
        be_store
            .create(&meta("thread-be-old", &backend, None, 50))
            .unwrap();
        be_store
            .create(&meta("thread-be-new", &backend, Some("后端"), 300))
            .unwrap();

        let index = WorkspaceIndex::new(root.path().join("workspaces.json"));
        index.add(&frontend).unwrap();
        index.add(&backend).unwrap();

        // 不排除任何会话：`peer/listSessions` 用它汇总本环境的全部普通会话。
        let all = scan_local_sessions(&index, None, None, None, 30);
        let ids: Vec<&str> = all.iter().map(|r| r.thread_id.as_str()).collect();
        assert_eq!(ids, vec!["thread-be-new", "thread-fe", "thread-be-old"]);
        assert_eq!(all[0].title.as_deref(), Some("后端"));
        assert_eq!(all[0].cwd, backend.display().to_string());
        assert_eq!(all[0].project, "backend");
        assert_eq!(all[0].status, "cold");
        assert_eq!(all[0].updated_at, 300);
        assert_eq!(all[2].title, None);

        let excluded = scan_local_sessions(&index, None, Some("thread-be-new"), None, 30);
        let ids: Vec<&str> = excluded.iter().map(|r| r.thread_id.as_str()).collect();
        assert_eq!(ids, vec!["thread-fe", "thread-be-old"]);

        let limited = scan_local_sessions(&index, None, None, None, 1);
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].thread_id, "thread-be-new");

        // project 过滤大小写不敏感，且两端的空白被忽略。
        let filtered = scan_local_sessions(&index, None, None, Some(" BACK "), 30);
        let ids: Vec<&str> = filtered.iter().map(|r| r.thread_id.as_str()).collect();
        assert_eq!(ids, vec!["thread-be-new", "thread-be-old"]);

        // 空白过滤串等于不过滤。
        let blank = scan_local_sessions(&index, None, None, Some("   "), 30);
        assert_eq!(blank.len(), 3);
    }

    /// 建一套 `Broadcaster` + 已注册客户端接收端，用于拦截工具发出的反向请求。
    fn relay_fixture() -> (Arc<PeerRelayClient>, mpsc::Receiver<Value>) {
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let rx = hub.register(crate::broadcast::ClientId::local());
        (Arc::new(PeerRelayClient::new(hub)), rx)
    }

    fn session_ids(result: &ToolResult) -> Vec<String> {
        let parsed: Value = serde_json::from_str(&text_of(result)).unwrap();
        parsed["sessions"]
            .as_array()
            .expect("sessions array")
            .iter()
            .map(|s| s["thread_id"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn list_sessions_merges_remote_sessions_and_sorts_by_updated_at() {
        let root = tempfile::tempdir().unwrap();
        let frontend = root.path().join("frontend");
        std::fs::create_dir_all(&frontend).unwrap();
        let store = ThreadStore::new(&frontend);
        store
            .create(&meta("thread-self", &frontend, Some("自己"), 999))
            .unwrap();
        store
            .create(&meta("thread-local-new", &frontend, Some("本机新"), 100))
            .unwrap();
        store
            .create(&meta("thread-local-old", &frontend, Some("本机旧"), 50))
            .unwrap();
        let index = Arc::new(WorkspaceIndex::new(root.path().join("workspaces.json")));
        index.add(&frontend).unwrap();

        let (relay, mut hub_rx) = relay_fixture();
        relay.configure(true, "local".into(), "本机".into());
        let tool = Arc::new(ListSessionsTool::with_relay(
            "thread-self".to_string(),
            index,
            None,
            constant(true),
            Some(Arc::clone(&relay)),
        ));

        let remote_session = serde_json::json!({
            "environment": "prod-gpu",
            "environment_label": "GPU 服务器",
            "thread_id": "thread-remote",
            "title": "训练任务",
            "cwd": "/data/train",
            "project": "train",
            "status": "running",
            "updated_at": 200,
        });

        // 第一轮：不带过滤，远端会话更新的 updated_at 必须排到最前。
        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move { tool.call(serde_json::json!({})).await })
        };
        let frame = hub_rx.recv().await.expect("reverse request frame");
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(id.starts_with(PEER_REQ_PREFIX), "id must keep prefix: {id}");
        assert_eq!(frame["method"], "peer/listRemoteSessions");
        assert_eq!(frame["params"]["limit"], 30);
        assert!(
            frame["params"].get("environment").is_none(),
            "no environment filter must omit the key: {}",
            frame["params"]
        );
        assert!(
            relay
                .try_resolve(
                    &id,
                    Ok(serde_json::json!({ "sessions": [remote_session.clone()] }))
                )
                .await
        );

        let result = call.await.unwrap();
        assert!(!result.is_error, "unexpected error: {}", text_of(&result));
        assert_eq!(
            session_ids(&result),
            vec!["thread-remote", "thread-local-new", "thread-local-old"],
            "merged newest-first"
        );
        let parsed: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let sessions = parsed["sessions"].as_array().unwrap();
        assert_eq!(sessions[0]["environment"], "prod-gpu");
        assert_eq!(sessions[0]["environment_label"], "GPU 服务器");
        assert_eq!(sessions[0]["is_current_environment"], false);
        assert_eq!(sessions[0]["title"], "训练任务");
        assert_eq!(sessions[0]["status"], "running");
        assert_eq!(sessions[1]["environment"], "local");
        assert_eq!(sessions[1]["environment_label"], "本机");
        assert_eq!(sessions[1]["is_current_environment"], true);
        assert_eq!(sessions[2]["is_current_environment"], true);

        // 第二轮：environment / project / limit 原样转给客户端，本机行被
        // environment 过滤掉（远端汇总交给桌面端处理）。
        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move {
                tool.call(serde_json::json!({
                    "environment": " prod-gpu ",
                    "project": " frontend ",
                    "limit": 2
                }))
                .await
            })
        };
        let frame = hub_rx.recv().await.expect("reverse request frame");
        assert_eq!(frame["params"]["environment"], "prod-gpu");
        assert_eq!(frame["params"]["project"], "frontend");
        assert_eq!(frame["params"]["limit"], 2);
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(
            relay
                .try_resolve(
                    &id,
                    Ok(serde_json::json!({ "sessions": [remote_session.clone()] }))
                )
                .await
        );
        let result = call.await.unwrap();
        assert!(!result.is_error, "unexpected error: {}", text_of(&result));
        assert_eq!(session_ids(&result), vec!["thread-remote"]);

        // 第三轮：合并后按 updated_at 倒序截断到 limit。
        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move { tool.call(serde_json::json!({ "limit": 1 })).await })
        };
        let frame = hub_rx.recv().await.expect("reverse request frame");
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(
            relay
                .try_resolve(&id, Ok(serde_json::json!({ "sessions": [remote_session] })))
                .await
        );
        let result = call.await.unwrap();
        assert_eq!(session_ids(&result), vec!["thread-remote"]);
    }

    #[tokio::test]
    async fn list_sessions_degrades_gracefully_when_relay_disabled() {
        let root = tempfile::tempdir().unwrap();
        let frontend = root.path().join("frontend");
        std::fs::create_dir_all(&frontend).unwrap();
        ThreadStore::new(&frontend)
            .create(&meta("thread-local", &frontend, Some("本机"), 100))
            .unwrap();
        let index = Arc::new(WorkspaceIndex::new(root.path().join("workspaces.json")));
        index.add(&frontend).unwrap();

        let (relay, mut hub_rx) = relay_fixture();
        relay.configure(false, "local".into(), "本机".into());
        let tool = ListSessionsTool::with_relay(
            "thread-self".to_string(),
            index,
            None,
            constant(true),
            Some(Arc::clone(&relay)),
        );

        let result = tool.call(serde_json::json!({})).await;
        assert!(!result.is_error, "unexpected error: {}", text_of(&result));
        let parsed: Value = serde_json::from_str(&text_of(&result)).unwrap();
        let sessions = parsed["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["thread_id"], "thread-local");
        assert_eq!(sessions[0]["environment"], "local");
        assert_eq!(sessions[0]["environment_label"], "本机");
        assert_eq!(sessions[0]["is_current_environment"], true);
        assert!(
            hub_rx.try_recv().is_err(),
            "disabled relay must not broadcast any reverse request"
        );
    }

    #[tokio::test]
    async fn send_to_session_forwards_via_relay_for_remote_environment() {
        let root = tempfile::tempdir().unwrap();
        let here = root.path().join("web");
        std::fs::create_dir_all(&here).unwrap();
        ThreadStore::new(&here)
            .create(&meta("thread-self", &here, Some("前端调整"), 10))
            .unwrap();

        let (relay, mut hub_rx) = relay_fixture();
        relay.configure(true, "local".into(), "本机".into());
        let tool = Arc::new(SendToSessionTool::with_relay(
            PeerInbox::new(),
            "thread-self".to_string(),
            here.clone(),
            constant(true),
            Some(Arc::clone(&relay)),
        ));

        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move {
                tool.call(serde_json::json!({
                    "thread_id": " thread-xyz ",
                    "message": " 请帮我看下训练日志 ",
                    "environment": " prod-gpu "
                }))
                .await
            })
        };
        let frame = hub_rx.recv().await.expect("reverse request frame");
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(id.starts_with(PEER_REQ_PREFIX), "id must keep prefix: {id}");
        assert_eq!(frame["method"], "peer/forwardMessage");
        assert_eq!(
            frame["params"],
            serde_json::json!({
                "from_thread_id": "thread-self",
                "from_title": "前端调整",
                "from_project": "web",
                "to_environment": "prod-gpu",
                "to_thread_id": "thread-xyz",
                "message": "请帮我看下训练日志",
            })
        );
        assert!(
            relay
                .try_resolve(
                    &id,
                    Ok(serde_json::json!({ "ok": true, "receipt": "已投递" }))
                )
                .await
        );
        let res = call.await.unwrap();
        assert!(!res.is_error, "unexpected error: {}", text_of(&res));
        assert_eq!(text_of(&res), "已投递");

        // 业务失败由客户端包装成 `{ ok: false, error }`，工具透传为错误。
        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move {
                tool.call(serde_json::json!({
                    "thread_id": "thread-xyz",
                    "message": "再试一次",
                    "environment": "prod-gpu"
                }))
                .await
            })
        };
        let frame = hub_rx.recv().await.expect("reverse request frame");
        let id = frame["id"].as_str().expect("string id").to_string();
        assert!(
            relay
                .try_resolve(
                    &id,
                    Ok(serde_json::json!({
                        "ok": false,
                        "error": "目标环境 \"prod-gpu\" 未连接，请先在桌面端连接后再重试。"
                    }))
                )
                .await
        );
        let res = call.await.unwrap();
        assert!(res.is_error);
        assert!(
            text_of(&res).contains("未连接"),
            "expected the client error to be surfaced, got: {}",
            text_of(&res)
        );
    }

    #[tokio::test]
    async fn send_to_session_rejects_remote_when_relay_disabled() {
        let (relay, mut hub_rx) = relay_fixture();
        relay.configure(false, "local".into(), "本机".into());
        let inbox = PeerInbox::new();
        let mut inbox_rx = inbox.take_receiver().expect("receiver");
        let tool = SendToSessionTool::with_relay(
            inbox,
            "thread-self".to_string(),
            PathBuf::from("/repos/sender"),
            constant(true),
            Some(relay),
        );

        let res = tool
            .call(serde_json::json!({
                "thread_id": "thread-xyz",
                "message": "hi",
                "environment": "prod-gpu"
            }))
            .await;
        assert!(res.is_error);
        assert_eq!(
            text_of(&res),
            "error: 当前客户端不支持跨环境会话互聊，仅支持向当前环境内的会话发送消息。"
        );
        assert!(
            inbox_rx.try_recv().is_err(),
            "a remote target must never fall back to the local inbox"
        );
        assert!(
            hub_rx.try_recv().is_err(),
            "disabled relay must not broadcast any reverse request"
        );

        // 未接入中继（等价于 relay 未开启）时同样拒绝。
        let tool = SendToSessionTool::new(
            PeerInbox::new(),
            "thread-self".to_string(),
            PathBuf::from("/repos/sender"),
            constant(true),
        );
        let res = tool
            .call(serde_json::json!({
                "thread_id": "thread-xyz",
                "message": "hi",
                "environment": "prod-gpu"
            }))
            .await;
        assert!(res.is_error);
        assert!(
            text_of(&res).contains("当前客户端不支持跨环境会话互聊"),
            "got: {}",
            text_of(&res)
        );
    }

    #[tokio::test]
    async fn send_to_session_uses_local_inbox_when_environment_matches_current_slot() {
        let (relay, mut hub_rx) = relay_fixture();
        relay.configure(true, "local".into(), "本机".into());
        let inbox = PeerInbox::new();
        let mut inbox_rx = inbox.take_receiver().expect("receiver");
        let tool = Arc::new(SendToSessionTool::with_relay(
            inbox,
            "thread-self".to_string(),
            PathBuf::from("/repos/sender"),
            constant(true),
            Some(Arc::clone(&relay)),
        ));

        // 显式指向当前槽位：走本地快路径。
        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move {
                tool.call(serde_json::json!({
                    "thread_id": " target ",
                    "message": "hi",
                    "environment": "local"
                }))
                .await
            })
        };
        let req = inbox_rx.recv().await.expect("local inbox request");
        assert_eq!(req.from_thread_id, "thread-self");
        assert_eq!(req.from_cwd, PathBuf::from("/repos/sender"));
        assert_eq!(req.to_thread_id, "target");
        assert_eq!(req.message, "hi");
        assert_eq!(req.from_environment, None, "local fast path stays same-env");
        req.reply
            .send(Ok("消息已异步投递至会话 target。".into()))
            .unwrap();
        let res = call.await.unwrap();
        assert!(!res.is_error, "unexpected error: {}", text_of(&res));
        assert_eq!(text_of(&res), "消息已异步投递至会话 target。");

        // 空白 environment 等价于省略，同样走本地快路径。
        let call = {
            let tool = Arc::clone(&tool);
            tokio::spawn(async move {
                tool.call(serde_json::json!({
                    "thread_id": "target",
                    "message": "hi again",
                    "environment": "   "
                }))
                .await
            })
        };
        let req = inbox_rx.recv().await.expect("local inbox request");
        assert_eq!(req.message, "hi again");
        req.reply.send(Ok("已投递".into())).unwrap();
        let res = call.await.unwrap();
        assert_eq!(text_of(&res), "已投递");

        assert!(
            hub_rx.try_recv().is_err(),
            "current-slot targets must not emit any reverse request"
        );
    }
}
