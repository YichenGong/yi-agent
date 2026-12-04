//! 组长通道:把普通会话的消息投给所属项目的组长。
//!
//! 为什么在此处中转而不直连子 agent runtime:`ThreadRoot` 的 attach key 是
//! `thread:<id>`,daemon 的 `is_descendant_of` 只认自身子树,两个会话的 root
//! 互相不可达(测试 `two_conversation_roots_do_not_share_children_or_reach_across`
//! 刻意钉住了这条不变量)。给会话开一张指向组长 root 的 capability 会破坏它,
//! 因此 thread → 组长的通信一律经 app-server 中转:app-server 本就持有
//! 「thread → 项目 → 组长」的映射。
//!
//! 投递是**单向且非阻塞**的:工具把消息放进该项目组长的信箱即返回,不等待回复。
//! 阻塞往返(A `LeadReplies` 登记表 + 收尾回填)已被 2026-12-02 的 reshaping 移除,
//! 理由见 `docs/superpowers/specs/2026-12-02-lead-agent-reshape-design.md` §3:
//! 组长的 turn 可能很长,一个普通会话在 turn 里静等两分钟既拖住它自己,也让组长
//! 变成串行瓶颈。需要裁决就留言,组长会以它自己的节奏回应。

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use yi_agent_core::{Tool, ToolMetadata, ToolResult, ToolSource};

use crate::thread_store::{LEAD_ROLE, ThreadMeta, ThreadMode, ThreadStore};

/// 组长会话的角色提示词。
///
/// 追加在**整个 prompt 的最后**（见 `RuntimeConfig::role_prompt` 的顺序契约）：
/// 默认提示词 → 用户段 → 项目指令 → 环境 → 日期 → catalog → 本段。位置在最后是
/// 有意的——组长身份与只读纪律不能被任何一次设置刷新挤到前面去。
///
/// 三条内容各自对应 spec §4.3 的一项要求：身份、工具边界、只读纪律。
pub const LEAD_SYSTEM_PROMPT: &str = "\
你是当前项目的常驻组长（Project Lead）。\n\
职责：跨本项目的普通会话与看板卡片汇总进展、回答项目全局问题、沉淀长期决策与跨会话约定，并在需要时编排本项目的普通会话。\n\
工具规范：\n\
- 使用 lead_list_threads 与 lead_read_thread 按需只读查看本项目会话与看板卡片，不要臆测未读内容。\n\
- 使用 lead_remember 记录不可再生的决策理由与长期约定，使用 lead_recall 按需检索；不要把可从会话现算的瞬时状态写入记忆。\n\
- 可使用 lead_create_thread、lead_send_message、lead_close_thread、lead_delete_thread 编排本项目的普通会话，但禁止操作看板卡片会话。\n\
- 所有会话间通信均为异步投递：发出消息或派发任务后不必空等；避免与同一会话反复来回确认，触及连续自动交互上限时应暂停并交由用户介入。";

/// 一条投给组长的消息。
///
/// `project_key` 在投递侧就算好并随消息携带:主循环收到后据此把消息路由给
/// 该项目的组长 thread,不必重新反推发送方属于哪个项目。
#[derive(Debug)]
pub struct LeadEnvelope {
    pub project_key: String,
    pub from_thread_id: String,
    pub message: String,
    /// 投递回执:主循环处理完(入队成功或明确失败)后回包。
    ///
    /// `None` 的投递给不出回执(仅供不需要确认的内部调用);`ask_lead` 必带。
    /// 回执给的是「这条消息是否已进入组长的队列」,不是组长的答复——因此不会把
    /// 普通会话钉在 turn 里等组长那一轮跑完。
    pub reply: Option<oneshot::Sender<Result<(), String>>>,
}

/// 每项目一份的组长信箱。
///
/// 用 `mpsc` 而非 `broadcast`:每条消息要带一条一次性回执通道(见
/// [`LeadEnvelope::reply`]),只有一个消费者能兑现它;`broadcast` 会把同一条消息
/// 发给所有订阅者,回执端无从归属。接收端放在 `Arc<StdMutex<Option<..>>>` 里,
/// 使 [`new`](Self::new) 保持零参数、[`take_receiver`](Self::take_receiver)
/// 幂等地把接收端交给主循环——既有夹具(clone 一份进 `serve`、原件留在测试侧)
/// 零改动。与 `LeadActionInbox` 同一手法。容量 64 亦与之一致。
#[derive(Clone)]
pub struct LeadInbox {
    tx: mpsc::Sender<LeadEnvelope>,
    rx: std::sync::Arc<std::sync::Mutex<Option<mpsc::Receiver<LeadEnvelope>>>>,
}

impl LeadInbox {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel(64);
        Self {
            tx,
            rx: std::sync::Arc::new(std::sync::Mutex::new(Some(rx))),
        }
    }

    /// 取出接收端(只能取一次)。主循环在 `serve()` 里调用。
    pub fn take_receiver(&self) -> Option<mpsc::Receiver<LeadEnvelope>> {
        self.rx.lock().ok()?.take()
    }

    /// 投递一条消息(不等回执)。接收端已被取走且队列满、或服务已关闭时返回
    /// `Err`——静默丢弃会让调用方以为送达了。需要确认的路径用
    /// [`deliver_with_receipt`](Self::deliver_with_receipt)。
    pub fn deliver(&self, envelope: LeadEnvelope) -> Result<(), String> {
        // 与 `LeadActionInbox::send_and_wait_with_timeout` 同一条理由:投递跑在
        // 会话的 turn 里,在满队列上 `await` 会把调用方钉住,故用 `try_send`。
        self.tx.try_send(envelope).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => {
                "组长信箱已满，投递失败，请稍后重试。".to_string()
            }
            mpsc::error::TrySendError::Closed(_) => "组长信箱未连接（服务已关闭）。".to_string(),
        })
    }

    /// 投递一条消息并等待主循环的回执。
    ///
    /// 回执的语义是「主循环已处理这次投递」:成功即已入队给组长,失败即明确的
    /// 拒绝(开关关闭 / 熔断触顶 / 组长队列满)。超时保护调用侧——主循环卡住时
    /// 不让 turn 永久悬挂。
    pub async fn deliver_with_receipt(
        &self,
        project_key: String,
        from_thread_id: String,
        message: String,
        timeout: std::time::Duration,
    ) -> Result<(), String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.deliver(LeadEnvelope {
            project_key,
            from_thread_id,
            message,
            reply: Some(reply_tx),
        })?;
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("组长投递中断，未收到主循环回执。".to_string()),
            Err(_) => Err("组长投递超时（超过 15 秒未收到回执）。".to_string()),
        }
    }
}

impl Default for LeadInbox {
    fn default() -> Self {
        Self::new()
    }
}

/// 一次组长动作的等待上限。主循环是唯一执行者,超时上限保护的是**调用侧**
/// (`ask_lead` / 四个编排工具)不会因为主循环卡住而永久悬挂。
pub const LEAD_ACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// 组长可对本项目的普通会话执行的编排动作。
///
/// 变体与 wire 上的四个工具一一对应(`lead_create_thread` / `lead_close_thread` /
/// `lead_delete_thread` / `lead_send_message`)。动作**不在**工具里执行:工具只把
/// 请求投放进 [`LeadActionInbox`],真正动 `threads` / 磁盘的是主循环——那正是
/// 「一个主循环串行拥有 `threads`」这条前提的要求。
#[derive(Debug)]
pub enum LeadActionKind {
    CreateThread {
        title: Option<String>,
        initial_message: Option<String>,
        role: Option<yi_agent_core::subagent::task::SubagentRole>,
    },
    CloseThread {
        thread_id: String,
    },
    DeleteThread {
        thread_id: String,
    },
    SendMessage {
        thread_id: String,
        message: String,
    },
}

/// 一条投给主循环的组长动作请求。
///
/// `project_key` 在工具侧就算好并随请求携带:主循环收到后据此定位该项目的根与
/// 组长,不必从 thread id 反推。`reply` 是回执通道,主循环处理完(成功或失败)后
/// 必须回包——否则调用侧只能等到超时。
pub struct LeadActionRequest {
    pub project_key: String,
    pub from_lead_thread_id: String,
    pub kind: LeadActionKind,
    pub reply: tokio::sync::oneshot::Sender<Result<String, String>>,
}

/// 每进程一份的组长动作信箱。
///
/// 用 `mpsc` 而非 `broadcast`:每条请求都带一个一次性的 `reply` 回执通道,只有
/// 一个消费者(主循环)能兑现它;`broadcast` 会把同一条请求发给所有订阅者,回执
/// 端无从归属。接收端放在 `Arc<StdMutex<Option<..>>>` 里,使 [`new`](Self::new)
/// 保持零参数、[`take_receiver`](Self::take_receiver) 幂等地把接收端交给主循环
/// ——既有夹具(clone 一份进 `serve`、原件留在测试侧)零改动。
#[derive(Clone)]
pub struct LeadActionInbox {
    tx: tokio::sync::mpsc::Sender<LeadActionRequest>,
    rx: std::sync::Arc<std::sync::Mutex<Option<tokio::sync::mpsc::Receiver<LeadActionRequest>>>>,
}

impl LeadActionInbox {
    pub fn new() -> Self {
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        Self {
            tx,
            rx: std::sync::Arc::new(std::sync::Mutex::new(Some(rx))),
        }
    }

    /// 取出接收端(只能取一次)。主循环在 `serve()` 里调用。
    pub fn take_receiver(&self) -> Option<tokio::sync::mpsc::Receiver<LeadActionRequest>> {
        self.rx.lock().ok()?.take()
    }

    /// 投递一条动作并等回执,使用默认超时。
    pub async fn send_and_wait(
        &self,
        project_key: String,
        from_lead_thread_id: String,
        kind: LeadActionKind,
    ) -> Result<String, String> {
        self.send_and_wait_with_timeout(project_key, from_lead_thread_id, kind, LEAD_ACTION_TIMEOUT)
            .await
    }

    /// 投递一条动作并等回执,超时可自定义(单测用它避免等满 15 秒)。
    ///
    /// 投递使用 `try_send`:工具跑在会话的 turn 里,而主循环是唯一消费端,
    /// 在满队列上 `await` 会把调用方钉住。队列满即返回明确错误。
    pub async fn send_and_wait_with_timeout(
        &self,
        project_key: String,
        from_lead_thread_id: String,
        kind: LeadActionKind,
        timeout: std::time::Duration,
    ) -> Result<String, String> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let req = LeadActionRequest {
            project_key,
            from_lead_thread_id,
            kind,
            reply: reply_tx,
        };
        match self.tx.try_send(req) {
            Ok(()) => {}
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                return Err("组长动作队列已满，请稍后重试。".to_string());
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                return Err("组长动作通道未连接（服务已关闭）。".to_string());
            }
        }
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("组长动作执行中断，未收到主循环回执。".to_string()),
            Err(_) => Err("组长动作执行超时（超过 15 秒未收到回执）。".to_string()),
        }
    }
}

impl Default for LeadActionInbox {
    fn default() -> Self {
        Self::new()
    }
}

/// 生成项目组长固定标题：优先使用项目 cwd 的最后一级目录名。
pub(crate) fn lead_title_for_cwd(cwd: &Path) -> String {
    cwd.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(|name| format!("{name} 组长"))
        .unwrap_or_else(|| "组长".to_string())
}

/// 确保 `cwd` 目录存在组长 meta,返回它以及本次是否真的建了。
///
/// 只写 meta,不建 agent、不起 driver:调用点之一是 `thread/listAll`,那是纯
/// 列表查询,在上面做重活会让侧栏每次刷新都付一次装配成本。真正的 agent 由
/// 用户打开组长对话时的 `thread/resume` 建。
///
/// `created` 区分本次调用是否真的建了:`ThreadMeta` 不带该信息,故一并返回,
/// 让 `thread/lead` 能如实回答调用方。
///
/// 注意返回的是**落盘后重新查一次** `find_lead` 的结果(首次创建时也一样),
/// 而不是刚造出的那份 `meta`。竞态下用户可能拿到一份「落盘晚于别人」的 id,
/// 若直接回它,`thread/lead` 就会毒化客户端缓存:此后 `listAll` 里
/// `find_lead` 选的是另一个组长,而客户端还记着刚才那个。以 `find_lead` 的
/// 结论为唯一出口,分歧就只在落盘内存在(见 `ThreadStore::find_lead` 的注释)。
pub fn ensure_lead_meta(store: &ThreadStore, cwd: &Path) -> std::io::Result<(ThreadMeta, bool)> {
    ensure_lead_meta_with_baseline(store, cwd, None)
}

/// `ensure_lead_meta` with an explicitly known sandbox baseline.
///
/// The lead conversation runs tools like any other, so it needs the baseline it
/// is created under. Callers that have the runtime configuration pass it here;
/// callers that do not (pure listing/fan-out helpers, which must not pay for
/// configuration resolution) pass `None`, and the activation path adopts and
/// persists today's default — safe precisely because a freshly seeded lead has
/// never run a turn.
pub fn ensure_lead_meta_with_baseline(
    store: &ThreadStore,
    cwd: &Path,
    sandbox_baseline: Option<crate::session_sandbox::SandboxBaseline>,
) -> std::io::Result<(ThreadMeta, bool)> {
    // 插件 worktree(见 [`crate::driver_worktree`])不是项目:它没有组长,也绝不能
    // 有。堵在**落盘侧**是唯一能止住幽灵组长的地方——真机上已经落错的那些
    // (`role:"lead"` 且 `driver_project: None`,只有路径这条线索)由 `is_lead_meta`
    // 在读时过滤。
    if crate::driver_worktree::is_driver_worktree(cwd) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is a plugin worktree, not a project", cwd.display()),
        ));
    }
    if let Some(existing) = store.find_lead()? {
        let title = lead_title_for_cwd(cwd);
        if existing.title.as_deref() != Some(title.as_str()) {
            store.set_lead_title(&existing.thread_id, &title)?;
        }
        let normalized = store
            .load(&existing.thread_id)?
            .map(|loaded| loaded.meta)
            .unwrap_or(existing);
        return Ok((normalized, false));
    }
    // 竞态说明:两个请求同时走到这里会各造一个 meta。`find_lead` 取 `created_at`
    // 最早者,故此后所有读取都收敛到同一个;下面的复读让本次响应也以它为准。
    let now = chrono::Utc::now().timestamp_millis();
    let meta = ThreadMeta {
        thread_id: format!("thread-lead-{}", uuid::Uuid::new_v4()),
        cwd: cwd.display().to_string(),
        model: String::new(), // 空 = 跟随全局默认,与「损坏重建」同款兜底
        created_at: now,
        updated_at: now,
        title: Some(lead_title_for_cwd(cwd)),
        permission_mode: ThreadMode::Normal,
        pin_seq: None,
        driver_project: None,
        driver_ref: None,
        model_ref: None,
        reasoning_effort: None,
        tag: None,
        avatar: None,
        preserve_thinking: true,
        // 组长由 `thread/lead` 懒创建，不经 `thread/start` 的关联根快照路径；
        // 关联根是**会话级**能力增量，组长这里保持单根（空集）。
        extra_roots: Vec::new(),
        role: Some(LEAD_ROLE.to_string()),
        content_epoch: 0,
        last_item_id: None,
        anchor_sha: None,
        last_read_at: 0,
        last_completed_at: 0,
        last_input_at: 0,
        forked_from: None,
        sandbox_baseline,
    };
    store.create(&meta)?;
    // 复读:并发下这里可能读到别人先落的、`created_at` 更早的那一个。
    match store.find_lead()? {
        Some(winner) => Ok((winner, true)),
        None => Ok((meta, true)),
    }
}

/// 普通会话用来给组长留言的工具。
///
/// 单向投递:消息放进该项目组长的信箱即返回,本轮不会收到回复。刻意不提供阻塞
/// 选项——见模块文档里 reshaping 的理由。装配侧不再需要回信登记表,工具因此只有
/// 三个字段(收件箱、项目键、发送方 thread id)。
pub struct AskLeadTool {
    inbox: LeadInbox,
    project_key: String,
    from_thread_id: String,
}

#[derive(Debug, Deserialize)]
struct AskLeadArgs {
    message: String,
}

impl AskLeadTool {
    pub fn new(inbox: LeadInbox, project_key: String, from_thread_id: String) -> Self {
        Self {
            inbox,
            project_key,
            from_thread_id,
        }
    }
}

#[async_trait::async_trait]
impl Tool for AskLeadTool {
    fn name(&self) -> &str {
        "ask_lead"
    }

    fn description(&self) -> &str {
        "向本项目组长发送一条异步汇报或确认请求，消息入队后立即返回，不阻塞等待。如果需要等组长答复，可以先结束本轮，组长回复时会自动唤醒本会话。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "What the lead should know. Be specific and self-contained; the lead may not have read this conversation."
                }
            },
            "required": ["message"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: AskLeadArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let text = parsed.message.trim().to_string();
        if text.is_empty() {
            return ToolResult::error("message must not be empty");
        }
        // 等回执:送达(入队)与否是可观测的,开关关闭 / 熔断 / 队列满都如实返回
        // 错误。回执不包含组长的答复——那要等组长自己那一轮,消息里已说明。
        match self
            .inbox
            .deliver_with_receipt(
                self.project_key.clone(),
                self.from_thread_id.clone(),
                text,
                LEAD_ACTION_TIMEOUT,
            )
            .await
        {
            Ok(()) => ToolResult::text(format!(
                "已投递给你所在项目的组长 ({})。本条已入队,组长会以自己的节奏处理;本轮不会收到回复,请继续手上的工作。",
                self.project_key
            )),
            Err(e) => ToolResult::error(format!("failed to deliver to lead: {e}")),
        }
    }

    fn metadata(&self) -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Extension {
                name: "lead".to_string(),
            },
            requires_confirmation: false,
            read_only: true,
            version: None,
        }
    }
}

/// 组长编排对话的四把工具的公共底座:投递一条动作、等主循环回执。
///
/// 四个工具只在名字、参数 schema 与动作变体上不同,投递/回执/错误包装完全一致,
/// 故收敛到一处——分开写四遍最容易漂移的正是「满队列 / 超时」这两条文案。
struct OrchestrationTool {
    inbox: LeadActionInbox,
    project_key: String,
    from_lead_thread_id: String,
}

impl OrchestrationTool {
    fn new(inbox: LeadActionInbox, project_key: String, from_lead_thread_id: String) -> Self {
        Self {
            inbox,
            project_key,
            from_lead_thread_id,
        }
    }

    async fn run(&self, kind: LeadActionKind) -> ToolResult {
        match self
            .inbox
            .send_and_wait(
                self.project_key.clone(),
                self.from_lead_thread_id.clone(),
                kind,
            )
            .await
        {
            Ok(reply) => ToolResult::text(reply),
            Err(error) => ToolResult::error(error),
        }
    }

    /// 编排动作会改 `threads` 与磁盘,故都不是只读工具;也不需要用户逐次确认
    /// ——确认粒度是「组长这个能力开关」,不是每一次动作。
    fn metadata() -> ToolMetadata {
        ToolMetadata {
            source: ToolSource::Extension {
                name: "lead".to_string(),
            },
            requires_confirmation: false,
            read_only: false,
            version: None,
        }
    }
}

#[derive(Debug, Deserialize)]
struct CreateThreadArgs {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    initial_message: Option<String>,
    #[serde(default)]
    role: Option<Value>,
}

/// 合法角色的线格式名，逗号分隔——只从 `SubagentRole::ALL` 派生，避免再出现
/// 「新增角色忘了改文案」的漂移。
fn subagent_role_names() -> String {
    yi_agent_core::subagent::task::SubagentRole::ALL
        .iter()
        .map(|r| r.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `role` 参数的 JSON Schema 枚举，同样派生自 `SubagentRole::ALL`。
fn subagent_role_enum() -> Value {
    let values: Vec<&'static str> = yi_agent_core::subagent::task::SubagentRole::ALL
        .iter()
        .map(|r| r.as_str())
        .collect();
    Value::from(values)
}

/// `lead_create_thread`:在本项目里起一个新的普通会话,可带标题与首条消息。
pub struct LeadCreateThreadTool {
    inner: OrchestrationTool,
}

impl LeadCreateThreadTool {
    pub fn new(inbox: LeadActionInbox, project_key: String, from_lead_thread_id: String) -> Self {
        Self {
            inner: OrchestrationTool::new(inbox, project_key, from_lead_thread_id),
        }
    }
}

#[async_trait::async_trait]
impl Tool for LeadCreateThreadTool {
    fn name(&self) -> &str {
        "lead_create_thread"
    }

    fn description(&self) -> &str {
        "在本项目里新建一个普通会话来承接一项具体工作。新会话默认继承组长的权限模式与模型；可选传 role（explore / plan / coding / review / chore）按用户配置的角色模型路由，未配置时回落继承组长模型。可给出标题与首条消息；首条消息以「[来自项目组长]」前缀投递并立刻开跑，不会等待它完成。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Optional short title for the new conversation, shown in the sidebar."
                },
                "initial_message": {
                    "type": "string",
                    "description": "Optional first message to deliver. It is prefixed with [来自项目组长] and starts a turn immediately; delivery is asynchronous."
                },
                "role": {
                    "type": "string",
                    "enum": subagent_role_enum(),
                    "description": "Optional specialization that selects the configured model for this conversation from subagent role settings: 'explore' (codebase search and research), 'plan' (architecture and planning), 'coding' (implementation), 'review' (code review and verification), 'chore' (routine maintenance, cleanup, and mechanical tasks). Omit (or if that role is not configured) to inherit the lead's current model."
                }
            }
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: CreateThreadArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let title = parsed
            .title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let initial_message = parsed
            .initial_message
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        let role = match parsed.role {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                match yi_agent_core::subagent::task::SubagentRole::parse(&raw) {
                    Some(r) => Some(r),
                    None => {
                        return ToolResult::error(format!(
                            "role must be one of: {}",
                            subagent_role_names()
                        ));
                    }
                }
            }
            Some(_) => {
                return ToolResult::error(format!(
                    "role must be one of: {}",
                    subagent_role_names()
                ));
            }
        };
        self.inner
            .run(LeadActionKind::CreateThread {
                title,
                initial_message,
                role,
            })
            .await
    }

    fn metadata(&self) -> ToolMetadata {
        OrchestrationTool::metadata()
    }
}

#[derive(Debug, Deserialize)]
struct CloseThreadArgs {
    thread_id: String,
}

/// `lead_close_thread`:释放一个普通会话的运行态,**保留**它的磁盘历史。
///
/// 这是回收资源而非销毁:`lead_delete_thread` 才是破坏性的。关闭对冷会话幂等。
pub struct LeadCloseThreadTool {
    inner: OrchestrationTool,
}

impl LeadCloseThreadTool {
    pub fn new(inbox: LeadActionInbox, project_key: String, from_lead_thread_id: String) -> Self {
        Self {
            inner: OrchestrationTool::new(inbox, project_key, from_lead_thread_id),
        }
    }
}

#[async_trait::async_trait]
impl Tool for LeadCloseThreadTool {
    fn name(&self) -> &str {
        "lead_close_thread"
    }

    fn description(&self) -> &str {
        "关闭本项目一个普通会话的运行态以释放资源，历史与元数据保留、之后可再次打开。不销毁任何内容。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "thread_id": {
                    "type": "string",
                    "description": "The id of the same-project normal conversation to close."
                }
            },
            "required": ["thread_id"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: CloseThreadArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let thread_id = parsed.thread_id.trim().to_string();
        if thread_id.is_empty() {
            return ToolResult::error("thread_id must not be empty");
        }
        self.inner
            .run(LeadActionKind::CloseThread { thread_id })
            .await
    }

    fn metadata(&self) -> ToolMetadata {
        OrchestrationTool::metadata()
    }
}

#[derive(Debug, Deserialize)]
struct DeleteThreadArgs {
    thread_id: String,
}

/// `lead_delete_thread`:删除本项目的普通会话,连同它的磁盘历史。
///
/// 与 `lead_close_thread` 的边界:`lead_close_thread` 只释放运行态、保留历史;
/// 本工具是**破坏性**的,仅用于会话已完成且不再需要的情况。看板卡片与组长自身
/// 不是合法目标(校验在主循环侧,工具不自行判定)。
pub struct LeadDeleteThreadTool {
    inner: OrchestrationTool,
}

impl LeadDeleteThreadTool {
    pub fn new(inbox: LeadActionInbox, project_key: String, from_lead_thread_id: String) -> Self {
        Self {
            inner: OrchestrationTool::new(inbox, project_key, from_lead_thread_id),
        }
    }
}

#[async_trait::async_trait]
impl Tool for LeadDeleteThreadTool {
    fn name(&self) -> &str {
        "lead_delete_thread"
    }

    fn description(&self) -> &str {
        "删除本项目的一个普通会话及其历史。不可恢复；只用于已经收尾、确定不再需要的会话，不适用于看板卡片。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "thread_id": {
                    "type": "string",
                    "description": "The id of the same-project normal conversation to delete permanently."
                }
            },
            "required": ["thread_id"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: DeleteThreadArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let thread_id = parsed.thread_id.trim().to_string();
        if thread_id.is_empty() {
            return ToolResult::error("thread_id must not be empty");
        }
        self.inner
            .run(LeadActionKind::DeleteThread { thread_id })
            .await
    }

    fn metadata(&self) -> ToolMetadata {
        OrchestrationTool::metadata()
    }
}

#[derive(Debug, Deserialize)]
struct SendMessageArgs {
    thread_id: String,
    message: String,
}

/// `lead_send_message`:向本项目的一个普通会话投一条消息并立刻开跑。
///
/// 这是组长「主动推进」的入口。投递是异步的:函数返回时消息已入队,不等待对方
/// 那一轮结束。连续自动交互上限由主循环侧的熔断器把关,触顶时返回明确错误文案。
pub struct LeadSendMessageTool {
    inner: OrchestrationTool,
}

impl LeadSendMessageTool {
    pub fn new(inbox: LeadActionInbox, project_key: String, from_lead_thread_id: String) -> Self {
        Self {
            inner: OrchestrationTool::new(inbox, project_key, from_lead_thread_id),
        }
    }
}

#[async_trait::async_trait]
impl Tool for LeadSendMessageTool {
    fn name(&self) -> &str {
        "lead_send_message"
    }

    fn description(&self) -> &str {
        "向本项目的一个普通会话发送一条消息，不等待完成。目标会话空闲时会立即开启新的一轮；若正在运行中，会像用户插话一样并入当前轮（若原轮恰好结束或取消则自动降级为新开一轮）。消息会带「[来自项目组长]」前缀。"
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "thread_id": {
                    "type": "string",
                    "description": "The id of the same-project normal conversation to message."
                },
                "message": {
                    "type": "string",
                    "description": "What to tell that conversation. Be specific and self-contained."
                }
            },
            "required": ["thread_id", "message"]
        })
    }

    async fn call(&self, args: Value) -> ToolResult {
        let parsed: SendMessageArgs = match serde_json::from_value(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(format!("invalid arguments: {e}")),
        };
        let thread_id = parsed.thread_id.trim().to_string();
        if thread_id.is_empty() {
            return ToolResult::error("thread_id must not be empty");
        }
        let message = parsed.message.trim().to_string();
        if message.is_empty() {
            return ToolResult::error("message must not be empty");
        }
        self.inner
            .run(LeadActionKind::SendMessage { thread_id, message })
            .await
    }

    fn metadata(&self) -> ToolMetadata {
        OrchestrationTool::metadata()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 投递带着发送方身份抵达,且主循环回执成功后工具返回成功文案。
    /// 主循环用 mpsc 接收端模拟:收一条请求、验身份、回 `Ok`。
    #[tokio::test]
    async fn delivering_reaches_a_subscriber_with_the_sender_identity() {
        let inbox = LeadInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver handed out once");
        let handle = tokio::spawn(async move {
            let envelope = rx.recv().await.expect("one envelope");
            assert_eq!(envelope.project_key, "proj-A");
            assert_eq!(envelope.from_thread_id, "thread-1");
            assert_eq!(envelope.message, "需要你裁决 X", "文本必须 trim");
            envelope
                .reply
                .expect("ask_lead must request a receipt")
                .send(Ok(()))
                .expect("receipt receiver alive");
        });
        let tool = AskLeadTool::new(inbox.clone(), "proj-A".into(), "thread-1".into());

        let result = tool.call(json!({"message": "  需要你裁决 X  "})).await;

        assert!(
            format!("{result:?}").contains("已投递") || format!("{result:?}").contains("delivered")
        );
        handle.await.expect("fake main loop must not panic");
    }

    #[tokio::test]
    async fn an_empty_message_is_rejected_and_delivers_nothing() {
        let inbox = LeadInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver");
        let tool = AskLeadTool::new(inbox.clone(), "proj-A".into(), "thread-1".into());

        let result = tool.call(json!({"message": "   "})).await;

        assert!(rx.try_recv().is_err(), "空消息不得投递");
        // 返回的是错误而非 panic;具体文案由实现决定,只要求它不成功。
        assert!(!format!("{result:?}").contains("已投递"));
    }

    /// 主循环回执 `Err`(开关关闭 / 熔断 / 组长队列满)必须变成工具错误,
    /// 不能吞成功——这正是换回执通道要换来的可观测性。
    #[tokio::test]
    async fn a_rejected_receipt_surfaces_as_a_tool_error() {
        let inbox = LeadInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver");
        let handle = tokio::spawn(async move {
            let envelope = rx.recv().await.expect("one envelope");
            envelope
                .reply
                .expect("receipt")
                .send(Err("组长自动交互已达上限".to_string()))
                .expect("receipt receiver alive");
        });
        let tool = AskLeadTool::new(inbox.clone(), "proj-A".into(), "thread-1".into());

        let result = tool.call(json!({"message": "hi"})).await;

        let debug = format!("{result:?}");
        assert!(debug.contains("组长自动交互已达上限"), "got {debug}");
        assert!(!debug.contains("已投递"), "被拒绝的投递不得报告成功");
        handle.await.expect("fake main loop must not panic");
    }

    /// 没有接收端时投递报错:组长信箱未连接是明确失败,不是静默丢弃。
    #[tokio::test]
    async fn delivering_with_no_receiver_is_an_error() {
        let inbox = LeadInbox::new();
        drop(inbox.take_receiver());
        let tool = AskLeadTool::new(inbox.clone(), "proj-A".into(), "thread-1".into());
        let result = tool.call(json!({"message": "hi"})).await;
        let debug = format!("{result:?}");
        assert!(!debug.contains("已投递"), "got {debug}");
        assert!(debug.contains("未连接"), "got {debug}");
    }

    /// 接收端在但无人兑现回执 ⇒ `deliver_with_receipt` 在短超时后返回错误。
    #[tokio::test]
    async fn an_unanswered_receipt_times_out() {
        let inbox = LeadInbox::new();
        let _rx = inbox.take_receiver().expect("receiver");
        let err = inbox
            .deliver_with_receipt(
                "proj-A".into(),
                "thread-1".into(),
                "hi".into(),
                std::time::Duration::from_millis(20),
            )
            .await
            .expect_err("unanswered receipt must time out");
        assert!(err.contains("超时"), "got {err}");
    }

    /// 组长动作信箱的往返与错误语义:正常收到主循环回复;接收端 drop 后立即
    /// 返回明确错误(不等满超时);超时返回超时错误。
    #[tokio::test]
    async fn lead_action_inbox_round_trip_and_closed_error() {
        let inbox = LeadActionInbox::new();
        let mut rx = inbox
            .take_receiver()
            .expect("the receiver is handed out once");
        // 模拟主循环:取走请求并回执。与真实主循环同一形状(收到即回包)。
        let handle = tokio::spawn(async move {
            let req = rx.recv().await.expect("one request");
            assert_eq!(req.project_key, "proj-A");
            assert_eq!(req.from_lead_thread_id, "lead-1");
            let _ = req.reply.send(Ok("handled".to_string()));
        });
        let reply = inbox
            .send_and_wait(
                "proj-A".into(),
                "lead-1".into(),
                LeadActionKind::CloseThread {
                    thread_id: "t1".into(),
                },
            )
            .await;
        assert_eq!(reply.as_deref(), Ok("handled"));
        handle.await.expect("the fake main loop must not panic");

        // 接收端 drop ⇒ `try_send` 立即报 Closed,不进入超时等待。
        let closed = LeadActionInbox::new();
        drop(closed.take_receiver());
        let err = closed
            .send_and_wait(
                "proj-A".into(),
                "lead-1".into(),
                LeadActionKind::CloseThread {
                    thread_id: "t1".into(),
                },
            )
            .await
            .expect_err("a closed inbox must fail, not hang");
        assert!(err.contains("通道未连接"), "got {err}");

        // 接收端在但无人兑现回执 ⇒ 短超时后返回超时错误。
        let hanging = LeadActionInbox::new();
        let _rx = hanging.take_receiver().expect("receiver");
        let err = hanging
            .send_and_wait_with_timeout(
                "proj-A".into(),
                "lead-1".into(),
                LeadActionKind::CloseThread {
                    thread_id: "t1".into(),
                },
                std::time::Duration::from_millis(20),
            )
            .await
            .expect_err("an unanswered request must time out");
        assert!(err.contains("超时"), "got {err}");
    }

    /// 工具必须声明为只读(它不改工作区),否则沙箱读数会误导权限层。
    #[test]
    fn ask_lead_is_read_only() {
        let tool = AskLeadTool::new(LeadInbox::new(), "p".into(), "t".into());
        assert!(tool.metadata().read_only);
    }

    #[test]
    fn ensure_lead_meta_updates_an_existing_lead_title_to_the_project_name() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("my-app");
        std::fs::create_dir_all(&project).unwrap();
        let store = ThreadStore::new(&project);
        let mut existing = ThreadMeta {
            thread_id: "thread-existing-lead".into(),
            cwd: project.display().to_string(),
            model: String::new(),
            created_at: 10,
            updated_at: 11,
            title: Some("组长".into()),
            permission_mode: ThreadMode::Normal,
            pin_seq: Some(7),
            driver_project: None,
            driver_ref: None,
            model_ref: None,
            reasoning_effort: None,
            tag: None,
            avatar: None,
            preserve_thinking: true,
            extra_roots: Vec::new(),
            role: Some(LEAD_ROLE.into()),
            content_epoch: 0,
            last_item_id: None,
            anchor_sha: None,
            last_read_at: 0,
            last_completed_at: 0,
            last_input_at: 0,
            sandbox_baseline: None,
            forked_from: None,
        };
        store.create(&existing).unwrap();

        let (normalized, created) = ensure_lead_meta(&store, &project).unwrap();
        assert!(!created);
        assert_eq!(normalized.thread_id, existing.thread_id);
        assert_eq!(normalized.title.as_deref(), Some("my-app 组长"));
        assert_eq!(normalized.pin_seq, Some(7));
        existing.title = Some("my-app 组长".into());
        let loaded = store.load(&normalized.thread_id).unwrap().unwrap().meta;
        assert_eq!(loaded.title, existing.title);
        assert_eq!(loaded.pin_seq, existing.pin_seq);
    }

    /// 看板 worktree 不是项目:`ensure_lead_meta` 必须**拒绝**,绝不落盘组长。
    ///
    /// 真机数据里已有 9 个幽灵组长,全部由卡片会话 `ask_lead` 触发的这条路径
    /// 落盘。落盘侧堵死,这类假组长才不会继续长出来。
    #[test]
    fn lead_title_uses_the_project_directory_basename() {
        assert_eq!(lead_title_for_cwd(Path::new("/work/my-app")), "my-app 组长");
    }

    #[test]
    fn lead_title_falls_back_when_the_path_has_no_basename() {
        assert_eq!(lead_title_for_cwd(Path::new("/")), "组长");
    }

    #[test]
    fn ensure_lead_meta_refuses_a_card_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join(".worktrees/kanban/card-1");
        std::fs::create_dir_all(&worktree).unwrap();
        let store = ThreadStore::new(&worktree);
        assert!(
            ensure_lead_meta(&store, &worktree).is_err(),
            "a kanban worktree is not a project and must not get a lead"
        );
        assert!(
            store.find_lead().unwrap().is_none(),
            "nothing may be persisted inside a kanban worktree"
        );

        // 普通项目目录照旧:拒绝的是**路径**,不是功能。
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let project_store = ThreadStore::new(&project);
        let (meta, created) = ensure_lead_meta(&project_store, &project).expect("lead meta");
        assert!(created);
        assert_eq!(meta.title.as_deref(), Some("proj 组长"));
        assert_eq!(
            project_store.find_lead().unwrap().unwrap().thread_id,
            meta.thread_id
        );
    }

    /// 合并轮的 worktree(`.worktrees/kanban-merge/<slug>`)与卡片 worktree 同属
    /// 「看板产生的目录」,`ensure_lead_meta` 同样必须拒绝。
    #[test]
    fn ensure_lead_meta_refuses_a_merge_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join(".worktrees/kanban-merge/main");
        std::fs::create_dir_all(&worktree).unwrap();
        let store = ThreadStore::new(&worktree);
        assert!(
            ensure_lead_meta(&store, &worktree).is_err(),
            "a merge worktree is not a project and must not get a lead"
        );
        assert!(
            store.find_lead().unwrap().is_none(),
            "nothing may be persisted inside a merge worktree"
        );
    }

    #[tokio::test]
    async fn lead_create_thread_tool_parses_optional_role_and_rejects_invalid() {
        use yi_agent_core::subagent::task::SubagentRole;

        let inbox = LeadActionInbox::new();
        let mut rx = inbox.take_receiver().expect("receiver");
        let tool = LeadCreateThreadTool::new(inbox.clone(), "proj-A".into(), "lead-1".into());

        let schema = tool.schema();
        assert_eq!(
            schema["properties"]["role"]["enum"],
            json!(["explore", "plan", "coding", "review", "chore"])
        );

        // 1. 缺省 role / 显式 null -> None；合法 role（含大小写与空白）-> Some(...)
        let server = tokio::spawn(async move {
            let req1 = rx.recv().await.expect("req1");
            match req1.kind {
                LeadActionKind::CreateThread { role, .. } => assert_eq!(role, None),
                other => panic!("expected CreateThread, got {other:?}"),
            }
            let _ = req1.reply.send(Ok("ok1".into()));

            let req2 = rx.recv().await.expect("req2");
            match req2.kind {
                LeadActionKind::CreateThread { role, .. } => assert_eq!(role, None),
                other => panic!("expected CreateThread, got {other:?}"),
            }
            let _ = req2.reply.send(Ok("ok2".into()));

            let req3 = rx.recv().await.expect("req3");
            match req3.kind {
                LeadActionKind::CreateThread { role, .. } => {
                    assert_eq!(role, Some(SubagentRole::Coding))
                }
                other => panic!("expected CreateThread, got {other:?}"),
            }
            let _ = req3.reply.send(Ok("ok3".into()));

            let req4 = rx.recv().await.expect("req4");
            match req4.kind {
                LeadActionKind::CreateThread { role, .. } => {
                    assert_eq!(role, Some(SubagentRole::Chore))
                }
                other => panic!("expected CreateThread, got {other:?}"),
            }
            let _ = req4.reply.send(Ok("ok4".into()));

            rx
        });

        let r1 = tool.call(json!({"title": "t1"})).await;
        assert!(!r1.is_error, "missing role must succeed: {r1:?}");

        let r2 = tool.call(json!({"title": "t_null", "role": null})).await;
        assert!(!r2.is_error, "null role must succeed: {r2:?}");

        let r3 = tool.call(json!({"title": "t2", "role": " Coding "})).await;
        assert!(!r3.is_error, "valid role must succeed: {r3:?}");

        let r4 = tool.call(json!({"title": "t3", "role": " Chore "})).await;
        assert!(!r4.is_error, "chore role must succeed: {r4:?}");

        let mut rx = server.await.expect("fake main loop must not panic");

        // 2. 非法字符串与非字符串均直接报错，不投递
        for bad in [
            json!({"role": "fast"}),
            json!({"role": 123}),
            json!({"role": ""}),
        ] {
            let err = tool.call(bad).await;
            assert!(err.is_error, "invalid role must error: {err:?}");
            let text: String = err
                .content
                .iter()
                .filter_map(|block| match block {
                    yi_agent_core::message::ContentBlock::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect();
            assert!(
                text.contains("explore, plan, coding, review, chore"),
                "unexpected error text: {text}"
            );
        }

        // 所有非法调用跑完后再校验队列仍为空
        assert!(rx.try_recv().is_err(), "invalid role must not enqueue");
    }
}
