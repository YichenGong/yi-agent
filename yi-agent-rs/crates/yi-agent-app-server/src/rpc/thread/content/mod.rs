//! `thread` 域的 content 组：list / listAll / diff/read / view/read /
//! subscribe / readItems。
//!
//! 臂体从 `rpc/thread/mod.rs` 的 `handle()` 逐字搬出（wave2 C3b），只做允许的
//! 三处改写：`continue` → `return Ok(Flow::Continue)`、`method.as_str()` →
//! `req.method.as_str()`、裸局部量 → `state.<字段>`。

use crate::protocol::{
    Item, RequestEnvelope, RequestId, RpcError, ThreadListResult, ThreadReadItemResult,
    ThreadReadItemsResult, ThreadSubscribeResult, ThreadSummary, WireSubagentTotals, WireTotals,
    WireTurnTiming, WireUsage,
};
use crate::rpc::{AppState, Flow};
use crate::server::{
    ok_response, require_known_thread, require_thread_id, store_lookup, thread_status,
    write_response,
};
use serde_json::json;
use std::sync::Arc;

pub(crate) mod context_read;
pub(crate) mod diff_read;
pub(crate) mod list_all;
pub(crate) mod meta_cache;

/// `compactToolCalls` 的阈值：单条 toolCall 的 `result`/`input` 超过这个字节数
/// 就会被截断。2 KiB 足够让手机端渲染摘要（命令首行、路径）而不必滚动，同时把
/// 典型的 `write` 50 KB 正文、`bash` 长输出从首屏 payload 里剔掉。
const COMPACT_TOOL_RESULT_MAX_BYTES: usize = 2048;
const COMPACT_TOOL_INPUT_MAX_BYTES: usize = 2048;

/// 摘要里单个字符串值（路径、命令、正则）的上限。比整体阈值小得多：它要留在
/// 一行卡片标题里，再长也只会被 CSS 省略号截掉。
const COMPACT_SUMMARY_VALUE_MAX_BYTES: usize = 256;

/// 大 `input` 里值得保留的键——它们构成「这是什么操作」的一句话摘要。
/// 顺序无关，只用于过滤；未列出的键（`content`、`old_string` 等正文）全部丢弃。
const COMPACT_INPUT_SUMMARY_KEYS: [&str; 5] = ["command", "path", "pattern", "url", "query"];

/// 按 UTF-8 字符边界向下截断到不超过 `max_bytes`。
///
/// 必须走 `is_char_boundary` 而不是 `&s[..max_bytes]`：后者切在多字节字符中间
/// 会 panic。中文/emoji 在 tool 输出里很常见，这不是理论边界。
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 把一个 toolCall 压成首屏够用的摘要版本。
///
/// 只有 `Item::ToolCall` 会被改动；其他 item 原样返回。**小 toolCall 也原样
/// 返回**——这一点很关键：`truncated` 的 `skip_serializing_if` 让未截断的条目
/// 连键都不出现，所以桌面端/老客户端看到的 JSON 与不加此参数时逐字节相同。
fn compact_tool_call_item(item: Item) -> Item {
    let Item::ToolCall {
        id,
        call_id,
        name,
        input,
        status,
        result,
        images,
        truncated,
    } = item
    else {
        return item;
    };

    let mut changed = truncated;

    // result：整体截断，保留开头（错误信息、输出首段通常在那里）。
    let result = match result {
        Some(text) if text.len() > COMPACT_TOOL_RESULT_MAX_BYTES => {
            changed = true;
            Some(truncate_utf8(&text, COMPACT_TOOL_RESULT_MAX_BYTES).to_string())
        }
        other => other,
    };

    // input：序列化后按字节数判断。序列化失败时保守地当作「不大」——反正
    // 后面也没有可压缩的结构。
    let serialized = serde_json::to_string(&input).unwrap_or_default();
    let input = if serialized.len() > COMPACT_TOOL_INPUT_MAX_BYTES {
        changed = true;
        match &input {
            serde_json::Value::Object(map) => {
                let mut kept = serde_json::Map::new();
                for key in COMPACT_INPUT_SUMMARY_KEYS {
                    if let Some(value) = map.get(key) {
                        kept.insert(key.to_string(), compact_summary_value(value));
                    }
                }
                serde_json::Value::Object(kept)
            }
            // 非对象（字符串/数组/数字）：没有可保留的键，整体换成截断后的
            // 序列化文本，至少让客户端显示「这里曾经有一大坨东西」。
            other => serde_json::Value::String(
                truncate_utf8(
                    &serde_json::to_string(other).unwrap_or(serialized),
                    COMPACT_SUMMARY_VALUE_MAX_BYTES,
                )
                .to_string(),
            ),
        }
    } else {
        input
    };

    Item::ToolCall {
        id,
        call_id,
        name,
        input,
        status,
        result,
        images,
        truncated: changed,
    }
}

/// 白名单键的取值：字符串按摘要上限截断，其他类型原样（它们本来就小）。
fn compact_summary_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) if s.len() > COMPACT_SUMMARY_VALUE_MAX_BYTES => {
            serde_json::Value::String(truncate_utf8(s, COMPACT_SUMMARY_VALUE_MAX_BYTES).to_string())
        }
        other => other.clone(),
    }
}

/// 把一页结果映射成 `thread/readItems` 的响应体。
///
/// 独立成函数是为了把线上契约（键名与「`anchorMissing` 仅在 true 时出现」）
/// 钉在单测里——组装散落在 `spawn_blocking` 分支之间时，没有任何测试能覆盖它。
fn read_items_result(
    page: crate::thread_store::ReadItemsPage,
    subagent_totals: Option<crate::protocol::SubagentTotals>,
) -> serde_json::Value {
    let anchor_missing = page.anchor_missing.then_some(true);
    let turn_timings = (!page.turn_timings.is_empty())
        .then(|| page.turn_timings.iter().map(WireTurnTiming::from).collect());
    let result = ThreadReadItemsResult {
        items: page.items,
        usage: page.usage.as_ref().map(WireUsage::from),
        totals: Some(WireTotals::from(&page.totals)),
        has_older: page.has_older,
        oldest_item_id: page.oldest_item_id,
        total_count: page.total_count,
        // 仅锚点缺失时附带；省略即表示 false（设计 §2.1）。
        anchor_missing,
        // 子 agent 累计用量同样「有才给」：daemon 不可达时传 `None`，响应与老服务端
        // 逐字节一致，客户端把它当成「没什么可垫底的」，而不是「归零」。
        subagent_totals: subagent_totals.map(WireSubagentTotals::from),
        // 每回合耗时同样「有才给」：没有 timing 记录（空会话 / 旧历史）时整键省略，
        // 老服务端与空会话的响应因此与之前逐字节一致。键名 camelCase，条目内部沿用
        // `TurnTimingRecord` 的 snake_case 字段（`turn_id` / `started_at` /
        // `completed_at` / `duration_ms`），缺省字段由 `skip_serializing_if` 省掉。
        turn_timings,
    };
    serde_json::to_value(result).unwrap_or(serde_json::Value::Null)
}

/// 本组认领的 method。`threads` 是 `thread/list` 的旧名，同一个臂兼收二者，
/// 故调用方按 `thread/list` 分派、归属判断要把它算进来。
pub(crate) fn owns(method: &str) -> bool {
    matches!(
        method,
        "thread/context/read"
            | "thread/list"
            | "threads"
            | "thread/listAll"
            | "thread/diff/read"
            | "thread/view/read"
            | "thread/subscribe"
            | "thread/readItems"
            | "thread/readItem"
    )
}

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    // 两个臂已各自成片，先转交；其余四个在本文件的第二个 match 里。
    match req.method.as_str() {
        "thread/listAll" => return list_all::handle(state, req, id).await,
        "thread/diff/read" => return diff_read::handle(state, req, id).await,
        "thread/context/read" => return context_read::handle(state, req, id).await,
        _ => {}
    }
    match req.method.as_str() {
        "thread/list" | "threads" => {
            // 单目录列表:仍是 `cfg.workdir` 的 store。跨目录分组见下方
            // `thread/listAll`。
            let store = crate::thread_store::ThreadStore::new(&state.cfg.workdir);
            match store.list() {
                Ok(metas) => {
                    // 显式映射而非直接序列化 ThreadMeta:wire 契约与存储结构解耦,
                    // 存储字段重命名不会悄悄改变 RPC 输出。
                    let threads: Vec<ThreadSummary> = metas
                        .into_iter()
                        .map(|m| {
                            let status = thread_status(state.threads, &m.thread_id);
                            ThreadSummary::from_meta(&m, status)
                        })
                        .collect();
                    state
                        .ok(
                            id,
                            serde_json::to_value(ThreadListResult { threads })
                                .unwrap_or(serde_json::Value::Null),
                        )
                        .await?;
                }
                Err(e) => {
                    state.err(id, RpcError::internal(e.to_string())).await?;
                }
            }
        }
        "thread/view/read" => {
            // 读回**帧**（模型给命令 / 结构化默认），与 `thread/diff/read` 的
            // 「结构化取数」是两条不同的路径，故是两个方法而不是一个方法的开关。
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            if !require_known_thread(
                state.hub,
                state.client,
                state.threads,
                &thread_id,
                id.clone(),
            )
            .await?
            {
                return Ok(Flow::Continue);
            }
            let refresh = req
                .params
                .get("refresh")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if refresh {
                // 重算这一帧：**分叉**在「这一帧原本是命令帧还是结构化默认」上。
                // 命令帧重跑同一条命令（模型可重复观察同一视角）；结构化默认则
                // 重算锚点 diff（工作区在这期间变了，重读必须反映新内容）。
                //
                // 与 `thread/diff/read` 同一理由搬进独立 task：结构化分支同步跑
                // thread_diff(5+ 次 git),命令分支虽 async 但开头同步
                // `Path::canonicalize`(挂载点失效时会卡住),都不该压在主循环上。
                let cwd = state
                    .threads
                    .get(&thread_id)
                    .map(|t| t.cwd.clone())
                    .filter(|c| !c.is_empty())
                    .unwrap_or_else(|| state.cfg.workdir.display().to_string());
                let repo = std::path::PathBuf::from(&cwd);
                // 只要 meta 的 `anchor_sha`：`load` 会把整份对话 jsonl 解析一遍,
                // 那是本任务要消除的主循环阻塞类 IO。同 `rpc/mod.rs:70` 的
                // `store.read_meta(thread_id)` 取法。
                let anchor = state
                    .threads
                    .get(&thread_id)
                    .and_then(|t| t.store.read_meta(&thread_id).ok().flatten())
                    .and_then(|m| m.anchor_sha);
                // 分两次短暂持锁，**不**把 guard 跨过 await：`serve()` 跑在
                // `tokio::spawn` 里，guard 过 await 会让整个 future 非 `Send`。
                // 快照连**基准来历**一起取：结构化帧可能是「模型指定的基准」
                // (`base_kind == "explicit"`)，重算时必须原样再用那个 base——
                // 只传 `explicit=None` 会让它退化成会话锚点。
                let snapshot = state
                    .view_frames
                    .lock()
                    .await
                    .get(&thread_id)
                    .map(|f| (f.command.clone(), f.base.clone(), f.base_kind.clone()));
                let command = snapshot.as_ref().and_then(|(c, _, _)| c.clone());
                let explicit = snapshot.as_ref().and_then(|(_, base, kind)| {
                    (kind == "explicit").then(|| base.clone()).flatten()
                });
                let hub = Arc::clone(state.hub);
                let client = state.client.clone();
                let view_frames = Arc::clone(state.view_frames);
                let tid_for_task = thread_id.clone();
                tokio::spawn(async move {
                    let next = match command.as_deref() {
                        // 命令帧：`command_frame` 是 async(tokio::process + 超时)，
                        // 放进本 task 即已脱离主循环。
                        Some(command) => {
                            crate::git_diff::command_frame(&repo, command, None, None).await
                        }
                        // 结构化帧：全同步(5+ 次 git_ok)，必须进 blocking 池。
                        None => {
                            let repo = repo.clone();
                            let explicit = explicit.clone();
                            let anchor = anchor.clone();
                            match tokio::task::spawn_blocking(move || {
                                crate::git_diff::structured_frame(
                                    &repo,
                                    explicit.as_deref(),
                                    anchor.as_deref(),
                                )
                            })
                            .await
                            {
                                Ok(frame) => frame,
                                Err(error) => {
                                    eprintln!("[app-server] view refresh task failed: {error}");
                                    // 算不出来就回读已有帧（CAS 阶段会读到它），
                                    // 不写坏帧、不丢响应。
                                    let existing = view_frames.lock().await;
                                    match existing.get(&tid_for_task) {
                                        Some(f) => f.clone(),
                                        None => {
                                            // 没有既有帧可回读时**也必须应答**：直接
                                            // return 会把这个响应的 promise 永远吊着，
                                            // 桌面 RPC 客户端没有单请求超时。空值与
                                            // 非 refresh 路径「无帧」的应答同形。
                                            eprintln!(
                                                "[app-server] view refresh has no frame to fall back on"
                                            );
                                            drop(existing);
                                            let _ = write_response(
                                                &hub,
                                                &client,
                                                ok_response(id, json!(null)),
                                            )
                                            .await;
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    };
                    // 写回用 CAS，不是无条件覆盖：「读缓存命令」与「写回新帧」之间
                    // 隔了一次 await（最多 VIEW_TIMEOUT）。期间别的写入者（另一次
                    // refresh、或 Task 4 的 watcher）可能已经写了更新的帧；若无条件
                    // 覆盖，面板就会显示与「刚刚请求的命令」不符的内容。
                    // 判定：槽里的命令仍等于我们读到的快照才写。
                    // 边界：判据只有 `command`，故它只对**命令帧**有区分力——两条
                    // 都是结构化帧时区分不出先后，后果仅是多算一遍，不产生错标。
                    let mut frames = view_frames.lock().await;
                    let unchanged = frames.get(&tid_for_task).and_then(|f| f.command.as_deref())
                        == command.as_deref();
                    if unchanged {
                        frames.insert(tid_for_task.clone(), next);
                    }
                    let result = frames
                        .get(&tid_for_task)
                        .map(|f| serde_json::to_value(f).unwrap_or(json!(null)))
                        .unwrap_or(json!(null));
                    drop(frames);
                    let _ = write_response(&hub, &client, ok_response(id, result)).await;
                });
                return Ok(Flow::Continue);
            }
            let result = state
                .view_frames
                .lock()
                .await
                .get(&thread_id)
                .map(|f| serde_json::to_value(f).unwrap_or(json!(null)))
                .unwrap_or(json!(null));
            state.ok(id, result).await?;
        }
        "thread/subscribe" => {
            // 整体替换该客户端的订阅集合。**不在 ADMIN_METHODS 内**:
            // 任何已初始化客户端都能收窄自己的 feed。未调用过的客户端
            // 保持 `Feed::All`(桌面行为不变)。
            let ids: Option<Vec<String>> = req
                .params
                .get("threadIds")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                });
            let Some(ids) = ids else {
                state
                    .err(id, RpcError::invalid_params("missing threadIds"))
                    .await?;
                return Ok(Flow::Continue);
            };
            if ids.len() > crate::broadcast::MAX_SUBSCRIPTIONS {
                state
                    .err(
                        id,
                        RpcError::invalid_params(format!(
                            "at most {} threadIds",
                            crate::broadcast::MAX_SUBSCRIPTIONS
                        )),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }
            state.hub.subscribe(state.client, ids.clone());
            state
                .ok(
                    id,
                    serde_json::to_value(ThreadSubscribeResult { subscribed: ids })
                        .unwrap_or(serde_json::Value::Null),
                )
                .await?;
        }
        "thread/readItems" => {
            // 只读补齐：读已落盘的 items，**不 resume、不重建 agent、
            // 不中断正在跑的回合**（这正是它相对 thread/resume 的意义）。
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            let after = req
                .params
                .get("afterItemId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let before = req
                .params
                .get("beforeItemId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let limit = req
                .params
                .get("limit")
                .and_then(serde_json::Value::as_u64)
                .map(|n| n as usize);
            // 手机端首屏省流量的开关。缺省 false ⇒ 桌面端与老客户端的响应
            // **逐字节不变**（连 `truncated` 键都不会出现）。
            let compact_tool_calls = req
                .params
                .get("compactToolCalls")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
            // 分页查询移出事件主循环：SQLite 查询虽快，仍不该在推送线程上做同步 IO。
            // `ThreadStore` 是 `Arc`，clone 一份句柄进阻塞线程即可。
            let query = crate::thread_store::ReadItemsQuery {
                after,
                before,
                limit,
            };
            let load_store = Arc::clone(&store);
            let load_tid = thread_id.clone();
            let mut page = match tokio::task::spawn_blocking(move || {
                load_store.read_items_page(&load_tid, &query)
            })
            .await
            {
                Ok(Ok(Some(p))) => p,
                Ok(Ok(None)) => {
                    state.err(id, RpcError::unknown_thread(&thread_id)).await?;
                    return Ok(Flow::Continue);
                }
                Ok(Err(e)) => {
                    state.err(id, RpcError::internal(e.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                Err(join_err) => {
                    state
                        .err(id, RpcError::internal(join_err.to_string()))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            if compact_tool_calls {
                // 先截断再组装响应：`read_items_result` 只需要 `Vec<Item>`，
                // 保持这条流水线单向（存储 → 截断 → 线上契约），避免两处都在
                // 关心截断标记。
                page.items = page.items.into_iter().map(compact_tool_call_item).collect();
            }
            // 该 thread **最后一轮**的用量快照与累计量，与 `thread/resume` 回放的
            // 是同一份（`read_items_page` 与 `load` 共用折叠规则）。回传它的理由：
            // 运行中的会话按既有约束**绝不 resume**、只走这里，不回传就等于让客户端
            // 在那条路径上永远拿不到这份已经读出来的数据。
            // 子 agent 累计用量：尽力而为。这只读会话**绝不**因它失败，
            // 所以解析 socket、等 daemon 回包都在这里降级成 `None`。
            //
            // socket 必须在主循环上解析（要借用 `state.runtimes`/`state.threads`），
            // 而 IPC 是同步阻塞调用，必须整体丢进 `spawn_blocking`，否则一次慢
            // daemon 就会卡住整个推送循环。
            let subagent_totals =
                match crate::server::socket_for_thread(state.runtimes, state.threads, &thread_id) {
                    Some(socket) => {
                        let tid = thread_id.clone();
                        tokio::task::spawn_blocking(move || {
                            let tasks = yi_agent_store::ipc::DaemonClient::with_socket(socket)
                                .list_tasks(None, false, Some(tid.clone()))
                                .ok()?;
                            let children = crate::server::children_for_thread(&tasks, &tid);
                            Some(crate::server::subagent_totals(&children))
                        })
                        .await
                        .ok()
                        .flatten()
                    }
                    None => None,
                };
            let result = read_items_result(page, subagent_totals);
            state.ok(id, result).await?;
        }
        "thread/readItem" => {
            // `thread/readItems({ compactToolCalls })` 的配对接口：列表里被截断的
            // 那条，展开时按 id 取回未截断全文。
            //
            // 用 `require_thread_id` 而**不**先查 `thread_known`：未知会话的判定
            // 与错误码留在存储层（`ReadItemLookup::UnknownThread`），这样
            // 「会话没了」和「item 没了」不会被两处不同实现判岔。
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            let Some(item_id) = req
                .params
                .get("itemId")
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                state
                    .err(id, RpcError::invalid_params("missing itemId"))
                    .await?;
                return Ok(Flow::Continue);
            };
            let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
            let load_store = Arc::clone(&store);
            let load_tid = thread_id.clone();
            let load_item = item_id.clone();
            let lookup = match tokio::task::spawn_blocking(move || {
                load_store.read_item(&load_tid, &load_item)
            })
            .await
            {
                Ok(Ok(found)) => found,
                Ok(Err(e)) => {
                    state.err(id, RpcError::internal(e.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                Err(join_err) => {
                    state
                        .err(id, RpcError::internal(join_err.to_string()))
                        .await?;
                    return Ok(Flow::Continue);
                }
            };
            let reply = match lookup {
                crate::thread_store::ReadItemLookup::Found(item) => {
                    Ok(serde_json::to_value(ThreadReadItemResult { item })
                        .unwrap_or(serde_json::Value::Null))
                }
                crate::thread_store::ReadItemLookup::UnknownThread => {
                    Err(RpcError::unknown_thread(&thread_id))
                }
                crate::thread_store::ReadItemLookup::NotFound => {
                    Err(RpcError::invalid_params(format!("unknown item: {item_id}")))
                }
            };
            state.respond(id, reply).await?;
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

#[cfg(test)]
mod read_items_tests {
    use super::*;
    use crate::protocol::Item;
    use crate::thread_store::{
        ReadItemsPage, ReadItemsQuery, ThreadMeta, ThreadStore, TurnLine, TurnUsage, UsageTotals,
    };

    // ---- 响应体契约 -------------------------------------------------------
    // 这些键就是线上契约；Task 4 的手机端分页直接依赖 hasOlder/oldestItemId。

    fn page() -> ReadItemsPage {
        ReadItemsPage {
            items: vec![Item::UserMessage {
                id: "item-0".into(),
                text: "hi".into(),
                attachments: vec![],
                images: vec![],
                links: Vec::new(),
            }],
            has_older: true,
            oldest_item_id: Some("item-0".into()),
            total_count: 9,
            anchor_missing: false,
            usage: Some(TurnUsage {
                model: "m".into(),
                input_tokens: 3,
                output_tokens: 4,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
                prompt_total_tokens: None,
            }),
            totals: UsageTotals {
                input_tokens: 30,
                output_tokens: 40,
                cache_creation_input_tokens: 0,
                cache_read_input_tokens: 0,
            },
            turn_timings: Vec::new(),
        }
    }

    /// 这六个键必须始终存在且取自对应的页字段。
    #[test]
    fn result_emits_the_contract_keys_from_the_page() {
        let result = read_items_result(page(), None);
        assert_eq!(result["items"].as_array().unwrap().len(), 1);
        assert_eq!(result["hasOlder"], json!(true));
        assert_eq!(result["oldestItemId"], json!("item-0"));
        assert_eq!(result["totalCount"], json!(9));
        assert_eq!(result["usage"]["model"], json!("m"));
        assert_eq!(result["totals"]["input_tokens"], json!(30));
    }

    /// `anchorMissing` 只在 true 时出现：省略即表示 false，老客户端按缺省理解。
    #[test]
    fn result_omits_anchor_missing_unless_set() {
        let result = read_items_result(page(), None);
        assert!(
            result.get("anchorMissing").is_none(),
            "false 时必须省略该键: {result}"
        );

        let mut p = page();
        p.anchor_missing = true;
        assert_eq!(read_items_result(p, None)["anchorMissing"], json!(true));
    }

    /// `turnTimings` 同样「有才给」：没有 timing 记录时整键省略（老响应与空会话的
    /// 响应逐字节不变）；有记录时键名 camelCase、条目沿用 `TurnTimingRecord` 的
    /// snake_case 字段，进行中记录省略 `completed_at` / `duration_ms`。
    #[test]
    fn read_items_result_includes_turn_timings_only_when_present() {
        let without = read_items_result(page(), None);
        assert!(
            without.get("turnTimings").is_none(),
            "空 turn_timings 时必须省略该键: {without}"
        );

        let mut p = page();
        p.turn_timings = vec![
            crate::thread_store::TurnTimingRecord {
                turn_id: "turn-done".into(),
                started_at: 1_000,
                completed_at: Some(2_500),
                duration_ms: Some(1_500),
            },
            crate::thread_store::TurnTimingRecord {
                turn_id: "turn-live".into(),
                started_at: 3_000,
                completed_at: None,
                duration_ms: None,
            },
        ];
        let result = read_items_result(p, None);
        let timings = result["turnTimings"]
            .as_array()
            .unwrap_or_else(|| panic!("turnTimings must be an array: {result}"));
        assert_eq!(timings.len(), 2);
        assert_eq!(timings[0]["turn_id"], json!("turn-done"));
        assert_eq!(timings[0]["started_at"], json!(1_000));
        assert_eq!(timings[0]["completed_at"], json!(2_500));
        assert_eq!(timings[0]["duration_ms"], json!(1_500));
        assert_eq!(timings[1]["turn_id"], json!("turn-live"));
        assert!(
            timings[1].get("completed_at").is_none(),
            "an in-progress timing must omit completed_at: {timings:?}"
        );
        assert!(
            timings[1].get("duration_ms").is_none(),
            "an in-progress timing must omit duration_ms: {timings:?}"
        );
        // 其余契约键不受影响。
        assert_eq!(result["totalCount"], json!(9));
    }

    /// `subagentTotals` 是尽力而为的附加键：有值才出现，`None` 时整键省略，
    /// 老服务端/daemon 不可达的响应因此与之前逐字节一致。
    #[test]
    fn read_items_result_includes_subagent_totals_when_present_and_omits_when_none() {
        let without = read_items_result(page(), None);
        assert!(
            without.get("subagentTotals").is_none(),
            "None 时必须省略该键: {without}"
        );
        // 其余契约键不受影响。
        assert_eq!(without["totalCount"], json!(9));

        let with = read_items_result(
            page(),
            Some(crate::protocol::SubagentTotals {
                input: 120,
                output: 34,
                cache_read: 56,
            }),
        );
        assert_eq!(with["subagentTotals"]["input_tokens"], json!(120));
        assert_eq!(with["subagentTotals"]["output_tokens"], json!(34));
        assert_eq!(with["subagentTotals"]["cache_read_tokens"], json!(56));
    }

    // ---- 分页语义（经真实 ThreadStore，覆盖懒迁移后的 SQLite 路径）--------
    // 原先直接测内存切片 `slice_read_items`；切片已删除，语义由
    // `read_items_page` 承担，故断言原样保留，只把输入换成真实落盘的历史。

    fn store() -> (tempfile::TempDir, ThreadStore) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = ThreadStore::new(dir.path());
        (dir, store)
    }

    fn meta(id: &str) -> ThreadMeta {
        serde_json::from_value(json!({
            "thread_id": id,
            "cwd": "/tmp",
            "model": "m",
            "created_at": 1,
            "updated_at": 1,
        }))
        .expect("minimal meta json deserializes")
    }

    /// 造 n 条 `item-{i}` 一次落盘（seq 按给定顺序分配）。
    fn seed(store: &ThreadStore, id: &str, n: usize) {
        let items = (0..n)
            .map(|i| Item::UserMessage {
                id: format!("item-{i}"),
                text: "x".into(),
                attachments: vec![],
                images: vec![],
                links: Vec::new(),
            })
            .collect();
        store
            .append_turn(
                id,
                &TurnLine::Turn {
                    items,
                    usage: None,
                    usage_total: None,
                    messages: vec![],
                    turn_id: None,
                    started_at: None,
                    completed_at: None,
                    duration_ms: None,
                },
            )
            .unwrap();
    }

    fn ids(page: &ReadItemsPage) -> Vec<String> {
        page.items
            .iter()
            .map(|it| crate::server::item_id(it).unwrap().to_string())
            .collect()
    }

    fn read(
        store: &ThreadStore,
        id: &str,
        after: Option<&str>,
        before: Option<&str>,
        limit: Option<usize>,
    ) -> ReadItemsPage {
        store
            .read_items_page(
                id,
                &ReadItemsQuery {
                    after: after.map(str::to_string),
                    before: before.map(str::to_string),
                    limit,
                },
            )
            .unwrap()
            .expect("thread exists")
    }

    #[test]
    fn tail_window_slices_last_n_and_sets_has_older() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 10);

        let p = read(&s, "t", None, None, Some(4));
        assert_eq!(ids(&p), vec!["item-6", "item-7", "item-8", "item-9"]);
        assert!(p.has_older);
        assert_eq!(p.oldest_item_id.as_deref(), Some("item-6"));
        assert_eq!(p.total_count, 10);
        assert!(!p.anchor_missing);
    }

    #[test]
    fn tail_window_when_limit_covers_all_sets_has_older_false() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 4);

        let p = read(&s, "t", None, None, Some(60));
        assert_eq!(ids(&p), vec!["item-0", "item-1", "item-2", "item-3"]);
        assert!(!p.has_older);
        assert_eq!(p.oldest_item_id.as_deref(), Some("item-0"));
        assert_eq!(p.total_count, 4);
    }

    #[test]
    fn before_item_id_pages_backward_until_start() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 10);

        let p1 = read(&s, "t", None, Some("item-6"), Some(4));
        assert_eq!(
            ids(&p1),
            vec!["item-2", "item-3", "item-4", "item-5"],
            "the anchor itself is excluded"
        );
        assert!(p1.has_older);
        assert_eq!(p1.oldest_item_id.as_deref(), Some("item-2"));

        let p2 = read(&s, "t", None, Some("item-2"), Some(4));
        assert_eq!(ids(&p2), vec!["item-0", "item-1"]);
        assert!(!p2.has_older);
        assert_eq!(p2.oldest_item_id.as_deref(), Some("item-0"));
    }

    #[test]
    fn before_item_id_missing_sets_anchor_missing() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 5);

        let p = read(&s, "t", None, Some("gone"), Some(10));
        assert!(p.items.is_empty());
        assert!(!p.has_older);
        assert!(p.anchor_missing);
        assert_eq!(p.oldest_item_id, None);
    }

    #[test]
    fn after_item_id_preserves_legacy_incremental_semantics() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 5);

        let p = read(&s, "t", Some("item-2"), None, None);
        assert_eq!(ids(&p), vec!["item-3", "item-4"]);
        assert!(!p.has_older);
    }

    #[test]
    fn after_item_id_missing_with_limit_caps_to_tail() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 10);

        let p = read(&s, "t", Some("gone"), None, Some(3));
        assert_eq!(ids(&p), vec!["item-7", "item-8", "item-9"]);
        assert!(p.has_older);
    }

    #[test]
    fn no_params_returns_all_for_legacy_clients() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();
        seed(&s, "t", 5);

        let p = read(&s, "t", None, None, None);
        assert_eq!(p.items.len(), 5);
        assert!(!p.has_older);
        assert_eq!(p.total_count, 5);
    }

    #[test]
    fn empty_thread_and_limit_clamping() {
        let (_d, s) = store();
        s.create(&meta("t")).unwrap();

        // 存在但为空 ≠ unknown：必须是 Some(空页)，不是 None（None 会被映射成
        // unknown_thread 错误）。
        let empty = read(&s, "t", None, None, Some(60));
        assert!(empty.items.is_empty());
        assert!(!empty.has_older);
        assert_eq!(empty.oldest_item_id, None);
        assert_eq!(empty.total_count, 0);

        seed(&s, "t", 5);
        // limit 0 被夹到 1：至少返回一条，而不是空页。
        let zero = read(&s, "t", None, None, Some(0));
        assert_eq!(ids(&zero), vec!["item-4"]);
        assert!(zero.has_older);
    }

    /// 不存在的 thread ⇒ `None`（调用方映射成 unknown_thread）。
    #[test]
    fn unknown_thread_returns_none() {
        let (_d, s) = store();
        assert!(
            s.read_items_page("nope", &ReadItemsQuery::default())
                .unwrap()
                .is_none()
        );
    }
}

#[cfg(test)]
mod compact_tool_calls_tests {
    use super::*;
    use crate::protocol::{Item, ToolStatus};
    use serde_json::json;

    fn tool_call(input: serde_json::Value, result: Option<String>) -> Item {
        Item::ToolCall {
            id: "t-1".into(),
            call_id: "c-1".into(),
            name: "write".into(),
            input,
            status: ToolStatus::Completed,
            result,
            images: Vec::new(),
            truncated: false,
        }
    }

    // ---- `truncate_utf8`：绝不在多字节字符中间切 ------------------------

    #[test]
    fn truncate_utf8_never_splits_a_multibyte_char() {
        // 「内」是 3 字节。上限 4 若直接 `&s[..4]` 会 panic，必须退到边界 3。
        let s = "内内内内";
        let cut = truncate_utf8(s, 4);
        assert_eq!(cut, "内");
        assert!(s.is_char_boundary(cut.len()));
        assert!(cut.len() <= 4);
    }

    #[test]
    fn truncate_utf8_returns_the_input_when_it_already_fits() {
        assert_eq!(truncate_utf8("abc", 3), "abc");
        assert_eq!(truncate_utf8("abc", 99), "abc");
        // 边界正好落在字符尾：不必退。
        assert_eq!(truncate_utf8("内", 3), "内");
    }

    // ---- `compact_tool_call_item`：四条判据 -----------------------------

    #[test]
    fn a_large_result_is_truncated_at_a_char_boundary_and_flagged() {
        // 「内」3 字节：阈值 2048 不是 3 的倍数，所以这里必然触发「退到字符边界」
        // 那条路径——正是中文 tool 输出会走的路。
        let big = "内".repeat(1000); // 3000 bytes
        let out = compact_tool_call_item(tool_call(json!({}), Some(big.clone())));
        let Item::ToolCall {
            result, truncated, ..
        } = out
        else {
            panic!("expected a toolCall");
        };
        let result = result.expect("result must stay Some when it was Some");
        assert!(result.len() <= COMPACT_TOOL_RESULT_MAX_BYTES, "{result:?}");
        assert!(
            result.len() > COMPACT_TOOL_RESULT_MAX_BYTES - 4,
            "只该丢零头"
        );
        assert!(big.starts_with(&result), "必须保留开头而不是中间一段");
        assert!(result.chars().all(|c| c == '内'), "不得切出半个字符");
        assert!(truncated);
    }

    #[test]
    fn a_large_input_object_keeps_only_the_summary_keys() {
        // `write` 的典型形状：`path` 是摘要，`content` 才是洪水。
        let out = compact_tool_call_item(tool_call(
            json!({
                "path": "notes/报告.md",
                "content": "内".repeat(20_000),
                "unrelated": [1, 2, 3],
            }),
            None,
        ));
        let Item::ToolCall {
            input, truncated, ..
        } = out
        else {
            panic!("expected a toolCall");
        };
        assert_eq!(input["path"], json!("notes/报告.md"), "摘要键必须原样保留");
        assert!(input.get("content").is_none(), "正文键必须被剔除: {input}");
        assert!(
            input.get("unrelated").is_none(),
            "不在白名单里的键一律剔除: {input}"
        );
        assert!(truncated);
        assert!(
            serde_json::to_string(&input).unwrap().len() < COMPACT_TOOL_INPUT_MAX_BYTES,
            "压缩后必须真的变小"
        );
    }

    #[test]
    fn a_long_summary_value_is_itself_truncated() {
        // 白名单键也可能很长（一条超长命令、一个长正则）。它们只留在卡片标题
        // 一行里，所以按更小的摘要上限截断。
        let long_cmd = "x".repeat(4000);
        let out = compact_tool_call_item(tool_call(
            json!({ "command": long_cmd, "content": "y".repeat(4000) }),
            None,
        ));
        let Item::ToolCall { input, .. } = out else {
            panic!("expected a toolCall");
        };
        let cmd = input["command"].as_str().unwrap();
        assert_eq!(cmd.len(), COMPACT_SUMMARY_VALUE_MAX_BYTES);
    }

    #[test]
    fn a_large_non_object_input_becomes_a_truncated_string() {
        let out = compact_tool_call_item(tool_call(json!("z".repeat(5000)), None));
        let Item::ToolCall {
            input, truncated, ..
        } = out
        else {
            panic!("expected a toolCall");
        };
        let text = input
            .as_str()
            .expect("non-object input collapses to a string");
        assert!(
            text.len() <= COMPACT_SUMMARY_VALUE_MAX_BYTES + 2,
            "含引号: {text}"
        );
        assert!(truncated);
    }

    #[test]
    fn a_small_tool_call_is_returned_byte_for_byte() {
        // 这条是向后兼容的核心：小 toolCall 连 `truncated` 键都不许出现。
        let out = compact_tool_call_item(tool_call(
            json!({ "command": "ls -la" }),
            Some("total 0".into()),
        ));
        let json = serde_json::to_string(&out).unwrap();
        assert!(
            !json.contains("truncated"),
            "未截断的条目绝不能序列化出 truncated 键: {json}"
        );
        assert!(json.contains("ls -la"));
        assert!(json.contains("total 0"));
    }

    #[test]
    fn non_tool_items_pass_through_untouched() {
        let item = Item::AgentMessage {
            id: "a-1".into(),
            text: "内".repeat(5000),
        };
        let json = serde_json::to_string(&compact_tool_call_item(item.clone())).unwrap();
        assert_eq!(json, serde_json::to_string(&item).unwrap());
    }

    #[test]
    fn an_already_truncated_item_keeps_its_flag() {
        // 幂等性：压缩一个 `truncated: true` 的小条目不能把标记抹掉，否则客户端
        // 会以为手里的仍是全文、不再去 `thread/readItem` 取。
        let mut item = tool_call(json!({ "path": "a" }), None);
        if let Item::ToolCall { truncated, .. } = &mut item {
            *truncated = true;
        }
        let out = compact_tool_call_item(item);
        assert!(matches!(
            out,
            Item::ToolCall {
                truncated: true,
                ..
            }
        ));
    }
}
