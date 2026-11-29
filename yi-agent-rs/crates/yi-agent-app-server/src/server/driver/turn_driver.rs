//! thread driver 主循环：消费 driver 事件、把 delta 合并后投递给会话。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 7）。

use crate::protocol::{
    JSONRPC_VERSION, Notification, ReverseRequest, SubagentTotals, ThreadStatus,
};
use crate::session::{CompactOutcome, InterjectionRequest, SessionCommand, TurnPrompt};
use crate::translate::Translator;
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, mpsc, oneshot};
use yi_agent_core::permission::Decision;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use futures::StreamExt;

use crate::server::{
    DeltaCoalescer, PartialTurnInput, TurnEvent, apply_session_command, build_partial, checkpoint,
    finished_event, generate_title_for_first_input, persist_and_finish_turn, saturate_u32,
    update_status, write_notification,
};

/// Whether the process groups this turn started are all gone.
///
/// Only a real observation counts: a group this turn left behind is `false`, and
/// the daemon then keeps the execution unsettled instead of letting a later
/// driver take over while something may still be writing. Processes that were
/// already alive when the turn began are not this turn's, so they are excluded --
/// a long-lived server from an earlier turn must not make every later stop
/// unprovable.
fn tools_stopped_since(manager: &yi_agent_tools::ProcessManager, before: &[String]) -> bool {
    manager.list().iter().all(|process| {
        if before.iter().any(|id| id == &process.process_id) {
            return true;
        }
        matches!(
            process.status,
            yi_agent_tools::ProcessStatus::Exited { .. }
                | yi_agent_tools::ProcessStatus::Killed
                | yi_agent_tools::ProcessStatus::FailedToStart { .. }
        )
    })
}

/// 单个 thread 的 driver task:串行消费 turn,驱动 `agent.run()` 的 stream,
/// 经 `Translator` 写成协议通知。
///
/// **取消安全**:`Agent::run()` 每次都会重置 cancel token,因此必须在
/// `run().await` 返回**之后**再取 `cancel_token()`,否则 `turn/interrupt` 无效。
///
/// **权限审批闭环**:遇到 `AgentEvent::PermissionRequest` 时,driver 发出反向
/// 请求 `item/toolCall/requestApproval`(id 取自进程级 `perm_seq`)并等待客户端
/// 经 `pending` 登记表回传的决定;超时或中断按 `Deny` 处理。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_thread_driver(
    thread_id: String,
    mut agent: yi_agent_core::Agent,
    mut prompt_rx: mpsc::Receiver<TurnPrompt>,
    mut interrupt_rx: mpsc::Receiver<String>,
    mut interject_rx: mpsc::Receiver<InterjectionRequest>,
    mut session_rx: mpsc::Receiver<SessionCommand>,
    hub: Arc<crate::broadcast::Broadcaster>,
    // 发起本 thread 的客户端(取自某次 thread/start)。反向审批请求**广播**给
    // 所有客户端(决策 5:谁先答谁生效),故这里不再需要它来寻址;保留它是为了
    // 复刻「发起方断开即收尾本轮」的原判据(见下方 `is_connected` 守卫)。
    client: crate::broadcast::ClientId,
    turn_tx: mpsc::Sender<TurnEvent>,
    decision_tx: Option<mpsc::Sender<(u64, Decision)>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Decision>>>>,
    permission_timeout: Duration,
    perm_seq: Arc<AtomicU64>,
    catalog: Option<yi_agent_runtime::bootstrap::SkillsCatalogHandle>,
    store: Arc<crate::thread_store::ThreadStore>,
    // 该 thread 的共享状态句柄;driver 在各转换点更新并推送
    // `thread/status/updated`(与写进 `ThreadSession.status` 的是同一 `Arc`)。
    status: Arc<std::sync::Mutex<ThreadStatus>>,
    // clear / compact 需要它们：compact 要调 provider 生成摘要，两者都要重建 agent。
    provider: Arc<dyn yi_agent_core::Provider>,
    config: yi_agent_core::AgentConfig,
    // subagent 用量汇总。由 `watch_children` 写入，本 driver 读出来推给客户端。
    mut subagent_rx: tokio::sync::watch::Receiver<SubagentTotals>,
    // MCP 管理器。driver 每轮开跑前用它检查 `.yi-agent/mcp.json` 是否被改过，
    // `SessionCommand::ReloadMcp` 也靠它重新读盘。**非 naked 路径恒为 `Some`**：
    // 配置缺失时是一份空快照的 manager，`mcp_reload` 与它是同一个 `Arc`，用户
    // 在对话里第一次加 MCP 也能生效。
    mcp: Option<Arc<yi_agent_mcp::McpManager>>,
    // 该 thread 的 cwd：`config.workdir` 在 driver 里被 clone 过多次，但
    // MCP 配置固定在 thread cwd 下的 `.yi-agent/mcp.json`，故显式传入更清楚。
    mcp_workdir: std::path::PathBuf,
    // This process's authority to drive foreground roots, when it has one.
    //
    // `None` is the honest answer for an embedded runtime, a build without the
    // contract and a runtime whose guardian refused; in every one of those the turn
    // runs with legacy semantics, which is exactly the promise the contract makes.
    // The host is shared by every thread because the control channel accounts for
    // *clients*: one lease per thread would look like several frontends.
    foreground_host: Option<Arc<crate::server::foreground::ForegroundDispatch>>,
    // The sandbox policy this thread's tools were built with. The per-turn delegation
    // tool set is built from it, so the spawn tools read the same live YOLO switch as
    // the rest of the registry instead of a second, drifting copy.
    sandbox: yi_agent_tools::SandboxController,
    // The process manager that builds this thread's shell/process tools. A turn's
    // stop proof has to name whether the groups it started are actually gone, and
    // this is the only place that knows. It is observed, never trusted blindly:
    // see `tools_stopped_since`.
    process_manager: Arc<yi_agent_tools::ProcessManager>,
    // This conversation as a *parent*: the source a `/side` inherits, when the
    // host has the side capability. `None` for a host without it, and for a
    // conversation that had nothing forkable when its driver started.
    //
    // Owned by the driver for its whole life: dropping it removes the entry, so
    // every exit path (return, panic, task abort) unpublishes without a cleanup
    // call we could forget.
    side_source: Option<Arc<crate::side_conversation::LiveParentSource>>,
    // How to retry this conversation's delegation attach on a later turn.
    //
    // `None` means "this driver must never try": a `--naked` host, a bare test
    // driver, and any conversation that was never meant to delegate. Those keep
    // byte-identical behaviour and still report `this conversation has no
    // delegation root`, which is the truth for them.
    //
    // `Some` is captured once when the driver is spawned, from the same inputs the
    // initial attach was given: a conversation that opened degraded because the
    // shell had not yet registered its lease must be able to heal on a later turn,
    // under the identity it would have had, instead of staying rootless until the
    // process restarts.
    reattacher: Option<crate::server::thread_index::DelegationReattacher>,
    // 本会话的 `/context` 共享快照句柄。与 `ThreadSession` 上那份是同一个 `Arc`：
    // driver 在切模型 / 重载 MCP / 改策略后同步元数据，RPC 读它出快照。
    context_inspector: Arc<yi_agent_core::ContextInspector>,
) {
    // Foreground authority is per *process*, so it is resolved once -- lazily, from
    // the first root this thread is handed -- and kept for the life of the driver. A
    // lease registered per turn would look like a new client every time and keep the
    // runtime alive after the window closed.
    let mut foreground_host: Option<Arc<crate::server::foreground::ForegroundDispatch>> =
        foreground_host;
    let mut foreground_host_resolved = foreground_host.is_some();
    // The root this thread drives its activity through, captured on the turn that
    // activated it. Later turns carry `activate: None` (activation is once per thread),
    // so the driver has to remember instead of asking the prompt again.
    let mut foreground_root: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>> = None;
    // Per-turn delegation. Built from the same root the foreground contract uses, so
    // there is exactly one place that decides "can this conversation delegate".
    //
    // Deliberately *not* the same thing as activation: activation is a once-per-thread
    // fact about the runtime, while delegation is re-decided every turn. A turn whose
    // preparation fails runs the conversation without delegation and says so; it does
    // not leave a hook for the next turn to inherit.
    //
    // 用共享的 `Arc<Mutex<..>>` 而不是独占的驱动：驱动跨回合存活，而 `TurnSlot`
    // 需要在每个回合末把自己的 turn 交回**同一份**驱动。Task 5 会补上这条接线；
    // Task 3 只需要这个形状，好让 slot 能在这里构造出来。
    let mut delegation: Option<Arc<std::sync::Mutex<crate::server::delegation::ThreadDelegation>>> =
        None;

    // 每个 thread 一个 translator:item id 带 turn_id 前缀(`item-<turn_id>-<n>`),
    // 故即便 resume 后计数器归 1,新 item 也不会与回放的历史 id 冲突。
    // 累计基线：本 thread 已落盘轮次之和。读失败按 0 处理——最坏是首次打开时
    // 累计偏小，绝不能让 driver 起不来。
    let baseline = store
        .load(&thread_id)
        .ok()
        .flatten()
        .map(|loaded| loaded.totals)
        .unwrap_or_default();
    let mut translator = Translator::new(thread_id.clone(), baseline);
    // `/clear` 之前已经烧掉的 subagent 用量。daemon 的 task 记录不会随 clear 删除，
    // 故必须靠基线把旧量扣掉，否则清零后旧数字会被下一次推送带回来。
    let mut subagent_baseline = SubagentTotals::default();
    // 最近一次从 watch 收到的原始汇总（未减基线）。
    let mut subagent_raw = SubagentTotals::default();
    // 只在首个 turn 尝试激活:objective 会被写进 root 任务,不能用占位串,也不能
    // 每轮重写。即使 `activate` 为 None 也置位,避免每轮重试。
    let mut activation_attempted = false;
    // 内层 select 期间收到的会话命令。此刻 turn 正在跑，不能改 agent，
    // 暂存到这里，等本轮收尾时执行（见 persist_and_finish_turn 之后的处理）。
    let mut pending_session_command: Option<SessionCommand> = None;
    // 探测到的图片上限也走「本轮收尾后生效」，但**不占用户的槽**：
    // `pending_session_command` 只有一个位置，探测若挤进去，同一轮里用户点的
    // 切模型就会被回「另有一个会话命令待执行」——一个后台行为不该有能力拒绝
    // 用户的显式操作。同一条目重复探测只留最新的一个值。
    let mut pending_image_limit: Option<u32> = None;
    // Execution completion alone is not evidence that the final snapshot was saved.
    let mut last_persist: Result<(), String> = Ok(());
    let mut pending_persistence = crate::server::turn::persist::PendingPersistence::default();
    loop {
        // 空闲路径:没有 turn 在跑时收到的会话命令,立即执行——此刻改 agent 是安全的。
        // 没有这条路径,空闲 thread 永远读不到 clear / compact(命令会一直躺在 channel 里)。
        //
        // 只在 `select!` 里做 `recv`,把执行放到 `select!` 之外:`apply_session_command`
        // 按值消费并返回 agent,若写进分支体就会与另一分支的 `prompt_rx` 借用冲突。
        let turn_prompt = tokio::select! {
            Some(command) = session_rx.recv() => {
                if let SessionCommand::PauseWriter { reply } = command {
                    if pending_persistence.has_work() { last_persist = pending_persistence.retry(&store, &thread_id); }
                    match &last_persist {
                        Err(error) => { let _ = reply.send(Err(error.clone())); },
                        Ok(()) => {
                            let (control, resume) = tokio::sync::oneshot::channel();
                            if reply.send(Ok(control)).is_ok() && resume.await == Ok(true) { break; }
                        }
                    }
                    continue;
                }
                if pending_persistence.has_work() {
                    last_persist = pending_persistence.retry(&store, &thread_id);
                    if let Err(error) = &last_persist {
                        command.refuse(format!("previous turn is unsaved: {error}"));
                        continue;
                    }
                }
                let clearing = matches!(&command, SessionCommand::Clear { .. });
                let outcome = apply_session_command(
                    agent, command, &provider, &config, &store, &thread_id, &hub, &turn_tx,
                    &status, mcp.as_ref(), &mcp_workdir,
                    &mut pending_persistence,
                    Some(&context_inspector),
                )
                .await;
                agent = outcome.0;
                last_persist = last_persist.and(outcome.1);
                if clearing {
                    // 顺序要紧：先把当前原始汇总钉成基线，再归零 translator。
                    // 不钉的话，下一次 children 推送仍带着 clear 前的量，数字会
                    // 立刻弹回旧值。
                    subagent_baseline = subagent_raw;
                    for n in translator.reset_totals() {
                        let _ = write_notification(&hub, &n).await;
                    }
                }
                // 每个改过父会话来源的入口都要重发布：清空之后的历史为空，
                // 重发布会让之后的 `/side` 得到明确的 parent_not_started，而不是
                // 继承清空前的旧内容。
                if let Some(source) = &side_source {
                    source.refresh(&agent);
                }
                continue;
            }
            // subagent 用量变化：`watch_children` 已把它算好送过来。空闲时也要
            // 处理，否则子任务在 turn 之外收尾时报的量要等到下一轮才显示。
            Ok(()) = subagent_rx.changed() => {
                subagent_raw = *subagent_rx.borrow_and_update();
                let totals = subagent_raw.saturating_sub(subagent_baseline);
                let notification = translator.set_subagent_totals(totals);
                let _ = write_notification(&hub, &notification).await;
                continue;
            }
            maybe_prompt = prompt_rx.recv() => maybe_prompt,
        };
        let Some(TurnPrompt {
            turn_id,
            prompt,
            mut activate,
            attachments: turn_attachments,
            image_blocks,
            image_refs,
            display_text,
            lead_request_id,
        }) = turn_prompt
        else {
            break; // prompt_rx 关闭:driver 收尾退出
        };
        if pending_persistence.has_work() {
            last_persist = pending_persistence.retry(&store, &thread_id);
            if let Err(error) = &last_persist {
                let _ = write_notification(
                    &hub,
                    &Notification::Error {
                        message: format!(
                            "Previous turn is unsaved: {error}; repair storage before retrying"
                        ),
                    },
                )
                .await;
                let _ = write_notification(
                    &hub,
                    &Notification::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        status: crate::protocol::TurnStatus::Failed,
                        error: Some(error.clone()),
                        completed_at: None,
                    },
                )
                .await;
                let _ = update_status(&hub, &status, &thread_id, ThreadStatus::Idle).await;
                let _ = turn_tx
                    .send(finished_event(&thread_id, &turn_id, None, lead_request_id))
                    .await;
                continue;
            }
        }
        // Activation is attempted once per thread *per success*, not once per thread.
        //
        // Marking it attempted before knowing the outcome is how one startup race
        // became permanent: the desktop shell registers its lease while the sidecar
        // attaches, so the very first conversation of a fresh launch can lose that
        // race, and a driver that had recorded "tried" would then keep its `None`
        // root -- no delegation tools -- for the whole life of the process. Later
        // turns now re-arm instead, and the bring-up path already knows how to wait
        // out a peer that is still starting.
        // A conversation whose attach failed when it opened has no root for the
        // rest of the process, so every turn would report the same generic
        // sentence even after the cause (a startup lease race, a daemon still
        // coming up) is long gone. Retry before activating: the retry either
        // yields the root this turn activates through, or records the real reason
        // so the announcement below can say what actually failed.
        //
        // Guarded on both halves being absent. `foreground_root` means a previous
        // turn already attached; `activate` means this turn was handed one at
        // `thread/start`. The reattacher itself is `None` for the drivers that must
        // never do this (`--naked`, bare test drivers), so the guard below is the
        // only place that decides -- and those callers cannot reach it.
        let mut reattach_error: Option<String> = None;
        if foreground_root.is_none()
            && activate.is_none()
            && let Some(reattacher) = reattacher.as_ref()
        {
            let attempt = reattacher.clone();
            // Blocking on purpose, like activation: the attach takes a std mutex and
            // may wait on the daemon, and this is an async task.
            match tokio::task::spawn_blocking(move || attempt.try_attach_root()).await {
                Ok(Ok(root)) => {
                    tracing::info!(
                        %thread_id,
                        "reattached the delegation root of a degraded conversation"
                    );
                    activate = Some(root);
                }
                Ok(Err(cause)) => {
                    tracing::warn!(
                        %thread_id,
                        %cause,
                        "delegation root reattach failed; a later turn will retry"
                    );
                    reattach_error = Some(cause);
                }
                Err(error) => {
                    let cause = format!("delegation root reattach task failed: {error}");
                    tracing::warn!(%thread_id, %cause);
                    reattach_error = Some(cause);
                }
            }
        }
        // Pick whichever root has not been activated yet: either the one supplied
        // on this turn (from `pending_activation` or this turn's reattach), or a
        // previously reattached `foreground_root` whose first `activate` call failed.
        // Without the fallback, a reattached thread whose first `activate` fails
        // would never retry because `pending_activation` still holds `None`.
        let activation_target =
            pending_activation_target(activation_attempted, activate, foreground_root.as_ref());
        if let Some(binding) = activation_target {
            // Kept so every turn after this one can still report activity: the
            // activation happens once per thread, so later prompts carry `None`.
            foreground_root = Some(Arc::clone(&binding));
            let objective = prompt.clone();
            // 同步调用放到阻塞线程池:driver 是 async 任务,直接调用会占住 executor。
            // `activate` 先探活、必要时重建 runtime,所以即便 daemon 在这轮之前
            // 已经死掉(例如承载它的终端被关掉),这里也能自愈后再激活。
            let outcome = tokio::task::spawn_blocking(move || binding.activate(&objective)).await;
            match outcome {
                Ok(Ok(())) => activation_attempted = true,
                Ok(Err(cause)) => tracing::warn!(
                    stage = "activation",
                    %cause,
                    %thread_id,
                    "subagent delegation unavailable for this thread; a later turn will retry"
                ),
                Err(error) => tracing::warn!(
                    stage = "activation",
                    %error,
                    %thread_id,
                    "subagent delegation unavailable for this thread; a later turn will retry"
                ),
            }
        }
        // Foreground activity for this turn. Resolved on the first root the driver sees
        // and reused afterwards; a failure here leaves the turn running with legacy
        // semantics rather than aborting a working conversation.
        let mut foreground_turn: Option<yi_agent_subagent::foreground::ForegroundTurn> = None;
        if let Some(root) = foreground_root.as_ref() {
            if root.is_managed() {
                // A managed conversation has no lease of its own to register with: the
                // App's lease belongs to the desktop shell. It binds with the authority
                // the shell brokered for *this* root, and only if that authority exists.
                foreground_turn =
                    crate::server::foreground::ForegroundDispatch::begin_authorized(root, &turn_id);
            } else {
                if !foreground_host_resolved {
                    foreground_host_resolved = true;
                    match crate::server::foreground::ForegroundDispatch::connect_root(root) {
                        Ok(Some(host)) => foreground_host = Some(Arc::new(host)),
                        Ok(None) => {}
                        Err(cause) => {
                            tracing::warn!(%cause, "foreground authority unavailable for this thread")
                        }
                    }
                }
                if let Some(host) = foreground_host.as_ref() {
                    foreground_turn = host.begin(root, &turn_id);
                }
            }
        }

        // 本回合的委派。顺序是刻意的：先 prepare/begin，再装工具，最后通报。客户端
        // 看到 `ready: true`，就可以确定 `spawn_agent` 会被 daemon 接受。prepare 失败
        // 时工具照旧装着，失败只作为数据返回；稳定码要等调用时由 slot 交给模型——
        // 这是本次改动的要点，“这次没准备好”并不等于“这个会话不许委派”。
        // 这段每个回合都跑，有没有 root 都跑。没有委派 root 的线程必须一个委派工具
        // 都不剩：装配期注册的旧实例不带回合，留着就等于给模型一个“还能应答”的
        // `spawn_agent`，而这正是本次要堵的洞——历史终结了委派，工具却还在应答。
        // 两种情况下状态都会通报，所以“我没有委派”是可见的事实，而不是静默的缺口。
        if delegation.is_none()
            && let Some(root) = foreground_root.as_ref()
        {
            delegation = Some(Arc::new(std::sync::Mutex::new(
                crate::server::delegation::ThreadDelegation::for_thread(
                    Arc::clone(root),
                    &store.session_identity_directory(),
                ),
            )));
        }
        // A fresh registry per turn, never a mutation of the one a previous
        // turn's tools still hold: that is what stops a slow call from borrowing
        // the authority of the turn that replaced it.
        let mut registry = (*agent.tools()).clone();
        let caller = yi_agent_subagent::CallerContext::unbound();
        caller.bind(agent.session_handle());
        // 本回合的 slot：驱动比回合活得久，slot 不。
        //
        // 有驱动的会话永远拿得到 slot，哪怕准备失败：工具照样装着，失败在调用时
        // 报出来，因为“这次没准备好”不等于“这个会话不许委派”。**没有**驱动的
        // 会话拿不到 slot，因而也没有工具——那是 `--naked` / 显式禁用委派的
        // 情形，必须依旧什么都不装。
        let slot = delegation.as_ref().map(|shared| {
            Arc::new(yi_agent_subagent::turn_slot::TurnSlot::new(
                Arc::clone(shared),
                turn_id.clone(),
            ))
        });
        // 锁只覆盖这段同步块，绝不跨 `.await`：`std::sync::MutexGuard` 不是
        // `Send`，而这个 driver future 是被 spawn 出去的。本块只交出普通数据，
        // 所以 guard 在下面第一个 `.await` 之前必定已经死掉。
        // `delegation_turn` 持的是**本回合的 slot**，不是准备结果里的 turn。
        //
        // 差别是决定性的：`prepare` 返回 `NotReady` 的回合，turn 仍可能在之后被
        // 某次工具调用**惰性**建立起来（slot 的单飞建立）。若把退役依据钉在准备
        // 结果上，这一路永远不进退役分支——`end_session_turn` 不发、`record_stopped`
        // 不调，daemon 那边该执行一直停在 `starting`；下一次进程启动
        // `settle_replaced_driver` 只能给 `StopUnproven`，此后再也派不出去。
        // 所以回合末只认 slot：slot 没建立起 turn 就是「无事可退」（本来也没登记
        // 任何执行），建立过就一定能拿到 `execution()` 和 `finish()`。
        let mut delegation_turn: Option<Arc<yi_agent_subagent::turn_slot::TurnSlot>> = None;
        let failure: Option<crate::server::delegation::DelegationFailure> = {
            let mut delegation_guard = delegation.as_ref().map(|shared| {
                shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            });
            // Resolve managed vs embedded *before* preparing: a guardian's refusal
            // must be reported as such, not silently replaced by the host's own
            // secret. An *accepted* answer is kept for the life of the conversation
            // because it is a property of the host's lease rather than of the turn;
            // a refusal is re-asked here every turn, so a startup lease race heals.
            //
            // The source is chosen by `authority_source`, not by whether a guardian
            // manager happens to exist. A managed conversation has no manager of its
            // own -- its authority was brokered by the desktop shell and lives in the
            // root's store -- so keying this off `foreground_host` left every App
            // conversation with no recorded authority, which the daemon then refused
            // as a self-declared identity and which removed all five delegation tools.
            let authority_failure = match delegation_guard.as_deref_mut() {
                Some(driver) if driver.needs_authority_resolution() => {
                    // Bound first: `authority_source` borrows the root, and asking the
                    // driver inline would hand it a temporary that dies at the end of
                    // the statement.
                    let root = driver.root();
                    let source = crate::server::delegation::authority_source(
                        Some(&root),
                        foreground_host.as_deref(),
                    );
                    match crate::server::delegation::resolve_authority(
                        source,
                        &format!("app-server:{}", turn_id),
                    ) {
                        Ok(authority) => {
                            driver.set_authority(authority);
                            None
                        }
                        Err(reason) => Some(
                            crate::server::delegation::DelegationFailure::Unavailable(reason),
                        ),
                    }
                }
                // Already authorized, or no delegation root at all.
                _ => None,
            };
            let prepared = match authority_failure {
                Some(failure) => crate::server::delegation::PreparedTurn::NotReady(failure),
                None => delegation_guard
                    .as_deref_mut()
                    .map(|driver| driver.prepare_turn(&turn_id))
                    // The generic sentence is only the truth for a conversation that
                    // was never meant to delegate (or has no driver at all). A turn
                    // that just tried and failed says what actually went wrong, or
                    // the user cannot act on it.
                    .unwrap_or_else(|| {
                        crate::server::delegation::PreparedTurn::NotReady(
                            crate::server::delegation::DelegationFailure::Unavailable(
                                reattach_error.take().unwrap_or_else(|| {
                                    "this conversation has no delegation root".to_string()
                                }),
                            ),
                        )
                    }),
            };
            match slot.as_ref() {
                Some(slot) => {
                    let failure = yi_agent_subagent::delegation::install_turn_tools(
                        &mut registry,
                        Arc::clone(slot),
                        prepared,
                        sandbox.clone(),
                        Some(thread_id.clone()),
                        caller,
                    );
                    // 无论准备成不成功都留下 slot：它是回合末唯一的退役依据。
                    // 准备失败只是让 slot 一开始是空的，工具照样装着（`failure`
                    // 随后用于通知，`ready: false` 才是诚实的状态）。
                    delegation_turn = Some(Arc::clone(slot));
                    failure
                }
                None => {
                    // 没有驱动就没有 slot，不能凭空造一个。但装配期注册的旧实例
                    // 仍然必须摘掉：它们不带回合，调用只会在 daemon 那边被
                    // `SessionIdentityRequired` 拒掉，而这正是本计划要关的洞。
                    // 失败原因照旧上报，`ready: false` 才是诚实的状态。
                    yi_agent_subagent::delegation::strip_turn_tools(&mut registry, &prepared)
                }
            }
        };
        agent.set_tools_for_next_run(Arc::new(registry));
        let notification = crate::protocol::Notification::DelegationStatusUpdated {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            ready: failure.is_none(),
            failure: failure.map(|failure| crate::server::delegation::payload(&failure)),
        };
        let _ = write_notification(&hub, &notification).await;
        // Every exit path below runs this. The turn's tools must stop writing the
        // moment the turn ends, whatever ended it.
        //
        // Two facts are reported, in this order, and the order is the point:
        //
        // 1. the turn closes **locally first**, so a tool that outlived the run
        //    cannot write even if the daemon never answers;
        // 2. the execution is retired with a stop proof built from what this driver
        //    actually observed -- the run was joined, and the process groups the run
        //    started are gone.
        //
        // A `false` here is not a bug to paper over: the daemon then keeps the
        // execution unsettled instead of being told a process that may still be
        // writing is gone. The next driver takes over silently and clears that row,
        // so reporting stays best-effort rather than blocking the session.
        macro_rules! finish_delegation {
            ($run:expr, $before:expr) => {
                // 退役依据是**本回合的 slot**，不是准备结果：`NotReady` 的回合也
                // 可能被某次工具调用惰性建立起 turn，那一份同样必须在这里退役。
                // slot 没建立起 turn 就什么都不做——本来也没有执行被登记。
                if let Some(slot) = delegation_turn.as_ref() {
                    // 先本地封回合：从这里起，这一回合的工具不再发出任何写入。
                    // 同步、不取锁、不 await，因此与下面那段互不干扰。
                    slot.close_local();
                    if let (Some(execution), Some(shared)) = (slot.execution(), delegation.as_ref())
                    {
                        // `joined` 在取锁之前就算好：`stop_and_join` 是个 `.await`，
                        // 而 `std::sync::MutexGuard` 绝不能跨过它。
                        let joined = match $run.as_mut() {
                            Some(run) => run.stop_and_join(Duration::from_secs(2)).await.is_ok(),
                            None => false,
                        };
                        let tools_stopped = tools_stopped_since(&process_manager, $before);
                        // guard 在这个块**里面**就释放了，在下面那个 `.await` 之前。
                        // `std::sync::MutexGuard` 不是 `Send`，而 driver future 是被
                        // spawn 出去的，把 guard 带进通知那一步会让整个 driver 不再是
                        // `Send`。
                        //
                        // 先 `finish`（daemon 侧关回合），再 `record_stopped`（退役执行），
                        // 两步在同一把锁内按这个顺序。`finish` 收的是 `&mut
                        // ThreadDelegation` 而不是自己取锁，否则就是同一把锁的二次加锁
                        // ——`std::sync::Mutex` 不可重入，会当场死锁。
                        let stopped = {
                            let mut guard = shared
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let closed = slot.finish(&mut guard);
                            // `joined` is an observation, so it may only be claimed when
                            // the control we hold really joined. Two cases are honestly
                            // *not* joined:
                            //
                            // * `run_tracked_blocks` failed, so no control exists -- the
                            //   execution never started, and "joined" would describe a
                            //   task that was never created;
                            // * `stop_and_join` failed (the root panicked), so the join
                            //   has no result to point at.
                            //
                            // Reporting `joined: false` leaves the execution unsettled,
                            // which is the correct answer: the daemon is never told that a
                            // process which may still be writing is gone. A later driver
                            // takes over silently and clears the unsettled row, so this
                            // no longer blocks the session.
                            if closed {
                                guard
                                    .record_stopped(&execution, joined, tools_stopped)
                                    .err()
                            } else {
                                None
                            }
                        };
                        if let Some(error) = stopped {
                            // 尽力而为，只留日志：新 driver 接管时会沉默清掉未结的
                            // 执行行，所以一次没报成功的停止不再让下一回合被永久拒绝。
                            // 既然不阻塞，就不该往 UI 推一条告警横幅。
                            tracing::warn!(
                                thread_id = %thread_id,
                                turn_id = %slot.turn_id(),
                                %error,
                                "the turn closed but its execution stop was not recorded (best-effort)"
                            );
                        }
                    }
                }
            };
        }

        // 本轮累加器:最终 item 与最近一次用量(用于落盘)。
        // `last_usage` 记录的是本轮**最后一次** provider 调用的完整快照
        // (input 来自 `message_start`、output 来自 `message_delta`,由 Translator 合并)。
        let mut completed_items: Vec<crate::protocol::Item> = Vec::new();
        let mut last_usage: Option<crate::thread_store::TurnUsage> = None;
        // 本轮**所有** provider 调用的累加值，落盘供下次启动恢复累计基线。
        let mut turn_usage_total: Option<crate::thread_store::TurnUsage> = None;
        // 气泡正文=用户原话(不含注入的清单);`prompt`(带清单)只送模型。
        let user_prompt = display_text;
        // 本轮附件暂存:落盘时写进开启的 userMessage item。
        let user_attachments = turn_attachments;
        // 本轮图片暂存:落盘时写进开启的 userMessage item 的 `images`。
        // 直接取 `TurnPrompt` 上 `prepare_turn_core` 算好的那一份引用,不再从
        // 内容块里反推元数据:反推就得重新求 `size`,而实时开启项（`start_turn_core`
        // 里的 `opening_user_item`）用的是 prepare 阶段那一份——两处各算各的,
        // 一旦口径不同,同一个图在实时气泡与回放气泡上会显示成两个大小。
        let user_image_refs = image_refs;
        // 送给模型的内容块:文本(若有)在前,图片在后。
        let mut blocks: Vec<yi_agent_core::ContentBlock> = Vec::new();
        if !prompt.is_empty() {
            blocks.push(yi_agent_core::ContentBlock::Text(prompt.clone()));
        }
        blocks.extend(image_blocks.iter().cloned());
        // 防御:空 blocks 会给模型塞一条没有任何内容的消息。正常路径够不到,
        // 但有一条例外:一条**只有图片**的消息里那张图被丢弃时(上传句柄未知 /
        // 已过期——见 `prepare_turn_core` 的丢弃分支),文本与图片就都空了。
        // 此时这里必须自己兜住,而不是把边界甩给模型。
        if blocks.is_empty() {
            blocks.push(yi_agent_core::ContentBlock::Text(String::new()));
        }
        translator.set_turn(turn_id.clone());

        // turn 开始就把提问落进 checkpoint：即使这一轮随后立刻崩溃，
        // 至少提问不会丢。
        checkpoint(
            &store,
            &thread_id,
            build_partial(
                PartialTurnInput {
                    turn_id: &turn_id,
                    user_prompt: &user_prompt,
                    user_attachments: &user_attachments,
                    user_image_refs: &user_image_refs,
                },
                &[],
                agent.session().messages().to_vec(),
                None,
                None,
            ),
        );

        // 用户输入一到就命名会话:不再等本轮跑完。`touch` 仍兼任「是否首次」的
        // 判据——它返回 `true` 只可能是 meta 的 title 刚由 `None` 变成兜底截断值。
        // 生成放到独立 task:driver 是本 thread 唯一的串行执行者,若在这里 await,
        // 标题模型最慢会把用户首字延迟 TITLE_TIMEOUT（5 秒）。
        if !user_prompt.trim().is_empty() {
            match store.touch(&thread_id, Some(&user_prompt)) {
                Ok(true) => {
                    tokio::spawn(generate_title_for_first_input(
                        thread_id.clone(),
                        user_prompt.clone(),
                        crate::thread_store::title_from(&user_prompt),
                        Arc::clone(&provider),
                        config.clone(),
                        Arc::clone(&store),
                        Arc::clone(&hub),
                    ));
                }
                Ok(false) => {}
                Err(e) => eprintln!("[app-server] failed to update meta for {thread_id}: {e}"),
            }
        }

        // 每轮开跑前检查 `.yi-agent/mcp.json` 是否被改过(用户在别的窗口编辑、
        // 或 `mcp/set` 刚写过盘)。只探测变化的 server,缓存命中则秒过。
        //
        // 第二个条件是**必须**的:`mcp_reload` 工具在**本轮内**就自己调过
        // `reload()`,把 `last_seen` 指纹推进到最新值。于是下一轮这里
        // `needs_reload` 返回 false,而 agent 的 registry 仍是旧的(工具在自己
        // 执行期间加不进本轮工具表),新工具永远注册不进来。只看「磁盘变没变」
        // 是个会被自己骗过的代理指标,必须再比一次「registry 与快照是否一致」。
        if let Some(mcp) = &mcp
            && (mcp.needs_reload(&mcp_workdir, yi_agent_mcp::now_unix())
                || mcp.needs_registry_refresh(&agent.tools()))
        {
            // 只读盘重载:快照若已是最新(上面的第二种情形),`reload` 会逐条
            // 走缓存短路,不会重新探测,也不产生进程。
            let report = mcp.reload(&mcp_workdir, yi_agent_mcp::now_unix()).await;
            for s in &report.servers {
                if let Some(err) = &s.error {
                    tracing::warn!(server = %s.name, error = %err, "MCP reload probe failed");
                }
            }
            let mut refreshed = (*agent.tools()).clone();
            mcp.refresh_registry(&mut refreshed);
            let next_config = agent.config().clone();
            let session_handle = agent.session_handle();
            let permission = agent.permission_checker();
            let decision = agent.decision_rx();
            // Carry the live bindings across the rebuild: a rebuilt agent that
            // silently dropped them would keep serving the settings it was
            // started with, and a manual `/compact` would stop taking its own
            // admission lease. Both are cheap `Arc` clones.
            let live_settings = agent.live_settings_source();
            let provider_turn_gate = agent.provider_turn_gate();
            let mut rebuilt =
                yi_agent_core::Agent::new(Arc::clone(&provider), Arc::new(refreshed), next_config)
                    .with_session_arc(session_handle);
            if let (Some(checker), Some(rx)) = (permission, decision) {
                rebuilt = rebuilt.with_permission(checker, rx);
            }
            if let Some(source) = live_settings {
                rebuilt.set_live_settings(source);
            }
            if let Some(gate) = provider_turn_gate {
                rebuilt = rebuilt.with_provider_turn_gate(gate);
            }
            agent = rebuilt;
            tracing::info!("MCP registry refreshed for this turn");
            // 重建换了 provider 对象与工具集，来源必须整组替换：读侧不能看到
            // 「新 provider + 旧 config」。
            if let Some(source) = &side_source {
                source.refresh(&agent);
            }
        }

        // 每轮开跑前刷新 skills catalog:skills 热重载,让本轮看到最新的
        // system prompt(catalog 未变时输出逐字节相同,不破坏 prompt cache)。
        if let Some(handle) = &catalog
            && let Some(new_prompt) = handle.current_system_prompt()
        {
            agent.set_system_prompt(Some(new_prompt));
            // prompt 是旁支要继承的一部分。skills 热重载改了它，就必须让之后
            // 打开的旁支看到新值，否则同一个父会话前后两个旁支会拿到不同口径
            // 的 prompt 而没有任何标记。
            if let Some(source) = &side_source {
                source.refresh(&agent);
            }
        }

        // The process groups already alive when this turn starts. Anything this
        // turn adds and still leaves running at exit is *not* proven stopped, and
        // the daemon must be told so.
        let processes_at_start = process_manager.list();
        let processes_at_start: Vec<String> = processes_at_start
            .into_iter()
            .map(|process| process.process_id)
            .collect();

        // Tracked, not plain: the plain API detaches the run's real task, so a turn
        // that ended would leave the loop unjoined and "the execution stopped" would
        // be a claim rather than an observation.
        let tracked = agent.run_tracked_blocks(blocks).await;
        let mut run_control = None;
        let mut stream = match tracked {
            Ok(run) => {
                run_control = Some(run.control);
                run.events
            }
            Err(e) => {
                // run() 本身失败:翻译成 Error → turn/completed(failed)。
                for n in translator.on_event(yi_agent_core::AgentEvent::Error(e)) {
                    let _ = write_notification(&hub, &n).await;
                }
                // A startup failure still owns a user input. Persist it through the
                // same retryable path rather than permanently poisoning the barrier.
                let failed_at = match translator.completed_at() {
                    0 => crate::thread_store::now_millis(),
                    at => at,
                };
                last_persist = persist_and_finish_turn(
                    &thread_id,
                    Some(&turn_id),
                    failed_at,
                    Some(&user_prompt),
                    &user_attachments,
                    &user_image_refs,
                    lead_request_id,
                    &agent,
                    std::mem::take(&mut completed_items),
                    last_usage.take(),
                    turn_usage_total.take(),
                    &store,
                    &hub,
                    &turn_tx,
                    &status,
                    &mut pending_persistence,
                )
                .await;
                // A failed run is still a finished turn: closing it here keeps the
                // daemon's view from holding a turn that can never end.
                if let Some(mut turn) = foreground_turn.take() {
                    turn.finish();
                }
                // Same for delegation. `run_tracked_blocks` failed, so there is no
                // control to join -- and that is exactly the honest evidence: the
                // execution never started, so its tools cannot be running. Reporting
                // `tools_stopped` from a real observation (the manager's list) still
                // applies, and an exception is never invented.
                finish_delegation!(run_control, processes_at_start.as_slice());
                continue;
            }
        };

        // 必须在 run() 之后捕获:run() 内部会重建 cancel token。
        let cancel_token = agent.cancel_token();
        // 同一次 run 的投递句柄;run() 结束即失效,下一轮重新取。
        let inbox = agent.inbox_handle();
        let mut cancel_sent = false;
        // 逐字流合并器（仅在本轮驱动内有效）。当存在订阅者时，`item/delta`
        // 先按 thread 攒批，再由 100ms tick 或非 delta 屏障刷出；无订阅者时
        // 走原来的直发路径，字节不变。
        let mut coalescer = DeltaCoalescer::default();
        let mut delta_tick = tokio::time::interval(Duration::from_millis(100));
        delta_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // checkpoint 去抖：item finalize 只标脏，由 500ms tick 合并成一次写盘，
        // 避免长 turn 里每个 item 都同步写一次。
        let mut checkpoint_tick = tokio::time::interval(Duration::from_millis(500));
        checkpoint_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut checkpoint_dirty = false;

        loop {
            tokio::select! {
                ev = stream.next() => {
                    match ev {
                        Some(yi_agent_core::AgentEvent::PermissionRequest {
                            request_id, tool_name, tool_input, prefix_suggestion, kind,
                        }) => {
                            let perm_id = format!("perm-{}", perm_seq.fetch_add(1, Ordering::SeqCst));
                            let (dtx, mut drx) = oneshot::channel::<Decision>();
                            pending.lock().await.insert(perm_id.clone(), dtx);

                            let reverse = ReverseRequest {
                                jsonrpc: JSONRPC_VERSION,
                                id: perm_id.clone(),
                                method: "item/toolCall/requestApproval",
                                params: json!({
                                    "thread_id": thread_id,
                                    "turn_id": turn_id,
                                    "request_id": request_id,
                                    "tool_name": tool_name,
                                    "tool_input": tool_input,
                                    "prefix_suggestion": prefix_suggestion,
                                    "kind": kind,
                                }),
                            };
                            let frame = match serde_json::to_value(&reverse) {
                                Ok(frame) => frame,
                                Err(e) => {
                                    tracing::error!("failed to serialize reverse request: {e}");
                                    pending.lock().await.remove(&perm_id);
                                    // 序列化失败即放弃本轮:无回复可回填。
                                    let _ = turn_tx.send(finished_event(&thread_id, &turn_id, None, None)).await;
                                    // 本轮就此结束：turn-start 写的 checkpoint 必须清掉，
                                    // 否则盘上留一条已结束 turn 的残留，重启后 resume 会
                                    // 把最后这一轮误标为 interrupted。与其它 clear 站点同款：
                                    // 尽力删，失败只记 stderr，绝不影响收尾。
                                    if let Err(e) = store.clear_partial(&thread_id) {
                                        eprintln!("[app-server] failed to clear turn checkpoint ({thread_id}): {e}");
                                    }
                                    finish_delegation!(run_control, processes_at_start.as_slice());
                                    return;
                                }
                            };
                            // 反向审批请求**广播**给所有客户端(spec §4.4;Tier 1
                            // 决策 5:审批先到先得)。发起 turn 的是共享的
                            // app-server,等待决定的设备可能不止一台——每台都要
                            // 看到弹窗,谁先答谁生效,其余设备靠随后的
                            // `item/toolCall/approvalResolved` 广播关掉弹窗。
                            //
                            // 断连语义:不再用 `try_send`。这一帧既是**唯一**能让
                            // 用户看到弹窗的载体，也是本轮的阻塞点：丢了它，服务
                            // 端照样把状态推到 `AwaitingApproval`（那条走
                            // `write_notification` → `broadcast_await`，不会丢），
                            // 于是侧栏亮起黄点、而弹窗永远不会出现，只能等
                            // `PERMISSION_TIMEOUT` 超时按 Deny 自愈。桌面端是
                            // `Feed::All` 且从不订阅，逐字流能把 256 格队列瞬间灌满
                            // （bash 每 4 KiB 一帧），所以这条丢帧路径在真实使用中
                            // 一定会踩到——与 bug-list 314 号 `turn/completed` 被丢
                            // 是同一根因。
                            //
                            // 因此与状态帧同档：走带背压的 `broadcast_await`，队列
                            // 满时等出口泵抽干而不是丢掉当前帧。代价是 driver 会在这里
                            // 短暂等待，这是**正确**的——它本来就要停下来等用户决定。
                            //
                            // 只推给"订阅了该 thread"的客户端 + 全收的客户端（桌面）：
                            // 没打开这个会话的手机不该被它的审批打断。
                            let _ = hub.broadcast_await(Some(&thread_id), frame).await;
                            if !hub.is_connected(&client) {
                                // 发起客户端已断开:与旧语义一致(写失败即收尾)。
                                pending.lock().await.remove(&perm_id);
                                // 客户端断连即放弃本轮:无回复可回填。
                                let _ = turn_tx.send(finished_event(&thread_id, &turn_id, None, None)).await;
                                // 本轮就此结束（客户端断连，不是崩溃）：清掉 checkpoint，
                                // 否则重启后会把这一轮误报为 interrupted。与其它站点同款。
                                if let Err(e) = store.clear_partial(&thread_id) {
                                    eprintln!("[app-server] failed to clear turn checkpoint ({thread_id}): {e}");
                                }
                                finish_delegation!(run_control, processes_at_start.as_slice());
                                return;
                            }
                            // 反向请求已写出:进入等待审批状态。
                            let _ = update_status(
                                &hub,
                                &status,
                                &thread_id,
                                ThreadStatus::AwaitingApproval,
                            )
                            .await;

                            // 等客户端决定;超时或中断按 Deny 处理。只接受针对当前 turn 的中断,
                            // 其它 turn 的残留信号忽略后继续等待(deadline 不重置)。
                            let timeout = tokio::time::sleep(permission_timeout);
                            tokio::pin!(timeout);
                            let decision = loop {
                                tokio::select! {
                                    d = &mut drx => break d.unwrap_or(Decision::Deny),
                                    _ = &mut timeout => {
                                        pending.lock().await.remove(&perm_id);
                                        break Decision::Deny;
                                    }
                                    Some(target) = interrupt_rx.recv(), if !cancel_sent => {
                                        if target == turn_id {
                                            cancel_sent = true;
                                            cancel_token.cancel();
                                            pending.lock().await.remove(&perm_id);
                                            break Decision::Deny;
                                        }
                                        // 其它 turn 的残留信号:忽略,继续等待。
                                    }
                                }
                            };

                            // 决定已到(或超时/中断按 Deny):恢复为 Running,
                            // 继续消费本轮 stream。
                            let _ = update_status(&hub, &status, &thread_id, ThreadStatus::Running)
                                .await;

                            if let Some(tx) = &decision_tx {
                                let _ = tx.send((request_id, decision)).await;
                            }
                        }
                        Some(e) => {
                            for n in translator.on_event(e) {
                                if let crate::protocol::Notification::ItemCompleted { item, .. } = &n {
                                    completed_items.push(item.clone());
                                    checkpoint_dirty = true;
                                }
                                // 用量通知携带本轮累积快照(见 Translator::on_event),最后一条即落盘用的完整用量。
                                if let crate::protocol::Notification::TokenUsage {
                                    model,
                                    input_tokens,
                                    output_tokens,
                                    cache_creation_input_tokens,
                                    cache_read_input_tokens,
                                    prompt_total_tokens,
                                    ..
                                } = &n
                                {
                                    last_usage = Some(crate::thread_store::TurnUsage {
                                        model: model.clone(),
                                        input_tokens: *input_tokens,
                                        output_tokens: *output_tokens,
                                        cache_creation_input_tokens: *cache_creation_input_tokens,
                                        cache_read_input_tokens: *cache_read_input_tokens,
                                        prompt_total_tokens: Some(*prompt_total_tokens),
                                    });
                                    // 同一条通知里带着translator 算好的累计量：本轮值随时
                                    // 刷新，turn 收尾时取最后一次（= 全部调用之和）。
                                    let totals = translator.turn_totals();
                                    turn_usage_total = Some(crate::thread_store::TurnUsage {
                                        model: model.clone(),
                                        input_tokens: saturate_u32(totals.input_tokens),
                                        output_tokens: saturate_u32(totals.output_tokens),
                                        cache_creation_input_tokens: saturate_u32(
                                            totals.cache_creation_input_tokens,
                                        ),
                                        cache_read_input_tokens: saturate_u32(
                                            totals.cache_read_input_tokens,
                                        ),
                                        // 累计行不是单次请求口径，不写派生值。
                                        prompt_total_tokens: None,
                                    });
                                }
                                // 逐字流：仅当存在订阅者时合并；否则走原来的直发。
                                // **屏障**：任何**非 delta** 通知到达时，先刷它所属 thread
                                // 的待发 delta，保证「先吐字、再标记这项完成」的顺序不变。
                                // 缺这道屏障时，某 item 的 `item/completed` 会**越过**自己
                                // 那条尚未刷出的 delta 先发出：客户端先按 id 整条替换成
                                // 完整文本，随后迟到的 delta 又被就地追加一遍，尾部于是
                                // 重复。注释与实现必须同时成立，这里补上被漏掉的分支。
                                let mut to_send: Vec<Notification> = Vec::new();
                                match &n {
                                    Notification::ItemDelta { thread_id: t, item_id, delta }
                                        if hub.has_subscribed_clients() =>
                                    {
                                        for (pid, text) in coalescer.push(t, item_id, delta) {
                                            to_send.push(Notification::ItemDelta {
                                                thread_id: t.clone(),
                                                item_id: pid,
                                                delta: text,
                                            });
                                        }
                                    }
                                    _ => {
                                        // 非 delta 通知：先刷**它自己 thread** 的待发
                                        // delta（若有），再发这条通知。无订阅者时
                                        // 缓冲恒空，这里是 no-op、字节不变。
                                        if let Some(t) = n.thread_key()
                                        && let Some((pid, text)) = coalescer.take(t) {
                                            to_send.push(Notification::ItemDelta {
                                                thread_id: t.to_string(),
                                                item_id: pid,
                                                delta: text,
                                            });
                                        }
                                        to_send.push(n.clone());
                                    }
                                }
                                for out in to_send {
                                    if write_notification(&hub, &out).await.is_err() {
                                        // 客户端可能已断开;先上报 Finished,
                                        // 避免 active_turn_id 永久卡住。
                                        // 写帧失败即放弃本轮:无回复可回填。
                                        let _ = turn_tx.send(finished_event(&thread_id, &turn_id, None, None)).await;
                                        // 本轮就此结束（写失败，不是崩溃）：清掉 checkpoint，
                                        // 否则重启后会把这一轮误报为 interrupted。与其它站点同款。
                                        if let Err(e) = store.clear_partial(&thread_id) {
                                            eprintln!("[app-server] failed to clear turn checkpoint ({thread_id}): {e}");
                                        }
                                        finish_delegation!(run_control, processes_at_start.as_slice());
                                        return;
                                    }
                                }
                            }
                        }
                        None => {
                            // 流结束：把该 thread 攒下的逐字流刷出，避免丢尾
                            // （最后一个 tick 之后、流结束之前可能仍有待发 delta）。
                            if let Some((pid, text)) = coalescer.take(&thread_id) {
                                let _ = write_notification(
                                    &hub,
                                    &Notification::ItemDelta {
                                        thread_id: thread_id.clone(),
                                        item_id: pid,
                                        delta: text,
                                    },
                                )
                                .await;
                            }
                            break;
                        }
                    }
                }
                _ = delta_tick.tick() => {
                    // 100ms 兜底刷出：即便没有后续非 delta 通知，攒下的逐字流
                    // 也必须按时送达。
                    for (t, (pid, text)) in coalescer.take_all() {
                        let _ = write_notification(
                            &hub,
                            &Notification::ItemDelta {
                                thread_id: t,
                                item_id: pid,
                                delta: text,
                            },
                        )
                        .await;
                    }
                }
                _ = checkpoint_tick.tick(), if checkpoint_dirty => {
                    checkpoint(
                        &store,
                        &thread_id,
                        build_partial(
                            PartialTurnInput {
                                turn_id: &turn_id,
                                user_prompt: &user_prompt,
                                user_attachments: &user_attachments,
                                user_image_refs: &user_image_refs,
                            },
                            &completed_items,
                            agent.session().messages().to_vec(),
                            last_usage.clone(),
                            turn_usage_total.clone(),
                        ),
                    );
                    checkpoint_dirty = false;
                }
                // subagent 用量在 turn 进行中变了：立刻推一条，让数字随子任务
                // 每次 provider 调用增长（这正是不落盘、走实时通道的理由）。
                Ok(()) = subagent_rx.changed() => {
                    subagent_raw = *subagent_rx.borrow_and_update();
                    let totals = subagent_raw.saturating_sub(subagent_baseline);
                    let notification = translator.set_subagent_totals(totals);
                    if write_notification(&hub, &notification).await.is_err() {
                        // 写帧失败即放弃本轮：与其它写失败站点同款。
                        let _ = turn_tx
                            .send(finished_event(&thread_id, &turn_id, None, None))
                            .await;
                        if let Err(e) = store.clear_partial(&thread_id) {
                            eprintln!(
                                "[app-server] failed to clear turn checkpoint ({thread_id}): {e}"
                            );
                        }
                        finish_delegation!(run_control, processes_at_start.as_slice());
                        return;
                    }
                }
                Some(target) = interrupt_rx.recv(), if !cancel_sent => {
                    // 只接受针对当前 turn 的中断;忽略上一轮残留的信号。
                    if target == turn_id {
                        cancel_sent = true;
                        cancel_token.cancel();
                    }
                    // 继续消费 stream,直到 run loop 发 Cancelled 并结束。
                }
                Some(request) = interject_rx.recv() => {
                    // 只并入这条请求所指的 turn;上一轮的残留请求直接还回客户端,
                    // 否则它会落进错误的上下文。
                    let matches_turn = request.turn_id == turn_id;
                    let accepted = matches_turn
                        && inbox
                            .as_ref()
                            .is_some_and(|handle| {
                                handle
                                    .interject(request.text.clone(), Some(request.interjection_id.clone()))
                                    .is_ok()
                            });
                    if !accepted {
                        // 未能并入(非当前 turn / 无句柄 / inbox 满):把文本还回去,
                        // 让客户端能恢复输入而不是静默丢弃。
                        for n in translator.on_event(
                            yi_agent_core::AgentEvent::InterjectionsReturned {
                                items: vec![yi_agent_core::Interjection {
                                    seq: 0,
                                    text: request.text,
                                    tag: Some(request.interjection_id),
                                }],
                            },
                        ) {
                            let _ = write_notification(&hub, &n).await;
                        }
                    }
                }
                Some(command) = session_rx.recv() => {
                    // 探测投递的上限先进自己的槽：它没有回执、也不该和用户的命令
                    // 争那唯一的暂存位置。后到的覆盖先到的，只保留最新值。
                    if let SessionCommand::HotApplyImageLimit { max_images } = command {
                        pending_image_limit = Some(max_images);
                    } else if pending_session_command.is_some() {
                        match command {
                            SessionCommand::Clear { reply } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::Compact { reply } => {
                                let _ = reply.send(CompactOutcome::Failed(
                                    "另有一个会话命令待执行".into(),
                                ));
                            }
                            SessionCommand::SetModel { reply, .. } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::SetReasoningEffort { reply, .. } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::SetPreserveThinking { reply, .. } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            SessionCommand::PauseWriter { reply } => {
                                let _ = reply.send(Err("writer is still busy; retry later".into()));
                            }
                            SessionCommand::ReloadMcp { reply } => {
                                let _ = reply.send(Err("另有一个会话命令待执行".into()));
                            }
                            // 已在上面单独接走，进不到这里；列出来只为 match 完整。
                            SessionCommand::HotApplyImageLimit { .. } => {}                        }
                    } else {
                        pending_session_command = Some(command);
                    }
                }
            }
        }

        // 先保存本轮结果，再执行任何暂存命令。
        // 与已广播的 `turn/completed.completed_at` 同源；若本轮没有走终结事件
        // （流意外结束时 `translator` 没来得及定时刻），在这里补一个，以免这次
        // 回合结束在未读口径里凭空消失。
        let turn_completed_at = match translator.completed_at() {
            0 => crate::thread_store::now_millis(),
            at => at,
        };
        last_persist = persist_and_finish_turn(
            &thread_id,
            Some(&turn_id),
            turn_completed_at,
            Some(&user_prompt),
            &user_attachments,
            &user_image_refs,
            lead_request_id.clone(),
            &agent,
            std::mem::take(&mut completed_items),
            last_usage.take(),
            turn_usage_total.take(),
            &store,
            &hub,
            &turn_tx,
            &status,
            &mut pending_persistence,
        )
        .await;

        // 此刻本轮已经保存；暂存命令可以安全地变更上下文。
        //
        // 探测的上限先应用：它是纯配置改动、无回执、不影响历史，且必须在本轮
        // 落盘之后（否则正在跑的这轮会被改写语义）。用户命令若也在排队，随后
        // 执行并以它为准——用户的选择永远覆盖后台探测值。
        if let Some(max_images) = pending_image_limit.take()
            && last_persist.is_ok()
        {
            let (next_agent, applied) = apply_session_command(
                agent,
                SessionCommand::HotApplyImageLimit { max_images },
                &provider,
                &config,
                &store,
                &thread_id,
                &hub,
                &turn_tx,
                &status,
                mcp.as_ref(),
                &mcp_workdir,
                &mut pending_persistence,
                Some(&context_inspector),
            )
            .await;
            agent = next_agent;
            last_persist = last_persist.and(applied);
        }
        if let Some(command) = pending_session_command.take() {
            if let Err(error) = &last_persist {
                command.refuse(format!("turn could not be saved: {error}"));
                if let Some(mut turn) = foreground_turn.take() {
                    turn.finish();
                }
                finish_delegation!(run_control, processes_at_start.as_slice());
                continue;
            }
            let clearing = matches!(&command, SessionCommand::Clear { .. });
            let outcome = apply_session_command(
                agent,
                command,
                &provider,
                &config,
                &store,
                &thread_id,
                &hub,
                &turn_tx,
                &status,
                mcp.as_ref(),
                &mcp_workdir,
                &mut pending_persistence,
                Some(&context_inspector),
            )
            .await;
            agent = outcome.0;
            last_persist = last_persist.and(outcome.1);
            if clearing {
                for n in translator.reset_totals() {
                    let _ = write_notification(&hub, &n).await;
                }
            }
            // 与空闲路径同一规则：清空/压缩都换了父会话的可继承历史，来源必须
            // 整组重发布，之后打开的旁支才是当前状态。
            if let Some(source) = &side_source {
                source.refresh(&agent);
            }
            if let Some(mut turn) = foreground_turn.take() {
                turn.finish();
            }
            finish_delegation!(run_control, processes_at_start.as_slice());
            continue;
        }

        // 本轮已经进了父会话的历史。下一次 `/side` 必须看到它——这不是「父变了
        // 所以作废旧旁支」，而是「父有了新内容所以新旁支要包含它」。已打开的旁支
        // 早已按快照冻结，不会因为这次发布而变。
        if let Some(source) = &side_source {
            source.refresh(&agent);
        }
        // Closed on the normal path too, and after the turn is persisted: a close that
        // ran first would tell the daemon the turn ended while it was still being
        // written, which is the one ordering a reader can observe.
        if let Some(mut turn) = foreground_turn.take() {
            turn.finish();
        }
        finish_delegation!(run_control, processes_at_start.as_slice());
    }
}

/// Decides which root (if any) needs `activate()` on this turn.
///
/// A thread that opened normally keeps its root in `pending_activation`, so every
/// turn passes `Some(root)` until `activation_attempted` turns `true`. A degraded
/// thread that recovered via `DelegationReattacher` has `None` in
/// `pending_activation`, so after the first turn stores the reattached root in
/// `foreground_root`, later turns receive `activate = None`. Falling back to
/// `foreground_root` keeps activation retries working for both paths alike.
fn pending_activation_target(
    activation_attempted: bool,
    activate: Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
    foreground_root: Option<&Arc<yi_agent_subagent::thread_root::ThreadRoot>>,
) -> Option<Arc<yi_agent_subagent::thread_root::ThreadRoot>> {
    if activation_attempted {
        return None;
    }
    activate.or_else(|| foreground_root.cloned())
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 取出某个 `macro_rules!` 的完整展开体：从名字后面的第一个 `{` 起按括号
    /// 配对，直到深度归零。这样断言就能只针对这段代码，而不会被文件里其它
    /// `.await` / `lock()` 干扰。
    fn macro_body(source: &str, name: &str) -> String {
        let start = source
            .find(&format!("macro_rules! {name}"))
            .unwrap_or_else(|| panic!("`{name}` must exist"));
        let open = source[start..]
            .find('{')
            .map(|offset| start + offset)
            .expect("a macro has a body");
        let mut depth = 0usize;
        for (offset, ch) in source[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return source[open..=open + offset].to_string();
                    }
                }
                _ => {}
            }
        }
        panic!("`{name}` has no balanced body");
    }

    /// S4（app-server 一半）：driver 经同一条共享函数装工具，并且**不论准备结果**
    /// 都保留本回合的 slot。以前是 `Ok(installed) / Err(failure)` 两分，失败那
    /// 一支不注册工具——一次瞬时故障于是升级成整场会话没有 subagent。
    #[test]
    fn session_spawn_always_available_app_server_registers_tools_unconditionally() {
        let source = include_str!("turn_driver.rs");
        assert!(
            source.contains("install_turn_tools"),
            "the turn driver must install through the shared function"
        );
        assert!(
            source.contains("delegation_turn = Some(Arc::clone(slot));"),
            "the slot must be kept regardless of the prepare outcome"
        );
        // 本文件自己 `include_str!` 进来，所以被禁的旧写法必须用 `concat!` 拼出来：
        // 直接写成一整串会匹配到自己这一行，断言就永远为假。
        let old_split = concat!("Err(failure) => Some(", "failure),");
        assert!(
            !source.contains(old_split),
            "the old `Ok(installed) / Err(failure)` split registered tools only on success"
        );
        // 工具装上还不够：`NotReady` 时若从准备结果里取 `(turn, execution)`，就没
        // 有退役依据（惰性建立的 turn 会被漏掉）。工具注册与「留下 slot」必须
        // 在同一个分支里发生，而不是各自按准备结果分叉。
        let from_prepare = concat!("PreparedTurn::Ready { ", "turn, execution }");
        assert!(
            !source.contains(from_prepare),
            "the install block must not unpack a turn out of the prepare result"
        );
    }

    /// S5（app-server 一半）：回合末的退役依据必须是 slot，而不是准备结果。
    ///
    /// 这是本任务的关键洞：`prepare` 返回 `NotReady` 的回合，turn 可能被之后的
    /// 某次工具调用**惰性**建立起来。旧代码把 `(turn, execution)` 从准备结果里
    /// 取出，于是这一路永远不进退役分支——`end_session_turn` 不发、`record_stopped`
    /// 不调，daemon 那边该执行一直停在 `starting`，下一次进程启动时
    /// `settle_replaced_driver` 只能给 `StopUnproven`，此后再也派不出去。
    ///
    /// 这是**结构性**断言：它证明回合末只认 slot（服务端真实行为见集成层），
    /// 不能证明一次真的惰性建立被退役。
    #[test]
    fn session_spawn_always_available_lazily_established_turn_is_retired() {
        let source = include_str!("turn_driver.rs");
        assert!(
            source.contains(
                "let mut delegation_turn: Option<Arc<yi_agent_subagent::turn_slot::TurnSlot>> = None;"
            ),
            "`delegation_turn` must hold the per-turn slot, so a lazily established turn is \
             still retired"
        );

        let body = macro_body(source, "finish_delegation");
        assert!(
            body.contains("slot.close_local()"),
            "the slot must be closed locally first, without taking the lock"
        );
        assert!(
            body.contains("slot.execution()"),
            "the execution must be read from the slot, not from the prepare result"
        );
        assert!(
            body.contains("slot.finish(&mut guard)"),
            "the turn must be finished from the slot under the driver's own guard"
        );
        assert!(
            body.contains("record_stopped(&execution, joined, tools_stopped)"),
            "the stop proof must be recorded for the role the slot established"
        );

        // 老形状（把准备结果里的 `(turn, execution)` 当成退役依据）必须彻底消失。
        // 同样用 `concat!`：本文件包含自己，整串字面量会匹配到断言本身。
        let prepare_tuple = concat!("Some((", "turn, execution))");
        assert!(
            !source.contains(prepare_tuple),
            "retirement must not be derived from the prepare result any more"
        );
        let tuple_match = concat!("(", "delegation_turn.as_ref(), delegation.as_ref())");
        assert!(
            !source.contains(tuple_match),
            "the slot must not be matched together with the driver in one tuple pattern"
        );

        // `.await` 在前、加锁在后：`std::sync::MutexGuard` 绝不跨 await。
        let joined = body
            .find("let joined")
            .expect("the join must be computed before the lock");
        let lock = body
            .find(".lock()")
            .expect("the driver must be locked for the turn's retirement");
        let finish = body
            .find("slot.finish(")
            .expect("the turn must be finished from the slot");
        assert!(
            joined < lock,
            "`stop_and_join` is an await, so it must be computed before the guard is taken"
        );
        assert!(
            lock < finish,
            "`slot.finish` needs the driver, so it must run under the guard taken above"
        );

        // 宏在回合主体的块表达式里展开：`return` 会退出整个 driver 函数，把落盘与
        // 通知一起跳过。
        assert!(
            !body.contains("return"),
            "the macro must not `return`: it expands inside the turn body"
        );
    }

    /// 回合末的停止上报是**尽力而为**：失败只留一条 warn 日志，不再发
    /// `DelegationStatusUpdated { ready: false, code: "stop_unrecorded" }`。
    ///
    /// 原因在 store/subagent 两侧的沉默接管：新的 driver 换上来时会清掉未结
    /// 的执行行，所以一次失败的上报不再意味着「下一回合被永久拒绝」。既然
    /// 不构成阻塞，就不该在 UI 上弹一条告警横幅。
    ///
    /// 结构性断言：只证明宏里不再拼这个 code，真实行为由集成层覆盖。
    #[test]
    fn finish_delegation_does_not_emit_stop_unrecorded_warning() {
        let source = include_str!("turn_driver.rs");
        let body = macro_body(source, "finish_delegation");
        assert!(
            !body.contains("stop_unrecorded"),
            "stop recording is best-effort and must not emit a stop_unrecorded warning banner"
        );
        assert!(
            body.contains("tracing::warn!"),
            "a stop that could not be recorded must still leave a warn log"
        );
    }

    #[test]
    fn pending_activation_target_retries_reattached_root_when_first_activate_failed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = yi_agent_subagent::thread_root::ThreadRoot::new(
            yi_agent_subagent::binding::RuntimeBinding::fixed(
                yi_agent_subagent::binding::RuntimeHandle {
                    socket_path: dir.path().join("daemon.sock"),
                    workspace_root: dir.path().to_path_buf(),
                    session_id: "sess".to_string(),
                    task_id: "task".to_string(),
                    capability: "cap".to_string(),
                },
            ),
            "thread-1",
            dir.path().to_path_buf(),
            Vec::new(),
        );

        // Turn 1 (reattached): `activate` is Some, `foreground_root` is None.
        let turn1 = pending_activation_target(false, Some(Arc::clone(&root)), None);
        assert!(turn1.is_some(), "reattached turn must activate its root");

        // Turn 2 after turn 1's `activate()` failed: `pending_activation` still
        // holds None so `activate` is None, while `foreground_root` holds the
        // reattached root and `activation_attempted` is still false.
        let turn2 = pending_activation_target(false, None, Some(&root));
        assert!(
            turn2.is_some(),
            "a reattached root whose first activate failed must retry on the next turn"
        );

        // Once activation succeeds, neither `activate` nor `foreground_root` re-runs it.
        let turn3 = pending_activation_target(true, Some(Arc::clone(&root)), Some(&root));
        assert!(
            turn3.is_none(),
            "an already-activated thread must not re-run activate"
        );
    }
}
