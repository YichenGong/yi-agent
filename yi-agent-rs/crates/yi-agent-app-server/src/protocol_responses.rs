//! 第一层响应类型：`app-server` 自有、原先以裸 `serde_json::json!` 拼装的应答体。
//!
//! 本模块只做两件事：
//! 1. 给这些线上形状一个强类型**源头**（字段名 / casing / 可选语义写在这里）。
//! 2. `#[derive(TS)]` 导出到 `desktop/src/lib/generated/`，由 `just bindings-check` 保护。
//!
//! ## 与既有 `protocol.rs` 的分工
//!
//! `protocol.rs` 是 JSON-RPC 信封、通知与请求参数的家；本模块是「RPC 应答 / 参数结构」
//! 的家，由 `protocol.rs` 统一 `pub use`，调用方仍写 `crate::protocol::Xxx`。
//!
//! ## 线格式零破坏性变更（本模块的最高约束）
//!
//! 每个字段的 serde 标注都对应既有 `json!` 输出的**逐字节**形状：
//! - 服务端**总是**发出的键（哪怕值是 `null`）→ 不加 `skip_serializing_if`；
//! - 服务端**仅在存在时**发出的键（`role` / `avatar` / `error` / 压缩统计 / `prompt_total_tokens`
//!   / `pinned` / `etag` / `running_subagents`）→ 加 `skip_serializing_if = "Option::is_none"`；
//! - `i64` / `u64` / `usize` 一律显式 `#[ts(type = "number")]`（默认会生成 `bigint`）。
//!
//! ## 可选性（TS 的 `?`）—— 两种做法，都在本模块出现
//!
//! ts-rs 11 的 `#[ts(optional)]` **要求字段类型本身是 `Option<T>`**（宏在编译期对字段类型
//! 做 `T: IsOption` 断言，否则直接编译失败）。据此本模块用两种手段表达「运行时照常发、
//! 但 TS 里应当是 `?`」：
//!
//! 1. **`Option<T>` 承载，构造时恒为 `Some(..)`**：serde 对 `Some(x)` 的序列化与裸 `x`
//!    逐字节相同，故既有线上字节又有 TS 可选（`driver_project` / `content_epoch` /
//!    `last_item_id` 等用它）。
//! 2. **`#[ts(as = "Option<T>")]` 施加在非 `Option` 字段上**：Rust 字段保持裸类型（运行时
//!    必然带值），`as` 只影响 TS 侧、渲染成 `?: T`（`permission_mode` / `status` /
//!    `pinned` / `WorkspaceGroup.groups` 用它，值不会被包一层 `Option`）。

use serde::Serialize;
use ts_rs::TS;

use crate::protocol::{AgentChild, AgentTraceRow, ThreadStatus};

/// `thread/status` 里 `permission_mode` 的线上取值。
///
/// 镜像 `crate::thread_store::ThreadMode`（lowercase enum）但显式实现 `TS`，供
/// `ThreadSummary::permission_mode` 以 `#[ts(inline)]` 内联成字面量联合
/// `"normal" | "yolo"`（与 `desktop/src/lib/threadPermissionMode.ts` 的 `ThreadMode` 同形）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
pub enum ThreadModeWire {
    Normal,
    Yolo,
}

impl From<crate::thread_store::ThreadMode> for ThreadModeWire {
    fn from(mode: crate::thread_store::ThreadMode) -> Self {
        match mode {
            crate::thread_store::ThreadMode::Normal => Self::Normal,
            crate::thread_store::ThreadMode::Yolo => Self::Yolo,
        }
    }
}

/// 一条持久化的会话摘要（`thread/list` / `thread/listAll` 的成员项）。
///
/// 必须与 `server/thread_index.rs::thread_summary_json_with_status` 的既有输出逐键一致：
/// 除 `role` / `avatar` / `has_interrupted_turn` 外每个键都常发（缺失值为 `null`）。
/// 字段的可选性（TS `?`）对齐既有 `desktop/src/lib/protocol.ts` 的 `ThreadSummary`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadSummary {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
    // 必填且可空：`title: string | null`。
    pub title: Option<String>,
    // 常发；`?` 只为对齐旧客户端「缺省按 normal 读」。内联成字面量联合。
    #[ts(as = "Option<ThreadModeWire>")]
    #[ts(optional)]
    #[ts(inline)]
    pub permission_mode: crate::thread_store::ThreadMode,
    #[ts(as = "Option<ThreadStatus>")]
    #[ts(optional)]
    pub status: ThreadStatus,
    #[ts(as = "Option<bool>")]
    #[ts(optional)]
    pub pinned: bool,
    // 常发（缺失即 null），TS 侧 `?`。值为 String 时可选；null 原样发出。
    #[ts(optional)]
    pub driver_project: Option<String>,
    #[ts(optional)]
    pub driver_ref: Option<String>,
    #[ts(optional = nullable)]
    pub model_ref: Option<String>,
    #[ts(optional = nullable)]
    pub tag: Option<String>,
    // 常发数字；TS 侧 `?: number | null`。
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub content_epoch: Option<u64>,
    #[ts(optional = nullable)]
    pub last_item_id: Option<String>,
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub last_read_at: Option<i64>,
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub last_completed_at: Option<i64>,
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub last_input_at: Option<i64>,
    // 仅合法组长发送该键。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub role: Option<String>,
    // 仅已设置头像时发送该键。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub avatar: Option<String>,
    // 仅当会话处于 Idle 且磁盘残留未恢复的 `.partial.json` 时为 true；
    // false 时省略该键，保持正常会话线上 JSON 与 ETag 字节级兼容。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>")]
    #[ts(optional)]
    pub has_interrupted_turn: bool,
}

impl ThreadSummary {
    /// 从盘上 meta 构造线上摘要。与旧 `thread_summary_json_with_status` 同源：
    /// 状态由调用方给（`thread/listAll` 用快照，`thread/list` 用实时表）。
    pub(crate) fn from_meta(m: &crate::thread_store::ThreadMeta, status: ThreadStatus) -> Self {
        Self {
            thread_id: m.thread_id.clone(),
            cwd: m.cwd.clone(),
            model: m.model.clone(),
            created_at: m.created_at,
            updated_at: m.updated_at,
            title: m.title.clone(),
            permission_mode: m.permission_mode,
            status,
            pinned: m.pin_seq.is_some(),
            driver_project: m.driver_project.clone(),
            driver_ref: m.driver_ref.clone(),
            model_ref: m.model_ref.clone(),
            tag: m.tag.clone(),
            content_epoch: Some(m.content_epoch),
            last_item_id: m.last_item_id.clone(),
            last_read_at: Some(m.last_read_at),
            last_completed_at: Some(m.last_completed_at),
            last_input_at: Some(m.last_input_at),
            // 与旧实现一致：只有**合法**组长才发该键（排除卡片 worktree 里的假组长）。
            role: crate::thread_store::is_lead_meta(m).then(|| "lead".to_string()),
            avatar: m.avatar.clone(),
            // 默认无中断标记：只有调用方查到未恢复的 `.partial.json` 才链式置 true。
            has_interrupted_turn: false,
        }
    }

    /// 链式设置 `has_interrupted_turn`（仅 `Idle` 且有 `.partial.json` 时由调用方传 `true`）。
    pub(crate) fn with_interrupted_turn(mut self, has_interrupted_turn: bool) -> Self {
        self.has_interrupted_turn = has_interrupted_turn;
        self
    }
}

/// `thread/listAll` 的一个目录分组。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGroup {
    pub workspace: String,
    pub exists: bool,
    pub threads: Vec<ThreadSummary>,
    // 常发（数组）；`?` 只为对齐旧服务端「缺省视为无分组」。
    #[ts(as = "Option<Vec<SessionGroup>>")]
    #[ts(optional)]
    pub groups: Vec<SessionGroup>,
}

/// 一个 workspace 内的会话分组（纯视图层）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct SessionGroup {
    pub id: String,
    pub name: String,
    pub description: String,
    pub thread_ids: Vec<String>,
}

/// `thread/listAll` 命中 `ifNoneMatch` 时的分支：只回 `unchanged: true`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ListAllUnchanged {
    #[ts(type = "true")]
    pub unchanged: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub etag: Option<String>,
}

/// `thread/listAll` 的完整列表分支（`unchanged` 缺省或 false）。
///
/// 运行时仍由 `list_all.rs` 以 `serde_json::Value` 组装并据此计算 ETag（见 spec §3.1：
/// 强制走本结构有 ETag 漂移风险，故仅作为导出的契约形状 + 等价测试锚点）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ListAllFull {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "false")]
    pub unchanged: Option<bool>,
    pub groups: Vec<WorkspaceGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub pinned: Option<Vec<ThreadSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub running_subagents: Option<usize>,
}

/// `thread/listAll` 的应答体：命中条件请求 → `unchanged`，否则 → 全量。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(untagged)]
pub enum ListAllResponse {
    Unchanged(ListAllUnchanged),
    Full(ListAllFull),
}

/// `workspace/list` 的单项。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct Workspace {
    pub path: String,
    pub exists: bool,
    /// 该目录被关联到的主根（canonical 绝对路径）；`null` / 缺省 = 顶层目录。
    #[ts(optional = nullable)]
    pub linked_to: Option<String>,
}

/// `thread/clear` 的参数（camelCase 请求参数）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadClearParams {
    pub thread_id: String,
}

/// `thread/clear` 的结果：空对象 `{}`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadClearResult {}

/// `thread/compact` 的参数（camelCase 请求参数）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactParams {
    pub thread_id: String,
}

/// `thread/compact` 的状态三态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThreadCompactStatus {
    Compacted,
    NotReduced,
    Failed,
}

/// `thread/compact` 的应答体。
///
/// 四个统计字段是**增量**的：只有 `compacted` 且服务端较新时才有，故全部
/// `skip_serializing_if` + 可选。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadCompactResult {
    #[ts(inline)]
    pub status: ThreadCompactStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub before_messages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub after_messages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub before_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub after_tokens: Option<u64>,
}

/// `agent/children/list` 的应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct AgentChildrenListResult {
    pub children: Vec<AgentChild>,
}

/// `agent/trace/read` 与 `agent/trace/watch` 的应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentTraceSnapshotResult {
    pub rows: Vec<AgentTraceRow>,
    // 与 `read_task_trace` 的 `i64` 返回值同型：不引入任何数值转换，字节不变。
    #[ts(type = "number")]
    pub high_water_id: i64,
}

/// `agent/cancel/preview` 的应答体：确认取消所需的 token 与它的有效期。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct AgentCancelPreviewResult {
    pub confirmation_token: String,
    pub task_ids: Vec<String>,
    #[ts(type = "number")]
    pub expires_in_secs: u64,
}

/// 一轮落盘用量（`thread/readItems` / `thread/resume` 的 `usage` 字段）。
///
/// 镜像 `thread_store::turns::TurnUsage`（snake_case）。`cache_*` 缺省按 0；
/// `prompt_total_tokens` 缺失即省略。运行期 `read_items_result` 仍直接序列化
/// `TurnUsage`；本结构是导出的契约形状，二者由等价测试锁定（附录 A4）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireUsage {
    pub model: String,
    // 常发且 protocol.ts 标为必填。
    #[ts(type = "number")]
    pub input_tokens: u32,
    #[ts(type = "number")]
    pub output_tokens: u32,
    // 常发但 protocol.ts 标 `?`（旧数据可缺，读侧按 0）。
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_creation_input_tokens: Option<u32>,
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_read_input_tokens: Option<u32>,
    // 缺失即省略，protocol.ts 标 `?`。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number")]
    pub prompt_total_tokens: Option<u32>,
}

impl From<&crate::thread_store::TurnUsage> for WireUsage {
    fn from(u: &crate::thread_store::TurnUsage) -> Self {
        Self {
            model: u.model.clone(),
            input_tokens: u.input_tokens,
            output_tokens: u.output_tokens,
            cache_creation_input_tokens: Some(u.cache_creation_input_tokens),
            cache_read_input_tokens: Some(u.cache_read_input_tokens),
            prompt_total_tokens: u.prompt_total_tokens,
        }
    }
}

/// 会话累计用量（线形状，snake_case）。镜像 `thread_store::turns::UsageTotals`。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireTotals {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    // 常发（缺失即 0）；`?` 仅供旧数据「只发前两项」时仍能读。
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_read_input_tokens: Option<u64>,
    #[ts(optional)]
    #[ts(type = "number")]
    pub cache_creation_input_tokens: Option<u64>,
}

impl From<&crate::thread_store::UsageTotals> for WireTotals {
    fn from(t: &crate::thread_store::UsageTotals) -> Self {
        Self {
            input_tokens: t.input_tokens,
            output_tokens: t.output_tokens,
            cache_read_input_tokens: Some(t.cache_read_input_tokens),
            cache_creation_input_tokens: Some(t.cache_creation_input_tokens),
        }
    }
}

/// 会话内所有 subagent 的累计用量（线形状，snake_case）。
///
/// 注意键名是 `cache_read_tokens`（不是 `cache_read_input_tokens`），与
/// `read_items_result` 的既有输出一致。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireSubagentTotals {
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub cache_read_tokens: u64,
}

impl From<crate::protocol::SubagentTotals> for WireSubagentTotals {
    fn from(t: crate::protocol::SubagentTotals) -> Self {
        Self {
            input_tokens: t.input,
            output_tokens: t.output,
            cache_read_tokens: t.cache_read,
        }
    }
}

/// `thread/readItems` 里的一轮计时（线形状，snake_case）。
///
/// 镜像 `thread_store::turns::TurnTimingRecord` 的既有序列化：已完成回合四键齐全，
/// 进行中回合省略 `completed_at` / `duration_ms`（`skip_serializing_if`）。
/// 等价性由 `wire_turn_timing_matches_turn_timing_record_json` 锁定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct WireTurnTiming {
    pub turn_id: String,
    #[ts(type = "number")]
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    #[ts(type = "number | null")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
}

impl From<&crate::thread_store::TurnTimingRecord> for WireTurnTiming {
    fn from(t: &crate::thread_store::TurnTimingRecord) -> Self {
        Self {
            turn_id: t.turn_id.clone(),
            started_at: t.started_at,
            completed_at: t.completed_at,
            duration_ms: t.duration_ms,
        }
    }
}

/// `thread/readItems` 的应答体。
///
/// 与旧 `read_items_result` 的 `json!` 输出逐字节等价：
/// - 六个契约键（`items` / `usage` / `totals` / `hasOlder` / `oldestItemId` / `totalCount`）
///   **总是**发出（`None` 即 `null`）；
/// - `anchorMissing` 仅在 `Some(true)` 时发出（`false` 省略）；
/// - `subagentTotals` / `turnTimings` 仅在 `Some` 时发出。
///
/// TS 侧的可选性对齐旧 `remoteHistory.ts` 的 `ReadItemsResponse`（旧服务端 / 测试可缺省）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "camelCase")]
pub struct ThreadReadItemsResult {
    pub items: Vec<crate::protocol::Item>,
    #[ts(optional = nullable)]
    pub usage: Option<WireUsage>,
    #[ts(optional = nullable)]
    pub totals: Option<WireTotals>,
    /// Present from stage-2 servers: there is history older than this window.
    // 常发；`?` 只为容忍旧服务端缺省该键。
    #[ts(as = "Option<bool>")]
    #[ts(optional)]
    pub has_older: bool,
    /// Id of the oldest item in this window; the `beforeItemId` cursor for paging.
    #[ts(optional = nullable)]
    pub oldest_item_id: Option<String>,
    /// Total items the server holds for this thread (diagnostics only).
    // 常发；`?` 只为容忍旧服务端缺省该键。`u32` 只是 TS 视图（`number`），
    // 运行时字段仍是 `usize`（`as` 不影响 serde）。
    #[ts(as = "Option<u32>")]
    #[ts(optional)]
    pub total_count: usize,
    /// The `beforeItemId` we sent no longer exists in the server's log.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub anchor_missing: Option<bool>,
    /// Best-effort subagent usage total for the conversation.
    ///
    /// Optional: a server that cannot reach the store daemon omits the key.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub subagent_totals: Option<WireSubagentTotals>,
    /// 已落盘的每回合耗时与进行中回合的 `started_at`。
    ///
    /// 可选：老服务端与空会话整键省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub turn_timings: Option<Vec<WireTurnTiming>>,
}

/// `thread/readItem` 的应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadReadItemResult {
    pub item: crate::protocol::Item,
}

/// `thread/list` 的应答体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadListResult {
    pub threads: Vec<ThreadSummary>,
}

/// `thread/subscribe` 的应答体：本次实测生效的订阅集合。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadSubscribeResult {
    pub subscribed: Vec<String>,
}

/// `thread/start` 的应答体。
///
/// 与旧 `lifecycle/mod.rs` 的 `json!` 输出逐键一致：七个键全发，`model_ref` /
/// `reasoning_effort` 缺省即 `null`；`permission_mode` 是 lowercase 枚举。
/// TS 侧 `model_ref` / `reasoning_effort` / `preserve_thinking` 标可选：旧服务端
/// 可能省略这些键，客户端按「缺省」兜底。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadStartResult {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    #[ts(optional = nullable)]
    pub model_ref: Option<String>,
    #[ts(as = "Option<ThreadModeWire>")]
    #[ts(optional)]
    #[ts(inline)]
    pub permission_mode: crate::thread_store::ThreadMode,
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
    // 常发；`?` 只为对齐旧服务端「缺省按 true 读」。
    #[ts(as = "Option<bool>")]
    #[ts(optional)]
    pub preserve_thinking: bool,
}

/// `thread/resume` 的应答体：`thread/start` 的字段 + 可选的 `turnTimings`。
///
/// `turnTimings` 与 `thread/readItems` 同口径「有才给」：没有 timing 记录
/// （空会话 / 旧会话）或热会话懒激活分支时整键省略，响应与老服务端逐字节一致。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadResumeResult {
    pub thread_id: String,
    pub cwd: String,
    pub model: String,
    #[ts(optional = nullable)]
    pub model_ref: Option<String>,
    #[ts(as = "Option<ThreadModeWire>")]
    #[ts(optional)]
    #[ts(inline)]
    pub permission_mode: crate::thread_store::ThreadMode,
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
    // 常发；`?` 只为对齐旧服务端「缺省按 true 读」。
    #[ts(as = "Option<bool>")]
    #[ts(optional)]
    pub preserve_thinking: bool,
    #[serde(rename = "turnTimings", skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub turn_timings: Option<Vec<WireTurnTiming>>,
}

/// `turn/start` 的应答体：仅返回新回合的 id。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct TurnStartResult {
    pub turn_id: String,
}

/// `turn/interject` 的应答体：被追加的回合 id 与本次追加的 id（线格式均为字符串）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct TurnInterjectResult {
    pub turn_id: String,
    pub interjection_id: String,
}

/// `kanban/installed` 的应答体：已装看板的项目路径列表。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct KanbanInstalledResult {
    pub installed: Vec<String>,
}

/// 看板不可用的原因（稳定线名，与 `rpc/kanban/ops.rs::UnavailableReason::as_str` 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(rename_all = "snake_case")]
pub enum KanbanUnavailableReason {
    Starting,
    NotRunning,
    Busy,
    Disabled,
    NotAdded,
    Error,
}

/// `kanban/board` 的应答体：内部标记 `state: "ok" | "unavailable"`。
///
/// `Unavailable` 的 `reason` 在线上**始终**发出（旧 `unavailable_payload` 恒带该键）；
/// TS 侧标 `?` 只为兼容旧夹具/旧服务端缺省该键的情形。`detail` 恒发。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum KanbanBoardResult {
    Ok {
        #[ts(type = "unknown")]
        board: serde_json::Value,
    },
    Unavailable {
        // 线上恒发；`?` 只为兼容旧响应/夹具缺省该键。
        #[ts(as = "Option<KanbanUnavailableReason>")]
        #[ts(optional)]
        reason: KanbanUnavailableReason,
        detail: String,
    },
}

/// 模型提供方（`model/list` 的 `provider` 字段）。
///
/// 镜像 `yi_agent_runtime::models::ModelProvider`（serde lowercase，ChatGPT 订阅
/// 的 `openai_chatgpt` 带下划线、由变体级 `rename` 给出）；TS 侧内联成
/// `"anthropic" | "openai" | "openai_chatgpt"`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "ModelProvider")]
#[serde(rename_all = "lowercase")]
pub enum ModelProviderWire {
    Anthropic,
    Openai,
    /// ChatGPT 订阅（OAuth 登录，不走 API Key）。
    ///
    /// 容器上的 `rename_all = "lowercase"` 会把它拼成 `openaichatgpt`，与 runtime
    /// 的 `ModelProvider` / `models.json` 对不上，故在此显式覆盖成 `openai_chatgpt`。
    #[serde(rename = "openai_chatgpt")]
    OpenaiChatgpt,
}

impl From<yi_agent_runtime::models::ModelProvider> for ModelProviderWire {
    fn from(provider: yi_agent_runtime::models::ModelProvider) -> Self {
        match provider {
            yi_agent_runtime::models::ModelProvider::Anthropic => Self::Anthropic,
            yi_agent_runtime::models::ModelProvider::Openai => Self::Openai,
            yi_agent_runtime::models::ModelProvider::OpenaiChatgpt => Self::OpenaiChatgpt,
        }
    }
}

/// 子代理角色（`model/list` 的 `subagent_role_models` 键）。
///
/// 镜像 `yi_agent_core::subagent::SubagentRole`（serde snake_case）；TS 侧与旧
/// `models.ts` 的 `SubagentRole` 同形（`"explore" | "plan" | "coding" | "review" | "chore"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "SubagentRole")]
#[serde(rename_all = "snake_case")]
pub enum SubagentRoleWire {
    Explore,
    Plan,
    Coding,
    Review,
    Chore,
}

impl From<yi_agent_core::subagent::SubagentRole> for SubagentRoleWire {
    fn from(role: yi_agent_core::subagent::SubagentRole) -> Self {
        match role {
            yi_agent_core::subagent::SubagentRole::Explore => Self::Explore,
            yi_agent_core::subagent::SubagentRole::Plan => Self::Plan,
            yi_agent_core::subagent::SubagentRole::Coding => Self::Coding,
            yi_agent_core::subagent::SubagentRole::Review => Self::Review,
            yi_agent_core::subagent::SubagentRole::Chore => Self::Chore,
        }
    }
}

/// 单请求图片张数上限的探测结论（`model/list` 条目 `limits` 字段）。
///
/// 镜像 `yi_agent_runtime::models::ModelLimits` 的既有序列化：
/// `max_images` 缺省省略（`skip_serializing_if`），`error` 缺省仍发 `null`。
/// TS 侧两者都标 `?`（旧服务端/夹具可缺省）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ModelLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    #[ts(type = "number | null")]
    pub max_images: Option<u32>,
    #[ts(type = "number")]
    pub probed_at: u64,
    #[ts(optional = nullable)]
    pub error: Option<String>,
}

impl From<&yi_agent_runtime::models::ModelLimits> for ModelLimits {
    fn from(limits: &yi_agent_runtime::models::ModelLimits) -> Self {
        Self {
            max_images: limits.max_images,
            probed_at: limits.probed_at,
            error: limits.error.clone(),
        }
    }
}

/// 单条通道的探测结论（`model/list` 条目 `reasoning_capabilities` 的成员）。
///
/// 镜像 `yi_agent_runtime::models::ChannelCapability`：`error` 缺省仍发 `null`，
/// TS 侧标 `?`（旧服务端/夹具可缺省）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChannelCapability {
    pub supported: Vec<String>,
    #[ts(type = "number")]
    pub probed_at: u64,
    #[ts(optional = nullable)]
    pub error: Option<String>,
}

impl From<&yi_agent_runtime::models::ChannelCapability> for ChannelCapability {
    fn from(cap: &yi_agent_runtime::models::ChannelCapability) -> Self {
        Self {
            supported: cap.supported.clone(),
            probed_at: cap.probed_at,
            error: cap.error.clone(),
        }
    }
}

/// 三条通道各自的能力（`model/list` 条目 `reasoning_capabilities` 字段）。
///
/// 镜像 `yi_agent_runtime::models::ReasoningCapabilities`：三个键常发（`None` 即
/// `null`）；TS 侧标 `?`（旧服务端/夹具可缺省）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ReasoningCapabilities {
    #[ts(optional = nullable)]
    pub chat: Option<ChannelCapability>,
    #[ts(optional = nullable)]
    pub responses: Option<ChannelCapability>,
    #[ts(optional = nullable)]
    pub anthropic: Option<ChannelCapability>,
}

impl From<&yi_agent_runtime::models::ReasoningCapabilities> for ReasoningCapabilities {
    fn from(caps: &yi_agent_runtime::models::ReasoningCapabilities) -> Self {
        Self {
            chat: caps.chat.as_ref().map(ChannelCapability::from),
            responses: caps.responses.as_ref().map(ChannelCapability::from),
            anthropic: caps.anthropic.as_ref().map(ChannelCapability::from),
        }
    }
}

/// `model/list` 清单里的一条（key 只回掩码，绝不回明文）。
///
/// 与旧 `rpc/model/ops.rs::entry_view` 的 `json!` 输出逐键一致：所有键常发，
/// 可空字段 `None` 即 `null`。TS 侧除必填字段外均可选可空（旧服务端可缺省）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ModelEntryView {
    pub name: String,
    #[ts(type = "\"anthropic\" | \"openai\" | \"openai_chatgpt\"")]
    pub provider: String,
    pub api_url: String,
    pub model: String,
    #[ts(optional = nullable)]
    #[ts(type = "number | null")]
    pub context_length: Option<u32>,
    #[ts(optional = nullable)]
    pub api_style: Option<String>,
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
    #[ts(optional = nullable)]
    pub reasoning_capabilities: Option<ReasoningCapabilities>,
    #[ts(optional = nullable)]
    pub limits: Option<ModelLimits>,
    pub has_key: bool,
    pub api_key_masked: String,
}

impl From<&yi_agent_runtime::models::ModelEntry> for ModelEntryView {
    fn from(entry: &yi_agent_runtime::models::ModelEntry) -> Self {
        Self {
            name: entry.name.clone(),
            provider: entry.provider.as_str().to_string(),
            api_url: entry.api_url.clone(),
            model: entry.model.clone(),
            context_length: entry.context_length,
            api_style: entry.api_style.clone(),
            reasoning_effort: entry.reasoning_effort.clone(),
            reasoning_capabilities: entry.reasoning_capabilities.as_ref().map(From::from),
            limits: entry.limits.as_ref().map(From::from),
            has_key: !entry.api_key.is_empty(),
            api_key_masked: yi_agent_runtime::models::mask_key(&entry.api_key),
        }
    }
}

/// `model/list` 的 `effective` 字段：当前默认**实际解析到哪里**（清单条目或 `.env`）。
///
/// 与旧 `effective_view` 的 `json!` 输出逐键一致：所有键常发，可空字段 `None` 即
/// `null`。`source` 为 `"catalog" | "env"`；`provider` 保留 `string`（`.env` 分支
/// 原样透出 `cfg.provider`，与旧 `models.ts` 的 `provider: string` 一致）。
/// TS 侧 `context_length` / `api_style` / `reasoning_effort` / `reasoning_capabilities`
/// 可选可空（旧服务端可能不带这些键）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct EffectiveModel {
    #[ts(type = "\"catalog\" | \"env\"")]
    pub source: String,
    pub model_ref: Option<String>,
    pub provider: String,
    pub api_url: String,
    pub model: String,
    #[ts(optional = nullable)]
    #[ts(type = "number | null")]
    pub context_length: Option<u32>,
    #[ts(optional = nullable)]
    pub api_style: Option<String>,
    #[ts(optional = nullable)]
    pub reasoning_effort: Option<String>,
    #[ts(optional = nullable)]
    pub reasoning_capabilities: Option<ReasoningCapabilities>,
    pub has_key: bool,
    pub api_key_masked: String,
}

impl From<&yi_agent_runtime::models::ModelEntry> for EffectiveModel {
    fn from(entry: &yi_agent_runtime::models::ModelEntry) -> Self {
        let view = ModelEntryView::from(entry);
        Self {
            source: "catalog".to_string(),
            model_ref: Some(view.name),
            provider: view.provider,
            api_url: view.api_url,
            model: view.model,
            context_length: view.context_length,
            api_style: view.api_style,
            reasoning_effort: view.reasoning_effort,
            reasoning_capabilities: view.reasoning_capabilities,
            has_key: view.has_key,
            api_key_masked: view.api_key_masked,
        }
    }
}

/// `model/list` 的完整应答体：清单 + 两个全局引用 + 角色覆写表 + 实际生效项。
///
/// 与旧 `rpc/model/ops.rs` 的 `json!` 输出逐键一致：
/// - `default_model` / `subagent_model` / `effective` 常发（`None` 即 `null`）；
/// - `subagent_role_models` **总是对象**（空即 `{}`，而非省略/null）；
/// - TS 侧 `subagent_role_models` 仍标 `?`：旧服务端可能不发该键，读取方按 `{}` 兜底。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ModelListResult {
    pub models: Vec<ModelEntryView>,
    pub default_model: Option<String>,
    pub subagent_model: Option<String>,
    // 常发且恒为对象；`as = Option<..>` + `optional` 只为 TS 侧保留旧 `?` 语义。
    #[ts(as = "Option<std::collections::BTreeMap<SubagentRoleWire, String>>")]
    #[ts(optional)]
    pub subagent_role_models: std::collections::BTreeMap<SubagentRoleWire, String>,
    pub effective: Option<EffectiveModel>,
}

// ===========================================================================
// 第二层：`yi-agent-core` / `yi-agent-tools` 源类型在 `app-server` 的 `*Wire` 镜像
// ===========================================================================
//
// 这些类型的源头在别的 crate（`ts-rs` 不进 `core` / `tools`），故在此镜像一份供 TS
// 导出。镜像与原类型之间的**序列化等价**由本文件底部的守卫测试锁定；两个并非
// serde 镜像的枚举（`RetryCause` / `Decision`）则对齐 `translate.rs` /
// `thread_index.rs` 的线上映射，而不是对齐源类型自己的 serde。

/// 重试原因（`turn/retry` 通知里的 `cause`）。
///
/// **不是** `yi_agent_core::RetryCause` 的 serde 镜像：后者序列化成 PascalCase
/// （`IdleStall`），而线上值是 snake_case（`idle_stall`），由 `translate.rs` 的
/// 映射产生。本枚举直接以线上取值为准，`From` 用穷尽 `match` 跟随 core 变体
/// （core 新增变体时这里编译失败，不会被静默落下）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "RetryCause")]
#[serde(rename_all = "snake_case")]
pub enum RetryCauseWire {
    IdleStall,
    RequestTimeout,
    RateLimited,
    ServerError,
    NetworkError,
}

impl From<yi_agent_core::RetryCause> for RetryCauseWire {
    fn from(cause: yi_agent_core::RetryCause) -> Self {
        match cause {
            yi_agent_core::RetryCause::IdleStall => Self::IdleStall,
            yi_agent_core::RetryCause::RequestTimeout => Self::RequestTimeout,
            yi_agent_core::RetryCause::RateLimited => Self::RateLimited,
            yi_agent_core::RetryCause::ServerError => Self::ServerError,
            yi_agent_core::RetryCause::NetworkError => Self::NetworkError,
        }
    }
}

/// 工具权限的种类（审批反向请求里的 `kind`）。
///
/// 是 `yi_agent_core::permission::PermissionKind` 的**真 serde 镜像**：core 侧派生的
/// `Serialize` 就是外部标记（`"Normal"` / `{"Blacklisted":"x"}`），不加
/// `rename_all`，因此可与源类型逐字节对比。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "PermissionKind")]
pub enum PermissionKindWire {
    Normal,
    Blacklisted(String),
}

impl From<yi_agent_core::permission::PermissionKind> for PermissionKindWire {
    fn from(kind: yi_agent_core::permission::PermissionKind) -> Self {
        match kind {
            yi_agent_core::permission::PermissionKind::Normal => Self::Normal,
            yi_agent_core::permission::PermissionKind::Blacklisted(name) => Self::Blacklisted(name),
        }
    }
}

/// 客户端的权限决定（审批响应 `result`）。
///
/// **不是** `yi_agent_core::permission::Decision` 的 serde 镜像：core 侧是外部标记
/// （`"AllowOnce"` / `{"AlwaysAllowPrefix":"x"}`），而线上是内部标记
/// （`{"decision":"allow_once"}` / `{"decision":"always_allow_prefix","prefix":"x"}`），
/// 由 `thread_index.rs` 的 `parse_client_decision` / `decision_label` 定义。本枚举
/// 以线上形状为准，`From`/`TryFrom` 与 `parse_client_decision` 的语义一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "Decision")]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum DecisionWire {
    AllowOnce,
    AlwaysAllowTool,
    AlwaysAllowPrefix { prefix: String },
    Deny,
}

impl From<DecisionWire> for yi_agent_core::permission::Decision {
    fn from(decision: DecisionWire) -> Self {
        match decision {
            DecisionWire::AllowOnce => yi_agent_core::permission::Decision::AllowOnce,
            DecisionWire::AlwaysAllowTool => yi_agent_core::permission::Decision::AlwaysAllowTool,
            DecisionWire::AlwaysAllowPrefix { prefix } => {
                yi_agent_core::permission::Decision::AlwaysAllowPrefix(prefix)
            }
            DecisionWire::Deny => yi_agent_core::permission::Decision::Deny,
        }
    }
}

impl From<yi_agent_core::permission::Decision> for DecisionWire {
    fn from(decision: yi_agent_core::permission::Decision) -> Self {
        match decision {
            yi_agent_core::permission::Decision::AllowOnce => Self::AllowOnce,
            yi_agent_core::permission::Decision::AlwaysAllowTool => Self::AlwaysAllowTool,
            yi_agent_core::permission::Decision::AlwaysAllowPrefix(prefix) => {
                Self::AlwaysAllowPrefix { prefix }
            }
            yi_agent_core::permission::Decision::Deny => Self::Deny,
        }
    }
}

/// 审批反向请求的 `params`（`item/toolCall/requestApproval`）。
///
/// 与 `server/driver/turn_driver.rs` 里 `json!({...})` 的既有输出逐键一致：
/// 全部 snake_case、无 `rename_all`；`prefix_suggestion` 缺省即发 `null`
/// （故是裸 `Option`，不带 `skip_serializing_if`）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ApprovalRequestParams {
    pub thread_id: String,
    pub turn_id: String,
    #[ts(type = "number")]
    pub request_id: u64,
    pub tool_name: String,
    #[ts(type = "unknown")]
    pub tool_input: serde_json::Value,
    pub prefix_suggestion: Option<String>,
    pub kind: PermissionKindWire,
}

/// 前端契约里的进程状态视图（`process/list` / `process/read` 的 `status`）。
///
/// **刻意宽松**：旧 `protocol.ts` 把 `ProcessStatus` 写成 `{ state: string; code?;
/// reason? }`，以便后端将来新增状态时不至于让前端编译失败 —— 前端
/// `processPresentation()` 对未知状态本就原样回显。本类型专门导出这份**同形视图**
/// （`state` 是 `string` 而非字面量联合，`code` / `reason` 可选）。
///
/// 线的真实形状（内部标记枚举、逐变体收窄）由 [`ProcessStatusWire`] 镜像并做等价
/// 测试；本视图只负责 TS 契约，且必须与旧 `protocol.ts` 同形。
#[derive(Debug, Clone, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "ProcessStatus")]
pub struct ProcessStatusView {
    pub state: String,
    #[ts(optional = nullable)]
    pub code: Option<i32>,
    #[ts(optional)]
    pub reason: Option<String>,
}

/// 受管进程状态的**忠实 serde 镜像**（`yi_agent_tools::ProcessStatus`，内部标记、
/// 逐变体收窄）。仅用于等价守卫测试与线上序列化锚点：证明其 `to_value` 与工具侧源
/// 类型逐字节一致。不整体导出 TS —— 前端契约是宽松的 [`ProcessStatusView`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProcessStatusWire {
    Starting,
    Running,
    Ready,
    Exited { code: Option<i32> },
    Killed,
    FailedToStart { reason: String },
}

impl From<&yi_agent_tools::ProcessStatus> for ProcessStatusWire {
    fn from(status: &yi_agent_tools::ProcessStatus) -> Self {
        match status {
            yi_agent_tools::ProcessStatus::Starting => Self::Starting,
            yi_agent_tools::ProcessStatus::Running => Self::Running,
            yi_agent_tools::ProcessStatus::Ready => Self::Ready,
            yi_agent_tools::ProcessStatus::Exited { code } => Self::Exited { code: *code },
            yi_agent_tools::ProcessStatus::Killed => Self::Killed,
            yi_agent_tools::ProcessStatus::FailedToStart { reason } => Self::FailedToStart {
                reason: reason.clone(),
            },
        }
    }
}

/// `process/list` 的一项。镜像 `yi_agent_tools::ManagedProcessSnapshot`（snake_case，
/// 无 `rename_all`），逐字段对齐旧 `protocol.ts` 的 `ProcessInfo`。
///
/// `status` 的 Rust 类型是忠实镜像 [`ProcessStatusWire`]（保证序列化等价），但 TS
/// 侧用 `#[ts(as = "ProcessStatusView")]` 换成宽松视图（见该类型文档）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "ProcessInfo")]
pub struct ProcessInfoWire {
    pub process_id: String,
    pub name: Option<String>,
    pub pid: Option<u32>,
    pub command: String,
    pub cwd: String,
    #[ts(as = "ProcessStatusView")]
    pub status: ProcessStatusWire,
    pub ready: bool,
    /// 旧 `protocol.ts` 用字面量联合 `"kill" | "keep"`；`OnExitPolicy` 不导出 TS，故用字面量覆盖。
    #[ts(type = "\"kill\" | \"keep\"")]
    pub on_exit: yi_agent_tools::OnExitPolicy,
    pub exit_code: Option<i32>,
    pub elapsed_sec: f32,
    /// 旧 `protocol.ts` 标 `?: boolean`（旧 sidecar 不发，读侧 `?? false`）。
    /// 运行时恒为 `Some(..)`：`Some(x)` 与裸 `x` 序列化逐字节相同。
    #[ts(optional)]
    pub prevent_idle_sleep: Option<bool>,
    /// 服务端解析出的本机 dev-server 地址；空时整键省略（`process.rs` 的
    /// `attach_detected_urls` 运行时追加），故可选。
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub detected_urls: Option<Vec<String>>,
}

/// `process/list` 的响应体。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "ProcessListResult")]
pub struct ProcessListResultWire {
    pub processes: Vec<ProcessInfoWire>,
}

/// `process/read` 的响应体。镜像 `yi_agent_tools::ProcessReadResult`（snake_case）。
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
#[ts(rename = "ProcessReadResult")]
pub struct ProcessReadResultWire {
    pub process_id: String,
    pub name: Option<String>,
    pub stdout: String,
    pub stderr: String,
    #[ts(type = "number")]
    pub next_cursor: u64,
    pub truncated: bool,
    #[ts(as = "ProcessStatusView")]
    pub status: ProcessStatusWire,
    pub ready: bool,
    /// 同 `ProcessInfoWire`：TS `?: boolean`，运行时恒 `Some(..)`。
    #[ts(optional)]
    pub prevent_idle_sleep: Option<bool>,
}

impl From<&yi_agent_tools::ManagedProcessSnapshot> for ProcessInfoWire {
    fn from(s: &yi_agent_tools::ManagedProcessSnapshot) -> Self {
        Self {
            process_id: s.process_id.clone(),
            name: s.name.clone(),
            pid: s.pid,
            command: s.command.clone(),
            cwd: s.cwd.clone(),
            status: ProcessStatusWire::from(&s.status),
            ready: s.ready,
            on_exit: s.on_exit,
            exit_code: s.exit_code,
            elapsed_sec: s.elapsed_sec,
            prevent_idle_sleep: Some(s.prevent_idle_sleep),
            detected_urls: None,
        }
    }
}

impl From<&yi_agent_tools::ProcessReadResult> for ProcessReadResultWire {
    fn from(r: &yi_agent_tools::ProcessReadResult) -> Self {
        Self {
            process_id: r.process_id.clone(),
            name: r.name.clone(),
            stdout: r.stdout.clone(),
            stderr: r.stderr.clone(),
            next_cursor: r.next_cursor,
            truncated: r.truncated,
            status: ProcessStatusWire::from(&r.status),
            ready: r.ready,
            prevent_idle_sleep: Some(r.prevent_idle_sleep),
        }
    }
}

/// 项目文件浏览器的一条目录项（`thread/fs/list` 的 `entries[]`）。
///
/// `path` 是相对线程 cwd、以 `/` 分隔的路径；目录的 `size` / `modifiedMs` 为
/// `null`（与既有 `fs/listDir` 不同，这里带文件元数据供前端显示）。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    #[ts(type = "number | null")]
    pub size: Option<u64>,
    #[ts(type = "number | null")]
    pub modified_ms: Option<i64>,
}

/// `thread/fs/list` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsListResult {
    pub root: String,
    pub path: String,
    pub entries: Vec<ThreadFsEntry>,
}

/// `thread/fs/readText` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsReadTextResult {
    pub path: String,
    pub content: String,
    #[ts(type = "number")]
    pub size: u64,
    #[ts(type = "number")]
    pub modified_ms: i64,
}

/// `thread/fs/writeText` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsWriteTextResult {
    pub path: String,
    #[ts(type = "number")]
    pub size: u64,
    #[ts(type = "number")]
    pub modified_ms: i64,
}

/// `thread/fs/readBinary` 的响应（分片 base64）。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsReadBinaryResult {
    pub path: String,
    pub mime: String,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub offset: u64,
    pub data_base64: String,
    pub eof: bool,
}

/// `thread/fs/delete` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsDeleteResult {
    pub deleted: bool,
    pub path: String,
    pub is_dir: bool,
}

/// `thread/fs/move` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsMoveResult {
    pub from_path: String,
    pub to_path: String,
    pub moved: bool,
}

/// `thread/fs/importExternal` 的响应。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsImportResult {
    pub imported_paths: Vec<String>,
    pub skipped_paths: Vec<String>,
}

/// `thread/fs/statBatch` 单条路径的探测结果类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub enum ThreadFsStatKind {
    File,
    Dir,
    Missing,
}

/// `thread/fs/statBatch` 的单条结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsStatEntry {
    pub path: String,
    pub kind: ThreadFsStatKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub resolved_path: Option<String>,
}

/// `thread/fs/statBatch` 的响应。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ThreadFsStatBatchResult {
    pub entries: Vec<ThreadFsStatEntry>,
}

// ---------------------------------------------------------------------------
// `chatgptAuth/*`（ChatGPT 订阅 OAuth，spec §4.5）
// ---------------------------------------------------------------------------
//
// 六个方法的响应类型。**按构造就不含任何令牌**：凭证只在 runtime 的
// `ChatgptTokenManager` 里，这里只搬运它给出的脱敏/派生字段（邮箱、脱敏账号
// id、`plan_type`、状态串、登录会话 id 与 authorize URL）。任何 access_token /
// refresh_token / id_token / code_verifier 都不在这份结构里有一席之地——不是
// 「记得别填」，而是根本没有字段可填。

/// `chatgptAuth/status`（也是 `chatgptAuth/loginSubmitCallback` 的响应）。
///
/// `email` / `account_id_masked`（`…` + 末 4 位）/ `plan_type` / `reauth_reason`
/// 未登录时是 `null`。`token_state` 是 `"valid" | "expiring" | "expired" |
/// "reauth_required" | "logged_out"` 五个字面量之一（Rust 侧是 `String`，取值由
/// runtime 的 `ChatgptTokenState::as_str()` 决定）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChatgptAuthStatusResult {
    pub logged_in: bool,
    #[ts(optional = nullable)]
    #[ts(type = "string | null")]
    pub email: Option<String>,
    #[ts(optional = nullable)]
    #[ts(type = "string | null")]
    pub account_id_masked: Option<String>,
    #[ts(optional = nullable)]
    #[ts(type = "string | null")]
    pub plan_type: Option<String>,
    #[ts(type = "\"valid\" | \"expiring\" | \"expired\" | \"reauth_required\" | \"logged_out\"")]
    pub token_state: String,
    #[ts(optional = nullable)]
    #[ts(type = "string | null")]
    pub reauth_reason: Option<String>,
    pub login_pending: bool,
}

impl From<yi_agent_runtime::chatgpt_oauth::ChatgptAuthStatus> for ChatgptAuthStatusResult {
    fn from(status: yi_agent_runtime::chatgpt_oauth::ChatgptAuthStatus) -> Self {
        Self {
            logged_in: status.logged_in,
            email: status.email,
            account_id_masked: status.account_id_masked,
            plan_type: status.plan_type,
            token_state: status.token_state.as_str().to_string(),
            reauth_reason: status.reauth_reason,
            login_pending: status.login_pending,
        }
    }
}

/// `chatgptAuth/loginStart` 的响应。
///
/// `auth_url` 让客户端开浏览器；`callback_listening == false` 表示本地回调端口
/// 没绑上（例如 1455 被占），用户只能走 `loginSubmitCallback` 手动粘贴回调链接。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChatgptLoginStartResult {
    pub session_id: String,
    pub auth_url: String,
    pub callback_listening: bool,
}

impl From<yi_agent_runtime::chatgpt_oauth::LoginStartOutcome> for ChatgptLoginStartResult {
    fn from(outcome: yi_agent_runtime::chatgpt_oauth::LoginStartOutcome) -> Self {
        Self {
            session_id: outcome.session_id,
            auth_url: outcome.auth_url,
            callback_listening: outcome.callback_listening,
        }
    }
}

/// `chatgptAuth/loginCancel` 的响应：是否真的取消了一个进行中的登录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChatgptLoginCancelResult {
    pub cancelled: bool,
}

/// `chatgptAuth/logout` 的响应：是否真的删掉了凭证文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChatgptLogoutResult {
    pub logged_out: bool,
}

/// 模型目录里的一条（`chatgptAuth/models` 的 `models` 元素）。
///
/// 镜像 `yi_agent_llm::chatgpt::oauth_http::ChatgptModelDescriptor`；描述性字段
/// 上游可能不给，故 `description` / `context_window` 可空。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChatgptModelInfo {
    pub slug: String,
    pub display_name: String,
    #[ts(optional = nullable)]
    #[ts(type = "string | null")]
    pub description: Option<String>,
    #[ts(optional = nullable)]
    #[ts(type = "number | null")]
    pub context_window: Option<u32>,
    #[ts(type = "number")]
    pub priority: i32,
}

/// `chatgptAuth/models` 的响应。
///
/// `is_fallback == true` 表示这不是上游目录，而是内置回退清单（未登录 / 拉取
/// 失败 / 空目录）——用户仍可从中挑模型添加。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
pub struct ChatgptModelsResult {
    pub models: Vec<ChatgptModelInfo>,
    pub is_fallback: bool,
}

impl From<yi_agent_runtime::chatgpt_oauth::ChatgptModelsOutcome> for ChatgptModelsResult {
    fn from(outcome: yi_agent_runtime::chatgpt_oauth::ChatgptModelsOutcome) -> Self {
        Self {
            // 逐字段搬运：`ChatgptModelDescriptor` 属于 `yi-agent-llm`，本 crate
            // 不直接依赖它，也不需要——字段名与类型在这条映射里就是全部契约。
            models: outcome
                .models
                .iter()
                .map(|m| ChatgptModelInfo {
                    slug: m.slug.clone(),
                    display_name: m.display_name.clone(),
                    description: m.description.clone(),
                    context_window: m.context_window,
                    priority: m.priority,
                })
                .collect(),
            is_fallback: outcome.is_fallback,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meta(id: &str) -> crate::thread_store::ThreadMeta {
        crate::thread_store::ThreadMeta {
            thread_id: id.to_string(),
            cwd: "/w".into(),
            model: "m".into(),
            created_at: 1,
            updated_at: 2,
            title: Some("t".into()),
            permission_mode: crate::thread_store::ThreadMode::Yolo,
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

    /// 普通会话：`role` / `avatar` 两个键不出现，其余键全部出现（缺失为 null）。
    #[test]
    fn thread_summary_plain_matches_legacy_shape() {
        let m = meta("t1");
        let v = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Idle)).unwrap();
        assert!(v.get("role").is_none(), "普通会话不得发 role");
        assert!(v.get("avatar").is_none(), "未设头像不得发 avatar");
        for key in [
            "thread_id",
            "cwd",
            "model",
            "created_at",
            "updated_at",
            "title",
            "permission_mode",
            "status",
            "pinned",
            "driver_project",
            "driver_ref",
            "model_ref",
            "tag",
            "content_epoch",
            "last_item_id",
            "last_read_at",
            "last_completed_at",
            "last_input_at",
        ] {
            assert!(v.get(key).is_some(), "缺关键键: {key}");
        }
        assert_eq!(v["permission_mode"], json!("yolo"));
        assert_eq!(v["status"], json!("idle"));
        assert_eq!(v["pinned"], json!(false));
        assert_eq!(v["content_epoch"], json!(0));
        assert_eq!(v["title"], json!("t"));
        assert_eq!(v["model_ref"], json!(null));
    }

    /// **线格式快照守卫**：普通会话的完整 JSON 必须逐键等于旧
    /// `thread_summary_json_with_status` 的字面输出（含键序——它决定 ETag）。
    #[test]
    fn thread_summary_plain_full_wire_snapshot() {
        let m = meta("t1");
        let typed = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Idle)).unwrap();
        let legacy = json!({
            "thread_id": "t1",
            "cwd": "/w",
            "model": "m",
            "model_ref": null,
            "created_at": 1,
            "updated_at": 2,
            "last_input_at": 0,
            "title": "t",
            "permission_mode": "yolo",
            "pinned": false,
            "driver_project": null,
            "driver_ref": null,
            "tag": null,
            "status": "idle",
            "content_epoch": 0,
            "last_item_id": null,
            "last_read_at": 0,
            "last_completed_at": 0,
        });
        assert_eq!(typed, legacy);
        // ETag 的输入就是 `serde_json::to_vec(payload)`：字节必须完全一致。
        assert_eq!(
            serde_json::to_vec(&typed).unwrap(),
            serde_json::to_vec(&legacy).unwrap(),
            "ETag 输入字节必须不变"
        );
    }

    /// `has_interrupted_turn` 只在为 `true` 时发出；`false` 时键必须完全缺席，
    /// 否则普通会话的 JSON 与 ETag 都会漂移。
    #[test]
    fn thread_summary_omits_has_interrupted_turn_when_false() {
        let m = meta("t1");
        let idle = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Idle)).unwrap();
        assert!(
            idle.get("has_interrupted_turn").is_none(),
            "false must omit the key: {idle}"
        );
        let running =
            serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Running)).unwrap();
        assert!(running.get("has_interrupted_turn").is_none());

        let flagged = ThreadSummary::from_meta(&m, ThreadStatus::Idle).with_interrupted_turn(true);
        let v = serde_json::to_value(flagged).unwrap();
        assert_eq!(v["has_interrupted_turn"], json!(true));
    }

    /// 组长 + 头像变体：两个键出现。
    #[test]
    fn thread_summary_lead_and_avatar_emit_optional_keys() {
        let mut m = meta("lead");
        m.role = Some("lead".into());
        m.avatar = Some("🧭".into());
        let v = serde_json::to_value(ThreadSummary::from_meta(&m, ThreadStatus::Running)).unwrap();
        assert_eq!(v["role"], json!("lead"));
        assert_eq!(v["avatar"], json!("🧭"));
    }

    #[test]
    fn session_group_uses_camel_case_thread_ids() {
        let g = SessionGroup {
            id: "g".into(),
            name: "n".into(),
            description: "d".into(),
            thread_ids: vec!["a".into()],
        };
        assert_eq!(
            serde_json::to_value(&g).unwrap(),
            json!({"id":"g","name":"n","description":"d","threadIds":["a"]})
        );
    }

    #[test]
    fn workspace_emits_linked_to_null_when_absent() {
        let w = Workspace {
            path: "/p".into(),
            exists: true,
            linked_to: None,
        };
        assert_eq!(
            serde_json::to_value(&w).unwrap(),
            json!({"path":"/p","exists":true,"linked_to":null})
        );
    }

    #[test]
    fn list_all_unchanged_branch() {
        let r = ListAllResponse::Unchanged(ListAllUnchanged {
            unchanged: true,
            etag: Some("v1:abc".into()),
        });
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            json!({"unchanged":true,"etag":"v1:abc"})
        );
    }

    #[test]
    fn list_all_full_branch_matches_json_shape() {
        let full = ListAllFull {
            unchanged: None,
            groups: vec![WorkspaceGroup {
                workspace: "/w".into(),
                exists: true,
                threads: vec![],
                groups: vec![],
            }],
            pinned: Some(vec![]),
            etag: Some("v1:abc".into()),
            running_subagents: Some(2),
        };
        let v = serde_json::to_value(ListAllResponse::Full(full)).unwrap();
        assert_eq!(
            v,
            json!({"groups":[{"workspace":"/w","exists":true,"threads":[],"groups":[]}],"pinned":[],"etag":"v1:abc","running_subagents":2})
        );
        assert!(v.get("unchanged").is_none(), "full 分支不得发 unchanged");
    }

    #[test]
    fn thread_compact_variants() {
        let compacted = ThreadCompactResult {
            status: ThreadCompactStatus::Compacted,
            error: None,
            before_messages: Some(6),
            after_messages: Some(2),
            before_tokens: Some(600),
            after_tokens: Some(200),
        };
        assert_eq!(
            serde_json::to_value(&compacted).unwrap(),
            json!({"status":"compacted","beforeMessages":6,"afterMessages":2,"beforeTokens":600,"afterTokens":200})
        );

        let not_reduced = ThreadCompactResult {
            status: ThreadCompactStatus::NotReduced,
            error: None,
            before_messages: None,
            after_messages: None,
            before_tokens: None,
            after_tokens: None,
        };
        assert_eq!(
            serde_json::to_value(&not_reduced).unwrap(),
            json!({"status":"not_reduced"})
        );

        let failed = ThreadCompactResult {
            status: ThreadCompactStatus::Failed,
            error: Some("boom".into()),
            before_messages: None,
            after_messages: None,
            before_tokens: None,
            after_tokens: None,
        };
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            json!({"status":"failed","error":"boom"})
        );
    }

    #[test]
    fn agent_results_match_wire_keys() {
        let trace = AgentTraceSnapshotResult {
            rows: vec![],
            high_water_id: 7,
        };
        assert_eq!(
            serde_json::to_value(&trace).unwrap(),
            json!({"rows":[],"highWaterId":7})
        );
        let cancel = AgentCancelPreviewResult {
            confirmation_token: "tok".into(),
            task_ids: vec!["a".into()],
            expires_in_secs: 60,
        };
        assert_eq!(
            serde_json::to_value(&cancel).unwrap(),
            json!({"confirmationToken":"tok","taskIds":["a"],"expiresInSecs":60})
        );
        let children = AgentChildrenListResult { children: vec![] };
        assert_eq!(
            serde_json::to_value(&children).unwrap(),
            json!({"children":[]})
        );
    }

    /// `WireUsage` / `WireTotals` 与 store 侧的既有序列化逐字段相等（附录 A4）。
    #[test]
    fn wire_usage_and_totals_match_store_json() {
        let usage = crate::thread_store::TurnUsage {
            model: "m".into(),
            input_tokens: 1,
            output_tokens: 2,
            cache_creation_input_tokens: 3,
            cache_read_input_tokens: 4,
            prompt_total_tokens: Some(10),
        };
        assert_eq!(
            serde_json::to_value(WireUsage::from(&usage)).unwrap(),
            serde_json::to_value(&usage).unwrap(),
            "WireUsage 必须与 TurnUsage 的既有序列化逐字段相等"
        );

        // prompt_total_tokens 为 None 时两者都省略该键。
        let usage_none = crate::thread_store::TurnUsage {
            model: "m".into(),
            input_tokens: 0,
            output_tokens: 0,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 0,
            prompt_total_tokens: None,
        };
        assert_eq!(
            serde_json::to_value(WireUsage::from(&usage_none)).unwrap(),
            serde_json::to_value(&usage_none).unwrap()
        );

        let totals = crate::thread_store::UsageTotals {
            input_tokens: 10,
            output_tokens: 20,
            cache_creation_input_tokens: 30,
            cache_read_input_tokens: 40,
        };
        assert_eq!(
            serde_json::to_value(WireTotals::from(&totals)).unwrap(),
            serde_json::to_value(totals).unwrap(),
            "WireTotals 必须与 UsageTotals 的既有序列化逐字段相等"
        );

        let sub = crate::protocol::SubagentTotals {
            input: 1,
            output: 2,
            cache_read: 3,
        };
        assert_eq!(
            serde_json::to_value(WireSubagentTotals::from(sub)).unwrap(),
            json!({"input_tokens":1,"output_tokens":2,"cache_read_tokens":3})
        );
    }

    #[test]
    fn thread_clear_result_is_empty_object() {
        assert_eq!(
            serde_json::to_value(ThreadClearResult {}).unwrap(),
            json!({})
        );
    }

    /// M2: `ThreadMode` 与 `ThreadModeWire` 逐变体相等，防止 TS 字面量联合
    /// （`"normal" | "yolo"`）与 `thread_store::ThreadMode` 漂移。
    #[test]
    fn thread_mode_wire_matches_thread_mode_json() {
        for mode in [
            crate::thread_store::ThreadMode::Normal,
            crate::thread_store::ThreadMode::Yolo,
        ] {
            assert_eq!(
                serde_json::to_value(ThreadModeWire::from(mode)).unwrap(),
                serde_json::to_value(mode).unwrap(),
                "ThreadModeWire 必须与 ThreadMode 的既有序列化逐变体相等"
            );
        }
    }

    // ---------------------------------------------------------------------
    // 第二层镜像：与源类型的序列化等价守卫
    // ---------------------------------------------------------------------

    /// `RetryCause` 不是 serde 镜像：对齐 `translate.rs` 产出的线上字符串。
    #[test]
    fn retry_cause_wire_matches_translate_strings() {
        use yi_agent_core::RetryCause;
        let cases = [
            (RetryCause::IdleStall, "idle_stall"),
            (RetryCause::RequestTimeout, "request_timeout"),
            (RetryCause::RateLimited, "rate_limited"),
            (RetryCause::ServerError, "server_error"),
            (RetryCause::NetworkError, "network_error"),
        ];
        for (core, wire) in cases {
            assert_eq!(
                serde_json::to_value(RetryCauseWire::from(core)).unwrap(),
                json!(wire),
                "RetryCause 线上字符串必须与 translate.rs 一致"
            );
        }
    }

    /// `PermissionKind` 是真 serde 镜像：逐字节相等（两个变体）。
    #[test]
    fn permission_kind_wire_matches_core_json() {
        use yi_agent_core::permission::PermissionKind;
        for kind in [
            PermissionKind::Normal,
            PermissionKind::Blacklisted("rm".into()),
        ] {
            assert_eq!(
                serde_json::to_value(PermissionKindWire::from(kind.clone())).unwrap(),
                serde_json::to_value(&kind).unwrap(),
                "PermissionKindWire 必须与 core 的既有序列化逐字段相等"
            );
        }
    }

    /// `Decision` 不是 serde 镜像：对齐 `parse_client_decision` / `decision_label`
    /// 的内部标记线上形状，并验证与 core `Decision` 的双向转换语义一致。
    #[test]
    fn decision_wire_matches_online_shape_and_round_trips() {
        let cases = [
            (DecisionWire::AllowOnce, json!({"decision":"allow_once"})),
            (
                DecisionWire::AlwaysAllowTool,
                json!({"decision":"always_allow_tool"}),
            ),
            (
                DecisionWire::AlwaysAllowPrefix {
                    prefix: "ls".into(),
                },
                json!({"decision":"always_allow_prefix","prefix":"ls"}),
            ),
            (DecisionWire::Deny, json!({"decision":"deny"})),
        ];
        for (wire, expected) in cases.clone() {
            assert_eq!(
                serde_json::to_value(&wire).unwrap(),
                expected,
                "Decision 线上形状必须与 parse_client_decision 一致"
            );
            // Wire -> core -> Wire 必须回到自身。
            let core: yi_agent_core::permission::Decision = wire.clone().into();
            assert_eq!(DecisionWire::from(core), wire);
        }
    }

    /// `ProcessStatus` 忠实镜像：逐变体与工具侧源类型序列化相等。
    #[test]
    fn process_status_wire_matches_tools_json() {
        use yi_agent_tools::ProcessStatus;
        let cases = [
            ProcessStatus::Starting,
            ProcessStatus::Running,
            ProcessStatus::Ready,
            ProcessStatus::Exited { code: None },
            ProcessStatus::Exited { code: Some(0) },
            ProcessStatus::Exited { code: Some(1) },
            ProcessStatus::Killed,
            ProcessStatus::FailedToStart {
                reason: "spawn ENOENT".into(),
            },
        ];
        for status in cases {
            assert_eq!(
                serde_json::to_value(ProcessStatusWire::from(&status)).unwrap(),
                serde_json::to_value(&status).unwrap(),
                "ProcessStatusWire 必须与工具侧 ProcessStatus 逐变体相等（含 exited 的 code:null）"
            );
        }
    }

    /// `ProcessInfo` / `ProcessReadResult` 忠实镜像：与工具侧源结构体序列化相等。
    #[test]
    fn process_info_and_read_results_match_tools_json() {
        use yi_agent_tools::{
            ManagedProcessSnapshot, OnExitPolicy, ProcessReadResult, ProcessStatus,
        };

        let snapshot = ManagedProcessSnapshot {
            process_id: "p1".into(),
            name: Some("dev".into()),
            pid: Some(4242),
            command: "npm run dev".into(),
            cwd: "/w".into(),
            status: ProcessStatus::Running,
            ready: false,
            on_exit: OnExitPolicy::Kill,
            exit_code: None,
            elapsed_sec: 1.5,
            prevent_idle_sleep: true,
        };
        // `detected_urls` 由 `process.rs` 运行时追加（空则省略）；`prevent_idle_sleep`
        // 在 TS 侧是 `?: boolean` 故用 `Option` 承载，但运行时恒 `Some(..)`，序列化
        // 与源类型逐字节相同。直接拿源类型的 `to_value` 对比即可。
        assert_eq!(
            serde_json::to_value(ProcessInfoWire::from(&snapshot)).unwrap(),
            serde_json::to_value(&snapshot).unwrap(),
            "ProcessInfoWire 必须与 ManagedProcessSnapshot 的既有序列化逐字段相等"
        );

        let read = ProcessReadResult {
            process_id: "p1".into(),
            name: None,
            stdout: "out".into(),
            stderr: "err".into(),
            next_cursor: 7,
            truncated: true,
            status: ProcessStatus::Exited { code: Some(0) },
            ready: true,
            prevent_idle_sleep: false,
        };
        assert_eq!(
            serde_json::to_value(ProcessReadResultWire::from(&read)).unwrap(),
            serde_json::to_value(&read).unwrap(),
            "ProcessReadResultWire 必须与工具侧 ProcessReadResult 的既有序列化逐字段相等"
        );
    }

    /// `ApprovalRequestParams` 与 `turn_driver.rs` 的 `json!` 既有输出逐键相等
    /// （含 `prefix_suggestion: null` 常发）。
    #[test]
    fn approval_request_params_matches_turn_driver_json() {
        let params = ApprovalRequestParams {
            thread_id: "t".into(),
            turn_id: "u".into(),
            request_id: 3,
            tool_name: "bash".into(),
            tool_input: json!({"command":"ls"}),
            prefix_suggestion: None,
            kind: PermissionKindWire::Normal,
        };
        assert_eq!(
            serde_json::to_value(&params).unwrap(),
            json!({
                "thread_id": "t",
                "turn_id": "u",
                "request_id": 3,
                "tool_name": "bash",
                "tool_input": {"command": "ls"},
                "prefix_suggestion": null,
                "kind": "Normal",
            })
        );
    }

    /// 宽松视图与旧 `protocol.ts` 的 `ProcessStatus` 同形：未知 `state` 也能表示。
    #[test]
    fn process_status_view_is_permissive() {
        let unknown = ProcessStatusView {
            state: "quantum_flux".into(),
            code: None,
            reason: None,
        };
        // 仅验证它可以构造（TS 侧 `state: string` + 可选 code/reason）。
        assert_eq!(unknown.state, "quantum_flux");
    }

    // ---- 组 1：thread/readItems、readItem、list、subscribe -----------------

    /// `WireTurnTiming` 与 `TurnTimingRecord` 的既有序列化逐字段相等：
    /// 已完成回合四键齐全，进行中回合省略 `completed_at` / `duration_ms`。
    #[test]
    fn wire_turn_timing_matches_turn_timing_record_json() {
        let done = crate::thread_store::TurnTimingRecord {
            turn_id: "turn-done".into(),
            started_at: 1_000,
            completed_at: Some(2_500),
            duration_ms: Some(1_500),
        };
        assert_eq!(
            serde_json::to_value(WireTurnTiming::from(&done)).unwrap(),
            serde_json::to_value(&done).unwrap(),
            "WireTurnTiming 必须与 TurnTimingRecord 的既有序列化逐字段相等"
        );
        assert_eq!(
            serde_json::to_value(WireTurnTiming::from(&done)).unwrap(),
            json!({
                "turn_id": "turn-done",
                "started_at": 1_000,
                "completed_at": 2_500,
                "duration_ms": 1_500,
            })
        );

        let live = crate::thread_store::TurnTimingRecord {
            turn_id: "turn-live".into(),
            started_at: 3_000,
            completed_at: None,
            duration_ms: None,
        };
        let live_json = serde_json::to_value(WireTurnTiming::from(&live)).unwrap();
        assert_eq!(live_json, serde_json::to_value(&live).unwrap());
        assert!(
            live_json.get("completed_at").is_none(),
            "进行中回合必须省略 completed_at: {live_json}"
        );
        assert!(
            live_json.get("duration_ms").is_none(),
            "进行中回合必须省略 duration_ms: {live_json}"
        );
    }

    fn read_items_sample() -> ThreadReadItemsResult {
        ThreadReadItemsResult {
            items: vec![crate::protocol::Item::UserMessage {
                id: "item-0".into(),
                text: "hi".into(),
                attachments: vec![],
                images: vec![],
                links: Vec::new(),
                quotes: Vec::new(),
            }],
            usage: Some(WireUsage {
                model: "m".into(),
                input_tokens: 3,
                output_tokens: 4,
                cache_creation_input_tokens: Some(0),
                cache_read_input_tokens: Some(0),
                prompt_total_tokens: None,
            }),
            totals: Some(WireTotals {
                input_tokens: 30,
                output_tokens: 40,
                cache_read_input_tokens: Some(0),
                cache_creation_input_tokens: Some(0),
            }),
            has_older: true,
            oldest_item_id: Some("item-0".into()),
            total_count: 9,
            anchor_missing: None,
            subagent_totals: None,
            turn_timings: None,
        }
    }

    /// `ThreadReadItemsResult` 的常发键与省略键必须与旧 `read_items_result`
    /// 的 `json!` 输出逐字节等价：六个契约键常发，三个可选键缺省即省略。
    #[test]
    fn thread_read_items_result_matches_legacy_read_items_json() {
        let v = serde_json::to_value(read_items_sample()).unwrap();
        let legacy = json!({
            "items": [{
                "type": "userMessage",
                "id": "item-0",
                "text": "hi",
            }],
            "usage": {
                "model": "m",
                "input_tokens": 3,
                "output_tokens": 4,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
            },
            "totals": {
                "input_tokens": 30,
                "output_tokens": 40,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
            },
            "hasOlder": true,
            "oldestItemId": "item-0",
            "totalCount": 9,
        });
        assert_eq!(v, legacy);
        assert!(
            v.get("anchorMissing").is_none(),
            "false 时必须省略 anchorMissing: {v}"
        );
        assert!(
            v.get("subagentTotals").is_none(),
            "None 时必须省略 subagentTotals: {v}"
        );
        assert!(
            v.get("turnTimings").is_none(),
            "None 时必须省略 turnTimings: {v}"
        );
    }

    /// 三个可选键为 `Some` 时必须用精确的 camelCase 键名发出。
    #[test]
    fn thread_read_items_result_emits_optional_keys_when_set() {
        let mut result = read_items_sample();
        result.anchor_missing = Some(true);
        result.subagent_totals = Some(WireSubagentTotals {
            input_tokens: 120,
            output_tokens: 34,
            cache_read_tokens: 56,
        });
        result.turn_timings = Some(vec![WireTurnTiming {
            turn_id: "turn-live".into(),
            started_at: 3_000,
            completed_at: None,
            duration_ms: None,
        }]);
        let v = serde_json::to_value(result).unwrap();
        assert_eq!(v["anchorMissing"], json!(true));
        assert_eq!(
            v["subagentTotals"],
            json!({"input_tokens": 120, "output_tokens": 34, "cache_read_tokens": 56})
        );
        assert_eq!(
            v["turnTimings"],
            json!([{"turn_id": "turn-live", "started_at": 3_000}])
        );
        assert_eq!(v["hasOlder"], json!(true));
        assert_eq!(v["totalCount"], json!(9));
    }

    /// 常发的可空键在 `None` 时仍须发出键（值为 `null`），不得省略。
    #[test]
    fn thread_read_items_result_keeps_null_for_always_emitted_optionals() {
        let mut result = read_items_sample();
        result.usage = None;
        result.totals = None;
        result.oldest_item_id = None;
        let v = serde_json::to_value(result).unwrap();
        assert_eq!(v["usage"], json!(null));
        assert_eq!(v["totals"], json!(null));
        assert_eq!(v["oldestItemId"], json!(null));
    }

    /// `thread/readItem` 的应答体：`item` 键包裹单条 item。
    #[test]
    fn thread_read_item_result_wraps_item_under_item_key() {
        let item = crate::protocol::Item::AgentMessage {
            id: "item-1".into(),
            text: "ok".into(),
        };
        let v = serde_json::to_value(ThreadReadItemResult { item: item.clone() }).unwrap();
        assert_eq!(v, json!({ "item": item }));
    }

    /// `thread/list` 的应答体：`threads` 键包裹 `ThreadSummary` 数组。
    #[test]
    fn thread_list_result_wraps_summaries_under_threads_key() {
        let m = meta("t1");
        let summary = ThreadSummary::from_meta(&m, ThreadStatus::Idle);
        let v = serde_json::to_value(ThreadListResult {
            threads: vec![summary.clone()],
        })
        .unwrap();
        assert_eq!(
            v,
            json!({ "threads": [serde_json::to_value(&summary).unwrap()] })
        );
        assert!(v["threads"].is_array());
    }

    /// `thread/subscribe` 的应答体：`subscribed` 键回显本次生效的订阅集合。
    #[test]
    fn thread_subscribe_result_echoes_subscribed_ids() {
        let v = serde_json::to_value(ThreadSubscribeResult {
            subscribed: vec!["t1".into(), "t2".into()],
        })
        .unwrap();
        assert_eq!(v, json!({ "subscribed": ["t1", "t2"] }));
    }

    /// `thread/start` 应答体：七个键全发（可空值为 `null`），权限模式小写。
    #[test]
    fn thread_start_result_matches_legacy_shape() {
        let v = serde_json::to_value(ThreadStartResult {
            thread_id: "t1".into(),
            cwd: "/w".into(),
            model: "m".into(),
            model_ref: None,
            permission_mode: crate::thread_store::ThreadMode::Yolo,
            reasoning_effort: None,
            preserve_thinking: true,
        })
        .unwrap();
        assert_eq!(
            v,
            json!({
                "thread_id": "t1",
                "cwd": "/w",
                "model": "m",
                "model_ref": null,
                "permission_mode": "yolo",
                "reasoning_effort": null,
                "preserve_thinking": true,
            })
        );
    }

    /// `thread/resume` 应答体：没有 timing 记录时整键省略 `turnTimings`。
    #[test]
    fn thread_resume_result_omits_turn_timings_when_none() {
        let v = serde_json::to_value(ThreadResumeResult {
            thread_id: "t1".into(),
            cwd: "/w".into(),
            model: "m".into(),
            model_ref: Some("A".into()),
            permission_mode: crate::thread_store::ThreadMode::Normal,
            reasoning_effort: Some("low".into()),
            preserve_thinking: false,
            turn_timings: None,
        })
        .unwrap();
        assert_eq!(
            v,
            json!({
                "thread_id": "t1",
                "cwd": "/w",
                "model": "m",
                "model_ref": "A",
                "permission_mode": "normal",
                "reasoning_effort": "low",
                "preserve_thinking": false,
            })
        );
        assert!(v.get("turnTimings").is_none(), "None 时必须省略: {v}");
    }

    /// `thread/resume` 应答体：带 timing 时用 camelCase 键、条目保留 snake_case，
    /// 与旧 `serde_json::to_value(&loaded.turn_timings)` 逐字节等价。
    #[test]
    fn thread_resume_result_emits_turn_timings_when_present() {
        let v = serde_json::to_value(ThreadResumeResult {
            thread_id: "t1".into(),
            cwd: "/w".into(),
            model: "m".into(),
            model_ref: None,
            permission_mode: crate::thread_store::ThreadMode::Normal,
            reasoning_effort: None,
            preserve_thinking: true,
            turn_timings: Some(vec![
                WireTurnTiming {
                    turn_id: "u1".into(),
                    started_at: 1_000,
                    completed_at: Some(2_000),
                    duration_ms: Some(1_000),
                },
                WireTurnTiming {
                    turn_id: "u2".into(),
                    started_at: 3_000,
                    completed_at: None,
                    duration_ms: None,
                },
            ]),
        })
        .unwrap();
        assert_eq!(
            v["turnTimings"],
            json!([
                {"turn_id": "u1", "started_at": 1_000, "completed_at": 2_000, "duration_ms": 1_000},
                {"turn_id": "u2", "started_at": 3_000},
            ])
        );
    }

    /// `turn/start` 应答体只有 `turn_id` 一个键。
    #[test]
    fn turn_start_result_carries_only_turn_id() {
        let v = serde_json::to_value(TurnStartResult {
            turn_id: "turn-1".into(),
        })
        .unwrap();
        assert_eq!(v, json!({ "turn_id": "turn-1" }));
    }

    /// `turn/interject` 应答体：`turn_id` 与 `interjection_id` 都是字符串。
    #[test]
    fn turn_interject_result_carries_both_ids() {
        let v = serde_json::to_value(TurnInterjectResult {
            turn_id: "turn-1".into(),
            interjection_id: "interject-turn-1-abc".into(),
        })
        .unwrap();
        assert_eq!(
            v,
            json!({
                "turn_id": "turn-1",
                "interjection_id": "interject-turn-1-abc",
            })
        );
    }

    /// `kanban/installed` 应答体：`installed` 是已装看板的项目路径数组。
    #[test]
    fn kanban_installed_result_carries_project_paths() {
        let v = serde_json::to_value(KanbanInstalledResult {
            installed: vec!["/a".into(), "/b".into()],
        })
        .unwrap();
        assert_eq!(v, json!({ "installed": ["/a", "/b"] }));
    }

    /// `kanban/board` 的 ok / unavailable 两个分支都带 `state` 标签；
    /// unavailable 的 `reason` 始终发出。
    #[test]
    fn kanban_board_result_matches_legacy_tagged_shapes() {
        let ok = serde_json::to_value(KanbanBoardResult::Ok {
            board: json!({ "cards": [] }),
        })
        .unwrap();
        assert_eq!(ok, json!({ "state": "ok", "board": { "cards": [] } }));

        let unavailable = serde_json::to_value(KanbanBoardResult::Unavailable {
            reason: KanbanUnavailableReason::Starting,
            detail: "boot".into(),
        })
        .unwrap();
        assert_eq!(
            unavailable,
            json!({ "state": "unavailable", "reason": "starting", "detail": "boot" })
        );
        for (reason, wire) in [
            (KanbanUnavailableReason::Starting, "starting"),
            (KanbanUnavailableReason::NotRunning, "not_running"),
            (KanbanUnavailableReason::Busy, "busy"),
            (KanbanUnavailableReason::Disabled, "disabled"),
            (KanbanUnavailableReason::NotAdded, "not_added"),
            (KanbanUnavailableReason::Error, "error"),
        ] {
            let v = serde_json::to_value(KanbanBoardResult::Unavailable {
                reason,
                detail: "d".into(),
            })
            .unwrap();
            assert_eq!(v["state"], "unavailable");
            assert_eq!(v["reason"], wire, "wire name of {reason:?}");
            assert!(v.get("reason").is_some(), "reason 必须始终发出: {v}");
        }
    }

    /// `model/list` 顶层形状：空角色覆写是 `{}`（不是 null/缺键），
    /// 条目与 effective 的可空字段在 `None` 时仍发 `null`。
    #[test]
    fn model_list_result_matches_legacy_shape() {
        let v = serde_json::to_value(ModelListResult {
            models: vec![ModelEntryView {
                name: "A".into(),
                provider: "openai".into(),
                api_url: "https://a".into(),
                model: "m".into(),
                context_length: None,
                api_style: None,
                reasoning_effort: None,
                reasoning_capabilities: None,
                limits: None,
                has_key: false,
                api_key_masked: "••••".into(),
            }],
            default_model: Some("A".into()),
            subagent_model: None,
            subagent_role_models: std::collections::BTreeMap::new(),
            effective: None,
        })
        .unwrap();
        assert_eq!(
            v,
            json!({
                "models": [{
                    "name": "A",
                    "provider": "openai",
                    "api_url": "https://a",
                    "model": "m",
                    "context_length": null,
                    "api_style": null,
                    "reasoning_effort": null,
                    "reasoning_capabilities": null,
                    "limits": null,
                    "has_key": false,
                    "api_key_masked": "••••",
                }],
                "default_model": "A",
                "subagent_model": null,
                "subagent_role_models": {},
                "effective": null,
            })
        );
    }

    /// 模型子视图：`limits` 遵循运行期 `skip_serializing_if`（`max_images` 缺省省略），
    /// `error` 仍常发 `null`；能力通道缺省常发 `null`。
    #[test]
    fn model_view_subtypes_match_legacy_shapes() {
        let limits = serde_json::to_value(ModelLimits {
            max_images: None,
            probed_at: 7,
            error: None,
        })
        .unwrap();
        assert_eq!(limits, json!({ "probed_at": 7, "error": null }));

        let limits_some = serde_json::to_value(ModelLimits {
            max_images: Some(10),
            probed_at: 7,
            error: Some("e".into()),
        })
        .unwrap();
        assert_eq!(
            limits_some,
            json!({ "max_images": 10, "probed_at": 7, "error": "e" })
        );

        let caps = serde_json::to_value(ReasoningCapabilities {
            chat: Some(ChannelCapability {
                supported: vec!["low".into()],
                probed_at: 9,
                error: None,
            }),
            responses: None,
            anthropic: None,
        })
        .unwrap();
        assert_eq!(
            caps,
            json!({
                "chat": { "supported": ["low"], "probed_at": 9, "error": null },
                "responses": null,
                "anthropic": null,
            })
        );

        let effective = serde_json::to_value(EffectiveModel {
            source: "env".into(),
            model_ref: None,
            provider: "openai".into(),
            api_url: "https://env".into(),
            model: "env-model".into(),
            context_length: None,
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            has_key: true,
            api_key_masked: "••••9999".into(),
        })
        .unwrap();
        assert_eq!(
            effective,
            json!({
                "source": "env",
                "model_ref": null,
                "provider": "openai",
                "api_url": "https://env",
                "model": "env-model",
                "context_length": null,
                "api_style": null,
                "reasoning_effort": null,
                "reasoning_capabilities": null,
                "has_key": true,
                "api_key_masked": "••••9999",
            })
        );
    }
}
