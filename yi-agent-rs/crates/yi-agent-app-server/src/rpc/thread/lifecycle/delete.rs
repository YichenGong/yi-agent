//! 拆除类会话操作：`thread/delete`、`thread/fork`、`thread/clear`（wave2 C3d）。
//!
//! 从 `rpc/thread/mod.rs` 的 `handle()` 逐字搬出。

use crate::protocol::{Notification, RequestEnvelope, RequestId, RpcError, Scope, ThreadStatus};
use crate::rpc::{AppState, Flow};
use crate::server::{
    PersistWait, ThreadCancelOutcome, cancel_thread_children, detach_unused_runtimes,
    interrupt_and_wait_for_persist, interrupt_and_wait_for_persist_within, require_thread_id,
    stop_thread_watches, store_lookup, thread_cwd, worktree_json, write_notification,
};
use crate::session::SessionCommand;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::oneshot;

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "thread/delete" => {
            // 与 `thread/rename` / `thread/setModel` 同档:Control 起。
            // Observe 是掩码级只读视图,不得删除会话。
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            let force = req
                .params
                .get("force")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            // 删除成功后要清该会话的熔断计数;project_key 在删之前算好
            // (删完之后 store 仍在,但这一份快照更省一次反推)。
            let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
            let project_key = store.project_key();
            let mut ctx = ThreadLifecycleCtx {
                threads: state.threads,
                pending_activation: state.pending_activation,
                process_watches: state.process_watches,
                children_watches: state.children_watches,
                trace_watches: state.trace_watches,
                runtimes: state.runtimes,
                thread_roots: state.thread_roots,
                turn_rx: state.turn_rx,
                uploads: state.uploads,
                workspaces: state.workspaces,
                live_side_parents: state.live_side_parents,
                side_bridge: state.side_bridge,
                cfg: state.cfg,
            };
            match delete_thread_core(&mut ctx, &thread_id, force).await {
                Ok(DeleteOutcome::NeedsConfirmation { children, worktree }) => {
                    let mut payload = json!({
                        "status": "needs_confirmation",
                        "active_children": children,
                    });
                    if let Some(worktree) = worktree {
                        payload["worktree"] = worktree;
                    }
                    state.ok(id, payload).await?;
                }
                Ok(DeleteOutcome::Deleted { worktree_failure }) => {
                    // 只有"被承诺会删、且确实没删成"才带字段；普通会话（reclaim=None）、
                    // Keep、以及删除成功一律仍是空成功体，既有形状零变化。
                    let body = match worktree_failure {
                        Some(worktree) => json!({ "worktree": worktree }),
                        None => json!({}),
                    };
                    // 会话已不存在:残留的熔断计数只会在 id 复用时变成幽灵配额。
                    state
                        .lead_exchange_guard
                        .reset_thread(&project_key, &thread_id);
                    // 会话已不存在:互聊熔断里残留的计数同样会在 id 复用时变成
                    // 幽灵配额,一并清掉。
                    state.peer_exchange_guard.reset_thread(&thread_id);
                    // 快照缓存与磁盘目录一起清（spec §3.10）：留着它们会让同 id 新建
                    // 的会话带着上一份 manifest 开局。必须在回响应**之前**做完——
                    // 客户端看到「删除成功」就该意味着磁盘上真的没有残留了。
                    // 删除是同步 `remove_dir_all`，故走阻塞线程池；失败只在
                    // `purge_preview_store` 内部告警，不影响已成功的会话删除。
                    let storage_root = crate::server::instance_home_dir();
                    let store = Arc::clone(&store);
                    let tid = thread_id.clone();
                    if let Err(error) = tokio::task::spawn_blocking(move || {
                        store.purge_preview_store(&tid, &storage_root);
                    })
                    .await
                    {
                        tracing::warn!(
                            thread_id = %thread_id,
                            %error,
                            "preview purge task failed"
                        );
                    }
                    state.ok(id, body).await?;
                    // 真正删掉了才广播。被拒绝的删除（scope / 缺 threadId / 未知会话 /
                    // `needs_confirmation` / 中断或删盘失败）都走不到这里。
                    let _ = write_notification(state.hub, &Notification::ListChanged {}).await;
                }
                Err(error) => {
                    state.err(id, error).await?;
                }
            }
        }
        "thread/fork" => {
            // 与 `thread/rename` / `thread/delete` 同档：Control 本就能
            // `thread/start` + `turn/start`，单开此门不扩大能力面。
            if !state.require_scope(&id, Scope::Control).await? {
                return Ok(Flow::Continue);
            }
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            // 冷会话必须能 fork：复制一个旧会话去分支正是主要用法，所以不能
            // 只看 `state.threads`，要走 store_lookup。
            let store = store_lookup(state.threads, state.workspaces, state.cfg, &thread_id);
            let in_memory = state.threads.contains_key(&thread_id);
            if !in_memory && !store.exists(&thread_id) {
                state.err(id, RpcError::unknown_thread(&thread_id)).await?;
                return Ok(Flow::Continue);
            }

            // 运行中一律拒绝，且必须在任何磁盘动作之前：复制到半轮会产生一个
            // 结尾停在裸 tool_use 上的坏副本。判据与 `power_busy::local_busy`
            // 同一形状：有活跃 turn，或状态不是 Idle（含 awaiting_approval）。
            if let Some(session) = state.threads.get(&thread_id) {
                let status = *session
                    .status
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if session.active_turn_id.is_some() || !matches!(status, ThreadStatus::Idle) {
                    state
                        .err(id, RpcError::turn_in_progress(&thread_id))
                        .await?;
                    return Ok(Flow::Continue);
                }
            }

            // 目录没了就没法写出一个能打开的会话：明确报错，而不是让它落盘之后
            // 才在 resume 阶段失败。口径对齐 `thread/resume` 的同款检查。
            let Some(cwd) = thread_cwd(state.threads, state.workspaces, state.cfg, &thread_id)
            else {
                state.err(id, RpcError::unknown_thread(&thread_id)).await?;
                return Ok(Flow::Continue);
            };
            if !cwd.is_dir() {
                state
                    .err(
                        id,
                        RpcError::invalid_params(format!(
                            "working directory no longer exists: {}",
                            cwd.display()
                        )),
                    )
                    .await?;
                return Ok(Flow::Continue);
            }

            let new_id = format!("thread-{}", uuid::Uuid::new_v4());
            match store.fork_thread(&thread_id, &new_id) {
                Ok(created) => {
                    // 标题从落盘的 meta 回读：`fork_thread` 已经算好（含无标题时的
                    // 兜底派生），这里再推导一遍只会两处规则漂移。
                    let title = store
                        .read_meta(&created)
                        .ok()
                        .flatten()
                        .and_then(|m| m.title);
                    state
                        .ok(id, json!({ "thread_id": created, "title": title }))
                        .await?;
                    // 新分叉会话以 Idle 落盘、不广播 `thread/started`（它没起
                    // session），故只有这一条提示能让其它端把它拉进列表。
                    let _ = write_notification(state.hub, &Notification::ListChanged {}).await;
                }
                // `WouldBlock` 时 message 已是 `ThreadBusy` 的中文（「会话 X 正被
                // 另一个 yi-agent 实例使用」），原样上抛，客户端不必再翻译。
                Err(e) => {
                    state.err(id, RpcError::internal(e.to_string())).await?;
                }
            }
        }
        "thread/clear" => {
            let Some(thread_id) =
                require_thread_id(state.hub, state.client, &req.params, id.clone()).await?
            else {
                return Ok(Flow::Continue);
            };
            let Some(session) = state.threads.get(&thread_id) else {
                state.err(id, RpcError::unknown_thread(&thread_id)).await?;
                return Ok(Flow::Continue);
            };
            // 清空跑在半个 turn 上会产出不自洽的历史，直接拒绝。
            if session.active_turn_id.is_some() {
                state
                    .err(id, RpcError::turn_in_progress(&thread_id))
                    .await?;
                return Ok(Flow::Continue);
            }
            // 旁支父屏障:清空会抹掉父历史,正在跑的旁支必须随之销毁,且清空期间
            // 不得有新的 `side/open` 读到半清空的历史。拒绝路径(未知会话 /
            // 运行中)在 guard 之前,故 guard 只保护真正的清空动作。
            let side_guard = state
                .side_bridge
                .begin_parent_change(
                    &thread_id,
                    yi_agent_runtime::side_conversation::CloseReason::ParentCleared,
                )
                .await;
            let (reply_tx, reply_rx) = oneshot::channel();
            if session
                .session_tx
                .send(SessionCommand::Clear { reply: reply_tx })
                .await
                .is_err()
            {
                state
                    .err(id, RpcError::internal("thread driver is gone"))
                    .await?;
                return Ok(Flow::Continue);
            }
            match reply_rx.await {
                Ok(Ok(())) => {
                    // 清空成功才摘活跃父句柄:失败路径(早返回 / 驱动报错)让 guard
                    // Drop 回滚,活跃父表保持原样,父会话仍可开旁支。
                    state.live_side_parents.map(|live| live.remove(&thread_id));
                    side_guard.commit();
                    state
                        .ok(
                            id,
                            serde_json::to_value(crate::protocol::ThreadClearResult {})
                                .unwrap_or(serde_json::Value::Null),
                        )
                        .await?
                }
                Ok(Err(message)) => state.err(id, RpcError::internal(message)).await?,
                Err(_) => {
                    state
                        .err(id, RpcError::internal("thread driver dropped"))
                        .await?
                }
            }
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

/// `delete_thread_core` / `close_thread_runtime` 需要的宿主局部量。
///
/// 单独成结构体而不是收 `&mut AppState`:两个 helper 的调用方不止 RPC 臂,主循环
/// 的组长动作分支也要用,而那里没有 `AppState`(它是按请求现造的)。字段全是
/// 主循环的独占局部量,故仍按 `&mut` 借用,串行语义不变。
pub(crate) struct ThreadLifecycleCtx<'a> {
    pub(crate) threads: &'a mut std::collections::HashMap<String, crate::session::ThreadSession>,
    pub(crate) pending_activation: &'a mut std::collections::HashMap<
        String,
        Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    >,
    pub(crate) process_watches:
        &'a mut std::collections::HashMap<String, crate::server::ProcessWatch>,
    pub(crate) children_watches:
        &'a mut std::collections::HashMap<String, crate::server::ChildrenWatch>,
    pub(crate) trace_watches: &'a mut std::collections::HashMap<String, crate::server::TraceWatch>,
    pub(crate) runtimes: &'a crate::server::ProjectRuntimes,
    pub(crate) thread_roots: &'a crate::server::ThreadRoots,
    pub(crate) turn_rx: &'a mut tokio::sync::mpsc::Receiver<crate::server::TurnEvent>,
    pub(crate) uploads: &'a mut crate::image_upload::UploadRegistry,
    pub(crate) workspaces: &'a Arc<crate::workspace_index::WorkspaceIndex>,
    pub(crate) live_side_parents: Option<&'a Arc<crate::side_conversation::LiveSideParents>>,
    /// 旁支父屏障:删除前 `begin_parent_change`,删成功后 `commit`。
    pub(crate) side_bridge: &'a crate::side_conversation::SideAppBridge,
    pub(crate) cfg: &'a yi_agent_runtime::config::RuntimeConfig,
}

/// `delete_thread_core` 的结论。
///
/// 成功路径的两种结论:**需确认**(未 force 且有子代理/破坏性 worktree,什么都没动)、
/// **已删除**(成功,可能带 worktree 处置失败的回执)。失败(中断或删盘)走 `Err(RpcError)`,
/// 由 RPC 臂原样上送。抽成枚举而不是 `Value` 是为了让 `lead_delete_thread` 也能复用
/// 同一段逻辑,而不必读 RPC 的 JSON 形状。
pub(crate) enum DeleteOutcome {
    NeedsConfirmation {
        children: usize,
        worktree: Option<serde_json::Value>,
    },
    Deleted {
        worktree_failure: Option<serde_json::Value>,
    },
}

/// 删除一个会话的完整落盘/运行态流程,供 `thread/delete` RPC 与 `lead_delete_thread`
/// 共用。
///
/// 顺序是硬约束:**先中断活跃轮并等 driver 落盘,再删磁盘文件**。反过来的话,
/// driver 的 `append_turn`(`create(true)`)会把 `<id>.jsonl` 复活,删除后
/// `store.exists` 仍为真、`thread/resume` 能把已删 thread 拉回。
///
/// `force` 时真的回收子代理,不返回「需确认」;否则活跃子代理或破坏性 worktree
/// 处置先问一句,未确认就什么都不动。
pub(crate) async fn delete_thread_core(
    ctx: &mut ThreadLifecycleCtx<'_>,
    thread_id: &str,
    force: bool,
) -> Result<DeleteOutcome, RpcError> {
    // 优先用内存中该 thread 的权威 store(与其 driver 共享 lock),
    // 冷 thread 才按全局索引 / cfg.workdir 定位;存在性与删除都
    // 作用在该 thread 的真实目录上。
    let thread_store = store_lookup(ctx.threads, ctx.workspaces, ctx.cfg, thread_id);
    let in_memory = ctx.threads.contains_key(thread_id);
    let on_disk = thread_store.exists(thread_id);
    if !in_memory && !on_disk {
        return Err(RpcError::unknown_thread(thread_id));
    }
    // 删除前先问一句:这个会话还有子代理在跑吗?要问在中断 turn
    // 之前——被拒的前提是不该动它分毫。子代理跑在项目 daemon 里,
    // 对话文件不是它的权威,只删文件会把它留在无人可见的地方继续跑。
    // force=true 才真的回收,由客户端在用户确认后携带。
    //
    // 卡片会话的 worktree 判定：只读会话自带 meta，不碰插件。
    // 顺手把 driver_project 拷到局部变量：会话文件随后即被删除，
    // 到执行删除时再读只会失败，故必须在此刻留下。
    //
    // 用 `read_meta` 而不是 `load`：这里只要 meta 的三个字段，
    // 而 `load` 会把整份对话 jsonl 解析一遍（主循环上的无谓阻塞 IO）。
    // 计数语义不变：`load` 在 meta 缺失
    // 时走 `rebuild_meta`，其对 `driver_ref` / `driver_project` 都填
    // `None`，与 `read_meta` 返回 `None` 落到同一分支。
    // `read_meta` 是同步文件 IO，`decide` 还会起多条 git 子进程（status /
    // worktree list / merge-base ...）：一并放进阻塞线程池，主循环不被 IO 钉住。
    let (driver_project, reclaim) = {
        let store = Arc::clone(&thread_store);
        let tid = thread_id.to_string();
        match tokio::task::spawn_blocking(move || match store.read_meta(&tid) {
            Ok(Some(meta)) => {
                let driver_project = meta.driver_project.clone();
                let reclaim = crate::worktree_reclaim::decide(
                    meta.driver_ref.as_deref(),
                    meta.driver_project.as_deref(),
                    Path::new(&meta.cwd),
                );
                (driver_project, reclaim)
            }
            _ => (None, crate::worktree_reclaim::WorktreeReclaim::None),
        })
        .await
        {
            Ok(pair) => pair,
            Err(error) => {
                // 判定阶段还什么都没动：如实报错，会话原样保留。
                let mut rpc_error =
                    RpcError::internal(format!("worktree reclaim decision task failed: {error}"));
                rpc_error.data = Some(json!({"retryable":true,"sessionRetained":true}));
                return Err(rpc_error);
            }
        }
    };
    // 「需确认」= 有活跃子代理（既有）或 worktree 处置为破坏性/硬保留（新）。
    let children = if force {
        None
    } else {
        match cancel_thread_children(ctx.runtimes, ctx.threads, thread_id, false).await {
            Ok(ThreadCancelOutcome::NeedsConfirmation(count)) => Some(count),
            // 无事可取消时按 0 处理，交给 worktree 判定决定是否确认。
            Ok(ThreadCancelOutcome::Cancelled(_)) => Some(0),
            // 查询失败（如会话不在内存）按 0 处理，但照旧记日志——与既有行为一致。
            Err(cause) => {
                eprintln!("[app-server] could not cancel subagents for {thread_id}: {cause}");
                Some(0)
            }
        }
    };
    let worktree_needs_confirm = matches!(
        reclaim,
        crate::worktree_reclaim::WorktreeReclaim::DestructiveDelete { .. }
            | crate::worktree_reclaim::WorktreeReclaim::Keep { .. }
    );
    if !force && (children.unwrap_or(0) > 0 || worktree_needs_confirm) {
        return Ok(DeleteOutcome::NeedsConfirmation {
            children: children.unwrap_or(0),
            worktree: worktree_json(&reclaim),
        });
    }
    // 旁支父屏障:在真正拆除父会话之前先拿到它。它会先把该父下的活旁支
    // 排空销毁、把父槽位置为 `ParentChanging`(阻断并发的 `side/open`),
    // 并且只有删除成功后 `commit()` 才解除。删除失败(任一早返回)时
    // guard 随作用域 Drop,自动回滚——父会话仍可再开旁支。
    let side_guard = ctx
        .side_bridge
        .begin_parent_change(
            thread_id,
            yi_agent_runtime::side_conversation::CloseReason::ParentDeleted,
        )
        .await;
    if force {
        // force 下真的回收子代理（既有语义）。
        match cancel_thread_children(ctx.runtimes, ctx.threads, thread_id, true).await {
            Ok(ThreadCancelOutcome::Cancelled(cancelled)) if cancelled > 0 => {
                eprintln!("[app-server] cancelled {cancelled} subagent task(s) for {thread_id}");
            }
            Err(cause) => {
                eprintln!("[app-server] could not cancel subagents for {thread_id}: {cause}")
            }
            _ => {}
        }
    }
    // 活跃 thread:先中断,再等 driver 落盘完成才删文件。若像旧
    // 实现那样在 driver 落盘前就删文件,driver 的 `append_turn`
    // (`create(true)`)会把 `<id>.jsonl` 复活,导致删除后
    // `store.exists` 仍为真、`thread/resume` 能把已删 thread 拉回。
    // 故复用 resume 的等待模式,等落盘后再删。
    let paused_writer =
        match interrupt_and_wait_for_persist(ctx.threads, ctx.turn_rx, thread_id).await {
            Ok(paused) => paused,
            Err(error) => {
                let mut rpc_error = RpcError::internal(error);
                rpc_error.data = Some(json!({"retryable":true,"sessionRetained":true}));
                return Err(rpc_error);
            }
        };
    if let Err(error) = thread_store.delete(thread_id) {
        return Err(RpcError::internal(format!(
            "failed to delete thread files: {error}; session retained"
        )));
    }
    // 会话文件已摘除：反向索引条目同步失效（否则下次冷定位会先命中失效条目
    // 再回落慢路径，白做一次 stat）。
    crate::server::thread_index::unregister_thread_dir(thread_id);
    if let Some(paused) = paused_writer {
        paused.stop();
    }
    // 落盘已结束:现在从内存移除(drop prompt_tx 让 driver 收尾)并删文件。
    let removed_session = ctx.threads.remove(thread_id);
    if let Some(session) = &removed_session {
        // 保险：正常情况下 driver 已在本轮中断里收尾；这里再投递一次，
        // 避免等待路径失败时残留的 turn 仍持有进程。
        session.request_cancel_active_turn();
    }
    ctx.pending_activation.remove(thread_id);
    // End this conversation's own root before the shared binding is
    // considered for detach: the root is per conversation, the
    // binding is per project and outlives any single conversation.
    if let Some(root) = ctx
        .thread_roots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(thread_id)
    {
        root.detach();
    }
    stop_thread_watches(
        thread_id,
        ctx.trace_watches,
        ctx.children_watches,
        ctx.process_watches,
    )
    .await;
    // 会话已从活表移除：若没有其它 thread 共享同一 ProcessManager/McpManager，
    // 显式关闭它们（5s 有界），回收该会话管理的 Kill 进程与 MCP 子进程。
    if let Some(session) = &removed_session {
        crate::session::close_removed_session(session, ctx.threads).await;
    }
    let live_cwds = ctx
        .threads
        .values()
        .map(|session| session.cwd.clone())
        .collect::<Vec<_>>();
    detach_unused_runtimes(ctx.runtimes, &live_cwds);
    // 会话已删：成员表不能留悬空 id（spec「不变量 2」）。失败只记日志——
    // 会话删除本身已经成功，不该因为一次分组清理写失败而回滚。
    if let Some(cwd) = thread_store.root().parent().and_then(|p| p.parent())
        && let Err(e) = crate::group_store::remove_thread(cwd, thread_id)
    {
        eprintln!("[app-server] could not prune {thread_id} from groups: {e}");
    }
    // 收走该会话的附件:与 thread 文件同一生命周期。放在 delete
    // 之后(driver 已结束落盘),避免竞态——工作区被挪走时
    // `remove_attachments` 尽力而为,不让删除失败。这里拿不到
    // cwd(见 `detach_unused_runtimes` 的注释:不为它改
    // `store_lookup` 签名),故由 store 的 root
    // (`<cwd>/.yi-agent/threads`)上溯两级得到工作区。
    if let Some(cwd) = thread_store.root().parent().and_then(|p| p.parent()) {
        crate::attachments::remove_attachments(cwd, thread_id);
    }
    // 上传登记表也随 thread 一起 prune：否则一条 `Committed`
    // 记录会活到 10 分钟 TTL，让被删 thread 的 `uploadId` 仍能
    // 反查到已被删掉的附件路径（随后 `prepare_image_file` 读空），
    // 未 commit 的 staging 槽与进程级会话名额也被死 thread 白占。
    // `drop_thread` 只需内存与每条会话已记的 staging 路径，故这里
    // 拿不到 cwd 也无妨（已落盘的附件由上面 `remove_attachments` 收）。
    ctx.uploads.drop_thread(thread_id);
    // 会话文件已摘除：按判定处置 worktree。删除失败只记日志，不阻断会话删除（D9）。
    // driver_project 已在进分支时留好——此处绝不能再 load（会话文件已不存在）。
    // 但失败这件事本身必须回报：用户刚被告知该 worktree 会被删掉，此刻会话
    // 已摘除、应用内再也删不掉它，又按 D10 让卡片上的 thread_id 悬空——
    // 若默默失败，worktree 就无声滞留、用户永远看不见。故除宿主日志外，
    // 把这一次"该删却没删成"如实回给客户端（失败才现身，成功仍为空）。
    let mut worktree_failure: Option<serde_json::Value> = None;
    if let (
        crate::worktree_reclaim::WorktreeReclaim::Delete { path }
        | crate::worktree_reclaim::WorktreeReclaim::DestructiveDelete { path, .. },
        Some(project),
    ) = (&reclaim, driver_project.as_deref())
    {
        // `git worktree remove` 是子进程（带 10s 超时），同样放阻塞线程池。
        let remove_path = path.clone();
        let remove_project = project.to_string();
        let removed = tokio::task::spawn_blocking(move || {
            crate::worktree_reclaim::remove(&remove_path, Path::new(&remove_project), force)
        })
        .await
        .unwrap_or_else(|error| Err(format!("worktree remove task failed: {error}")));
        match removed {
            Ok(()) => {
                // worktree 已从磁盘删掉：同步把它从全局目录索引摘除，
                // 不再等下一次 `thread/listAll` 惰性清理。失败只记日志，
                // 不影响会话删除成功态。
                if crate::driver_worktree::is_driver_worktree(path)
                    && let Err(e) = ctx.workspaces.remove(path)
                {
                    eprintln!(
                        "[app-server] failed to prune removed worktree {} from workspace index: {e}",
                        path.display()
                    );
                }
            }
            Err(error) => {
                eprintln!("[app-server] could not remove the worktree for {thread_id}: {error}");
                worktree_failure = Some(json!({
                    "action": "remove",
                    "removed": false,
                    "path": path.to_string_lossy(),
                    "reason": error,
                }));
            }
        }
    }
    // 拆除已成功:先摘掉活跃父句柄,再解除父屏障。二者都放在成功路径上:
    // 任何一个早返回(中断失败 / 删盘失败)都走不到这里,guard 随作用域
    // Drop 回滚,而 `live_side_parents` 也保持未动——否则父会话还在,
    // 后续 `side/open` 却会走冷路径读到过期的会话。
    ctx.live_side_parents.map(|live| live.remove(thread_id));
    side_guard.commit();
    Ok(DeleteOutcome::Deleted { worktree_failure })
}

/// 关掉一个会话的**运行态**,但完整保留磁盘上的 meta 与 jsonl。
///
/// 供 `lead_close_thread` 使用(组长只关闭会话、不销毁历史)。返回关闭前该会话
/// 是否**非 Idle**——调用方据此决定是否广播 `thread/status/updated { Idle }`
/// (冷会话本来就没在跑,广播一帧 Idle 只会误导客户端)。
///
/// 与 `delete_thread_core` 的两点差别都是刻意的:
/// - **不删磁盘文件**、不摘 worktree、不清理附件/分组/上传;
/// - 中断活跃轮时带 5 秒超时保护,超时记 warn 后继续释放运行态——关闭动作跑在
///   主循环的 `select!` 分支里,在这里无限等待会把整个宿主钉住。删除路径不需要
///   该保护(`thread/delete` 的等待语义已由客户端确认流程兜底),故仍是裸等待。
///
/// 已处于冷态的同项目普通会话幂等返回 `Ok(false)`。
pub(crate) async fn close_thread_runtime(
    ctx: &mut ThreadLifecycleCtx<'_>,
    thread_id: &str,
    wait_timeout: std::time::Duration,
) -> Result<bool, String> {
    if !ctx.threads.contains_key(thread_id) {
        // 冷会话:没有运行态可释放,幂等成功。磁盘 meta/jsonl 原样保留。
        return Ok(false);
    }
    let was_busy = ctx.threads.get(thread_id).is_some_and(|session| {
        let status = *session
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        session.active_turn_id.is_some() || !matches!(status, ThreadStatus::Idle)
    });
    // 关闭前先立旁支父屏障:与删除路径同源,理由也相同——父会话的运行态马上要
    // 消失,期间的 `side/open` 不得读到即将过期的 live 源。
    let side_guard = ctx
        .side_bridge
        .begin_parent_change(
            thread_id,
            yi_agent_runtime::side_conversation::CloseReason::UserClosed,
        )
        .await;
    // 超时不是失败:关闭只释放运行态、磁盘历史原样保留,拖住落盘不该让组长
    // 关不掉一个会话。真正的失败(通道关闭 / 写入器无响应)仍然上报。
    let paused_writer = match interrupt_and_wait_for_persist_within(
        ctx.threads,
        ctx.turn_rx,
        thread_id,
        wait_timeout,
    )
    .await
    {
        PersistWait::Settled(paused) => paused,
        PersistWait::TimedOut => {
            tracing::warn!(
                thread_id,
                "timed out waiting for the thread to persist before closing; releasing runtime anyway"
            );
            None
        }
        PersistWait::Failed(error) => return Err(error),
    };
    if let Some(paused) = paused_writer {
        paused.stop();
    }
    let removed_session = ctx.threads.remove(thread_id);
    if let Some(session) = &removed_session {
        session.request_cancel_active_turn();
    }
    ctx.pending_activation.remove(thread_id);
    if let Some(root) = ctx
        .thread_roots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(thread_id)
    {
        root.detach();
    }
    stop_thread_watches(
        thread_id,
        ctx.trace_watches,
        ctx.children_watches,
        ctx.process_watches,
    )
    .await;
    if let Some(session) = &removed_session {
        crate::session::close_removed_session(session, ctx.threads).await;
    }
    let live_cwds = ctx
        .threads
        .values()
        .map(|session| session.cwd.clone())
        .collect::<Vec<_>>();
    detach_unused_runtimes(ctx.runtimes, &live_cwds);
    // 与删除路径同款:摘掉活跃父句柄再解除父屏障。留着过期条目会让后续
    // `side/open` 复用一个已经不再被驱动的父会话。
    ctx.live_side_parents.map(|live| live.remove(thread_id));
    side_guard.commit();
    Ok(was_busy)
}
