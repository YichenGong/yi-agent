//! 普通会话跨项目互聊（`session_messaging`）的信箱、防循环熔断与模型工具。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

use crate::driver_worktree::is_driver_worktree;
use crate::live_sessions::LiveSessions;
use crate::peer_gate::{PeerMessagingGate, is_session_messaging_enabled};
use crate::thread_store::{ThreadStore, is_lead_meta};
use crate::workspace_index::WorkspaceIndex;

pub const PEER_ACTION_TIMEOUT: Duration = Duration::from_secs(15);
pub const PEER_MAX_AUTO_EXCHANGES: u32 = 6;
const PEER_INBOX_CAPACITY: usize = 64;

#[derive(Debug)]
pub struct PeerMessageRequest {
    pub from_thread_id: String,
    pub from_cwd: PathBuf,
    pub to_thread_id: String,
    pub message: String,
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
        let (reply_tx, reply_rx) = oneshot::channel();
        let req = PeerMessageRequest {
            from_thread_id,
            from_cwd,
            to_thread_id,
            message,
            reply: reply_tx,
        };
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
pub fn format_peer_message(
    from_thread_id: &str,
    from_title: Option<&str>,
    from_cwd: &Path,
    message: &str,
) -> String {
    let mut header = format!("[来自会话 {from_thread_id}");
    if let Some(title) = from_title.map(str::trim).filter(|t| !t.is_empty()) {
        header.push_str(&format!(" | {title}"));
    }
    let project = from_cwd.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if !project.is_empty() {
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

#[derive(Debug, Deserialize)]
struct ListSessionsArgs {
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub struct ListSessionsTool {
    self_thread_id: String,
    workspaces: Arc<WorkspaceIndex>,
    live_sessions: Option<Arc<LiveSessions>>,
    peer_gate: PeerMessagingGate,
}

impl ListSessionsTool {
    pub fn new(
        self_thread_id: String,
        workspaces: Arc<WorkspaceIndex>,
        live_sessions: Option<Arc<LiveSessions>>,
        peer_gate: PeerMessagingGate,
    ) -> Self {
        Self {
            self_thread_id,
            workspaces,
            live_sessions,
            peer_gate,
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
        if !is_session_messaging_enabled(Some(&self.peer_gate)) {
            return ToolResult::error("会话互聊实验功能未开启。");
        }
        let parsed: ListSessionsArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let limit = parsed.limit.unwrap_or(30).clamp(1, 100);
        let project_filter = parsed
            .project
            .map(|p| p.trim().to_lowercase())
            .filter(|p| !p.is_empty());

        let mut seen: HashSet<String> = HashSet::new();
        let mut rows: Vec<Value> = Vec::new();
        for dir in self.workspaces.picker_list() {
            let store = ThreadStore::new(Path::new(&dir));
            let metas = match store.list() {
                Ok(m) => m,
                Err(e) => {
                    eprintln!("[app-server] list_sessions: cannot list {dir}: {e}");
                    continue;
                }
            };
            for meta in metas {
                if meta.thread_id == self.self_thread_id {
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
                let status = self
                    .live_sessions
                    .as_ref()
                    .map(|live| live.status_of(&meta.thread_id))
                    .unwrap_or("cold");
                rows.push(serde_json::json!({
                    "thread_id": meta.thread_id,
                    "title": meta.title,
                    "cwd": meta.cwd,
                    "project": project,
                    "status": status,
                    "updated_at": meta.updated_at,
                }));
            }
        }
        rows.sort_by(|a, b| {
            let key = |v: &Value| v["updated_at"].as_i64().unwrap_or(0);
            key(b).cmp(&key(a))
        });
        rows.truncate(limit);
        ToolResult::text(serde_json::json!({ "sessions": rows }).to_string())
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
}

pub struct SendToSessionTool {
    inbox: PeerInbox,
    from_thread_id: String,
    from_cwd: PathBuf,
    peer_gate: PeerMessagingGate,
}

impl SendToSessionTool {
    pub fn new(
        inbox: PeerInbox,
        from_thread_id: String,
        from_cwd: PathBuf,
        peer_gate: PeerMessagingGate,
    ) -> Self {
        Self {
            inbox,
            from_thread_id,
            from_cwd,
            peer_gate,
        }
    }
}

#[async_trait::async_trait]
impl Tool for SendToSessionTool {
    fn name(&self) -> &str {
        "send_to_session"
    }

    fn description(&self) -> &str {
        "向指定普通会话异步发送一条消息，入队或唤醒后立即返回，不等待对方回复。目标 thread_id 可通过 list_sessions 获取。"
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
                }
            },
            "required": ["thread_id", "message"],
            "additionalProperties": false
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        if !is_session_messaging_enabled(Some(&self.peer_gate)) {
            return ToolResult::error("会话互聊实验功能未开启。");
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
        if thread_id == self.from_thread_id {
            return ToolResult::error("不能向当前会话自身发送消息。");
        }
        match self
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

    use crate::live_sessions::LiveSessionRegistration;
    use crate::peer_gate::constant;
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
            anchor_sha: None,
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
        let gate: PeerMessagingGate = Arc::new(move || flag_read.load(Ordering::Relaxed));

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
            text_of(&list_res).contains("会话互聊实验功能未开启"),
            "got: {}",
            text_of(&list_res)
        );

        let send_res = send_tool
            .call(serde_json::json!({ "thread_id": "other", "message": "hi" }))
            .await;
        assert!(send_res.is_error);
        assert!(
            text_of(&send_res).contains("会话互聊实验功能未开启"),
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
}
