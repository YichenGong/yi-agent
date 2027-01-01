//! 轮次持久化：把这一轮的结果落盘、收尾、写 checkpoint。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 6）。

use std::sync::Arc;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::protocol::ThreadStatus;
use crate::server::{
    PartialTurnInput, TurnEvent, finished_event, opening_user_item, record_last_item_id,
    update_status,
};
use tokio::sync::mpsc;

/// At most one final snapshot awaits repair; no later turn may overwrite it.
#[derive(Default)]
pub(crate) struct PendingPersistence {
    record: Option<crate::thread_store::TurnLine>,
    clear_partial: bool,
}
impl PendingPersistence {
    pub(crate) fn has_work(&self) -> bool {
        self.record.is_some() || self.clear_partial
    }
    pub(crate) fn retry(
        &mut self,
        store: &crate::thread_store::ThreadStore,
        thread_id: &str,
    ) -> Result<(), String> {
        if let Some(record) = self.record.as_ref() {
            store
                .append_turn(thread_id, record)
                .map_err(|e| e.to_string())?;
            // Commit before cleanup: a failed remove must never duplicate the append.
            self.record = None;
        }
        if self.clear_partial {
            store.clear_partial(thread_id).map_err(|e| e.to_string())?;
            self.clear_partial = false;
        }
        Ok(())
    }
}

/// 组装当前 turn 的 checkpoint：已 finalize 的 item（含开头的用户提问）+ 当前
/// 上下文快照。进行中的流式文本不在 `completed_items` 里，故天然不入内。
pub(crate) fn build_partial(
    input: PartialTurnInput<'_>,
    completed_items: &[crate::protocol::Item],
    messages: Vec<yi_agent_core::Message>,
    usage: Option<crate::thread_store::TurnUsage>,
    usage_total: Option<crate::thread_store::TurnUsage>,
) -> crate::thread_store::PartialTurn {
    let mut items = Vec::with_capacity(completed_items.len() + 1);
    items.push(opening_user_item(
        input.turn_id,
        input.user_prompt,
        input.user_attachments.to_vec(),
        input.user_image_refs.to_vec(),
        input.user_links.to_vec(),
        input.user_quotes.to_vec(),
    ));
    items.extend(completed_items.iter().cloned());
    crate::thread_store::PartialTurn {
        turn_id: input.turn_id.to_string(),
        items,
        messages,
        usage,
        usage_total,
        started_at: input.started_at,
    }
}
/// 尽力写一次 checkpoint：失败只记 stderr，绝不打断 turn。
pub(crate) fn checkpoint(
    store: &crate::thread_store::ThreadStore,
    thread_id: &str,
    partial: crate::thread_store::PartialTurn,
) {
    if let Err(e) = store.write_partial(thread_id, &partial) {
        eprintln!("[app-server] failed to write turn checkpoint ({thread_id}): {e}");
    }
}
/// 一个 turn 结束后（或被 clear / compact 改动后）的收尾：把当前 session 快照
/// 落盘、置 Idle，并在 `turn_id` 为 `Some` 时上报 Finished。
///
/// clear / compact 之后必须调用它：`/clear` 要落一条空快照（否则 resume 回放的是
/// 旧日志），`/compact` 要把压缩结果写回 `.jsonl`。此时**没有 turn 在收尾**，
/// 传 `turn_id = None`：不发 `TurnEvent::Finished`，也不 touch meta。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn persist_and_finish_turn(
    thread_id: &str,
    turn_id: Option<&str>,
    // 随 `turn/completed` 广播出去的那个完成时刻。落盘必须复用它而不是重新取一次
    // 墙钟：广播发生在落盘之前，各取一次会让落盘值更晚，另一端的客户端收到广播
    // 立刻 markRead 时写下的已读水位就盖不住它，重连后蓝点复活。
    completed_at: i64,
    // 本轮开始时刻（epoch 毫秒）与本轮耗时（毫秒，单调时钟优先，spec §3.2.3）。
    // 两者都随 `TurnLine::Turn` 落盘，供 `thread_turn_timings` 与 `thread/readItems`
    // 的 `turnTimings` 使用。`None`（命令收尾 / 老路径）时整组计时字段省略。
    started_at: Option<i64>,
    duration_ms: Option<u64>,
    user_prompt: Option<&str>,
    user_attachments: &[crate::protocol::Attachment],
    user_image_refs: &[crate::protocol::ImageRef],
    user_links: &[crate::protocol::InlineLink],
    user_quotes: &[crate::protocol::TextQuote],
    agent: &yi_agent_core::Agent,
    completed_items: Vec<crate::protocol::Item>,
    last_usage: Option<crate::thread_store::TurnUsage>,
    // 本轮所有 provider 调用的累加值（`last_usage` 只是最后一次调用的快照）。
    usage_total: Option<crate::thread_store::TurnUsage>,
    store: &crate::thread_store::ThreadStore,
    hub: &crate::broadcast::Broadcaster,
    turn_tx: &mpsc::Sender<TurnEvent>,
    status: &Arc<std::sync::Mutex<ThreadStatus>>,
    pending: &mut PendingPersistence,
    // 实时运行态账本：本轮收尾（`turn_id.is_some()`）时把该会话条目移除。
    // `None` = 该调用点不接账本（命令回退 / 裸测试）。
    active_ledger: Option<&crate::active_session_ledger::ActiveSessionLedger>,
) -> Result<(), String> {
    let prepared = crate::thread_store::prepare_turn_record(crate::thread_store::TurnRecordInput {
        opening_user: user_prompt.map(|prompt| crate::thread_store::OpeningUserPrompt {
            // 基线 server 不 emit userMessage，必须在落盘时补齐，否则 resume 会丢用户提问。
            item_id: format!("user-{}", turn_id.unwrap_or("session-command")),
            text: prompt,
            attachments: user_attachments.to_vec(),
            images: user_image_refs.to_vec(),
            links: user_links.to_vec(),
            quotes: user_quotes.to_vec(),
        }),
        completed_items,
        // 落盘副本由 `prepare_turn_record` 统一剥离思考块（`preserve_thinking == false`
        // 时），会话本体（展示与请求的权威）不受影响。
        messages: agent.session().messages().to_vec(),
        preserve_thinking: agent.config().preserve_thinking,
        usage: last_usage,
        usage_total,
        turn_id: turn_id.map(str::to_string),
        started_at,
        // 计时只在**确实是回合收尾**（`turn_id` 有值）时落盘：`/clear`、`/compact`
        // 这类会话命令传 `None`，不该给它们造一条 timing 记录。
        completed_at: turn_id.map(|_| completed_at),
        duration_ms,
    });
    if prepared.repaired_unpaired_tool_uses > 0 {
        eprintln!(
            "[app-server] repaired {} unpaired tool_use block(s) before persisting thread {thread_id}",
            prepared.repaired_unpaired_tool_uses
        );
    }
    let record = prepared.record;
    // append 失败则跳过 meta 维护：避免出现"幽灵" thread。
    let persisted = store
        .append_turn(thread_id, &record)
        .map_err(|e| e.to_string());
    pending.record = persisted.is_err().then(|| record.clone());
    pending.clear_partial = turn_id.is_some();
    // 落盘成功时才写进 meta 的字段（与合并前 `set_last_item_id` / `touch` 同在
    // 成功分支内一致）：失败分支只维护下面的完成时刻。
    let mut last_item_id: Option<String> = None;
    let mut title_hint: Option<&str> = None;
    if let Err(e) = &persisted {
        eprintln!("[app-server] failed to persist turn {thread_id}: {e}");
        if let (
            Some(turn_id),
            crate::thread_store::TurnLine::Turn {
                items,
                messages,
                usage,
                usage_total,
                ..
            },
        ) = (turn_id, &record)
        {
            checkpoint(
                store,
                thread_id,
                crate::thread_store::PartialTurn {
                    turn_id: turn_id.into(),
                    items: items.clone(),
                    messages: messages.clone(),
                    usage: usage.clone(),
                    usage_total: usage_total.clone(),
                    started_at,
                },
            );
        }
        let _ = crate::server::write_notification(hub, &crate::protocol::Notification::Error {
            message: format!("Turn ended but could not be saved: {e}. Session retained; retry after repairing storage."),
        }).await;
    } else {
        // `last_item_id` 供 `thread/listAll` 报告"客户端是否落后"的**保守下界**；
        // 「锚点是否仍在」的权威判据是读真实 jsonl 的 `contains_item_id`（spec §3）。
        //
        // 只有本次落盘确实产出了 item 才更新游标。空 items 的落盘（`compact` /
        // `SetPreserveThinking`）不改变可见内容集合，写 `None` 会把「有 items」
        // 误报成「从未有过 item」，从而永久削弱 `listAll` 的「是否落后」信号。
        // 真正清空内容的 `clear` 路径在它的调用点显式清游标（见下）。
        last_item_id = record_last_item_id(&record);
        // 标题已在 turn 开始时（`run_thread_driver` 收到输入后）由
        // `title_on_first_input` 写入并尝试用 LLM 标题覆盖；这里只负责刷新
        // `updated_at`（并在标题仍为空时兜底），返回值不再有意义。
        title_hint = user_prompt;
    }

    // 记下**回合结束**时刻：未读由 `last_completed_at > last_read_at` 派生，而
    // `updated_at` 在回合**开始**时也会被 `touch` 刷新，不能兼任这个职责（否则
    // 另一端刚发问、还在跑的会话会立刻亮蓝点）。
    //
    // 刻意放在 append 成功/失败**之外**：两者是独立失败。日志写不进去只说明内容
    // 没存下来，回合本身确确实实结束了、用户也在流里看到了输出。把这条记账绑在
    // append 成功上，这一轮就会在未读口径里凭空消失——另一端重连后毫无「有新内容」
    // 的提示，直到下一轮跑完。
    //
    // 只在 `turn_id.is_some()` 时写：`clear` / `compact` / `SetPreserveThinking`
    // 收尾传 `None`，它们不是回合结束，记下去会让刚清空上下文的会话凭空亮蓝点。
    //
    // 三段 meta 变更合并为**一次**读-改-写 + 原子写（原先 `set_last_item_id` /
    // `touch` / `mark_turn_completed` 各写一次，等于同一回合收尾 fsync 三次）：
    // 三者都落在同一个 `.meta.json`，单次 `record_turn_finished` 在同一个
    // `meta_lock` 临界区里完成，且只在确有字段变化时才真正落盘。全为 `None` 时
    // 直接跳过（`clear` / `compact` / `SetPreserveThinking` 收尾），不白白读盘。
    // 进程关停 teardown 期间账本已冻结：此刻对在途 turn 的取消是为了优雅退出与
    // 重启续跑，绝不是「回合自然跑完」。不推进 `last_completed_at`，避免重启后
    // 侧栏小蓝点与灵动岛把未完成的会话误报为「已完成」。
    let is_teardown =
        active_ledger.is_some_and(crate::active_session_ledger::ActiveSessionLedger::is_frozen);
    let completed_at_update = if is_teardown {
        None
    } else {
        turn_id.map(|_| completed_at)
    };
    if last_item_id.is_some() || title_hint.is_some() || completed_at_update.is_some() {
        let update = crate::thread_store::TurnFinishMeta {
            last_item_id: last_item_id.as_deref(),
            title_hint,
            completed_at: completed_at_update,
        };
        if let Err(e) = store.record_turn_finished(thread_id, update) {
            eprintln!("[app-server] failed to update meta for {thread_id}: {e}");
        }
    }

    // Finish all turn-owned disk writes before publishing completion.
    let persisted = persisted.and_then(|()| pending.retry(store, thread_id));
    // Finished settles execution only. Lifecycle callers also require the idle writer handshake.
    // 标题生成已前移到 turn 开始处，收尾路径不再有任何可等待的模型调用。
    let _ = update_status(hub, status, thread_id, ThreadStatus::Idle).await;
    if let Some(turn_id) = turn_id {
        let _ = turn_tx.send(finished_event(thread_id, turn_id)).await;
        // 正常 / 中断 / 错误的回合收尾：账本条目移除（`clear`/`compact` 等无
        // `turn_id` 的收尾不动账本）。放在 `update_status(Idle)` 之后，与「回合
        // 已结束」对外可见的那一步同源。
        if let Some(ledger) = active_ledger {
            ledger.remove(thread_id);
        }
    }
    persisted
}
