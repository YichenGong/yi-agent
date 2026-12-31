//! `turn/*` 域的 RPC 处理函数。
//!
//! 从 `server.rs` 的 `serve()` dispatch 逐字搬出(Task 3 batch 2)。轮次启动/中断/中途追加;`turn/start` 仍委托带帧的 `start_turn_core`(顺序与抽取前一致,故该 helper 留在 server.rs)。
//!
//! 臂体保持原样,只有两处改名:主循环局部量改走 [`AppState`] 字段(`hub` ->
//! `state.hub` 等;字段本身已是引用,故冗余的 `&` 一并去掉),以及 `continue`
//! 换成 `return Ok(Flow::Continue)`——后者的语义由 `serve()` 翻回 `continue`,
//! 与搬移前逐字一致。

use serde_json::json;

use crate::protocol::{Notification, RequestEnvelope, RequestId, RpcError, TurnInterjectResult};
use crate::rpc::{AppState, Flow};
use crate::server::{require_thread_id, start_turn_core, store_lookup, write_notification};
use crate::session::InterjectionRequest;

/// 处理本域的一个 RPC 请求。
///
/// 返回 [`Flow::Continue`] 表示「本域已应答,主循环回到下一轮」(等价于搬移前臂
/// 里的 `continue`);[`Flow::Unknown`] 表示方法不在本域内,交回 `serve()` 的原始
/// dispatch(走既有的 `method_not_found`),响应形状与搬移前一致。
pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "turn/start" => {
            // 客户端可携带它以为的上下文锚点（spec §7.1）。仅当携带时校验：
            // 桌面/老客户端不带 ⇒ 逐字节零回归。
            if let Some(anchor) = req.params.get("contextAnchor")
                && let Some(thread_id) = req.params.get("threadId").and_then(|v| v.as_str())
            {
                let store = store_lookup(state.threads, state.workspaces, state.cfg, thread_id);
                let current_epoch = store
                    .load(thread_id)
                    .ok()
                    .flatten()
                    .map(|l| l.meta.content_epoch);
                let claimed_epoch = anchor.get("contentEpoch").and_then(|v| v.as_u64());
                // 世代不符 ⇒ 客户端持有的是服务端不存在的内容。
                let epoch_stale = matches!(
                    (claimed_epoch, current_epoch),
                    (Some(c), Some(cur)) if c != cur
                );
                // 锚点已不在日志中 ⇒ 同样结构性不一致。
                // **落后于末条不算失效**：那是两端并存的正常形状。
                let anchor_gone = match anchor.get("lastItemId").and_then(|v| v.as_str()) {
                    Some(a) => !store.contains_item_id(thread_id, a).unwrap_or(false),
                    None => false,
                };
                if epoch_stale || anchor_gone {
                    state
                        .err(id.clone(), RpcError::stale_context(thread_id))
                        .await?;
                    return Ok(Flow::Continue);
                }
            }
            // 缺 threadId：交给 `prepare_turn_core` 统一报错。
            // 校验 / 占 `active_turn_id` / turn/started / Running 状态 /
            // 响应 / 投递 prompt 全在 start_turn_core 内,顺序与抽取前一致;
            // `Ok(None)` 表示已写过错误响应,这里 continue。
            // 投递前记下目标 thread id:成功之后要用它清熔断计数(用户主动发
            // 一轮 = 本轮自动交互到此为止)。缺 threadId 时 `start_turn_core`
            // 会自己报错,这里取到 `None` 就不做任何重置。
            let user_turn_thread = req
                .params
                .get("threadId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            // 实时预览台防丢代码护栏（spec §3.2 / §3.3）：若该会话正停在历史快照上，
            // 先还原工作区到 LIVE 最新态，再启动这一轮——确保 AI 永远基于最新代码
            // 继续开发，不会在旧快照上覆盖最新成果。
            //
            // 放在 `start_turn_core` 之前（它才会投递 prompt、真正开跑）。
            //
            // **不受 `preview_enabled()` 门控**：曾经倒带过、随后关掉开关的会话
            // （包括当前没被选中的其它会话）也必须在下一次发消息前回到 LIVE，
            // 否则面板已卸载、再没有「回到 LIVE」按钮，工作区会永久卡在旧快照上。
            // 无 manifest 时 `ensure_live_head()` 在第一次 `exists()` 就返回，不建
            // 任何目录，故开关关着且从未用过的会话仍是零副作用。
            //
            // 磁盘 I/O 走 `spawn_blocking`（spec §3.7）。失败只记警告、不阻断
            // 这一轮：还原失败不该把用户的对话挡在门外。
            if let Some(thread_id) = &user_turn_thread {
                let store = store_lookup(state.threads, state.workspaces, state.cfg, thread_id);
                let storage_root = crate::server::instance_home_dir();
                let preview_store = store.preview_store(thread_id, &storage_root);
                match tokio::task::spawn_blocking(move || preview_store.ensure_live_head()).await {
                    Ok(Ok(_restored)) => {}
                    Ok(Err(err)) => {
                        tracing::warn!(
                            thread_id = %thread_id,
                            %err,
                            "preview ensure_live_head before turn failed"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            thread_id = %thread_id,
                            %err,
                            "preview ensure_live_head task failed"
                        );
                    }
                }
            }
            if start_turn_core(
                state.threads,
                state.pending_activation,
                state.uploads,
                state.hub,
                state.client,
                &req.params,
                id,
                // 用户发图的编码上限取**实时**设置：设置页刚保存的 512 必须从
                // 下一轮起生效，不能等会话重建。
                crate::server::turn::resolve_max_image_dimension(state.live_settings, state.cfg),
            )
            .await?
            .is_none()
            {
                return Ok(Flow::Continue);
            }
            // 成功投递后清理计数。用落盘 meta 判定角色(组长 ⇒ 清整个项目,
            // 普通会话 ⇒ 只清自己);meta 读不到时 fail-closed 不清(见 helper)。
            if let Some(thread_id) = user_turn_thread {
                let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
                crate::server::driver::lead::reset_for_user_turn(
                    &store,
                    &store.project_key(),
                    &thread_id,
                    state.lead_exchange_guard,
                );
                // 用户在本会话发起新一轮 = 介入,清掉互聊熔断里所有含本会话的
                // 会话对计数,让自动交互可以重新开始。
                state.peer_exchange_guard.reset_thread(&thread_id);
            }
        }
        "turn/interrupt" => {
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            let Some(session) = state.threads.get(&thread_id) else {
                state.err(id, RpcError::unknown_thread(&thread_id)).await?;
                return Ok(Flow::Continue);
            };
            let already_idle = match session.active_turn_id.clone() {
                Some(turn_id) => match session.interrupt_tx.try_send(turn_id) {
                    Ok(()) => false,
                    // driver 已退出:它再也不会为这一轮发 `turn/completed`,如实告诉
                    // 客户端「已经空闲」,否则前端的 Stop 会一直挂在 stopping 上。
                    Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                        tracing::warn!(
                            thread_id = %thread_id,
                            "turn/interrupt: driver channel closed; reporting alreadyIdle"
                        );
                        true
                    }
                    // 队列已满(已有 8 条未消费):不能谎称已投递,让客户端退出
                    // stopping 并允许重试。
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                        state
                            .err(
                                id,
                                RpcError::internal("interrupt queue full; retry shortly"),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                },
                // 没有活跃轮 = 这一轮已经结束了,本地的 Stop 是**过期状态**。
                // 只回空 `ok {}` 的话,前端无从分辨「已取消」与「本来就没在跑」:
                // `turnActive` 只由 `turn/started` / `turn/completed` 翻转,一旦
                // 后者丢失(出站队列被逐字流灌满),那枚 Stop 就永久卡住,每次点击
                // 都在这里空转。显式回一个标志,让客户端能就地清掉它。
                None => true,
            };
            state.ok(id, json!({ "alreadyIdle": already_idle })).await?;
        }
        "turn/interject" => {
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            let (display_text, _paths, links) =
                crate::attachments::parse_input_with_links(&req.params);
            if display_text.trim().is_empty() {
                state
                    .err(id, RpcError::invalid_params("missing or empty input text"))
                    .await?;
                return Ok(Flow::Continue);
            }
            // 送模型的是按位置重写成 Markdown 的那一份;回显用原话与链接区间。
            let text = crate::inline_links::rewrite_links_for_prompt(&display_text, &links);
            // 单值 `active_turn_id` 决定了"往哪一轮追加":没有活跃 turn
            // 就没有可并入的上下文,返回 -32013 让客户端改走 turn/start。
            let (tx, turn_id) = {
                let Some(session) = state.threads.get(&thread_id) else {
                    state.err(id, RpcError::unknown_thread(&thread_id)).await?;
                    return Ok(Flow::Continue);
                };
                match session.active_turn_id.clone() {
                    Some(turn_id) => (session.interject_tx.clone(), turn_id),
                    None => {
                        state.err(id, RpcError::not_running()).await?;
                        return Ok(Flow::Continue);
                    }
                }
            };
            let interjection_id = format!("interject-{}-{}", turn_id, uuid::Uuid::new_v4());
            if tx
                .send(InterjectionRequest {
                    turn_id: turn_id.clone(),
                    interjection_id: interjection_id.clone(),
                    text,
                    display_text,
                    links,
                    fallback_to_new_turn: false,
                    counted: false,
                })
                .await
                .is_err()
            {
                // driver 已退出:没有接收方,按"没有活跃 turn"报。
                state.err(id, RpcError::not_running()).await?;
                return Ok(Flow::Continue);
            }
            // 中途追加也是「用户输入」：让这条会话立刻排到侧栏最前。
            //
            // 这条路径**不发 `turn/started`**（不开新轮，只是往在途回合里追加），
            // 故前端那两处刷新触发都覆盖不到它——排序信号只能由服务端在这里落盘，
            // 并在成功后广播 `thread/listChanged`，让其他端/后台槽位也立刻重拉列表。
            // 失败不写：`send` 已经失败说明 driver 不在了，这一句没有送达。
            let mut input_marked = false;
            if let Some(session) = state.threads.get(&thread_id) {
                match session.store.mark_input(&thread_id) {
                    Ok(Some(_)) => input_marked = true,
                    Ok(None) => {}
                    Err(e) => {
                        eprintln!(
                            "[app-server] failed to record last_input_at for {thread_id}: {e}"
                        );
                    }
                }
            }
            if input_marked {
                let _ = write_notification(state.hub, &Notification::ListChanged {}).await;
            }
            state
                .ok(
                    id,
                    serde_json::to_value(TurnInterjectResult {
                        turn_id,
                        interjection_id,
                    })
                    .unwrap_or(serde_json::Value::Null),
                )
                .await?;
        }
        // 域内兜底:本模块只实现上面列出的方法。若 `domain_for` 把别的同前缀
        // 方法也划给本域,交回 `serve()` 原始 dispatch,而不是在这里自行编造响应。
        _ => return Ok(Flow::Unknown),
    }
    // 臂体走完而**没有** `continue` 的路径,在搬移前同样落到本轮 dispatch 的
    // 末尾、回到主循环下一轮 —— 即与 `continue` 等价,故统一在此收束。
    Ok(Flow::Continue)
}
