//! `AgentEvent` → 线协议通知的翻译层。
//!
//! [`Translator`] 是纯同步、无 I/O 的状态机:调用方把 `yi_agent_core::AgentEvent`
//! 逐个喂进 [`Translator::on_event`],拿回零个或多个 [`Notification`]。
//! 它只负责事件翻译,不负责发帧——发帧由上层 server 主循环通过
//! `transport::MessageWriter` 完成。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use yi_agent_core::message::{ContentBlock, ImageSource, ThinkingToken};
use yi_agent_core::{AgentEvent, DoneReason, TokenUsage};

use crate::protocol::{Item, Notification, ToolStatus, TurnStatus};
use crate::thread_store::UsageTotals;

static INFERENCE_TELEMETRY_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级推理速度遥测运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_inference_telemetry_enabled(enabled: bool) {
    INFERENCE_TELEMETRY_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级推理速度遥测运行期闸门（默认 `false`）。
pub fn is_inference_telemetry_enabled() -> bool {
    INFERENCE_TELEMETRY_ENABLED.load(Ordering::Relaxed)
}

/// 串行化所有读写 [`INFERENCE_TELEMETRY_ENABLED`] 的测试。
///
/// 该开关是进程级 `AtomicBool`，`cargo test` 的同一个测试进程里多个用例并发
/// 跑时会互相踩；改动它的用例先取此锁。
#[cfg(test)]
pub(crate) static INFERENCE_TELEMETRY_GATE_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// 正在累积、尚未 finalize 的 agent 文本消息。
struct ActiveAgentMsg {
    item_id: String,
    text: String,
}

/// 已开始、可能尚未结束的工具调用条目。
struct ToolItem {
    item_id: String,
    name: String,
    input: Value,
    /// 入参仍在流式生成时的累积状态；`ToolCall`（完整入参到达）之后清空。
    streaming: Option<crate::streaming_tool::StreamingToolState>,
    /// 已收到的提前终结状态（来自 `ToolExit` / `ToolTimeout`），等待后续
    /// `ToolResult` 到达时一起合并发出 `item/completed`。
    /// 一旦被置为 `ToolStatus::Failed`，后续 `ToolExit` 不得将其改回 `Completed`。
    pending_status: Option<ToolStatus>,
}

/// 单个 turn 内的用量快照。
///
/// Anthropic 把一次 provider 调用拆成两个事件:`message_start` 带 input/cache,
/// `message_delta` 带 output。翻译层把一次调用的多个事件合并成完整快照
/// (新调用整体替换、同一调用内按字段补齐);多步 turn 下即最后一次调用的快照。
#[derive(Default)]
struct UsageSnapshot {
    model: String,
    input_tokens: u32,
    output_tokens: u32,
    cache_creation_input_tokens: u32,
    cache_read_input_tokens: u32,
    /// `input_tokens` 是否不含缓存命中（Anthropic 原生为 true）。
    input_tokens_exclude_cache: bool,
}

impl UsageSnapshot {
    /// 字段级合并:仅在事件携带非零值 / `Some` 时覆盖,使拆分事件可拼回完整快照。
    ///
    /// `input_tokens > 0` 标识一次新的 provider 调用(`message_start`,或 OpenAI 的
    /// 单条合并事件):此时整体替换,避免上一次调用的字段残留。同一次调用的后续
    /// 事件(`message_delta`,只带 output)按字段合并。
    ///
    /// 假设一次新调用必带非零 `input_tokens`(Anthropic / OpenAI 均如此);若某网关
    /// 省略该字段,会被误判为同一调用的后续事件。
    /// 四类计数全为 0 视为「没有待结算的调用」。
    fn is_empty(&self) -> bool {
        self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_creation_input_tokens == 0
            && self.cache_read_input_tokens == 0
    }

    fn merge(&mut self, model: &str, usage: &TokenUsage) {
        self.model = model.to_string();
        if usage.input_tokens > 0 {
            // 新的一次调用:整体替换,防止上一调用字段残留。
            self.input_tokens = usage.input_tokens;
            self.output_tokens = usage.output_tokens;
            self.cache_creation_input_tokens = usage.cache_creation_input_tokens.unwrap_or(0);
            self.cache_read_input_tokens = usage.cache_read_input_tokens.unwrap_or(0);
            self.input_tokens_exclude_cache = usage.input_tokens_exclude_cache;
        } else {
            // 同一次调用的后续事件:只覆盖事件携带的字段。
            if usage.output_tokens > 0 {
                self.output_tokens = usage.output_tokens;
            }
            if let Some(v) = usage.cache_creation_input_tokens {
                self.cache_creation_input_tokens = v;
            }
            if let Some(v) = usage.cache_read_input_tokens {
                self.cache_read_input_tokens = v;
            }
            // 严禁直接赋值：Anthropic `message_delta` 的标记是 false，
            // 覆盖会把 `message_start` 的 true 冲掉。
            self.input_tokens_exclude_cache |= usage.input_tokens_exclude_cache;
        }
    }
}

/// 把 `AgentEvent` 流翻译成 [`Notification`]。
///
/// 每个 `Translator` 绑定一个 thread;当前 turn id 由上层在 turn 开始时通过
/// [`Translator::set_turn`] 注入。内部维护"当前打开的 agentMessage"和
/// 每个 `call_id` 对应的工具条目,以保证 `item/started` / `item/delta` /
/// `item/completed` 生命周期配对。
///
/// `tool_items` 是有界的:条目在收到 `ToolResult` 或 turn 终结事件时被移除,
/// 不会跨 turn 累积(`ToolExit` / `ToolTimeout` 仅暂存终结状态,等待 `ToolResult`
/// 合并发出完整结果)。收到终结事件
/// (`Done` / `Cancelled` / `Error`)后 `tool_items` 必为空;上层必须为下一个
/// turn 调用 [`Translator::set_turn`] 再继续喂事件。
///
/// `TokenUsage` 通知携带的是**本轮累积快照**:provider 可能把一次调用的用量
/// 拆成多个事件(Anthropic 的 `message_start` 带 input/cache、`message_delta`
/// 带 output),翻译层合并后发出(新调用整体替换、同一调用内按字段补齐),
/// 故每条通知都是迄今完整的本轮用量。
pub struct Translator {
    thread_id: String,
    turn_id: String,
    next_item: u64,
    active_agent_msg: Option<ActiveAgentMsg>,
    tool_items: HashMap<String, ToolItem>,
    usage: UsageSnapshot,
    /// 本次 driver 启动前已落盘轮次的累计（只有 `/clear` 会清零）。
    committed: UsageTotals,
    /// 本轮**已结束**调用的累计；`set_turn` 时并入 `committed` 后清零。
    turn: UsageTotals,
    /// 本会话所有 subagent 的累计。与 `committed`/`turn`/`usage` 平行但独立：
    /// 它不来自本 thread 的 provider 流，而是从子任务列表汇总来的。
    subagent: crate::protocol::SubagentTotals,
    /// 偏好 `inference_telemetry_enabled` 的运行期闸门（默认关）。
    ///
    /// 默认读进程级 `AtomicBool` 闸门 [`is_inference_telemetry_enabled`]，
    /// 该闸门随 `ui/settings/read` / `ui/settings/write` 翻转；测试用
    /// [`Translator::with_inference_telemetry_gate`] 替换。它是一个
    /// `Fn` 而不是 `bool`，因为开关可以在运行期翻转，而 `Translator`
    /// 每个 thread 只建一次。
    inference_telemetry_gate: Arc<dyn Fn() -> bool + Send + Sync>,
    /// 当前进行中的 provider 调用的序号，由 `InferenceCallStarted` 更新。
    ///
    /// `DecodeDelta` 本身不带序号，靠它补上「这段解码属于第几次调用」。
    /// 为 0 表示本次 turn 还没有开始过调用。
    active_call_seq: u32,
    /// 本回合的完成时刻，在 [`Translator::finish_turn`] 里**一次性**定下。
    ///
    /// 它同时用于两处：随 `turn/completed` 广播出去，以及稍后落盘成
    /// `last_completed_at`。两处必须同源——广播先于落盘，各取一次墙钟会让落盘
    /// 值更晚，另一端收到广播就 markRead 时写下的已读水位便盖不住它，重连后
    /// 蓝点复活。回合未结束时为 0。
    completed_at: i64,
    /// 本轮开始时刻（墙钟 epoch 毫秒），由 [`Translator::set_turn`] 注入。
    ///
    /// 只用于 `turn/completed.started_at` 的透传与毫秒回退计算；单调时钟
    /// `started_instant` 可用时优先用它。
    started_at: Option<i64>,
    /// 本轮开始的单调时钟，防墙钟回拨导致负耗时（spec §3.2.3）。
    started_instant: Option<std::time::Instant>,
    /// 本回合耗时（毫秒），在 [`Translator::finish_turn`] 里一次性定下。
    ///
    /// `set_turn` 显式清零（`None`），避免复用 `Translator` 时把上一轮的耗时
    /// 带进下一轮。
    duration_ms: Option<u64>,
    /// 本次 driver 启动前已落盘的最后一轮展示快照。
    ///
    /// **只用于展示**：在尚未产生本轮新 provider 用量时，`usage_notification`
    /// 用它填充通知里的单轮字段（`model` / `input_tokens` / `prompt_total_tokens` 等），
    /// 避免空闲态或刚恢复时的 subagent 用量推送把客户端的 `model` / `promptTotal`
    /// 冲成空或 0。
    ///
    /// 它**绝不**参与 `totals()` / `turn_totals()` / `committed` / `turn` 的累加，
    /// 否则每次推送都会把上一轮用量重复计入累计值。
    persisted_usage: Option<crate::thread_store::TurnUsage>,
    /// 已并入本轮、但尚未被 core 消费的插话回显元数据（tag → `display_text` +
    /// `links`）。core 的 `AgentEvent::InterjectionAccepted` 只携带送模型的
    /// `text`（已重写为 Markdown 链接），不含用户原话与链接区间；driver 在
    /// 接受插话时登记到这里，`on_event` 翻译成 `UserInterjection` 时按 `tag`
    /// 取出并移除。没有登记的（例如测试直接构造事件）回落到事件自带的 `text`
    /// 与空 `links`。
    interjection_meta: HashMap<String, (String, Vec<crate::protocol::InlineLink>)>,
}

impl Translator {
    /// `thread_id` is stamped onto every emitted notification.
    ///
    /// `baseline` 是该 thread 已落盘轮次的累计（新会话为全零）：重启后累计值
    /// 从这里接着涨，而不是从 0 重新开始。
    pub fn new(thread_id: String, baseline: UsageTotals) -> Self {
        Self {
            thread_id,
            turn_id: String::new(),
            next_item: 1,
            active_agent_msg: None,
            tool_items: HashMap::new(),
            usage: UsageSnapshot::default(),
            committed: baseline,
            turn: UsageTotals::default(),
            subagent: crate::protocol::SubagentTotals::default(),
            inference_telemetry_gate: Arc::new(is_inference_telemetry_enabled),
            active_call_seq: 0,
            completed_at: 0,
            started_at: None,
            started_instant: None,
            duration_ms: None,
            persisted_usage: None,
            interjection_meta: HashMap::new(),
        }
    }

    /// 登记一条已并入本轮 inbox 的插话的回显元数据（见 `interjection_meta`）。
    pub fn set_interjection_meta(
        &mut self,
        tag: &str,
        display_text: String,
        links: Vec<crate::protocol::InlineLink>,
    ) {
        self.interjection_meta
            .insert(tag.to_string(), (display_text, links));
    }

    /// 丢弃一条不会再被消费的插话的元数据（被退回 / 提前结束），并返回被丢弃的
    /// `(display_text, links)`，便于退回客户端时用原话替换被重写过的 `text`。
    pub fn clear_interjection_meta(
        &mut self,
        tag: &str,
    ) -> Option<(String, Vec<crate::protocol::InlineLink>)> {
        self.interjection_meta.remove(tag)
    }

    /// 替换推理遥测闸门（测试注入，或将来做运行期热切换）。
    pub fn with_inference_telemetry_gate(
        mut self,
        gate: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        self.inference_telemetry_gate = gate;
        self
    }

    /// 注入会话恢复时已落盘的最后一轮快照。
    ///
    /// 见 `persisted_usage` 字段文档：仅供展示，不参与任何累计。
    pub fn with_persisted_usage(mut self, usage: Option<crate::thread_store::TurnUsage>) -> Self {
        self.persisted_usage = usage;
        self
    }

    /// 把当前调用快照结算进「本轮已结束调用」。
    fn settle_snapshot(&mut self) {
        if self.usage.is_empty() {
            return;
        }
        self.turn.input_tokens += self.usage.input_tokens as u64;
        self.turn.output_tokens += self.usage.output_tokens as u64;
        self.turn.cache_creation_input_tokens += self.usage.cache_creation_input_tokens as u64;
        self.turn.cache_read_input_tokens += self.usage.cache_read_input_tokens as u64;
        self.usage = UsageSnapshot::default();
    }

    /// 累计用量 = 已落盘轮次 + 本轮已结束调用 + 当前调用。
    ///
    /// 每次 provider 用量事件都重算，故 `message_start` 一到累计 input 就涨，
    /// `message_delta` 一到累计 output 再涨——界面因此能跟着每次调用增长。
    fn totals(&self) -> UsageTotals {
        let mut out = self.committed;
        out.add(&self.turn);
        out.input_tokens += self.usage.input_tokens as u64;
        out.output_tokens += self.usage.output_tokens as u64;
        out.cache_creation_input_tokens += self.usage.cache_creation_input_tokens as u64;
        out.cache_read_input_tokens += self.usage.cache_read_input_tokens as u64;
        out
    }

    /// 本轮所有调用的累加值，供落盘为 `usage_total`。
    pub fn turn_totals(&self) -> UsageTotals {
        let mut out = self.turn;
        out.input_tokens += self.usage.input_tokens as u64;
        out.output_tokens += self.usage.output_tokens as u64;
        out.cache_creation_input_tokens += self.usage.cache_creation_input_tokens as u64;
        out.cache_read_input_tokens += self.usage.cache_read_input_tokens as u64;
        out
    }

    /// 更新 subagent 累计并回一条通知。
    ///
    /// 只改 `subagent`，不动 `committed`/`turn`/`usage`——主会话与子 agent 是两组
    /// 独立的数，合并会让 `/usage` 无法分开呈现。
    ///
    /// 由 driver 调用而非 children watch 任务自己发通知：那个任务拿不到
    /// `total_*`，自行构造 `TokenUsage` 会把客户端已正确的主会话累计覆盖成零。
    ///
    /// `pub(crate)` 而非 `pub`：参数 `SubagentTotals` 是 crate 内部类型（刻意不带
    /// `TS` derive，不进入前端协议），公开方法签名会泄漏更私有的类型。
    pub(crate) fn set_subagent_totals(
        &mut self,
        totals: crate::protocol::SubagentTotals,
    ) -> Notification {
        self.subagent = totals;
        self.usage_notification()
    }

    /// `/clear` 之后累计归零，并推一条全零通知，保证客户端不保留旧数字。
    pub fn reset_totals(&mut self) -> Vec<Notification> {
        self.committed = UsageTotals::default();
        self.turn = UsageTotals::default();
        self.usage = UsageSnapshot::default();
        // subagent 累计一并归零：`/clear` 之后整段对话的历史都不存在了，
        // 留着旧子任务数字会让用户以为清空没生效。
        self.subagent = crate::protocol::SubagentTotals::default();
        // 上一轮的展示快照同样作废：`/clear` 之后没有「上一轮」可展示了，
        // 留着重启前的 model 会让归零通知继续带着旧模型名。
        self.persisted_usage = None;
        vec![self.usage_notification()]
    }

    fn usage_notification(&self) -> Notification {
        let totals = self.totals();
        // 单轮快照优先取实时数据；本回合还没有产生任何 provider 用量时，
        // 回退到恢复时的落盘快照——只为显示，`total_*` 仍只由 `totals()` 决定。
        let (model, input_tokens, output_tokens, cache_creation, cache_read, prompt_total) =
            if !self.usage.is_empty() {
                let prompt = if self.usage.input_tokens_exclude_cache {
                    self.usage
                        .input_tokens
                        .saturating_add(self.usage.cache_read_input_tokens)
                        .saturating_add(self.usage.cache_creation_input_tokens)
                } else {
                    self.usage.input_tokens
                };
                (
                    self.usage.model.clone(),
                    self.usage.input_tokens,
                    self.usage.output_tokens,
                    self.usage.cache_creation_input_tokens,
                    self.usage.cache_read_input_tokens,
                    prompt,
                )
            } else if let Some(u) = &self.persisted_usage {
                (
                    u.model.clone(),
                    u.input_tokens,
                    u.output_tokens,
                    u.cache_creation_input_tokens,
                    u.cache_read_input_tokens,
                    u.prompt_total_tokens.unwrap_or(u.input_tokens),
                )
            } else {
                (String::new(), 0, 0, 0, 0, 0)
            };
        Notification::TokenUsage {
            thread_id: self.thread_id.clone(),
            model,
            input_tokens,
            output_tokens,
            cache_creation_input_tokens: cache_creation,
            cache_read_input_tokens: cache_read,
            prompt_total_tokens: prompt_total,
            total_input_tokens: totals.input_tokens,
            total_output_tokens: totals.output_tokens,
            total_cache_creation_input_tokens: totals.cache_creation_input_tokens,
            total_cache_read_input_tokens: totals.cache_read_input_tokens,
            // 由 `set_subagent_totals` 维护；Task 5 接上真实值。
            subagent_input_tokens: self.subagent.input,
            subagent_output_tokens: self.subagent.output,
            subagent_cache_read_tokens: self.subagent.cache_read,
        }
    }

    /// Set the active turn id (called by the server when a turn starts).
    ///
    /// Notifications that carry `turn_id` use this value. Emits nothing.
    /// 本回合的完成时刻（0 = 尚未结束）。
    ///
    /// 调用方在收尾时用它落盘 `last_completed_at`，从而与已经广播出去的
    /// `turn/completed.completed_at` 严格同源。见字段文档。
    pub fn completed_at(&self) -> i64 {
        self.completed_at
    }

    pub fn set_turn(
        &mut self,
        turn_id: String,
        started_at: Option<i64>,
        started_instant: Option<std::time::Instant>,
    ) {
        // 上一轮若以 Error / Cancelled 结束而没走到结算，在这里补上，累计不丢数。
        self.settle_snapshot();
        self.committed.add(&self.turn);
        self.turn = UsageTotals::default();
        // `Translator` 在每个 thread 内被复用；序号是**回合内**概念，必须归零。
        // 否则上一轮遗留的序号会把新 turn 的首个 `DecodeDelta` 记到旧调用名下。
        self.active_call_seq = 0;
        // 上一轮遗留的插话回显元数据（被取消、未消费）不能带进新的一轮。
        self.interjection_meta.clear();
        // 计时状态同理必须归零：`completed_at` / `duration_ms` 是**回合内**事实，
        // 复用 `Translator` 时读到上一轮的值会让 `turn/completed` 携带旧耗时
        // （spec §3.2.3）。
        self.completed_at = 0;
        self.duration_ms = None;
        self.started_at = started_at;
        self.started_instant = started_instant;
        self.turn_id = turn_id;
    }

    /// 本回合耗时（毫秒，`finish_turn` 定下前为 `None`）。
    ///
    /// 调用方在收尾时用它落盘 `duration_ms`，与已经广播出去的
    /// `turn/completed.duration_ms` 严格同源。
    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    /// 计算本回合耗时：优先单调时钟，回退饱和墙钟减法（spec §3.2.3）。
    fn compute_duration_ms(&self, completed_at: i64) -> Option<u64> {
        if let Some(instant) = self.started_instant {
            return Some(instant.elapsed().as_millis() as u64);
        }
        let started_at = self.started_at?;
        Some(completed_at.saturating_sub(started_at).max(0) as u64)
    }

    fn alloc_item_id(&mut self) -> String {
        let id = format!("item-{}-{}", self.turn_id, self.next_item);
        self.next_item += 1;
        id
    }

    /// Finalize any open agent message, pushing an `item/completed` if present.
    fn finalize_agent_msg(&mut self, out: &mut Vec<Notification>) {
        if let Some(msg) = self.active_agent_msg.take() {
            out.push(Notification::ItemCompleted {
                thread_id: self.thread_id.clone(),
                item: Item::AgentMessage {
                    id: msg.item_id,
                    text: msg.text,
                },
            });
        }
    }

    /// Open the agent message if needed, append `s`, and emit the delta.
    fn append_agent_text(&mut self, s: String, out: &mut Vec<Notification>) {
        if self.active_agent_msg.is_none() {
            let item_id = self.alloc_item_id();
            out.push(Notification::ItemStarted {
                thread_id: self.thread_id.clone(),
                item: Item::AgentMessage {
                    id: item_id.clone(),
                    text: String::new(),
                },
            });
            self.active_agent_msg = Some(ActiveAgentMsg {
                item_id,
                text: String::new(),
            });
        }
        if let Some(msg) = self.active_agent_msg.as_mut() {
            msg.text.push_str(&s);
            out.push(Notification::ItemDelta {
                thread_id: self.thread_id.clone(),
                item_id: msg.item_id.clone(),
                delta: s,
            });
        }
    }

    /// Mark a tool item completed, emitting `item/completed` exactly once.
    ///
    /// The entry is removed from `tool_items`, so a second completion (or a
    /// late `ToolOutputDelta`) for the same `call_id` is automatically a no-op.
    ///
    /// `images` carries only *references* to tool-result images (never the
    /// base64 payload); see [`image_refs_from`].
    fn complete_tool(
        &mut self,
        call_id: &str,
        status: ToolStatus,
        result: Option<String>,
        images: Vec<crate::protocol::ImageRef>,
        out: &mut Vec<Notification>,
    ) {
        let Some(tool) = self.tool_items.remove(call_id) else {
            return;
        };
        out.push(Notification::ItemCompleted {
            thread_id: self.thread_id.clone(),
            item: Item::ToolCall {
                id: tool.item_id,
                call_id: call_id.to_string(),
                name: tool.name,
                input: tool.input,
                status,
                result,
                images,
                truncated: false,
                generating_tokens: None,
            },
        });
    }

    /// 记录 `ToolExit` / `ToolTimeout` 带来的提前终结状态，不立即关闭条目。
    ///
    /// 若 `call_id` 已被先到的 `ToolResult` 消费并移出 `tool_items`，此处自然为 no-op。
    /// 状态单调性：已记录 `Failed` 时（例如先 `ToolTimeout` 后 `ToolExit`），不得被后到的
    /// `Completed` 覆盖。
    fn record_tool_end_status(&mut self, call_id: &str, status: ToolStatus) {
        let Some(tool) = self.tool_items.get_mut(call_id) else {
            return;
        };
        match (&tool.pending_status, &status) {
            (Some(ToolStatus::Failed), ToolStatus::Completed) => {}
            _ => tool.pending_status = Some(status),
        }
    }

    /// Close every still-open tool item with its recorded `pending_status` or
    /// `fallback_status`.
    ///
    /// Terminal events (`Done` / `Cancelled` / `Error`) can arrive while tool
    /// futures are still in flight (e.g. a cancelled turn drops them before a
    /// `ToolResult` is emitted). This sweep guarantees the UI never leaves a
    /// tool card stuck on `running`.
    fn finalize_open_tools(&mut self, fallback_status: ToolStatus, out: &mut Vec<Notification>) {
        let open: Vec<(String, ToolStatus)> = self
            .tool_items
            .iter()
            .map(|(call_id, tool)| {
                let status = tool
                    .pending_status
                    .clone()
                    .unwrap_or_else(|| fallback_status.clone());
                (call_id.clone(), status)
            })
            .collect();
        for (call_id, status) in open {
            self.complete_tool(&call_id, status, None, Vec::new(), out);
        }
    }

    /// Close the turn: finalize any open items, then emit `turn/completed`.
    fn finish_turn(
        &mut self,
        status: TurnStatus,
        error: Option<String>,
        out: &mut Vec<Notification>,
    ) {
        self.finalize_agent_msg(out);
        self.finalize_open_tools(ToolStatus::Failed, out);
        // 先定下时刻，再发通知：落盘稍后会来取同一个值。
        self.completed_at = crate::thread_store::now_millis();
        // 耗时同样只在这里定一次：广播与落盘必须同源。
        self.duration_ms = self.compute_duration_ms(self.completed_at);
        out.push(Notification::TurnCompleted {
            thread_id: self.thread_id.clone(),
            turn_id: self.turn_id.clone(),
            status,
            error,
            // 由 `finish_turn` 刚刚定下，落盘复用**同一个**值（见
            // `Translator::completed_at`）。这里绝不自取墙钟。
            completed_at: Some(self.completed_at),
            started_at: self.started_at,
            duration_ms: self.duration_ms,
        });
    }

    /// Translate one agent event into zero or more protocol notifications.
    ///
    /// After a terminal event (`Done` / `Cancelled` / `Error`) all open items
    /// are closed and `tool_items` is empty; call [`Translator::set_turn`] for
    /// the next turn before feeding further events.
    pub fn on_event(&mut self, ev: AgentEvent) -> Vec<Notification> {
        let mut out = Vec::new();
        match ev {
            AgentEvent::AssistantText(s) => {
                if !s.is_empty() {
                    self.append_agent_text(s, &mut out);
                }
            }
            AgentEvent::ToolCall { id, name, input } => {
                self.finalize_agent_msg(&mut out);
                // `ToolCallStart` may already have opened this tool card for the
                // same `call_id`; reuse its `item_id` so the client updates the
                // in-place WIP card instead of rendering a second one.
                let item_id = match self.tool_items.get_mut(&id) {
                    Some(tool) => {
                        tool.name = name.clone();
                        tool.input = input.clone();
                        // Full input arrived: stop streaming, drop the WIP state.
                        tool.streaming = None;
                        tool.item_id.clone()
                    }
                    None => {
                        let item_id = self.alloc_item_id();
                        // Provider tool ids are unique in practice.
                        self.tool_items.insert(
                            id.clone(),
                            ToolItem {
                                item_id: item_id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                                streaming: None,
                                pending_status: None,
                            },
                        );
                        item_id
                    }
                };
                out.push(Notification::ItemStarted {
                    thread_id: self.thread_id.clone(),
                    item: Item::ToolCall {
                        id: item_id,
                        call_id: id,
                        name,
                        input,
                        status: ToolStatus::Running,
                        result: None,
                        images: Vec::new(),
                        truncated: false,
                        generating_tokens: None,
                    },
                });
            }
            AgentEvent::ToolCallStart { id, name } => {
                self.finalize_agent_msg(&mut out);
                let item_id = self.alloc_item_id();
                self.tool_items.insert(
                    id.clone(),
                    ToolItem {
                        item_id: item_id.clone(),
                        name: name.clone(),
                        input: serde_json::json!({}),
                        streaming: Some(crate::streaming_tool::StreamingToolState::new(&name)),
                        pending_status: None,
                    },
                );
                out.push(Notification::ItemStarted {
                    thread_id: self.thread_id.clone(),
                    item: Item::ToolCall {
                        id: item_id,
                        call_id: id,
                        name,
                        input: serde_json::json!({}),
                        status: ToolStatus::Running,
                        result: None,
                        images: Vec::new(),
                        truncated: false,
                        generating_tokens: Some(0),
                    },
                });
            }
            AgentEvent::ToolCallInputDelta { id, partial_json } => {
                // Snapshot what the notification needs so the mutable borrow of
                // `tool_items` ends before `self.thread_id` is read.
                let emit = match self.tool_items.get_mut(&id) {
                    Some(tool) => match tool.streaming.as_mut() {
                        Some(streaming) => {
                            let update = streaming.push_delta(&partial_json);
                            if let Some((key, value)) = update.extracted_summary {
                                tool.input = serde_json::json!({ key: value });
                            }
                            update.should_emit.then(|| {
                                (
                                    tool.item_id.clone(),
                                    tool.name.clone(),
                                    tool.input.clone(),
                                    update.tokens,
                                )
                            })
                        }
                        None => None,
                    },
                    None => None,
                };
                if let Some((item_id, name, input, tokens)) = emit {
                    out.push(Notification::ItemStarted {
                        thread_id: self.thread_id.clone(),
                        item: Item::ToolCall {
                            id: item_id,
                            call_id: id,
                            name,
                            input,
                            status: ToolStatus::Running,
                            result: None,
                            images: Vec::new(),
                            truncated: false,
                            generating_tokens: Some(tokens),
                        },
                    });
                }
            }
            AgentEvent::ToolOutputDelta { id, text, .. } => {
                if let Some(tool) = self.tool_items.get(&id) {
                    out.push(Notification::ItemDelta {
                        thread_id: self.thread_id.clone(),
                        item_id: tool.item_id.clone(),
                        delta: text,
                    });
                }
            }
            AgentEvent::ToolResult { id, result } => {
                let pending = self
                    .tool_items
                    .get(&id)
                    .and_then(|tool| tool.pending_status.clone());
                let status = if result.is_error || matches!(pending, Some(ToolStatus::Failed)) {
                    ToolStatus::Failed
                } else {
                    pending.unwrap_or(ToolStatus::Completed)
                };
                let rendered = render_content(&result.content);
                let images = image_refs_from(&result.content);
                self.complete_tool(&id, status, Some(rendered), images, &mut out);
            }
            AgentEvent::ToolExit { id, code } => {
                let status = if code == Some(0) {
                    ToolStatus::Completed
                } else {
                    ToolStatus::Failed
                };
                self.record_tool_end_status(&id, status);
            }
            AgentEvent::ToolTimeout { id } => {
                self.record_tool_end_status(&id, ToolStatus::Failed);
            }
            AgentEvent::ModelChanged { model } => {
                // Design §5.3 step 4: the driver rebuilt the agent around a new
                // model; surface the authoritative "now using this model" string
                // so clients can update without polling.
                out.push(Notification::ModelChanged {
                    thread_id: self.thread_id.clone(),
                    model,
                });
            }
            AgentEvent::ReasoningDelta { text, kind } => {
                // Display-only CoT. It is deliberately NOT merged into the open
                // agent message: a client renders it in a separate block
                // (design §6). The block-level credential is a different
                // channel — see the `ThinkingBlock` arm below.
                out.push(Notification::ReasoningDelta {
                    thread_id: self.thread_id.clone(),
                    text,
                    kind,
                });
            }
            AgentEvent::ThinkingBlock { text, token } => {
                // 块级凭证已在 `accumulate_stream` 进入 session，并随 `TurnLine.messages`
                // 落盘（server.rs 直接取 `agent.session().messages()`），故此处**无需**再
                // 持久化任何东西——本任务只接入展示通道，不改变落盘行为。
                //
                // 展示：明文增量由 `ReasoningDelta` 走 `thread/reasoningDelta` 实时下发；
                // 这里额外产出一个**不携带凭证**的 `Item::Thinking`（design §6.3），
                // 让客户端在历史回放期也能渲染「思考」卡片（实时期前端会用它接管
                // 已打开的本地推理块）。凭证（signature / encrypted_content / redacted
                // data）**绝不**进入该 item——`redacted` 只暴露"这是占位"这一位信息。
                //
                // 本分支绝不打开/追加 agentMessage：那会把 CoT 当答案正文（既有测试
                // `reasoning_delta_becomes_a_reasoning_notification` 钉住了这一点）。
                let redacted = matches!(token, ThinkingToken::Redacted(_));
                let id = self.alloc_item_id();
                let item = Item::Thinking { id, text, redacted };
                out.push(Notification::ItemStarted {
                    thread_id: self.thread_id.clone(),
                    item: item.clone(),
                });
                out.push(Notification::ItemCompleted {
                    thread_id: self.thread_id.clone(),
                    item,
                });
            }
            AgentEvent::Notice { level, text } => {
                // A non-fatal runtime notice (channel fallback / effort
                // downgrade). Status-line level by design §7: the client must
                // not render it as a turn failure. No barrier flush is needed —
                // the server flushes pending deltas on any non-delta frame.
                out.push(Notification::Notice {
                    thread_id: self.thread_id.clone(),
                    level,
                    text,
                });
            }
            AgentEvent::Usage { model, usage } => {
                // `input_tokens > 0` 即新的一次 provider 调用（与 `merge` 的判据一致）：
                // 先把上一次调用结算进本轮累计，再让 merge 整体替换快照。
                if usage.input_tokens > 0 {
                    self.settle_snapshot();
                }
                self.usage.merge(&model, &usage);
                // 本进程已经产生了实时快照：之后一律以它为准，恢复时的落盘
                // 快照作废（否则它会在下一次空闲推送里盖掉新数据）。
                self.persisted_usage = None;
                out.push(self.usage_notification());
            }
            AgentEvent::Done { reason } => {
                let (status, error) = match reason {
                    DoneReason::EndTurn | DoneReason::MaxTurns => (TurnStatus::Completed, None),
                    DoneReason::Interrupted { reason } => (TurnStatus::Interrupted, Some(reason)),
                };
                self.finish_turn(status, error, &mut out);
            }
            AgentEvent::Cancelled => {
                self.finish_turn(TurnStatus::Interrupted, None, &mut out);
            }
            AgentEvent::InterjectionAccepted { text, tag, .. } => {
                // `tag` is the interjection id minted at the RPC boundary; fall
                // back to the item namespace when a caller supplied none (the
                // TUI does not need cross-process matching).
                let (display_text, links) = tag
                    .as_deref()
                    .and_then(|t| self.interjection_meta.remove(t))
                    .unwrap_or_else(|| (text.clone(), Vec::new()));
                let id = tag.unwrap_or_else(|| self.alloc_item_id());
                let item = crate::protocol::Item::UserInterjection {
                    id,
                    text: display_text,
                    attachments: Vec::new(),
                    images: Vec::new(),
                    links,
                    quotes: Vec::new(),
                };
                out.push(Notification::ItemStarted {
                    thread_id: self.thread_id.clone(),
                    item: item.clone(),
                });
                out.push(Notification::ItemCompleted {
                    thread_id: self.thread_id.clone(),
                    item,
                });
            }
            AgentEvent::InterjectionsReturned { items } => {
                out.push(Notification::InterjectionsReturned {
                    thread_id: self.thread_id.clone(),
                    turn_id: self.turn_id.clone(),
                    items: items
                        .into_iter()
                        .map(|i| i.tag.unwrap_or_default())
                        .collect(),
                });
            }
            AgentEvent::Error(e) => {
                self.finish_turn(TurnStatus::Failed, Some(e.to_string()), &mut out);
            }
            AgentEvent::ProviderRetry {
                attempt,
                max,
                cause,
                ..
            } => {
                // A retry restarts the provider call from scratch; any tool call
                // that was still streaming its arguments will never receive its
                // full `ToolCall`. Close those WIP cards now so the UI never
                // leaves a dangling `running` item across the retry.
                let streaming_only: Vec<String> = self
                    .tool_items
                    .iter()
                    .filter(|(_, tool)| tool.streaming.is_some())
                    .map(|(call_id, _)| call_id.clone())
                    .collect();
                for call_id in streaming_only {
                    self.complete_tool(&call_id, ToolStatus::Failed, None, Vec::new(), &mut out);
                }
                // The desktop client shows this so a stalled stream does not
                // look like a hang during the backoff window. The cause lets it
                // word the notice accurately.
                out.push(Notification::TurnRetry {
                    thread_id: self.thread_id.clone(),
                    turn_id: self.turn_id.clone(),
                    attempt,
                    max,
                    cause: match cause {
                        yi_agent_core::RetryCause::IdleStall => "idle_stall".to_string(),
                        yi_agent_core::RetryCause::RequestTimeout => "request_timeout".to_string(),
                        yi_agent_core::RetryCause::RateLimited => "rate_limited".to_string(),
                        yi_agent_core::RetryCause::ServerError => "server_error".to_string(),
                        yi_agent_core::RetryCause::NetworkError => "network_error".to_string(),
                    },
                });
            }
            // ---- 推理速度遥测（开关门控）----
            //
            // 四条都由 `inference_telemetry` 闸门控制：关闭时直接 no-op，
            // 与「事件从未产生」等价。`InferenceCallStarted` 即使在关闭时
            // 也**不**更新 `active_call_seq`——关闭态下没有任何消费者需要它。
            AgentEvent::InferenceCallStarted {
                call_seq,
                model,
                prefill_est,
            } => {
                if (self.inference_telemetry_gate)() {
                    self.active_call_seq = call_seq;
                    out.push(Notification::InferenceStarted {
                        thread_id: self.thread_id.clone(),
                        call_seq,
                        model,
                        prefill_est,
                    });
                }
            }
            AgentEvent::InferenceCallCompleted {
                call_seq,
                model,
                input_tokens,
                prefill_tokens,
                output_tokens,
                ttft_ms,
                decode_ms,
                total_ms,
                aborted,
            } => {
                if (self.inference_telemetry_gate)() {
                    out.push(Notification::InferenceCompleted {
                        thread_id: self.thread_id.clone(),
                        call_seq,
                        model,
                        input_tokens,
                        prefill_tokens,
                        output_tokens,
                        ttft_ms,
                        decode_ms,
                        total_ms,
                        aborted,
                    });
                }
            }
            AgentEvent::ToolCallTiming {
                id,
                name,
                duration_ms,
            } => {
                if (self.inference_telemetry_gate)() {
                    out.push(Notification::InferenceToolTiming {
                        thread_id: self.thread_id.clone(),
                        call_id: id,
                        name,
                        duration_ms,
                    });
                }
            }
            AgentEvent::SleepStarted {
                seconds, reason, ..
            } => {
                out.push(Notification::TurnSleepStarted {
                    thread_id: self.thread_id.clone(),
                    turn_id: self.turn_id.clone(),
                    seconds,
                    reason,
                });
            }
            AgentEvent::SleepEnded {
                elapsed_seconds,
                woken_by_user,
                ..
            } => {
                out.push(Notification::TurnSleepEnded {
                    thread_id: self.thread_id.clone(),
                    turn_id: self.turn_id.clone(),
                    elapsed_seconds,
                    woken_by_user,
                });
            }
            AgentEvent::PersistentModeChanged { enabled } => {
                out.push(Notification::ThreadPersistentModeChanged {
                    thread_id: self.thread_id.clone(),
                    enabled,
                });
            }
            // 暂不产生通知的事件。
            //
            // 翻译层有意忽略 `PermissionRequest` / `PermissionResolved`:
            // `PermissionRequest` 由 server 的 driver 直接拦截并发出反向请求
            // `item/toolCall/requestApproval`(不走 translator);`PermissionResolved`
            // 在 baseline 中保持 no-op。此处不 panic。
            //
            // `DecodeDelta` 是**工具调用入参**的流式 JSON 分片(`agent.rs` 把
            // `ProviderEvent::ToolUseDelta.partial_json` 原样转发),不是助手散文。
            // 若当成 agent 正文渲染,同一段命令会在正文里出现一次、又在随后的
            // `toolCall` 卡片里出现一次(且分片到达时会显示成半截 JSON)。TUI
            // (`tui/history.rs` 的 `DecodeDelta => 不跟踪`)与 headless drain 都
            // 有意忽略它。
            //
            // 开关打开时它另有去处:遥测仪需要「解码速度」的真实分片,故转发成
            // 独立的 `thread/inference/decodeDelta`(带当前 `call_seq`),**仍然
            // 不进 agent 正文/历史**。关闭时与上述完全一致:直接忽略。
            AgentEvent::DecodeDelta(text) => {
                // `call_seq` 从 1 起算（design §3.1）；0 表示本 turn 还没有
                // `InferenceCallStarted`（例如开关在调用中途才打开），此时不产帧，
                // 免得下游出现无法归因的水位行。
                if (self.inference_telemetry_gate)() && self.active_call_seq != 0 {
                    out.push(Notification::InferenceDecodeDelta {
                        thread_id: self.thread_id.clone(),
                        call_seq: self.active_call_seq,
                        text,
                    });
                }
            }
            // App-server has no runtime bring-up of its own, so this event is
            // unreachable from its driver; a non-exhaustive arm would silently
            // swallow a future producer's notice.
            AgentEvent::SubagentRuntimeUnavailable { .. } => {
                tracing::warn!("subagent runtime unavailable for this session");
            }
            // The desktop side has no reclaim notice of its own: only the CLI
            // emits this event (the shared attach path used by the app-server
            // stays silent and logs instead), so the arm is defensive rather
            // than reachable. It logs rather than vanishing, so a future
            // producer's notice cannot be swallowed without a trace.
            AgentEvent::OrphanedTasksReclaimed { count } => {
                tracing::info!(count, "reclaimed orphaned subagent tasks");
            }
            AgentEvent::Start
            | AgentEvent::ToolRetry { .. }
            | AgentEvent::EstimatedPrefill(_)
            | AgentEvent::AutoCompacting { .. }
            | AgentEvent::ManualCompacted { .. }
            | AgentEvent::ManualCompactFailed { .. }
            | AgentEvent::PermissionRequest { .. }
            | AgentEvent::PermissionResolved { .. } => {}
        }
        out
    }
}

/// Collect the *references* to images carried by tool-result content blocks.
///
/// A `ContentBlock::Image` holds a base64 payload; nothing of that payload may
/// reach the wire (items carry refs, and the UI fetches bytes separately over
/// `image/read`). Only the image's on-disk `path` and `media_type` are kept.
///
/// A block without a `path` is not on-disk-referencable (the UI could not locate
/// it), so it produces no ref. `size` is `0`: the tool side that produced the
/// image does not know the original file's size, and the ref consumer does not
/// need it — inventing a value would be worse than the sentinel.
fn image_refs_from(blocks: &[ContentBlock]) -> Vec<crate::protocol::ImageRef> {
    let mut out = Vec::new();
    for block in blocks {
        if let ContentBlock::Image {
            source,
            path: Some(rel),
            ..
        } = block
        {
            let media_type = match source {
                ImageSource::Base64 { media_type, .. } => media_type.clone(),
                _ => "image/*".to_string(),
            };
            out.push(crate::protocol::ImageRef {
                path: rel.clone(),
                media_type,
                size: 0,
                detail: None,
            });
        }
    }
    out
}

/// Render tool-result content blocks into a single display string.
///
/// Text blocks are concatenated verbatim; non-text blocks become a short
/// placeholder so the UI still shows that something was there.
fn render_content(blocks: &[ContentBlock]) -> String {
    let mut rendered = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text(text) => rendered.push_str(text),
            ContentBlock::ToolUse { .. } => rendered.push_str("[tool_use]"),
            ContentBlock::ToolResult { .. } => rendered.push_str("[tool_result]"),
            ContentBlock::Image { .. } => rendered.push_str("[image]"),
            ContentBlock::Thinking { .. } => rendered.push_str("[thinking]"),
        }
    }
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Item, SubagentTotals, ToolStatus, TurnStatus};
    use serde_json::json;
    use yi_agent_core::AgentEvent;
    use yi_agent_core::agent::{AgentError, DoneReason};
    use yi_agent_core::message::{ImageDetail, ImageSource, ThinkingToken};
    use yi_agent_core::permission::PermissionKind;
    use yi_agent_core::provider::{ProviderError, TokenUsage};
    use yi_agent_core::tool::ToolResult;

    fn translator() -> Translator {
        let mut t = Translator::new("th1".into(), UsageTotals::default());
        t.set_turn("turn1".into(), None, None);
        t
    }

    /// App-server runs no runtime bring-up of its own, so this must not be
    /// mistaken for a turn failure (which would abort a turn the user can
    /// actually continue).
    #[test]
    fn subagent_runtime_unavailable_is_not_a_turn_failure() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::SubagentRuntimeUnavailable {
            stage: "runtime attach".into(),
            cause: "file is not a database".into(),
        });
        assert!(out.is_empty(), "unexpected notifications: {out:?}");
    }

    #[test]
    fn provider_retry_becomes_turn_retry_notification() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::ProviderRetry {
            attempt: 1,
            max: 3,
            idle_secs: 60,
            cause: yi_agent_core::RetryCause::RequestTimeout,
        });
        assert!(
            matches!(
                out.as_slice(),
                [Notification::TurnRetry {
                    attempt: 1,
                    max: 3,
                    cause,
                    ..
                }] if cause == "request_timeout"
            ),
            "expected TurnRetry carrying the cause, got: {out:?}"
        );
    }

    /// A retry is still the same turn: the server announces `TurnRetry` and
    /// emits **no** `TurnCompleted`. Closing the turn here would make the
    /// client drop a turn that is about to succeed.
    #[test]
    fn provider_retry_does_not_finish_the_turn() {
        let mut t = translator();
        for attempt in 1..=3u16 {
            let out = t.on_event(AgentEvent::ProviderRetry {
                attempt,
                max: 3,
                idle_secs: 0,
                cause: yi_agent_core::RetryCause::ServerError,
            });
            assert!(
                !out.iter()
                    .any(|n| matches!(n, Notification::TurnCompleted { .. })),
                "attempt {attempt}: a retry must not complete the turn: {out:?}"
            );
        }
    }

    /// The terminal outcome lands exactly once, *after* the retries: the
    /// successful `Done` (or the final `Error`) finishes the turn, and a failed
    /// stream after retries produces one `TurnCompleted`, not one per attempt.
    #[test]
    fn a_stream_failure_finishes_the_turn_exactly_once_after_retries() {
        let mut t = translator();
        // Two transient retries...
        let retry = t.on_event(AgentEvent::ProviderRetry {
            attempt: 1,
            max: 3,
            idle_secs: 0,
            cause: yi_agent_core::RetryCause::ServerError,
        });
        assert_eq!(retry.len(), 1, "only TurnRetry: {retry:?}");
        // ...then the exhausted failure surfaces the original provider error.
        let out = t.on_event(AgentEvent::Error(AgentError::Provider(
            ProviderError::Server("overloaded".into()),
        )));
        let completed = out
            .iter()
            .filter(|n| matches!(n, Notification::TurnCompleted { .. }))
            .count();
        assert_eq!(
            completed, 1,
            "the terminal error finishes the turn once: {out:?}"
        );
        match out.last() {
            Some(Notification::TurnCompleted { status, error, .. }) => {
                assert!(matches!(status, TurnStatus::Failed));
                assert!(
                    error.as_deref().is_some_and(|e| e.contains("overloaded")),
                    "the original provider error must be preserved: {error:?}"
                );
            }
            other => panic!("expected a TurnCompleted, got: {other:?}"),
        }
    }

    #[test]
    fn assistant_text_starts_agent_message() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::AssistantText("hello".into()));
        assert!(
            matches!(
                out.first(),
                Some(Notification::ItemStarted {
                    item: Item::AgentMessage { .. },
                    ..
                })
            ),
            "first notification should open an agentMessage, got {out:?}"
        );
    }

    #[test]
    fn assistant_text_also_emits_delta() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::AssistantText("hello".into()));
        assert!(
            out.iter().any(|n| matches!(
                n,
                Notification::ItemDelta { delta, .. } if delta == "hello"
            )),
            "expected ItemDelta with delta == hello, got {out:?}"
        );
    }

    #[test]
    fn decode_delta_is_not_rendered_as_agent_text() {
        // `DecodeDelta` carries streamed tool-call *arguments* JSON, not
        // assistant prose. Rendering it as an agentMessage duplicated the
        // command in the UI (once as text, once in the tool card). The TUI and
        // the headless drain both ignore it; the translator must too.
        let mut t = translator();
        t.on_event(AgentEvent::AssistantText("hi".into()));
        let out = t.on_event(AgentEvent::DecodeDelta("{\"command\":\"ls\"}".into()));
        assert!(
            out.is_empty(),
            "decode delta must emit nothing, got {out:?}"
        );
    }

    #[test]
    fn decode_delta_alone_does_not_open_agent_message() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::DecodeDelta("{\"command\":\"ls\"}".into()));
        assert!(
            out.is_empty(),
            "decode delta must not open an agentMessage, got {out:?}"
        );
    }

    /// 默认闸门跟随进程级共享开关（spec §2.3 / §5.1）：不注入
    /// `with_inference_telemetry_gate` 时，`Translator` 每次判定都读
    /// [`is_inference_telemetry_enabled`]，故开关翻转后无需重建翻译器。
    #[tokio::test]
    async fn default_gate_tracks_the_shared_toggle() {
        let _guard = crate::translate::INFERENCE_TELEMETRY_GATE_TEST_LOCK
            .lock()
            .await;
        set_inference_telemetry_enabled(true);
        let mut t = Translator::new("th1".into(), UsageTotals::default());
        assert!(is_inference_telemetry_enabled());
        let on = t.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 1,
            model: "m".into(),
            prefill_est: 500,
        });
        assert!(
            matches!(
                on.as_slice(),
                [Notification::InferenceStarted { call_seq: 1, .. }]
            ),
            "shared toggle on must open the gate: {on:?}"
        );

        set_inference_telemetry_enabled(false);
        let mut t2 = Translator::new("th2".into(), UsageTotals::default());
        assert!(!is_inference_telemetry_enabled());
        let off = t2.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 1,
            model: "m".into(),
            prefill_est: 500,
        });
        assert!(
            off.is_empty(),
            "shared toggle off must close the gate: {off:?}"
        );
    }

    #[test]
    fn inference_telemetry_gate_off_emits_zero_notifications() {
        let mut t = Translator::new("th1".into(), UsageTotals::default())
            .with_inference_telemetry_gate(Arc::new(|| false));
        assert!(
            t.on_event(AgentEvent::InferenceCallStarted {
                call_seq: 1,
                model: "m".into(),
                prefill_est: 500,
            })
            .is_empty()
        );
        assert!(
            t.on_event(AgentEvent::DecodeDelta("{\"a\":1}".into()))
                .is_empty()
        );
        assert!(
            t.on_event(AgentEvent::InferenceCallCompleted {
                call_seq: 1,
                model: "m".into(),
                input_tokens: Some(500),
                prefill_tokens: Some(120),
                output_tokens: Some(80),
                ttft_ms: Some(120),
                decode_ms: 400,
                total_ms: 520,
                aborted: false,
            })
            .is_empty()
        );
        assert!(
            t.on_event(AgentEvent::ToolCallTiming {
                id: "c1".into(),
                name: "edit".into(),
                duration_ms: 15,
            })
            .is_empty()
        );
    }

    #[test]
    fn inference_telemetry_gate_on_forwards_all_four_notifications() {
        let mut t = Translator::new("th1".into(), UsageTotals::default())
            .with_inference_telemetry_gate(Arc::new(|| true));
        let n1 = t.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 1,
            model: "chip-model".into(),
            prefill_est: 800,
        });
        assert!(matches!(
            n1.as_slice(),
            [Notification::InferenceStarted {
                call_seq: 1,
                prefill_est: 800,
                ..
            }]
        ));

        let n2 = t.on_event(AgentEvent::DecodeDelta(
            "{\"new_string\":\"fn a()\"}".into(),
        ));
        assert!(matches!(
            n2.as_slice(),
            [Notification::InferenceDecodeDelta { call_seq: 1, .. }]
        ));

        let n3 = t.on_event(AgentEvent::InferenceCallCompleted {
            call_seq: 1,
            model: "chip-model".into(),
            input_tokens: Some(800),
            prefill_tokens: Some(120),
            output_tokens: Some(100),
            ttft_ms: Some(90),
            decode_ms: 500,
            total_ms: 590,
            aborted: false,
        });
        assert!(matches!(
            n3.as_slice(),
            [Notification::InferenceCompleted {
                decode_ms: 500,
                output_tokens: Some(100),
                prefill_tokens: Some(120),
                ..
            }]
        ));

        let n4 = t.on_event(AgentEvent::ToolCallTiming {
            id: "c1".into(),
            name: "edit".into(),
            duration_ms: 18,
        });
        assert!(matches!(
            n4.as_slice(),
            [Notification::InferenceToolTiming {
                duration_ms: 18,
                ..
            }]
        ));
    }

    /// `prefill_tokens` 必须原样透传到线协议，包含 100% 命中缓存（`Some(0)`）
    /// 与「无 usage」（`None`）两种情况，供前端区分「跳过更新」与「回退兼容」。
    #[test]
    fn inference_completed_forwards_prefill_tokens_verbatim() {
        let mut t = Translator::new("th1".into(), UsageTotals::default())
            .with_inference_telemetry_gate(Arc::new(|| true));

        for value in [Some(0u64), Some(120), None] {
            let n = t.on_event(AgentEvent::InferenceCallCompleted {
                call_seq: 1,
                model: "m".into(),
                input_tokens: Some(500),
                prefill_tokens: value,
                output_tokens: Some(80),
                ttft_ms: Some(120),
                decode_ms: 400,
                total_ms: 520,
                aborted: false,
            });
            assert!(
                matches!(
                    n.as_slice(),
                    [Notification::InferenceCompleted {
                        thread_id,
                        input_tokens: Some(500),
                        prefill_tokens,
                        output_tokens: Some(80),
                        aborted: false,
                        ..
                    }] if thread_id == "th1" && *prefill_tokens == value
                ),
                "prefill_tokens must be forwarded verbatim for {value:?}: {n:?}"
            );
        }
    }

    /// 跨 turn 的序号隔离与重试归因。
    ///
    /// `Translator` 在一个 thread 内被复用，`active_call_seq` 必须随 `set_turn`
    /// 归零：否则上一轮遗留的序号会把新 turn 的首个 `DecodeDelta` 记到旧调用
    /// 名下。同一 turn 内重试（`call_seq` 1 → 2）则各自归属，互不影响。
    ///
    /// 另外 `active_call_seq == 0` 时（本 turn 尚未见过 `InferenceCallStarted`，
    /// 例如开关在某次调用中途才打开）`DecodeDelta` 不产帧：`call_seq` 按 §3.1
    /// 从 1 起算，0 是无法归因的非法值。
    #[test]
    fn decode_delta_call_seq_is_isolated_across_turns_and_zero_is_suppressed() {
        let mut t = Translator::new("th1".into(), UsageTotals::default())
            .with_inference_telemetry_gate(Arc::new(|| true));

        t.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 1,
            model: "m".into(),
            prefill_est: 100,
        });
        let d1 = t.on_event(AgentEvent::DecodeDelta("{\"a\":1}".into()));
        assert!(matches!(
            d1.as_slice(),
            [Notification::InferenceDecodeDelta { call_seq: 1, .. }]
        ));

        // 同一 turn 内重试：新调用拿到自己的序号，不沿用上一个。
        t.on_event(AgentEvent::InferenceCallStarted {
            call_seq: 2,
            model: "m".into(),
            prefill_est: 120,
        });
        let d2 = t.on_event(AgentEvent::DecodeDelta("{\"a\":2}".into()));
        assert!(matches!(
            d2.as_slice(),
            [Notification::InferenceDecodeDelta { call_seq: 2, .. }]
        ));

        // 下一 turn：上一 turn 的序号不得泄漏，且 0 不产帧。
        t.set_turn("u2".into(), None, None);
        let d3 = t.on_event(AgentEvent::DecodeDelta("{\"a\":3}".into()));
        assert!(
            d3.is_empty(),
            "decode delta before this turn's first call must emit nothing, got {d3:?}"
        );
    }

    /// 推理增量必须变成 `thread/reasoningDelta`，并带上本 translator 的 thread。
    ///
    /// 它**不能**打开/追加 agentMessage：CoT 是仅展示的旁路，翻译进正文会让
    /// 客户端把思考当答案，也会让它被后续轮次回灌（design §6.3 明确不做）。
    #[test]
    fn reasoning_delta_becomes_a_reasoning_notification() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::AssistantText("hi".into()));
        assert!(
            out.iter()
                .any(|n| matches!(n, Notification::ItemStarted { .. })),
            "precondition: an agent message is open"
        );

        let out = t.on_event(AgentEvent::ReasoningDelta {
            text: "let me think".into(),
            kind: yi_agent_core::ReasoningKind::Content,
        });
        assert_eq!(out.len(), 1, "expected exactly the notice, got {out:?}");
        match &out[0] {
            Notification::ReasoningDelta {
                thread_id,
                text,
                kind,
            } => {
                assert_eq!(thread_id, "th1");
                assert_eq!(text, "let me think");
                assert_eq!(*kind, yi_agent_core::ReasoningKind::Content);
            }
            other => panic!("expected ReasoningDelta, got {other:?}"),
        }

        // 打开的 agentMessage 不受影响：CoT 不落到正文里。
        let out = t.on_event(AgentEvent::AssistantText(" world".into()));
        assert!(
            out.iter().any(|n| matches!(
                n,
                Notification::ItemDelta { delta, .. } if delta == " world"
            )),
            "the open agent message must keep receiving text, got {out:?}"
        );
    }

    /// 块级凭证事件**不得**把 CoT 写进可见的 agentMessage。
    ///
    /// `ThinkingBlock` 携带 `ContentBlock::Thinking` 的凭证，而凭证已由
    /// `accumulate_stream` 写进 session、随 `TurnLine.messages` 落盘
    /// （server.rs 直接取 `agent.session().messages()`）。翻译层因此无需再
    /// 做任何持久化——它唯一需要保证的是**不污染展示**：明文增量已由
    /// `reasoningDelta` 走旁路，若这里再打开/追加 agentMessage，CoT 就会
    /// 被当成答案正文（同一约束见
    /// `reasoning_delta_becomes_a_reasoning_notification`）。
    ///
    /// 断言的是真实保证：不产生任何开/追加 agentMessage 的通知。它**不**断言
    /// 通知为空——Task 13 已在此接入 `Item::Thinking`（不携带凭证）的展示条目，
    /// 故本事件会多出一条 thinking 通知（见
    /// `thinking_block_becomes_a_credential_free_thinking_item`）。
    #[test]
    fn thinking_block_does_not_leak_into_the_visible_agent_message() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::AssistantText("hi".into()));
        assert!(
            out.iter()
                .any(|n| matches!(n, Notification::ItemStarted { .. })),
            "precondition: an agent message is open"
        );

        let out = t.on_event(AgentEvent::ThinkingBlock {
            text: "cot summary".into(),
            token: ThinkingToken::Signature("SIG".into()),
        });
        assert!(
            !out.iter().any(|n| matches!(
                n,
                Notification::ItemStarted {
                    item: Item::AgentMessage { .. },
                    ..
                } | Notification::ItemDelta { .. }
                    | Notification::ItemCompleted {
                        item: Item::AgentMessage { .. },
                        ..
                    }
            )),
            "the thinking block must not open or append the visible agent \
             message body, got {out:?}"
        );

        // 正文仍是纯答案：把消息收尾后，完成的 agentMessage 只含答案文本。
        let out = t.on_event(AgentEvent::Done {
            reason: yi_agent_core::DoneReason::EndTurn,
        });
        let body = out.iter().find_map(|n| match n {
            Notification::ItemCompleted {
                item: Item::AgentMessage { text, .. },
                ..
            } => Some(text.clone()),
            _ => None,
        });
        assert_eq!(
            body.as_deref(),
            Some("hi"),
            "the completed message body must be the answer alone, got {out:?}"
        );
    }

    /// 块级 `ThinkingBlock` 必须产出一个**不携带凭证**的 `Item::Thinking`
    /// 展示条目（design §6.3 / §6.1）：`item/started` + `item/completed` 各一次，
    /// text 为明文、redacted 由 token 变体决定，wire 上**绝不**出现 signature /
    /// encrypted_content。
    #[test]
    fn thinking_block_becomes_a_credential_free_thinking_item() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::ThinkingBlock {
            text: "cot summary".into(),
            token: ThinkingToken::Signature("SIG-MUST-NOT-LEAK".into()),
        });

        let started = out.iter().find_map(|n| match n {
            Notification::ItemStarted {
                item: Item::Thinking { id, text, redacted },
                ..
            } => Some((id.clone(), text.clone(), *redacted)),
            _ => None,
        });
        let (id, text, redacted) = started.expect("a thinking item must be started");
        assert_eq!(text, "cot summary");
        assert!(!redacted, "a signature block is not a redacted placeholder");

        let completed = out
            .iter()
            .find_map(|n| match n {
                Notification::ItemCompleted {
                    item: Item::Thinking { id: cid, .. },
                    ..
                } => Some(cid.clone()),
                _ => None,
            })
            .expect("a thinking item must be completed");
        assert_eq!(id, completed, "started and completed must share one id");

        // 凭证保真铁律的反面：展示条目不得把 signature 带到 wire 上。
        let raw = serde_json::to_string(&out).unwrap();
        assert!(
            !raw.contains("SIG-MUST-NOT-LEAK") && !raw.contains("signature"),
            "the thinking item must never carry the block credential: {raw}"
        );
    }

    /// redacted 块（Anthropic `redacted_thinking`）展示为占位：明文为空、
    /// `redacted = true`，同样不带凭证本体。
    #[test]
    fn redacted_thinking_block_becomes_a_placeholder_item() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::ThinkingBlock {
            text: String::new(),
            token: ThinkingToken::Redacted("REDACTED-DATA".into()),
        });

        let found = out.iter().find_map(|n| match n {
            Notification::ItemStarted {
                item: Item::Thinking { text, redacted, .. },
                ..
            } => Some((text.clone(), *redacted)),
            _ => None,
        });
        assert_eq!(
            found,
            Some((String::new(), true)),
            "a redacted block renders as an empty-text placeholder, got {out:?}"
        );
        let raw = serde_json::to_string(&out).unwrap();
        assert!(
            !raw.contains("REDACTED-DATA"),
            "the redacted credential must not reach the client: {raw}"
        );
    }

    /// 运行期告知必须变成 `thread/notice`，带 level 与 text。
    #[test]
    fn notice_becomes_a_notice_notification() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::Notice {
            level: yi_agent_core::NoticeLevel::Info,
            text: "已自动改用 Chat".into(),
        });
        assert_eq!(
            out.len(),
            1,
            "expected exactly one notification, got {out:?}"
        );
        match &out[0] {
            Notification::Notice {
                thread_id,
                level,
                text,
            } => {
                assert_eq!(thread_id, "th1");
                assert_eq!(*level, yi_agent_core::NoticeLevel::Info);
                assert_eq!(text, "已自动改用 Chat");
            }
            other => panic!("expected Notice, got {other:?}"),
        }
    }

    #[test]
    fn tool_call_starts_tool_item() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({"cmd": "ls"}),
        });
        assert_eq!(out.len(), 1);
        match &out[0] {
            Notification::ItemStarted {
                item:
                    Item::ToolCall {
                        call_id,
                        name,
                        status,
                        result,
                        ..
                    },
                ..
            } => {
                assert_eq!(call_id, "c1");
                assert_eq!(name, "bash");
                assert!(matches!(status, ToolStatus::Running));
                assert!(result.is_none());
            }
            other => panic!("expected ItemStarted ToolCall, got {other:?}"),
        }
    }

    #[test]
    fn tool_call_start_and_deltas_emit_in_progress_path_and_tokens_then_reuse_item_id() {
        let mut t = translator();
        let started = t.on_event(AgentEvent::ToolCallStart {
            id: "c1".into(),
            name: "write".into(),
        });
        assert_eq!(started.len(), 1, "start emits one ItemStarted: {started:?}");
        let item_id = match &started[0] {
            Notification::ItemStarted {
                item:
                    Item::ToolCall {
                        id,
                        call_id,
                        name,
                        input,
                        status,
                        result,
                        generating_tokens,
                        ..
                    },
                ..
            } => {
                assert_eq!(call_id, "c1");
                assert_eq!(name, "write");
                assert_eq!(input, &json!({}));
                assert!(matches!(status, ToolStatus::Running));
                assert!(result.is_none());
                assert_eq!(*generating_tokens, Some(0));
                id.clone()
            }
            other => panic!("expected ItemStarted ToolCall, got {other:?}"),
        };

        // Half of the path arrives: still incomplete, nothing emitted.
        let partial = t.on_event(AgentEvent::ToolCallInputDelta {
            id: "c1".into(),
            partial_json: r#"{"path":"src/foo"#.into(),
        });
        assert!(
            partial.is_empty(),
            "incomplete path must not emit: {partial:?}"
        );

        // Closing quote arrives: summary resolves and emits immediately.
        let resolved = t.on_event(AgentEvent::ToolCallInputDelta {
            id: "c1".into(),
            partial_json: r#".rs""#.into(),
        });
        assert_eq!(resolved.len(), 1, "summary emit: {resolved:?}");
        let first_tokens = match &resolved[0] {
            Notification::ItemStarted {
                item:
                    Item::ToolCall {
                        id,
                        input,
                        status,
                        generating_tokens,
                        ..
                    },
                ..
            } => {
                assert_eq!(
                    id, &item_id,
                    "must reuse the item_id opened by ToolCallStart"
                );
                assert_eq!(input, &json!({"path": "src/foo.rs"}));
                assert!(matches!(status, ToolStatus::Running));
                let tokens = generating_tokens.expect("in-progress tokens must be Some");
                assert!(tokens > 0, "tokens must have accumulated: {tokens}");
                tokens
            }
            other => panic!("expected ItemStarted ToolCall, got {other:?}"),
        };

        // A delta worth far more than 32 tokens emits a larger count.
        let big = format!(r#","content":"{}"}}"#, "x".repeat(400));
        let grown = t.on_event(AgentEvent::ToolCallInputDelta {
            id: "c1".into(),
            partial_json: big,
        });
        assert_eq!(grown.len(), 1, "token-step emit: {grown:?}");
        match &grown[0] {
            Notification::ItemStarted {
                item:
                    Item::ToolCall {
                        id,
                        input,
                        generating_tokens,
                        ..
                    },
                ..
            } => {
                assert_eq!(
                    id, &item_id,
                    "must reuse the item_id opened by ToolCallStart"
                );
                assert_eq!(input, &json!({"path": "src/foo.rs"}));
                let tokens = generating_tokens.expect("in-progress tokens must be Some");
                assert!(
                    tokens > first_tokens,
                    "large delta must grow tokens: {first_tokens} -> {tokens}"
                );
            }
            other => panic!("expected ItemStarted ToolCall, got {other:?}"),
        }

        // Full tool call arrives: same item, complete input, generating_tokens cleared.
        let full_input = json!({"path": "src/foo.rs", "content": "fn main() {}"});
        let call = t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "write".into(),
            input: full_input.clone(),
        });
        assert_eq!(call.len(), 1, "final ToolCall emit: {call:?}");
        match &call[0] {
            Notification::ItemStarted {
                item:
                    Item::ToolCall {
                        id,
                        input,
                        status,
                        generating_tokens,
                        ..
                    },
                ..
            } => {
                assert_eq!(
                    id, &item_id,
                    "must reuse the item_id opened by ToolCallStart"
                );
                assert_eq!(input, &full_input);
                assert!(matches!(status, ToolStatus::Running));
                assert_eq!(*generating_tokens, None);
            }
            other => panic!("expected ItemStarted ToolCall, got {other:?}"),
        }

        // Tool result completes the same item; completed JSON omits generating_tokens.
        let done = t.on_event(AgentEvent::ToolResult {
            id: "c1".into(),
            result: ToolResult::text("ok"),
        });
        assert_eq!(done.len(), 1, "tool result emit: {done:?}");
        match &done[0] {
            Notification::ItemCompleted { item, .. } => match item {
                Item::ToolCall {
                    id,
                    status,
                    generating_tokens,
                    ..
                } => {
                    assert_eq!(
                        id, &item_id,
                        "must reuse the item_id opened by ToolCallStart"
                    );
                    assert!(matches!(status, ToolStatus::Completed));
                    assert_eq!(*generating_tokens, None);
                }
                other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
            },
            other => panic!("expected ItemCompleted, got {other:?}"),
        }
        let serialized = serde_json::to_string(&done[0]).unwrap();
        assert!(
            !serialized.contains("\"generating_tokens\""),
            "completed item JSON must not carry generating_tokens: {serialized}"
        );
    }

    #[test]
    fn provider_retry_closes_streaming_only_tool_items_as_failed() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCallStart {
            id: "c1".into(),
            name: "write".into(),
        });
        let out = t.on_event(AgentEvent::ProviderRetry {
            attempt: 1,
            max: 3,
            idle_secs: 60,
            cause: yi_agent_core::RetryCause::RequestTimeout,
        });
        let closed = out.iter().position(|n| {
            matches!(
                n,
                Notification::ItemCompleted {
                    item: Item::ToolCall {
                        call_id,
                        status: ToolStatus::Failed,
                        result: None,
                        generating_tokens: None,
                        ..
                    },
                    ..
                } if call_id == "c1"
            )
        });
        let retried = out
            .iter()
            .position(|n| matches!(n, Notification::TurnRetry { .. }));
        let (Some(closed), Some(retried)) = (closed, retried) else {
            panic!("expected Failed ItemCompleted and TurnRetry, got {out:?}");
        };
        assert!(
            closed < retried,
            "the streaming-only tool must close before TurnRetry: {out:?}"
        );
        assert!(
            !t.tool_items.contains_key("c1"),
            "retry must drop the streaming tool item"
        );
        // A late delta for the closed call is a no-op.
        let late = t.on_event(AgentEvent::ToolCallInputDelta {
            id: "c1".into(),
            partial_json: r#"{"path":"a.rs"}"#.into(),
        });
        assert!(late.is_empty(), "late delta must not emit: {late:?}");
    }

    #[test]
    fn cancelled_turn_mid_tool_stream_closes_open_tool_as_failed() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCallStart {
            id: "c1".into(),
            name: "write".into(),
        });
        let out = t.on_event(AgentEvent::Cancelled);
        assert!(
            out.iter().any(|n| matches!(
                n,
                Notification::ItemCompleted {
                    item: Item::ToolCall {
                        call_id,
                        status: ToolStatus::Failed,
                        generating_tokens: None,
                        ..
                    },
                    ..
                } if call_id == "c1"
            )),
            "expected ItemCompleted Failed for streaming tool c1, got {out:?}"
        );
    }

    #[test]
    fn tool_result_status_and_payload() {
        struct Case {
            name: &'static str,
            result: ToolResult,
            expect_completed: bool,
            expect_result: Option<&'static str>,
        }
        let cases = [
            Case {
                name: "text result completes the item with the payload",
                result: ToolResult::text("ok"),
                expect_completed: true,
                expect_result: Some("ok"),
            },
            Case {
                name: "error result maps to failed",
                result: ToolResult::error("nope"),
                expect_completed: false,
                expect_result: None,
            },
        ];
        for case in cases {
            let mut t = translator();
            t.on_event(AgentEvent::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({}),
            });
            let out = t.on_event(AgentEvent::ToolResult {
                id: "c1".into(),
                result: case.result,
            });
            match &out[0] {
                Notification::ItemCompleted {
                    item: Item::ToolCall { status, result, .. },
                    ..
                } => {
                    if case.expect_completed {
                        assert_eq!(out.len(), 1, "{}: unexpected extra emissions", case.name);
                        assert!(matches!(status, ToolStatus::Completed), "{}", case.name);
                        assert_eq!(result.as_deref(), case.expect_result, "{}", case.name);
                    } else {
                        assert!(matches!(status, ToolStatus::Failed), "{}", case.name);
                    }
                }
                other => panic!(
                    "{}: expected ItemCompleted ToolCall, got {other:?}",
                    case.name
                ),
            }
        }
    }

    #[test]
    fn tool_result_image_becomes_an_item_ref_without_base64() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::ToolCall {
            id: "call-1".into(),
            name: "view_image".into(),
            input: json!({"path": "logo.png"}),
        });
        assert!(!out.is_empty());
        let out = t.on_event(AgentEvent::ToolResult {
            id: "call-1".into(),
            result: ToolResult::with_content(vec![
                ContentBlock::Text("viewed logo.png (8x8, image/png)".into()),
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                    detail: ImageDetail::High,
                    path: Some(".yi-agent/attachments/t1/a1-logo.png".into()),
                },
            ]),
        });
        let item = match out.into_iter().next() {
            Some(Notification::ItemCompleted {
                item: item @ Item::ToolCall { .. },
                ..
            }) => item,
            other => panic!("expected one ItemCompleted ToolCall, got {other:?}"),
        };
        let images = match &item {
            Item::ToolCall { images, .. } => images,
            _ => unreachable!(),
        };
        assert_eq!(images.len(), 1, "expected exactly one ref, got {images:?}");
        let v = serde_json::to_value(&item).unwrap();
        assert_eq!(
            v["images"][0]["path"], ".yi-agent/attachments/t1/a1-logo.png",
            "tool-result image must surface as a path ref, got {v}"
        );
        assert_eq!(v["images"][0]["media_type"], "image/png");
        assert_eq!(v["images"][0]["size"], 0);
        assert!(
            !v.to_string().contains("AAAA"),
            "no base64 in the item, got {v}"
        );
        // render_content text behaviour is unchanged: the placeholder stays.
        assert!(
            v["result"]
                .as_str()
                .is_some_and(|s| s == "viewed logo.png (8x8, image/png)[image]"),
            "render_content output must be unchanged, got {}",
            v["result"]
        );
    }

    /// A tool-result image that is not on disk (no `path`) has nothing to
    /// reference: `image/read` could not locate it, so it must not become a ref.
    #[test]
    fn tool_result_image_without_a_path_produces_no_ref() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "call-1".into(),
            name: "view_image".into(),
            input: json!({"path": "logo.png"}),
        });
        let out = t.on_event(AgentEvent::ToolResult {
            id: "call-1".into(),
            result: ToolResult::with_content(vec![
                ContentBlock::Text("viewed".into()),
                ContentBlock::Image {
                    source: ImageSource::Base64 {
                        media_type: "image/png".into(),
                        data: "AAAA".into(),
                    },
                    detail: ImageDetail::High,
                    path: None,
                },
            ]),
        });
        match &out[0] {
            Notification::ItemCompleted {
                item: Item::ToolCall { images, .. },
                ..
            } => assert!(
                images.is_empty(),
                "a pathless image is not referencable, got {images:?}"
            ),
            other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
        }
        let v = serde_json::to_value(&out[0]).unwrap();
        assert!(
            !v.to_string().contains("AAAA"),
            "no base64 in the item, got {v}"
        );
    }

    #[test]
    fn tool_result_without_images_omits_the_field() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        let out = t.on_event(AgentEvent::ToolResult {
            id: "c1".into(),
            result: ToolResult::text("ok"),
        });
        let v = serde_json::to_value(&out[0]).unwrap();
        assert!(
            v["item"].get("images").is_none(),
            "empty images must be skipped on the wire, got {v}"
        );
    }

    #[test]
    fn tool_output_delta_emits_item_delta() {
        let mut t = translator();
        let started = t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        let tool_item_id = match &started[0] {
            Notification::ItemStarted {
                item: Item::ToolCall { id, .. },
                ..
            } => id.clone(),
            other => panic!("expected ItemStarted ToolCall, got {other:?}"),
        };

        let out = t.on_event(AgentEvent::ToolOutputDelta {
            id: "c1".into(),
            stream: yi_agent_core::tool::OutputStream::Stdout,
            text: "chunk".into(),
        });
        assert_eq!(out.len(), 1);
        match &out[0] {
            Notification::ItemDelta { item_id, delta, .. } => {
                assert_eq!(item_id, &tool_item_id);
                assert_eq!(delta, "chunk");
            }
            other => panic!("expected ItemDelta, got {other:?}"),
        }
    }

    #[test]
    fn tool_output_delta_for_unknown_id_is_noop() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::ToolOutputDelta {
            id: "missing".into(),
            stream: yi_agent_core::tool::OutputStream::Stdout,
            text: "chunk".into(),
        });
        assert!(out.is_empty());
    }

    #[test]
    fn tool_result_then_exit_does_not_double_complete() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        let first = t.on_event(AgentEvent::ToolResult {
            id: "c1".into(),
            result: ToolResult::text("ok"),
        });
        assert_eq!(first.len(), 1);
        let second = t.on_event(AgentEvent::ToolExit {
            id: "c1".into(),
            code: Some(0),
        });
        assert!(second.is_empty(), "already-completed tool must be a no-op");
    }

    /// 工具结束事件与 ToolResult 合并的状态映射：
    /// `ToolExit(0) → ToolResult` 为 Completed 且保留完整结果文本；
    /// `ToolExit(非 0) → ToolResult(is_error=false)` 为 Failed 且保留完整结果文本；
    /// `ToolTimeout → ToolResult` 为 Failed 且保留超时结果文本。
    #[test]
    fn tool_end_events_merge_status_with_following_tool_result() {
        let cases = [
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(0),
                },
                ToolResult::text("cwd: /tmp\nexit: 0\nstdout:\nok\nstderr:\n"),
                ToolStatus::Completed,
                "cwd: /tmp\nexit: 0\nstdout:\nok\nstderr:\n",
            ),
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(2),
                },
                ToolResult::text("cwd: /tmp\nexit: 2\nstdout:\n\nstderr:\nerr"),
                ToolStatus::Failed,
                "cwd: /tmp\nexit: 2\nstdout:\n\nstderr:\nerr",
            ),
            (
                AgentEvent::ToolTimeout { id: "c1".into() },
                ToolResult::error("cwd: /tmp\ncommand timeout after 120s"),
                ToolStatus::Failed,
                // `ToolResult::error` 预置 `error: ` 前缀，渲染结果与既有行为一致。
                "error: cwd: /tmp\ncommand timeout after 120s",
            ),
        ];
        for (end_event, tool_result, expected_status, expected_text) in cases {
            let mut t = translator();
            t.on_event(AgentEvent::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({}),
            });
            let after_end = t.on_event(end_event);
            assert!(
                after_end.is_empty(),
                "ToolExit/ToolTimeout must wait for ToolResult before emitting ItemCompleted"
            );
            let out = t.on_event(AgentEvent::ToolResult {
                id: "c1".into(),
                result: tool_result,
            });
            assert_eq!(out.len(), 1);
            match &out[0] {
                Notification::ItemCompleted {
                    item: Item::ToolCall { status, result, .. },
                    ..
                } => {
                    assert_eq!(status, &expected_status);
                    assert_eq!(result.as_deref(), Some(expected_text));
                }
                other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
            }
        }
    }

    /// `ToolTimeout` 后再收到 `ToolExit(0)` 时，Failed 状态不得被降级为 Completed。
    #[test]
    fn tool_timeout_then_zero_exit_stays_failed_when_result_arrives() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        assert!(
            t.on_event(AgentEvent::ToolTimeout { id: "c1".into() })
                .is_empty()
        );
        assert!(
            t.on_event(AgentEvent::ToolExit {
                id: "c1".into(),
                code: Some(0),
            })
            .is_empty()
        );
        let out = t.on_event(AgentEvent::ToolResult {
            id: "c1".into(),
            result: ToolResult::text("late output"),
        });
        assert_eq!(out.len(), 1);
        match &out[0] {
            Notification::ItemCompleted {
                item: Item::ToolCall { status, result, .. },
                ..
            } => {
                assert_eq!(status, &ToolStatus::Failed);
                assert_eq!(result.as_deref(), Some("late output"));
            }
            other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
        }
    }

    /// 若收到 `ToolExit` / `ToolTimeout` 后从未等到 `ToolResult` 就结束 turn，
    /// `finalize_open_tools` 仍会关闭条目并优先保留已记录的终结状态。
    #[test]
    fn tool_end_without_result_finalizes_on_turn_done_with_recorded_status() {
        let cases = [
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(0),
                },
                ToolStatus::Completed,
            ),
            (
                AgentEvent::ToolExit {
                    id: "c1".into(),
                    code: Some(1),
                },
                ToolStatus::Failed,
            ),
            (
                AgentEvent::ToolTimeout { id: "c1".into() },
                ToolStatus::Failed,
            ),
        ];
        for (end_event, expected_status) in cases {
            let mut t = translator();
            t.on_event(AgentEvent::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                input: json!({}),
            });
            assert!(t.on_event(end_event).is_empty());
            let out = t.on_event(AgentEvent::Done {
                reason: DoneReason::EndTurn,
            });
            assert_eq!(out.len(), 2, "expected ItemCompleted + TurnCompleted");
            match &out[0] {
                Notification::ItemCompleted {
                    item: Item::ToolCall { status, result, .. },
                    ..
                } => {
                    assert_eq!(status, &expected_status);
                    assert!(result.is_none());
                }
                other => panic!("expected ItemCompleted ToolCall, got {other:?}"),
            }
        }
    }

    /// 正常结束与达到轮次上限都映射为 Completed（无 error）。
    #[test]
    fn done_end_turn_and_max_turns_both_complete() {
        for reason in [DoneReason::EndTurn, DoneReason::MaxTurns] {
            let mut t = translator();
            let out = t.on_event(AgentEvent::Done { reason });
            assert_eq!(out.len(), 1);
            match &out[0] {
                Notification::TurnCompleted { status, error, .. } => {
                    assert!(matches!(status, TurnStatus::Completed));
                    assert!(error.is_none());
                }
                other => panic!("expected TurnCompleted, got {other:?}"),
            }
        }
    }

    #[test]
    fn done_interrupted_maps_to_interrupted_with_reason() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::Done {
            reason: DoneReason::Interrupted {
                reason: "user stop".into(),
            },
        });
        match &out[0] {
            Notification::TurnCompleted { status, error, .. } => {
                assert!(matches!(status, TurnStatus::Interrupted));
                assert_eq!(error.as_deref(), Some("user stop"));
            }
            other => panic!("expected TurnCompleted, got {other:?}"),
        }
    }

    #[test]
    fn cancelled_completes_interrupted() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::Cancelled);
        match &out[0] {
            Notification::TurnCompleted { status, error, .. } => {
                assert!(matches!(status, TurnStatus::Interrupted));
                assert!(error.is_none());
            }
            other => panic!("expected TurnCompleted, got {other:?}"),
        }
    }

    #[test]
    fn error_completes_failed() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::Error(AgentError::ProviderTurnAdmission(
            "boom".into(),
        )));
        match &out[0] {
            Notification::TurnCompleted { status, error, .. } => {
                assert!(matches!(status, TurnStatus::Failed));
                assert!(
                    error.as_deref().is_some_and(|e| e.contains("boom")),
                    "error should carry the agent error text, got {error:?}"
                );
            }
            other => panic!("expected TurnCompleted, got {other:?}"),
        }
    }

    #[test]
    fn terminal_events_finalize_open_agent_message_first() {
        #[derive(Clone, Copy)]
        enum Expected {
            /// Only shape is pinned, matching the original done-case assertion.
            AnyTurnCompleted,
            Interrupted,
            FailedWithBoom,
        }
        struct Case {
            name: &'static str,
            text: &'static str,
            event: AgentEvent,
            expected: Expected,
        }
        let cases = [
            Case {
                name: "done finalizes open agent message first",
                text: "hello",
                event: AgentEvent::Done {
                    reason: DoneReason::EndTurn,
                },
                expected: Expected::AnyTurnCompleted,
            },
            Case {
                name: "cancelled finalizes open agent message",
                text: "hi",
                event: AgentEvent::Cancelled,
                expected: Expected::Interrupted,
            },
            Case {
                name: "error finalizes open agent message",
                text: "hi",
                event: AgentEvent::Error(AgentError::ProviderTurnAdmission("boom".into())),
                expected: Expected::FailedWithBoom,
            },
        ];
        for case in cases {
            let mut t = translator();
            t.on_event(AgentEvent::AssistantText(case.text.into()));
            let out = t.on_event(case.event);
            assert_eq!(
                out.len(),
                2,
                "{}: expected ItemCompleted then TurnCompleted",
                case.name
            );
            match &out[0] {
                Notification::ItemCompleted {
                    item: Item::AgentMessage { text, .. },
                    ..
                } => assert_eq!(text, case.text, "{}", case.name),
                other => panic!(
                    "{}: expected ItemCompleted AgentMessage, got {other:?}",
                    case.name
                ),
            }
            match (&out[1], case.expected) {
                (Notification::TurnCompleted { .. }, Expected::AnyTurnCompleted) => {}
                (Notification::TurnCompleted { status, .. }, Expected::Interrupted) => {
                    assert!(
                        matches!(status, TurnStatus::Interrupted),
                        "{}: expected Interrupted status",
                        case.name
                    );
                }
                (Notification::TurnCompleted { status, error, .. }, Expected::FailedWithBoom) => {
                    assert!(
                        matches!(status, TurnStatus::Failed),
                        "{}: expected Failed status",
                        case.name
                    );
                    assert!(
                        error.as_deref().is_some_and(|e| e.contains("boom")),
                        "{}: error should carry the agent error text, got {error:?}",
                        case.name
                    );
                }
                (other, _) => panic!("{}: expected TurnCompleted, got {other:?}", case.name),
            }
        }
    }

    /// `Usage` 事件 → `TokenUsage` 通知：model/input/output 透传，cache 字段有值透传、
    /// 缺省按 0。
    #[test]
    fn usage_maps_to_token_usage_with_cache_defaults() {
        struct Case {
            name: &'static str,
            usage: TokenUsage,
            input_tokens: u32,
            output_tokens: u32,
            cache_creation: u32,
            cache_read: u32,
        }
        let cases = [
            Case {
                name: "emits token usage",
                usage: TokenUsage {
                    input_tokens: 3,
                    output_tokens: 5,
                    ..Default::default()
                },
                input_tokens: 3,
                output_tokens: 5,
                cache_creation: 0,
                cache_read: 0,
            },
            Case {
                name: "carries cache tokens",
                usage: TokenUsage {
                    input_tokens_exclude_cache: false,
                    input_tokens: 3,
                    output_tokens: 5,
                    cache_creation_input_tokens: Some(100),
                    cache_read_input_tokens: Some(200),
                    reasoning_tokens: None,
                },
                input_tokens: 3,
                output_tokens: 5,
                cache_creation: 100,
                cache_read: 200,
            },
            Case {
                name: "defaults missing cache tokens to zero",
                usage: TokenUsage {
                    input_tokens: 1,
                    output_tokens: 1,
                    ..Default::default()
                },
                input_tokens: 1,
                output_tokens: 1,
                cache_creation: 0,
                cache_read: 0,
            },
        ];
        for case in cases {
            let mut t = translator();
            let out = t.on_event(AgentEvent::Usage {
                model: "m".into(),
                usage: case.usage,
            });
            assert_eq!(
                out.len(),
                1,
                "{}: usage must emit one notification",
                case.name
            );
            match &out[0] {
                Notification::TokenUsage {
                    model,
                    input_tokens,
                    output_tokens,
                    cache_creation_input_tokens,
                    cache_read_input_tokens,
                    ..
                } => {
                    assert_eq!(model, "m", "{}", case.name);
                    assert_eq!(*input_tokens, case.input_tokens, "{}", case.name);
                    assert_eq!(*output_tokens, case.output_tokens, "{}", case.name);
                    assert_eq!(
                        *cache_creation_input_tokens, case.cache_creation,
                        "{}",
                        case.name
                    );
                    assert_eq!(*cache_read_input_tokens, case.cache_read, "{}", case.name);
                }
                other => panic!("{}: expected TokenUsage, got {other:?}", case.name),
            }
        }
    }

    #[test]
    fn totals_grow_on_message_start_before_output_arrives() {
        let mut t = Translator::new("th".into(), UsageTotals::default());
        t.set_turn("a".into(), None, None);
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens_exclude_cache: false,
                input_tokens: 100,
                output_tokens: 0,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: Some(40),
                reasoning_tokens: None,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                input_tokens,
                total_input_tokens,
                total_cache_read_input_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 100);
                assert_eq!(*total_input_tokens, 100);
                assert_eq!(*total_cache_read_input_tokens, 40);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn totals_accumulate_across_calls_within_a_turn() {
        let mut t = Translator::new("th".into(), UsageTotals::default());
        t.set_turn("a".into(), None, None);
        // 调用 1：input 100，随后补 output 10。
        t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 0,
                ..Default::default()
            },
        });
        t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 10,
                ..Default::default()
            },
        });
        // 调用 2：input 200。
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 200,
                output_tokens: 0,
                ..Default::default()
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                total_input_tokens,
                total_output_tokens,
                ..
            } => {
                assert_eq!(*total_input_tokens, 300);
                assert_eq!(*total_output_tokens, 10);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn totals_keep_previous_turns_after_set_turn() {
        let mut t = Translator::new("th".into(), UsageTotals::default());
        t.set_turn("a".into(), None, None);
        t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 5,
                ..Default::default()
            },
        });
        t.set_turn("b".into(), None, None);
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 7,
                output_tokens: 0,
                ..Default::default()
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                total_input_tokens,
                total_output_tokens,
                ..
            } => {
                assert_eq!(*total_input_tokens, 107);
                assert_eq!(*total_output_tokens, 5);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn subagent_totals_are_reported_separately_from_session_totals() {
        let mut translator = Translator::new("t1".into(), UsageTotals::default());
        let notification = translator.set_subagent_totals(SubagentTotals {
            input: 500,
            output: 60,
            cache_read: 4000,
        });
        match notification {
            Notification::TokenUsage {
                total_input_tokens,
                subagent_input_tokens,
                subagent_output_tokens,
                subagent_cache_read_tokens,
                ..
            } => {
                // 主会话累计不受影响：两组数必须分开。
                assert_eq!(total_input_tokens, 0);
                assert_eq!(subagent_input_tokens, 500);
                assert_eq!(subagent_output_tokens, 60);
                assert_eq!(subagent_cache_read_tokens, 4000);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    /// 会话恢复后、本回合尚未产生新调用时，driver 仍会推送 subagent 用量。
    /// 那条 `TokenUsage` 必须沿用已落盘最后一轮的单轮快照（model / promptTotal），
    /// 否则客户端的 model 与 promptTotal 会被冲成空 / 0；但这份快照是**展示用**的，
    /// 绝不能并入 `total_*`，否则每次推送都会把累计值重复累加。
    #[test]
    fn set_subagent_totals_preserves_persisted_usage_without_double_counting() {
        let baseline = UsageTotals {
            input_tokens: 1000,
            output_tokens: 200,
            cache_creation_input_tokens: 50,
            cache_read_input_tokens: 300,
        };
        let persisted = crate::thread_store::TurnUsage {
            model: "claude-sonnet-4".to_string(),
            input_tokens: 400,
            output_tokens: 80,
            cache_creation_input_tokens: 10,
            cache_read_input_tokens: 100,
            prompt_total_tokens: Some(510),
        };
        let mut t =
            Translator::new("t1".to_string(), baseline).with_persisted_usage(Some(persisted));

        let n = t.set_subagent_totals(crate::protocol::SubagentTotals {
            input: 600,
            output: 90,
            cache_read: 40,
        });
        match n {
            Notification::TokenUsage {
                model,
                input_tokens,
                output_tokens,
                prompt_total_tokens,
                total_input_tokens,
                total_output_tokens,
                subagent_input_tokens,
                subagent_output_tokens,
                subagent_cache_read_tokens,
                ..
            } => {
                assert_eq!(model, "claude-sonnet-4");
                assert_eq!(input_tokens, 400);
                assert_eq!(output_tokens, 80);
                assert_eq!(prompt_total_tokens, 510);
                assert_eq!(
                    total_input_tokens, 1000,
                    "must not double-count persisted usage"
                );
                assert_eq!(total_output_tokens, 200);
                assert_eq!(subagent_input_tokens, 600);
                assert_eq!(subagent_output_tokens, 90);
                assert_eq!(subagent_cache_read_tokens, 40);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }

        // Starting a new turn and receiving a live usage event must not settle persisted_usage.
        t.set_turn("turn-2".to_string(), None, None);
        let events = t.on_event(AgentEvent::Usage {
            model: "claude-sonnet-4".to_string(),
            usage: TokenUsage {
                input_tokens: 50,
                output_tokens: 10,
                ..Default::default()
            },
        });
        let last = events.last().expect("must emit TokenUsage");
        match last {
            Notification::TokenUsage {
                total_input_tokens,
                total_output_tokens,
                ..
            } => {
                assert_eq!(*total_input_tokens, 1050);
                assert_eq!(*total_output_tokens, 210);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }

        // `/clear` must drop persisted_usage as well.
        let mut t2 = Translator::new("t1".to_string(), baseline).with_persisted_usage(Some(
            crate::thread_store::TurnUsage {
                model: "claude-sonnet-4".to_string(),
                input_tokens: 400,
                output_tokens: 80,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                prompt_total_tokens: Some(400),
            },
        ));
        let cleared = t2.reset_totals();
        match &cleared[0] {
            Notification::TokenUsage {
                model,
                input_tokens,
                total_input_tokens,
                ..
            } => {
                assert_eq!(model, "");
                assert_eq!(input_tokens, &0);
                assert_eq!(total_input_tokens, &0);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn reset_totals_clears_subagent_totals() {
        let mut translator = Translator::new("t1".into(), UsageTotals::default());
        translator.set_subagent_totals(SubagentTotals {
            input: 9,
            output: 1,
            cache_read: 0,
        });
        let notifications = translator.reset_totals();
        let last = notifications
            .last()
            .expect("reset must emit a notification");
        match last {
            Notification::TokenUsage {
                subagent_input_tokens,
                ..
            } => {
                assert_eq!(*subagent_input_tokens, 0);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn reset_totals_zeroes_everything_and_emits_a_zero_notice() {
        let mut t = Translator::new("th".into(), UsageTotals::default());
        t.set_turn("a".into(), None, None);
        t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 5,
                ..Default::default()
            },
        });
        let out = t.reset_totals();
        assert!(out.iter().any(|n| matches!(
            n,
            Notification::TokenUsage {
                total_input_tokens: 0,
                total_output_tokens: 0,
                ..
            }
        )));
        assert!(t.totals().is_empty());
    }

    #[test]
    fn anthropic_split_events_still_derive_a_full_prompt_total() {
        let mut t = translator();
        // message_start：input 不含缓存，标记为 true。
        let _ = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 0,
                cache_creation_input_tokens: Some(7),
                cache_read_input_tokens: Some(900),
                reasoning_tokens: None,
                input_tokens_exclude_cache: true,
            },
        });
        // message_delta：只带 output，标记为 false。
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 42,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                reasoning_tokens: None,
                input_tokens_exclude_cache: false,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                input_tokens,
                prompt_total_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 100, "计费口径不变");
                assert_eq!(
                    *prompt_total_tokens, 1007,
                    "上下文口径必须是三项之和，且不被后到事件冲回 false"
                );
                assert_eq!(*output_tokens, 42);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn openai_prompt_total_equals_input_tokens() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 1234,
                output_tokens: 5,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: Some(600),
                reasoning_tokens: None,
                input_tokens_exclude_cache: false,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                prompt_total_tokens,
                input_tokens,
                ..
            } => {
                assert_eq!(*prompt_total_tokens, 1234);
                assert_eq!(*input_tokens, 1234);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn usage_merges_split_anthropic_events() {
        let mut t = translator();
        // message_start:input + cache
        let _ = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens_exclude_cache: true,
                input_tokens: 100,
                output_tokens: 0,
                cache_creation_input_tokens: Some(7),
                cache_read_input_tokens: Some(9),
                reasoning_tokens: None,
            },
        });
        // message_delta:output only
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens_exclude_cache: true,
                input_tokens: 0,
                output_tokens: 42,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                reasoning_tokens: None,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                input_tokens,
                output_tokens,
                cache_creation_input_tokens,
                cache_read_input_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 100, "input from message_start must survive");
                assert_eq!(
                    *output_tokens, 42,
                    "output from message_delta must be merged"
                );
                assert_eq!(*cache_creation_input_tokens, 7);
                assert_eq!(*cache_read_input_tokens, 9);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn usage_snapshot_resets_each_turn() {
        let mut t = translator();
        let _ = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 100,
                output_tokens: 42,
                ..Default::default()
            },
        });
        t.set_turn("turn-2".into(), None, None);
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 5,
                output_tokens: 0,
                ..Default::default()
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                input_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 5);
                assert_eq!(*output_tokens, 0, "previous turn's output must not leak");
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn usage_new_call_replaces_previous_snapshot() {
        let mut t = translator();
        // 第一次调用:input + cache,再补 output。
        let _ = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens_exclude_cache: false,
                input_tokens: 100,
                output_tokens: 0,
                cache_creation_input_tokens: Some(7),
                cache_read_input_tokens: Some(9),
                reasoning_tokens: None,
            },
        });
        let _ = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 20,
                ..Default::default()
            },
        });
        // 第二次调用:新的 input,且 cache 缺省 → 不得残留上一次调用的 output/cache。
        let out = t.on_event(AgentEvent::Usage {
            model: "m".into(),
            usage: TokenUsage {
                input_tokens_exclude_cache: false,
                input_tokens: 150,
                output_tokens: 0,
                cache_creation_input_tokens: None,
                cache_read_input_tokens: None,
                reasoning_tokens: None,
            },
        });
        match &out[0] {
            Notification::TokenUsage {
                input_tokens,
                output_tokens,
                cache_creation_input_tokens,
                cache_read_input_tokens,
                ..
            } => {
                assert_eq!(*input_tokens, 150);
                assert_eq!(*output_tokens, 0, "previous call's output must not leak");
                assert_eq!(
                    *cache_creation_input_tokens, 0,
                    "previous call's cache must not leak"
                );
                assert_eq!(*cache_read_input_tokens, 0);
            }
            other => panic!("expected TokenUsage, got {other:?}"),
        }
    }

    #[test]
    fn noop_events_emit_nothing() {
        struct Case {
            name: &'static str,
            event: AgentEvent,
        }
        let cases = [
            Case {
                name: "PermissionRequest is a no-op in translator",
                event: AgentEvent::PermissionRequest {
                    request_id: 1,
                    tool_name: "bash".into(),
                    tool_input: json!({}),
                    prefix_suggestion: None,
                    kind: PermissionKind::Normal,
                },
            },
            Case {
                name: "PermissionResolved is a no-op in translator",
                event: AgentEvent::PermissionResolved {
                    request_id: 1,
                    decision: yi_agent_core::permission::Decision::AllowOnce,
                },
            },
            Case {
                name: "Start",
                event: AgentEvent::Start,
            },
            Case {
                name: "ToolRetry",
                event: AgentEvent::ToolRetry { id: "c1".into() },
            },
            Case {
                name: "EstimatedPrefill",
                event: AgentEvent::EstimatedPrefill(10),
            },
            Case {
                name: "AutoCompacting",
                event: AgentEvent::AutoCompacting {
                    old_msg_count: 9,
                    new_msg_count: 3,
                },
            },
            Case {
                name: "ManualCompacted",
                event: AgentEvent::ManualCompacted {
                    old_msg_count: 9,
                    new_msg_count: 3,
                },
            },
            Case {
                name: "ManualCompactFailed",
                event: AgentEvent::ManualCompactFailed {
                    message: "nope".into(),
                },
            },
        ];
        for case in cases {
            let mut t = translator();
            let out = t.on_event(case.event);
            assert!(out.is_empty(), "{} must be a no-op, got {out:?}", case.name);
        }
    }

    #[test]
    fn interjection_accepted_becomes_a_user_interjection_item() {
        let mut t = translator();
        t.set_turn("turn-1".into(), None, None);
        let out = t.on_event(AgentEvent::InterjectionAccepted {
            seq: 1,
            text: "also check the logs".into(),
            tag: Some("interject-turn-1-abc".into()),
        });
        assert_eq!(out.len(), 2, "expected ItemStarted then ItemCompleted");
        for n in &out {
            match n {
                Notification::ItemStarted {
                    item: Item::UserInterjection { id, text, .. },
                    ..
                }
                | Notification::ItemCompleted {
                    item: Item::UserInterjection { id, text, .. },
                    ..
                } => {
                    // The id must be the caller's tag, not a freshly allocated
                    // item id: that is what lets the client reconcile.
                    assert_eq!(id, "interject-turn-1-abc");
                    assert_eq!(text, "also check the logs");
                }
                other => panic!("expected UserInterjection item, got {other:?}"),
            }
        }
    }

    #[test]
    fn interjection_accepted_uses_registered_display_text_and_links() {
        let mut t = translator();
        t.set_turn("turn-2".into(), None, None);
        let link = crate::protocol::InlineLink {
            start: 2,
            end: 8,
            url: "https://example.com/api".into(),
        };
        t.set_interjection_meta(
            "interject-turn-2-1",
            "看 @接口文档".into(),
            vec![link.clone()],
        );
        let out = t.on_event(AgentEvent::InterjectionAccepted {
            seq: 1,
            text: "看 [@接口文档](https://example.com/api)".into(),
            tag: Some("interject-turn-2-1".into()),
        });
        assert_eq!(out.len(), 2, "expected ItemStarted then ItemCompleted");
        for n in &out {
            match n {
                Notification::ItemStarted {
                    item:
                        Item::UserInterjection {
                            id, text, links, ..
                        },
                    ..
                }
                | Notification::ItemCompleted {
                    item:
                        Item::UserInterjection {
                            id, text, links, ..
                        },
                    ..
                } => {
                    assert_eq!(id, "interject-turn-2-1");
                    assert_eq!(text, "看 @接口文档", "must echo the user's own words");
                    assert_eq!(links, &vec![link.clone()], "links must be preserved");
                }
                other => panic!("expected UserInterjection item, got {other:?}"),
            }
        }
        // 元数据只能被消费一次：同 tag 再来一次时回落到事件文本与空 links。
        let out = t.on_event(AgentEvent::InterjectionAccepted {
            seq: 2,
            text: "看 [@接口文档](https://example.com/api)".into(),
            tag: Some("interject-turn-2-1".into()),
        });
        match &out[0] {
            Notification::ItemStarted {
                item: Item::UserInterjection { text, links, .. },
                ..
            } => {
                assert_eq!(text, "看 [@接口文档](https://example.com/api)");
                assert!(links.is_empty());
            }
            other => panic!("expected UserInterjection, got {other:?}"),
        }
    }

    #[test]
    fn clearing_interjection_meta_falls_back_to_event_text() {
        let mut t = translator();
        t.set_turn("turn-3".into(), None, None);
        let link = crate::protocol::InlineLink {
            start: 2,
            end: 8,
            url: "https://example.com/api".into(),
        };
        t.set_interjection_meta("tag-1", "原话".into(), vec![link.clone()]);
        let removed = t.clear_interjection_meta("tag-1");
        assert_eq!(
            removed,
            Some(("原话".to_string(), vec![link])),
            "the removed meta must be handed back so returned drafts can restore the original text"
        );
        assert_eq!(t.clear_interjection_meta("tag-1"), None);
        let out = t.on_event(AgentEvent::InterjectionAccepted {
            seq: 1,
            text: "fallback".into(),
            tag: Some("tag-1".into()),
        });
        match &out[0] {
            Notification::ItemStarted {
                item: Item::UserInterjection { text, links, .. },
                ..
            } => {
                assert_eq!(text, "fallback");
                assert!(links.is_empty());
            }
            other => panic!("expected UserInterjection, got {other:?}"),
        }
    }

    #[test]
    fn interjection_without_a_tag_falls_back_to_an_item_id() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::InterjectionAccepted {
            seq: 1,
            text: "hi".into(),
            tag: None,
        });
        match &out[0] {
            Notification::ItemStarted {
                item: Item::UserInterjection { id, .. },
                ..
            } => assert!(!id.is_empty(), "expected an allocated item id"),
            other => panic!("expected UserInterjection, got {other:?}"),
        }
    }

    #[test]
    fn interjections_returned_is_reported_to_the_client() {
        let mut t = translator();
        t.set_turn("turn-7".into(), None, None);
        let out = t.on_event(AgentEvent::InterjectionsReturned {
            items: vec![
                yi_agent_core::Interjection {
                    seq: 3,
                    text: "alpha".into(),
                    tag: Some("interject-a".into()),
                },
                yi_agent_core::Interjection {
                    seq: 4,
                    text: "beta".into(),
                    tag: Some("interject-b".into()),
                },
            ],
        });
        assert_eq!(out.len(), 1, "expected exactly one notification");
        match &out[0] {
            Notification::InterjectionsReturned {
                thread_id,
                turn_id,
                items,
            } => {
                assert_eq!(thread_id, "th1");
                assert_eq!(turn_id, "turn-7");
                assert_eq!(
                    items,
                    &vec!["interject-a".to_string(), "interject-b".to_string()]
                );
            }
            other => panic!("expected InterjectionsReturned, got {other:?}"),
        }
    }

    #[test]
    fn set_turn_stamps_turn_id() {
        let mut t = Translator::new("th1".into(), UsageTotals::default());
        t.set_turn("u1".into(), None, None);
        let out = t.on_event(AgentEvent::Done {
            reason: DoneReason::EndTurn,
        });
        match &out[0] {
            Notification::TurnCompleted { turn_id, .. } => assert_eq!(turn_id, "u1"),
            other => panic!("expected TurnCompleted, got {other:?}"),
        }
    }

    /// 复用 `Translator` 时 `set_turn` 必须显式清零旧 `completed_at` /
    /// `duration_ms`，且 `finish_turn` 必须发出 `started_at` 与非负 `duration_ms`。
    ///
    /// 墙钟回拨场景（`started_at` 落在未来）下耗时必须优先取单调时钟
    /// `Instant::elapsed()`，不能因饱和减法退化成 0。
    ///
    /// 断言走线协议 JSON（`Notification` 的内部 tag/content 形态：字段平铺在
    /// 对象上），这样本用例在协议字段落地前也能编译并真实失败。
    #[test]
    fn set_turn_resets_completed_at_and_finish_turn_emits_monotonic_duration() {
        let mut t = Translator::new("th1".into(), UsageTotals::default());
        let started_at = crate::thread_store::now_millis();
        t.set_turn(
            "turn-1".into(),
            Some(started_at),
            Some(std::time::Instant::now()),
        );
        let out = t.on_event(AgentEvent::Done {
            reason: DoneReason::EndTurn,
        });
        assert!(t.completed_at() > 0, "finish_turn must stamp completed_at");
        let v = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(v["params"]["turn_id"], json!("turn-1"));
        assert_eq!(
            v["params"]["started_at"],
            json!(started_at),
            "finish_turn must emit started_at: {v}"
        );
        let duration = v["params"]["duration_ms"].as_u64().unwrap_or_else(|| {
            panic!("finish_turn must emit duration_ms when timing was set: {v}")
        });
        assert!(
            duration < 60_000,
            "duration must be measured by the monotonic clock, got {duration}"
        );

        // 复用同一个 Translator 起下一轮：上一轮的 completed_at 绝不能残留。
        let rolled_back_started_at = crate::thread_store::now_millis() + 3_600_000;
        t.set_turn(
            "turn-2".into(),
            Some(rolled_back_started_at),
            Some(std::time::Instant::now()),
        );
        assert_eq!(
            t.completed_at(),
            0,
            "set_turn must reset completed_at on a reused Translator"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        let out = t.on_event(AgentEvent::Done {
            reason: DoneReason::EndTurn,
        });
        let v = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(v["params"]["turn_id"], json!("turn-2"));
        assert_eq!(
            v["params"]["started_at"],
            json!(rolled_back_started_at),
            "finish_turn must emit the new turn's started_at: {v}"
        );
        let d = v["params"]["duration_ms"]
            .as_u64()
            .unwrap_or_else(|| panic!("finish_turn must emit duration_ms: {v}"));
        // `started_at` 在未来（墙钟回拨）时，饱和减法只会给出 0；
        // 单调时钟优先才能得到真实的小耗时。
        assert!(
            (5..60_000).contains(&d),
            "a future started_at (wall-clock rollback) must not distort the \
             monotonic duration, got {d}"
        );

        // 没有 `Instant` 时回退到 `completed_at - started_at` 的饱和减法，且不为负。
        let past = crate::thread_store::now_millis() - 250;
        t.set_turn("turn-3".into(), Some(past), None);
        let out = t.on_event(AgentEvent::Done {
            reason: DoneReason::EndTurn,
        });
        let v = serde_json::to_value(&out[0]).unwrap();
        assert_eq!(v["params"]["started_at"], json!(past), "{v}");
        let d = v["params"]["duration_ms"]
            .as_u64()
            .unwrap_or_else(|| panic!("the wall-clock fallback must still emit duration_ms: {v}"));
        assert!(
            (250..60_000).contains(&d),
            "the wall-clock fallback must use completed_at - started_at, got {d}"
        );

        // 完全没有计时信息时不伪造 0：`duration_ms` / `started_at` 省略。
        t.set_turn("turn-4".into(), None, None);
        let out = t.on_event(AgentEvent::Done {
            reason: DoneReason::EndTurn,
        });
        let v = serde_json::to_value(&out[0]).unwrap();
        assert!(
            v["params"].get("duration_ms").is_none(),
            "without timing info, duration_ms must be omitted: {v}"
        );
        assert!(
            v["params"].get("started_at").is_none(),
            "without started_at, started_at must be omitted: {v}"
        );
    }

    #[test]
    fn tool_call_finalizes_open_agent_message_first() {
        let mut t = translator();
        t.on_event(AgentEvent::AssistantText("hi".into()));
        let out = t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        assert_eq!(out.len(), 2, "expected ItemCompleted then ItemStarted");
        match &out[0] {
            Notification::ItemCompleted {
                item: Item::AgentMessage { text, .. },
                ..
            } => assert_eq!(text, "hi"),
            other => panic!("expected ItemCompleted AgentMessage, got {other:?}"),
        }
        assert!(matches!(
            out[1],
            Notification::ItemStarted {
                item: Item::ToolCall { .. },
                ..
            }
        ));
    }

    #[test]
    fn cancelled_closes_open_tool_items() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        let out = t.on_event(AgentEvent::Cancelled);
        assert!(
            out.iter().any(|n| matches!(
                n,
                Notification::ItemCompleted {
                    item: Item::ToolCall {
                        call_id,
                        status: ToolStatus::Failed,
                        result: None,
                        ..
                    },
                    ..
                } if call_id == "c1"
            )),
            "expected ItemCompleted Failed for call_id c1, got {out:?}"
        );
        assert!(
            out.iter().any(|n| matches!(
                n,
                Notification::TurnCompleted {
                    status: TurnStatus::Interrupted,
                    ..
                }
            )),
            "expected TurnCompleted Interrupted, got {out:?}"
        );
    }

    #[test]
    fn error_closes_open_tool_items() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        let out = t.on_event(AgentEvent::Error(AgentError::ProviderTurnAdmission(
            "boom".into(),
        )));
        assert!(
            out.iter().any(|n| matches!(
                n,
                Notification::ItemCompleted {
                    item: Item::ToolCall {
                        call_id,
                        status: ToolStatus::Failed,
                        ..
                    },
                    ..
                } if call_id == "c1"
            )),
            "expected ItemCompleted Failed for call_id c1, got {out:?}"
        );
    }

    #[test]
    fn tool_output_delta_after_completion_is_noop() {
        let mut t = translator();
        t.on_event(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "bash".into(),
            input: json!({}),
        });
        t.on_event(AgentEvent::ToolResult {
            id: "c1".into(),
            result: ToolResult::text("ok"),
        });
        let out = t.on_event(AgentEvent::ToolOutputDelta {
            id: "c1".into(),
            stream: yi_agent_core::tool::OutputStream::Stdout,
            text: "late".into(),
        });
        assert!(
            out.is_empty(),
            "late ToolOutputDelta for a completed call must be a no-op, got {out:?}"
        );
    }

    #[test]
    fn empty_assistant_text_is_noop() {
        let mut t = translator();
        let out = t.on_event(AgentEvent::AssistantText(String::new()));
        assert!(out.is_empty(), "empty delta must not open a message");
    }
}
