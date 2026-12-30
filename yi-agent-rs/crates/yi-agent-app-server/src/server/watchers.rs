//! 子 agent / 进程 / trace 三类观察流的轮询与汇总。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 2）。

use crate::protocol::{Notification, SubagentTotals};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供；走 `crate::server::`
// 路径引用，避免后续搬移改变 `super::` 的含义。
use crate::server::{agent_trace_row, write_notification};

pub(crate) fn trace_rows(
    rows: Vec<yi_agent_store::ipc::IpcTraceRow>,
) -> Vec<crate::protocol::AgentTraceRow> {
    rows.into_iter().map(agent_trace_row).collect()
}

/// Start the conversation's child-list watch, unless one already runs.
///
/// Called from every point that has just made a thread usable — `thread/resume`,
/// `thread/start`, and the list RPC itself. It used to live only in the list RPC,
/// which meant the watch existed only if a client happened to ask for the list
/// *after* the thread was registered: a cold-start client asks before its resume
/// lands (the request is refused with `unknown thread`), and a brand-new thread
/// never asks at all. In both cases nothing established the watch, so no
/// `agent/children/updated` was ever pushed and the rail stayed frozen at
/// whatever the first read returned.
///
/// Idempotent by the caller's map: an existing entry is reused, never replaced.
pub(crate) fn ensure_children_watch(
    hub: &Arc<crate::broadcast::Broadcaster>,
    runtimes: &crate::server::ProjectRuntimes,
    threads: &std::collections::HashMap<String, crate::server::ThreadSession>,
    thread_id: &str,
    initial: Vec<crate::protocol::AgentChild>,
    watches: &mut std::collections::HashMap<String, crate::server::ChildrenWatch>,
) {
    if watches.contains_key(thread_id) {
        return;
    }
    let Some(socket) = crate::server::socket_for_thread(runtimes, threads, thread_id) else {
        // No attached runtime means nothing to observe yet; the next call (a
        // resume that attaches, or a later list read) retries.
        return;
    };
    // sender 取自 session：它由 driver 创建并与之同生共死。取不到（session 已
    // 不在表里）时用一个孤儿 channel —— 汇总照旧发布，只是没有 driver 消费，
    // 等价于没有 subagent 用量。
    let subagent_tx = threads
        .get(thread_id)
        .map(|session| session.subagent_tx.clone())
        .unwrap_or_else(|| tokio::sync::watch::channel(SubagentTotals::default()).0);
    let task = tokio::spawn(watch_children(
        Arc::clone(hub),
        thread_id.to_string(),
        socket,
        initial,
        subagent_tx,
    ));
    watches.insert(thread_id.to_string(), crate::server::ChildrenWatch { task });
}

/// 子任务列表与 subagent 用量的轮询周期。
///
/// 500ms 是「右侧栏能接受的最慢刷新」的旧值；子 agent 的收尾瞬间与最后一次
/// 用量写入之间常只差一两拍，慢一拍就表现为「任务已完成、数字还是旧的」。
/// 200ms 仍远低于一次 `ListTaskSummaries` 的本地 IPC 成本，也不会让守护进程
/// 变忙。
pub(crate) const CHILDREN_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// 替换式重建某 thread 的子任务守望者。
///
/// `thread/resume` 会重建 `turn_driver` 与 `(subagent_tx, subagent_rx)`；
/// 旧守望者手里攥的是**已废弃的那一个** `subagent_tx`，它继续正常推送列表变更，
/// 但新 driver 的 `subagent_rx` 永远收不到 `changed()`，会话页的 subagent 用量
/// 就此停滞。故 resume 路径必须先停旧守望者，再按新的 `subagent_tx` 重建。
///
/// 与 `agent/children/list` / `thread/start` 用的幂等 [`ensure_children_watch`]
/// 相对：那两条路径不该打断一个正常运行的守望者。
pub(crate) async fn replace_children_watch(
    hub: &Arc<crate::broadcast::Broadcaster>,
    runtimes: &crate::server::ProjectRuntimes,
    threads: &std::collections::HashMap<String, crate::server::ThreadSession>,
    thread_id: &str,
    initial: Vec<crate::protocol::AgentChild>,
    watches: &mut std::collections::HashMap<String, crate::server::ChildrenWatch>,
) {
    if let Some(previous) = watches.remove(thread_id) {
        previous.stop().await;
    }
    ensure_children_watch(hub, runtimes, threads, thread_id, initial, watches);
}
/// 这个轮询失败是否在说「那个守护进程已经不在了」。
///
/// 只认 `connect` 阶段就可能出现的失败——请求一个字节都没写出去，也没有任何
/// 进程在监听那个路径。`TimedOut` / `WouldBlock` 必须留在外面：它们证明对端
/// **接了连接**却迟迟不应答，那是忙，不是死；把忙当成死会让一次慢查询永久
/// 停掉右侧栏的推送。`UnexpectedEof` / `TruncatedFrame` 同样在写入之后，属
/// 含糊情形，继续轮询即可。
///
/// 判据本身住在 [`yi_agent_store::ipc::IpcError::is_transport_gone`]，但与它
/// 并不完全相同：那边有七种（含 `UnexpectedEof`），这里只有六种。差的那一种
/// 正是本函数存活的意义——守望者退出是一次性的，判错就没有下一轮来纠正；而
/// `attach::is_dead_io` 判错最多多重试一次。所以差异留在调用点，不改判据。
fn socket_is_gone(error: &yi_agent_store::ipc::IpcError) -> bool {
    error.is_transport_gone()
        && !matches!(
            error,
            yi_agent_store::ipc::IpcError::Io(io)
                if io.kind() == std::io::ErrorKind::UnexpectedEof
        )
}

/// Push the conversation's child list whenever it changes.
///
/// The first frame is skipped: the caller has just answered the same question
/// synchronously, so pushing it again would be a duplicate. Every later
/// difference is pushed whole, because the list is small and a client that
/// applies it wholesale cannot drift out of order.
pub(crate) async fn watch_children(
    hub: Arc<crate::broadcast::Broadcaster>,
    thread_id: String,
    socket: PathBuf,
    initial: Vec<crate::protocol::AgentChild>,
    // 用量汇总的去处。用 `watch` 而非 `mpsc`：这里只关心最新值，且写端是独立
    // 任务，`mpsc` 满队列会让它卡住。
    subagent_tx: tokio::sync::watch::Sender<SubagentTotals>,
) {
    let mut last = initial;
    // 起始快照非空时立刻发布一次：`subagent_tx` 是 resume 时新开的 watch 通道，
    // 初值全零；若这条列表此后不再变化，下面的 diff 分支永不触发，新 driver 就
    // 一直读到 0。发布放在第一次轮询之前，恢复会话后毫秒级就有真实汇总。
    let initial_totals = subagent_totals(&last);
    if initial_totals != SubagentTotals::default() {
        subagent_tx.send_replace(initial_totals);
    }
    // `initial` 为空（`thread/resume` / `thread/start` 传入 `Vec::new()`）时，
    // 调用方尚未同步问过 daemon：首轮直接拉取，消除首屏等待；非空时
    // （`agent/children/list` 刚查过一次）先等一拍，避免紧邻的重复 IPC。
    let mut sleep_first = !last.is_empty();
    loop {
        if sleep_first {
            tokio::time::sleep(CHILDREN_POLL_INTERVAL).await;
        } else {
            sleep_first = true;
        }
        // 同步 IPC 必须离开 worker：这个看守任务与整个 app-server 共享
        // runtime，一次慢 daemon 若在这里就地阻塞，全线 RPC、定时器与取消
        // 都会排在它后面（与 `forward_to_daemon` 同一处缺陷）。
        let poll_socket = socket.clone();
        let poll_thread = thread_id.clone();
        let polled = tokio::task::spawn_blocking(move || {
            yi_agent_store::ipc::DaemonClient::with_socket(poll_socket).list_tasks(
                None,
                false,
                Some(poll_thread),
            )
        })
        .await;
        let tasks = match polled {
            Ok(Ok(tasks)) => tasks,
            // 非摘要帧 / 非 IPC 层的失败：typed 客户端把它们都归成 `Err`，
            // 与原来「收到别的帧」同属「这一拍不算数」，继续轮询。
            Ok(Err(yi_agent_store::ipc::IpcError::Io(io)))
                if io.kind() == std::io::ErrorKind::InvalidData =>
            {
                tracing::warn!(%thread_id, %io, "children watch received non-summary response");
                continue;
            }
            // 守护进程「连不上」不是一次抖动，而是「它不在了」：会话所在项目
            // 的 daemon 已退出，或整个 runtime 目录被删（worktree 被移除）。
            // 这种状态不会自行恢复——恢复的路径是重新 attach，而那条路径会建
            // 一个新的守望者——所以继续按轮询周期问下去只是在写日志：2026-11-27
            // 两条孤儿会话一小时打掉 5 万条告警，占当天全部日志的 99%。
            Ok(Err(error)) if socket_is_gone(&error) => {
                tracing::info!(
                    %thread_id,
                    %error,
                    "children watch stopped: the daemon socket is gone"
                );
                return;
            }
            // 其余失败仍按「暂时不可用」处理：读超时只证明守护进程接了连接却
            // 没应答（它正忙），下一轮还应当继续问。
            Ok(Err(error)) => {
                tracing::warn!(%thread_id, %error, "children watch poll failed");
                continue;
            }
            // 看守任务本身被取消 / panic：无法判断 daemon 状态，按「暂时不可用」
            // 继续，下一轮重建 blocking 任务即可。
            Err(join_error) => {
                tracing::warn!(%thread_id, %join_error, "children watch poll task failed");
                continue;
            }
        };
        let current = children_for_thread(&tasks, &thread_id);
        if current == last {
            continue;
        }
        last = current.clone();
        // 用量与列表同源（都来自这次 ListTaskSummaries），故在同一次推送里一起更新，
        // 客户端不会看到"列表已变、数字未变"的中间态。
        //
        // `send_replace` 永不失败、也不阻塞：没有 receiver（driver 已退出）时值仍
        // 写进共享槽，下一个 driver 起来能立刻读到最新值。
        subagent_tx.send_replace(subagent_totals(&current));
        let notification = Notification::AgentChildrenUpdated {
            thread_id: thread_id.clone(),
            children: current,
        };
        if write_notification(&hub, &notification).await.is_err() {
            return;
        }
    }
}
/// 把 manager 的状态广播转成 `process/updated` 通知。
///
/// 状态变化一律转发；`Output` 只做**增量 URL 探测**：读该进程自上次游标以来的
/// 新输出，提取本机 dev server 地址并写入会话缓存，只有在真的发现此前未见过的
/// 地址时才推一条 `process/updated { state: "running" }`（前端收到即重拉
/// `process/list`）。这条闸门是必须的：高频日志若每行都转发，前端会被迫不停
/// 重拉列表；而完全不转发，dev server 打印 URL 时前端又永远不知道。
///
/// 缓存与 `process/list` 共用同一份 `Arc`（见
/// [`crate::session::ThreadSession::detected_urls`]），因此启动横幅被后续日志挤出
/// 64KB 尾部窗口后，地址依然能从这里读到。
///
/// 关闭 thread 时由调用方 abort。
pub(crate) async fn watch_processes(
    hub: Arc<crate::broadcast::Broadcaster>,
    thread_id: String,
    manager: Arc<yi_agent_tools::ProcessManager>,
    mut rx: tokio::sync::broadcast::Receiver<yi_agent_tools::ProcessEvent>,
    detected_urls: Arc<std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>>,
) {
    use yi_agent_tools::{ProcessEvent, ProcessSelector};
    // 每个进程的增量读游标。只在 `Output` 上推进；进程退出时移除，避免条目
    // 随进程数无限增长（缓存里的 URL 不随之清空，那是给 `process/list` 读的）。
    let mut cursors: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    loop {
        match rx.recv().await {
            Ok(event) => {
                if let ProcessEvent::Output { process_id } = event {
                    let cursor = cursors.get(&process_id).copied().unwrap_or(0);
                    let read = manager
                        .read(
                            ProcessSelector::Id(process_id.clone()),
                            Some(cursor),
                            64 * 1024,
                        )
                        .await;
                    // 读失败（进程刚退出等）只意味着这一拍没有可解析的输出：留着
                    // 旧游标，下一拍或终态事件会收拾。
                    let Ok(result) = read else { continue };
                    cursors.insert(process_id.clone(), result.next_cursor);
                    let newly_found = crate::preview_urls::extract_local_urls(&format!(
                        "{}\n{}",
                        result.stdout, result.stderr
                    ));
                    if newly_found.is_empty() {
                        continue;
                    }
                    let discovered = {
                        let mut cache = detected_urls
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        crate::preview_urls::merge_detected_urls(
                            cache.entry(process_id.clone()).or_default(),
                            newly_found,
                        )
                    };
                    if !discovered {
                        // 同一批地址又出现一次（热重载、心跳、启动横幅重复打印）：
                        // 前端已经知道它们，不需要再拉一次列表。
                        continue;
                    }
                    let _ = write_notification(
                        &hub,
                        &Notification::ProcessUpdated {
                            thread_id: thread_id.clone(),
                            process_id,
                            state: "running".to_string(),
                        },
                    )
                    .await;
                    continue;
                }
                let (process_id, state) = match event {
                    ProcessEvent::Started { process_id } => (process_id, "starting"),
                    ProcessEvent::Ready { process_id } => (process_id, "ready"),
                    ProcessEvent::Exited { process_id, .. } => (process_id, "exited"),
                    ProcessEvent::Killed { process_id } => (process_id, "killed"),
                    // 上面已单独处理（含 `continue`），这里不可能命中。
                    ProcessEvent::Output { .. } => continue,
                };
                // 只在**终态**丢弃游标：`Started`/`Ready` 之后还会有输出，此时若把
                // 游标清零，下一拍会重读已扫过的 64KB（去重后不重复通知，但白读）。
                if matches!(state, "exited" | "killed") {
                    cursors.remove(&process_id);
                }
                let _ = manager.list(); // 保证条目仍在(仅作存在性自检,结果丢弃)
                let _ = write_notification(
                    &hub,
                    &Notification::ProcessUpdated {
                        thread_id: thread_id.clone(),
                        process_id,
                        state: state.to_string(),
                    },
                )
                .await;
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}
/// Forward a watched task's rows until the stream ends or the task is aborted.
///
/// The subscription is non-blocking so the task yields between polls; it ends on
/// its own when the daemon closes the stream, and is aborted when the client
/// unwatches, watches another task, or closes the thread.
pub(crate) async fn stream_trace(
    hub: Arc<crate::broadcast::Broadcaster>,
    thread_id: String,
    task_id: String,
    socket: PathBuf,
    after_id: i64,
) {
    // 订阅是一次同步 `connect` + 写请求（且 `connect` 没有超时），在 async fn
    // 里就地做会与 `forward_to_daemon` 一样把 worker 停住：daemon 卡住时整条
    // 推送循环都排在它后面。订阅本身丢给 blocking 池，`set_nonblocking` 是
    // 纯 setsockopt，留在本任务上即可。
    let subscribe_socket = socket.clone();
    let subscribe_task = task_id.clone();
    let subscribed = tokio::task::spawn_blocking(move || {
        yi_agent_store::ipc::DaemonClient::with_socket(subscribe_socket).subscribe_trace(
            after_id,
            std::slice::from_ref(&subscribe_task),
            &[],
        )
    })
    .await;
    let subscription = match subscribed {
        Ok(Ok(subscription)) => subscription,
        Ok(Err(error)) => {
            tracing::warn!(%error, %thread_id, %task_id, "trace watch could not subscribe");
            return;
        }
        Err(join_error) => {
            tracing::warn!(%join_error, %thread_id, %task_id, "trace watch subscribe task failed");
            return;
        }
    };
    if let Err(error) = subscription.set_nonblocking(true) {
        tracing::warn!(%error, %thread_id, %task_id, "trace watch could not poll");
        return;
    }
    let mut subscription = subscription;
    loop {
        match subscription.try_row() {
            Ok(Some(row)) => {
                let notification = Notification::AgentTraceEvent {
                    thread_id: thread_id.clone(),
                    task_id: task_id.clone(),
                    row: agent_trace_row(row),
                };
                if write_notification(&hub, &notification).await.is_err() {
                    return;
                }
            }
            // Nothing yet, or the stream ended: either way, yield and retry.
            // The stream ending is indistinguishable from a quiet moment by
            // design, so the loop is bounded by the abort that the caller does.
            Ok(None) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(error) => {
                tracing::warn!(%error, %thread_id, %task_id, "trace watch stream failed");
                return;
            }
        }
    }
}
/// Trimmed text, or `None` when there is nothing but whitespace.
///
/// A blank objective is not an objective: the client would render an empty
/// bubble for `Some("  ")` and a real one for `None`, so normalize here rather
/// than teaching every renderer to trim.
fn non_blank(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The children of one conversation, derived from a task-summary snapshot.
///
/// A conversation is scoped by the `thread_id` the spawner bound into its tools,
/// not by the directory: several conversations can share one directory and one
/// attached root, so the marker is the only thing that separates their children.
/// Root tasks are never children, and the `thread_id` filter is exact, so an
/// untagged task belongs to no conversation rather than to all of them.
pub(crate) fn children_for_thread(
    tasks: &[yi_agent_store::ipc::IpcTaskSummary],
    thread_id: &str,
) -> Vec<crate::protocol::AgentChild> {
    tasks
        .iter()
        .filter(|task| !task.is_root)
        .filter(|task| task.thread_id.as_deref() == Some(thread_id))
        .map(|task| crate::protocol::AgentChild {
            task_id: task.task_id.clone(),
            // 委派时写下的目标，来自 `ListTaskSummaries`（v20 起持久化）。
            objective: non_blank(task.objective.as_deref()),
            state: task.state.clone(),
            // 最新一条 trace 的一行摘要；静默/老 daemon 时为 `None`。
            last_step: non_blank(task.last_step.as_deref()),
            parent_task_id: task.parent_task_id.clone(),
            // 用量随列表一起给：客户端因此不需要为每个子任务再问一次。
            usage: crate::protocol::AgentChildUsage {
                input_tokens: task.usage.input_tokens,
                output_tokens: task.usage.output_tokens,
                cache_read_tokens: task.usage.cache_read_tokens,
            },
            // 角色以 snake_case 上线，与 `models.json` 的键、TUI/前端的枚举同一套拼写。
            subagent_role: task.subagent_role.map(|role| role.as_str().to_string()),
            // 模型名规范化空白后再给前端：`Some("  ")` 会渲染成一个空标签。
            model: non_blank(task.model.as_deref()),
        })
        .collect()
}
/// 一个会话里所有子任务的用量之和。
///
/// 对**整份列表**求和而不是只算运行中的：已完成的子任务烧掉的 token 同样是这个
/// 会话的真实开销，累计值必须包含它们。
pub(crate) fn subagent_totals(children: &[crate::protocol::AgentChild]) -> SubagentTotals {
    children
        .iter()
        .fold(SubagentTotals::default(), |mut acc, child| {
            acc.input = acc.input.saturating_add(child.usage.input_tokens);
            acc.output = acc.output.saturating_add(child.usage.output_tokens);
            acc.cache_read = acc.cache_read.saturating_add(child.usage.cache_read_tokens);
            acc
        })
}

/// 停掉一个 thread 的 trace 守望者。
///
/// 只碰 `traces`：`agent/trace/unwatch` 的含义是「客户端离开这个任务的详情」，
/// 不是「关掉这个会话的一切」。子任务列表与进程状态流各有自己的生命周期，
/// 由 `thread/delete`（经 [`stop_thread_watches`]）负责收尾。
pub(crate) async fn stop_trace_watch(
    thread_id: &str,
    traces: &mut std::collections::HashMap<String, crate::server::TraceWatch>,
) {
    if let Some(watch) = traces.remove(thread_id) {
        watch.stop().await;
    }
}

/// 拆掉一个 thread 的三类守望者：`thread/delete` 用。
///
/// 会话都没了，它的轨迹流、子任务列表和进程状态流都必须结束；先复用
/// [`stop_trace_watch`] 停轨迹，再停另外两类。
pub(crate) async fn stop_thread_watches(
    thread_id: &str,
    traces: &mut std::collections::HashMap<String, crate::server::TraceWatch>,
    children: &mut std::collections::HashMap<String, crate::server::ChildrenWatch>,
    processes: &mut std::collections::HashMap<String, crate::server::ProcessWatch>,
) {
    stop_trace_watch(thread_id, traces).await;
    if let Some(watch) = children.remove(thread_id) {
        watch.stop().await;
    }
    if let Some(watch) = processes.remove(thread_id) {
        watch.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;

    type DetectedUrls = Arc<StdMutex<HashMap<String, Vec<String>>>>;

    fn empty_detected_urls() -> DetectedUrls {
        Arc::new(StdMutex::new(HashMap::new()))
    }

    fn empty_runtimes() -> crate::server::ProjectRuntimes {
        Arc::new(StdMutex::new(HashMap::new()))
    }

    fn session_at(dir: &std::path::Path, thread_id: &str) -> crate::server::ThreadSession {
        let (prompt_tx, _prompt_rx) = tokio::sync::mpsc::channel(1);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel(1);
        let (interject_tx, _interject_rx) = tokio::sync::mpsc::channel(1);
        let (session_tx, _session_rx) = tokio::sync::mpsc::channel(1);
        crate::server::ThreadSession {
            thread_id: thread_id.to_string(),
            cwd: dir.display().to_string(),
            model: "test".to_string(),
            active_turn_id: None,
            persistent_mode: crate::session::empty_persistent_mode_controller(),
            side_source: None,
            yolo: yi_agent_core::autonomy::YoloSwitch::new(false),
            detected_urls: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            process_manager: yi_agent_tools::ProcessManager::new(std::env::temp_dir()),
            mcp: None,
            prompt_tx,
            interrupt_tx,
            interject_tx,
            in_flight_interjections: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            session_tx,
            store: Arc::new(crate::thread_store::ThreadStore::new(dir)),
            status: Arc::new(StdMutex::new(crate::protocol::ThreadStatus::Idle)),
            subagent_tx: tokio::sync::watch::channel(crate::protocol::SubagentTotals::default()).0,
            writer_lock: None,
            live_session: None,
            context_inspector: crate::session::empty_context_inspector(),
        }
    }

    /// 没有 attach 的项目 runtime 时不要建守望者：`watch_children` 只有 socket
    /// 才能轮询，建出来也只会每轮空转并永远推不出一帧。等到真正 attach 的
    /// 那次调用（下一次 resume 或列表读取）再建。
    #[tokio::test]
    async fn ensure_children_watch_skips_when_no_runtime_is_attached() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session_at(dir.path(), "thread-a"));
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let mut watches = HashMap::new();

        ensure_children_watch(
            &hub,
            &empty_runtimes(),
            &threads,
            "thread-a",
            Vec::new(),
            &mut watches,
        );

        assert!(
            watches.is_empty(),
            "no attached runtime means nothing to observe; a watch here would spin forever"
        );
    }

    /// 有 attach 的项目 runtime 时必须真的建起来——这是右侧栏能收到
    /// `agent/children/updated` 的唯一来源。
    #[tokio::test]
    async fn ensure_children_watch_starts_once_a_runtime_is_attached() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session_at(dir.path(), "thread-a"));
        let hub = Arc::new(crate::broadcast::Broadcaster::new());

        // 一个 fixed binding：`current()` 恒给出这份句柄，而 `socket_for_thread`
        // 只读 socket 路径的存在性，不去连它。
        let handle = yi_agent_subagent::binding::RuntimeHandle {
            socket_path: dir.path().join("runtime.sock"),
            workspace_root: dir.path().to_path_buf(),
            session_id: "s".to_string(),
            task_id: "t".to_string(),
            capability: "c".to_string(),
        };
        let key = crate::server::project_key(dir.path());
        let mut runtimes = HashMap::new();
        runtimes.insert(
            key,
            Ok(yi_agent_subagent::binding::RuntimeBinding::fixed(handle)),
        );
        let runtimes: crate::server::ProjectRuntimes = Arc::new(StdMutex::new(runtimes));

        let mut watches = HashMap::new();
        ensure_children_watch(
            &hub,
            &runtimes,
            &threads,
            "thread-a",
            Vec::new(),
            &mut watches,
        );

        assert_eq!(watches.len(), 1, "an attached runtime must start the watch");
        assert!(
            !watches["thread-a"].task.is_finished(),
            "the watch must still be polling"
        );
        if let Some(watch) = watches.remove("thread-a") {
            watch.stop().await;
        }
    }

    /// 建好守望者之后必须真的推得出 `agent/children/updated`——这是右侧栏看到
    /// 状态变化的唯一来源。假 daemon 只说 IPC：第一次问列表时报「什么都没有」，
    /// 之后报一个子任务，守望者应把第二份列表整份推出去。
    ///
    /// 起始快照传空，正是 `thread/resume` / `thread/start` 的用法：那两条路径
    /// 没有同步回答过列表问题，所以第一轮轮询拿到的东西必须推出去，否则只建了
    /// 一个永不发声的任务。
    #[tokio::test]
    #[cfg(unix)]
    async fn a_children_watch_started_at_thread_readiness_pushes_the_first_real_list() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::TempDir::new().unwrap();
        let socket_path = dir.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();

        // 假 daemon：第一问回空表，之后回一个 running 子任务。
        let server = std::thread::spawn(move || {
            let mut answered = 0usize;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .is_err()
                {
                    continue;
                }
                let request: yi_agent_store::ipc::RequestEnvelope =
                    serde_json::from_str(&line).expect("watch sends well-formed IPC");
                assert!(
                    matches!(
                        &request.command,
                        yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
                            thread_id: Some(t),
                            ..
                        } if t == "thread-a"
                    ),
                    "children watch must scope ListTaskSummaries to its own thread_id, got: {:?}",
                    request.command
                );
                let tasks = if answered == 0 {
                    Vec::new()
                } else {
                    vec![yi_agent_store::ipc::IpcTaskSummary {
                        task_id: "child-1".to_string(),
                        state: "running".to_string(),
                        is_root: false,
                        parent_task_id: Some("root".to_string()),
                        thread_id: Some("thread-a".to_string()),
                        usage: yi_agent_store::ipc::IpcTaskUsage::default(),
                        role: "execution".to_string(),
                        container_activity: "unknown".to_string(),
                        historical_execution_state: None,
                        objective: Some("do the thing".to_string()),
                        subagent_role: None,
                        model: None,
                        last_step: Some("running tests".to_string()),
                    }]
                };
                answered += 1;
                let reply = yi_agent_store::ipc::ResponseEnvelope {
                    protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                    request_id: request.request_id,
                    event_id: None,
                    event: None,
                    result: yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks },
                };
                let body = serde_json::to_vec(&reply).unwrap();
                let _ = stream.write_all(&body);
                let _ = stream.write_all(b"\n");
                let _ = stream.flush();
            }
        });

        // 客户端：一个订阅了 thread-a 的连接，用来收推送。
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let client = crate::broadcast::ClientId::local();
        let mut frames = hub.register_reliable(client.clone());
        hub.subscribe(&client, vec!["thread-a".to_string()]);

        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session_at(dir.path(), "thread-a"));
        let handle = yi_agent_subagent::binding::RuntimeHandle {
            socket_path,
            workspace_root: dir.path().to_path_buf(),
            session_id: "s".to_string(),
            task_id: "t".to_string(),
            capability: "c".to_string(),
        };
        let mut runtimes = HashMap::new();
        runtimes.insert(
            crate::server::project_key(dir.path()),
            Ok(yi_agent_subagent::binding::RuntimeBinding::fixed(handle)),
        );
        let runtimes: crate::server::ProjectRuntimes = Arc::new(StdMutex::new(runtimes));

        let mut watches = HashMap::new();
        ensure_children_watch(
            &hub,
            &runtimes,
            &threads,
            "thread-a",
            Vec::new(),
            &mut watches,
        );

        // 首轮立即拉取（`initial` 为空），第二拍才拿到真列表，故给足两轮的时间。
        let pushed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let frame = frames.recv().await.expect("the client stays registered");
                if frame.get("method").and_then(|m| m.as_str()) == Some("agent/children/updated") {
                    break frame;
                }
            }
        })
        .await
        .expect("the watch must push the first real list");

        assert_eq!(pushed["params"]["threadId"], "thread-a");
        assert_eq!(pushed["params"]["children"][0]["taskId"], "child-1");
        assert_eq!(pushed["params"]["children"][0]["state"], "running");

        if let Some(watch) = watches.remove("thread-a") {
            watch.stop().await;
        }
        // 假 daemon 的线程随进程结束，不必在这里 join：它的 listener 仍持有
        // 那份 inode，而 TempDir 已经把它从目录里摘掉了。
        drop(server);
    }

    /// 播种时那条 socket 就已经不存在了（会话所在项目的守护进程早已退出、或
    /// 其 runtime 目录被删），守望者必须自己结束，不能按轮询周期空转到本进程
    /// 退出。
    ///
    /// 现场：2026-11-27 两条孤儿会话在一小时内打掉 5 万条 `children watch poll
    /// failed`（占当天全部告警的 99%）。日志被这类噪声淹没的同时，真问题反而
    /// 看不见。
    ///
    /// 判据是**定向**的：只认「连不上或路径不存在」这类传输层失败，且必须在
    /// 一次轮询内就放弃——不是攒够若干次失败再退，因为守护进程没了之后它不会
    /// 自己回来（回来的路径是重新 attach，那会建一个新的守望者）。
    #[tokio::test]
    async fn a_children_watch_stops_itself_when_the_daemon_socket_is_already_gone() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session_at(dir.path(), "thread-a"));
        let hub = Arc::new(crate::broadcast::Broadcaster::new());

        // 句柄指向一个从未被 bind 过的路径：`socket_for_thread` 只看路径存在性，
        // 因此守望者照建；但第一次 `connect` 必然 `NotFound`。
        let handle = yi_agent_subagent::binding::RuntimeHandle {
            socket_path: dir.path().join("runtime.sock"),
            workspace_root: dir.path().to_path_buf(),
            session_id: "s".to_string(),
            task_id: "t".to_string(),
            capability: "c".to_string(),
        };
        let mut runtimes = HashMap::new();
        runtimes.insert(
            crate::server::project_key(dir.path()),
            Ok(yi_agent_subagent::binding::RuntimeBinding::fixed(handle)),
        );
        let runtimes: crate::server::ProjectRuntimes = Arc::new(StdMutex::new(runtimes));

        let mut watches = HashMap::new();
        ensure_children_watch(
            &hub,
            &runtimes,
            &threads,
            "thread-a",
            Vec::new(),
            &mut watches,
        );

        // 一轮轮询是 CHILDREN_POLL_INTERVAL；给足两轮以上的时间，足以区分
        // 「自己停了」与「还没开始」。
        let watch = watches.remove("thread-a").expect("the watch is seeded");
        let finished = tokio::time::timeout(std::time::Duration::from_millis(1500), watch.task)
            .await
            .is_ok();
        assert!(
            finished,
            "a watch whose socket is already gone must stop itself, not poll forever"
        );
    }

    /// 判据的边界：连不上 / 路径没了 / 对端已关，属「守护进程不在了」；
    /// **读超时不属于这一类**。后者证明对端接了连接却没应答（它正忙），把它
    /// 当成「死」会让一次慢查询永久停掉右侧栏推送——那正是 2026-11-01 让委派
    /// 工具误判守护进程已死的同一个坑。
    #[test]
    fn only_a_failure_that_never_reached_the_daemon_counts_as_gone() {
        use std::io::{Error, ErrorKind};
        use yi_agent_store::ipc::IpcError;

        for kind in [
            ErrorKind::NotFound,
            ErrorKind::ConnectionRefused,
            ErrorKind::ConnectionReset,
            ErrorKind::ConnectionAborted,
            ErrorKind::BrokenPipe,
            ErrorKind::NotConnected,
        ] {
            assert!(
                socket_is_gone(&IpcError::Io(Error::from(kind))),
                "{kind:?} means nothing is listening any more"
            );
        }

        for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock] {
            assert!(
                !socket_is_gone(&IpcError::Io(Error::from(kind))),
                "{kind:?} proves the peer accepted and then went quiet: busy, not gone"
            );
        }

        assert!(
            !socket_is_gone(&IpcError::TruncatedFrame { received: 3 }),
            "a truncated frame happened after the request was written; the next poll decides"
        );
    }

    /// `UnexpectedEof` 与共享判据的差：这里不算「不在」。
    ///
    /// 共享的 `is_transport_gone` 把它算作消失，因为委派工具判错最多多重试一次；
    /// 守望者判错就永久停掉右侧栏推送。EOF 说明对端接过连接、写了一半才关，
    /// 下一轮轮询可能就恢复了，所以这里必须留给下一轮。
    #[test]
    fn an_eof_after_a_partial_frame_keeps_the_watch_alive() {
        use std::io::{Error, ErrorKind};
        use yi_agent_store::ipc::IpcError;

        assert!(
            !socket_is_gone(&IpcError::Io(Error::from(ErrorKind::UnexpectedEof))),
            "an EOF means bytes did come back: poll again instead of stopping forever"
        );
        assert!(
            IpcError::Io(Error::from(ErrorKind::UnexpectedEof)).is_transport_gone(),
            "the shared predicate still calls it gone; the watcher is the deliberate exception"
        );
    }

    /// 幂等：已有守望者时不得替换。`thread/resume` 与列表 RPC 现在都会调用这个
    /// 函数，若它见一次建一次，每读一次列表就会多一个轮询任务，且旧的无人 abort。
    #[tokio::test]
    async fn ensure_children_watch_keeps_the_existing_watch() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session_at(dir.path(), "thread-a"));
        let hub = Arc::new(crate::broadcast::Broadcaster::new());

        // 一个永不自己结束的占位 task，`abort` 之后才结束。
        let existing = tokio::spawn(std::future::pending::<()>());
        let existing_abort = existing.abort_handle();
        let mut watches = HashMap::new();
        watches.insert(
            "thread-a".to_string(),
            crate::server::ChildrenWatch { task: existing },
        );

        ensure_children_watch(
            &hub,
            &empty_runtimes(),
            &threads,
            "thread-a",
            Vec::new(),
            &mut watches,
        );

        assert_eq!(watches.len(), 1, "the caller's map must not grow");
        assert!(
            !existing_abort.is_finished(),
            "the original watch must survive the second call"
        );
        assert!(
            !watches["thread-a"].task.is_finished(),
            "the map must still hold the original, running task"
        );
        if let Some(watch) = watches.remove("thread-a") {
            watch.stop().await;
        }
    }

    /// 起始快照非空时，守望者必须立刻把汇总写进 `subagent_tx`——不等第一次
    /// 轮询、也不等列表发生变化。
    ///
    /// 现场缺陷：`thread/resume` 会新建 driver 与 `(subagent_tx, subagent_rx)`，
    /// 而这个通道的**初值是全零**。旧守望者只在列表 diff 时才 `send_replace`，
    /// 于是 resume 之后如果子任务都已经完成、列表不再变化，新 driver 永远拿不到
    /// 真实汇总，UI 停在 0。
    #[tokio::test]
    #[cfg(unix)]
    async fn watch_children_emits_initial_nonzero_totals_even_without_poll_diff() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("no-poll.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let (tx, mut rx) = tokio::sync::watch::channel(SubagentTotals::default());
        let initial = vec![crate::protocol::AgentChild {
            task_id: "leaf-1".to_string(),
            parent_task_id: Some("child-1".to_string()),
            objective: Some("grandchild".to_string()),
            state: "completed".to_string(),
            last_step: None,
            subagent_role: None,
            model: None,
            usage: crate::protocol::AgentChildUsage {
                input_tokens: 400,
                output_tokens: 80,
                cache_read_tokens: 10,
            },
        }];

        let task = tokio::spawn(watch_children(
            Arc::clone(&hub),
            "thread-init".to_string(),
            socket,
            initial,
            tx,
        ));

        tokio::time::timeout(Duration::from_millis(100), rx.changed())
            .await
            .expect("initial non-zero totals must be published immediately")
            .unwrap();
        assert_eq!(
            *rx.borrow(),
            SubagentTotals {
                input: 400,
                output: 80,
                cache_read: 10,
            }
        );
        task.abort();
    }

    /// `replace_children_watch` 必须停掉旧任务，并把新的 `subagent_tx` 绑上去。
    ///
    /// 现场缺陷：`thread/resume` 新建 driver 后若沿用守卫式的 `ensure_*`，
    /// 旧守望者会继续向已废弃的 `subagent_tx` 写入，新 driver 永远收不到
    /// `subagent_rx.changed()`，会话页的 subagent 用量停滞。
    #[tokio::test]
    #[cfg(unix)]
    async fn replace_children_watch_stops_old_task_and_binds_new_sender() {
        let dir = tempfile::TempDir::new().unwrap();
        let socket = dir.path().join("runtime.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let hub = Arc::new(crate::broadcast::Broadcaster::new());

        // 一个 fixed binding：`socket_for_thread` 只读 socket 路径，不去连它。
        let handle = yi_agent_subagent::binding::RuntimeHandle {
            socket_path: socket.clone(),
            workspace_root: dir.path().to_path_buf(),
            session_id: "s".to_string(),
            task_id: "t".to_string(),
            capability: "c".to_string(),
        };
        let mut runtimes = HashMap::new();
        runtimes.insert(
            crate::server::project_key(dir.path()),
            Ok(yi_agent_subagent::binding::RuntimeBinding::fixed(handle)),
        );
        let runtimes: crate::server::ProjectRuntimes = Arc::new(StdMutex::new(runtimes));

        // 新 driver 的通道：replace 之后它必须收到起始汇总。
        let (new_tx, mut new_rx) = tokio::sync::watch::channel(SubagentTotals::default());
        let mut session = session_at(dir.path(), "thread-a");
        session.subagent_tx = new_tx;
        let mut threads = HashMap::new();
        threads.insert("thread-a".to_string(), session);

        // 旧守望者：一个永不自己结束的占位任务。
        let old_task = tokio::spawn(std::future::pending::<()>());
        let old_abort = old_task.abort_handle();
        let mut watches = HashMap::new();
        watches.insert(
            "thread-a".to_string(),
            crate::server::ChildrenWatch { task: old_task },
        );

        let seeded = vec![crate::protocol::AgentChild {
            task_id: "t-1".to_string(),
            parent_task_id: Some("root".to_string()),
            objective: Some("child".to_string()),
            state: "completed".to_string(),
            last_step: None,
            subagent_role: None,
            model: None,
            usage: crate::protocol::AgentChildUsage {
                input_tokens: 120,
                output_tokens: 30,
                cache_read_tokens: 50,
            },
        }];

        replace_children_watch(&hub, &runtimes, &threads, "thread-a", seeded, &mut watches).await;
        assert!(
            old_abort.is_finished(),
            "old children watch must be aborted on replace"
        );

        tokio::time::timeout(Duration::from_millis(200), new_rx.changed())
            .await
            .expect("new driver's subagent_rx must receive initial totals")
            .unwrap();
        assert_eq!(
            *new_rx.borrow(),
            SubagentTotals {
                input: 120,
                output: 30,
                cache_read: 50,
            }
        );
        if let Some(watch) = watches.remove("thread-a") {
            watch.stop().await;
        }
    }

    /// `initial` 为空时（`thread/resume` / `thread/start`），首轮不 sleep：
    /// 恢复会话后必须在远小于旧 500ms 的窗口内拿到真实汇总与列表，否则首屏
    /// 会先显示 0 再跳。
    #[tokio::test]
    #[cfg(unix)]
    async fn watch_children_with_empty_initial_polls_immediately() {
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixListener;

        let dir = tempfile::TempDir::new().unwrap();
        let socket_path = dir.path().join("runtime.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();

        // 假 daemon：第一问就回一个带用量的子任务。
        let server = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut line = String::new();
                if BufReader::new(stream.try_clone().unwrap())
                    .read_line(&mut line)
                    .is_err()
                {
                    continue;
                }
                let request: yi_agent_store::ipc::RequestEnvelope =
                    serde_json::from_str(&line).expect("watch sends well-formed IPC");
                let tasks = vec![yi_agent_store::ipc::IpcTaskSummary {
                    task_id: "child-1".to_string(),
                    state: "completed".to_string(),
                    is_root: false,
                    parent_task_id: Some("root".to_string()),
                    thread_id: Some("thread-fast".to_string()),
                    usage: yi_agent_store::ipc::IpcTaskUsage {
                        input_tokens: 77,
                        output_tokens: 11,
                        cache_read_tokens: 2,
                    },
                    role: "execution".to_string(),
                    container_activity: "unknown".to_string(),
                    historical_execution_state: None,
                    objective: Some("quick".to_string()),
                    subagent_role: None,
                    model: None,
                    last_step: None,
                }];
                let reply = yi_agent_store::ipc::ResponseEnvelope {
                    protocol_version: yi_agent_store::ipc::PROTOCOL_VERSION,
                    request_id: request.request_id,
                    event_id: None,
                    event: None,
                    result: yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks },
                };
                let body = serde_json::to_vec(&reply).unwrap();
                let _ = stream.write_all(&body);
                let _ = stream.write_all(b"\n");
                let _ = stream.flush();
            }
        });

        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let (tx, mut rx) = tokio::sync::watch::channel(SubagentTotals::default());
        let task = tokio::spawn(watch_children(
            Arc::clone(&hub),
            "thread-fast".to_string(),
            socket_path,
            Vec::new(),
            tx,
        ));

        // 远小于旧 500ms 首睡：首轮必须立刻拉取。
        tokio::time::timeout(Duration::from_millis(150), rx.changed())
            .await
            .expect("an empty initial must poll immediately, not after a 500ms sleep")
            .unwrap();
        assert_eq!(
            *rx.borrow(),
            SubagentTotals {
                input: 77,
                output: 11,
                cache_read: 2,
            }
        );
        task.abort();
        drop(server);
    }

    /// dev server 一打印地址，watcher 就必须把它记进会话缓存并推一条
    /// `process/updated { state: "running" }`。
    ///
    /// 这是 P1 #4 的根因回归：旧实现直接 `continue` 丢掉 `Output`，前端因此
    /// 永远等不到「URL 出现了」这个信号。
    #[tokio::test(flavor = "multi_thread")]
    async fn an_output_event_caches_the_detected_url_and_notifies_once() {
        let hub = Arc::new(crate::broadcast::Broadcaster::new());
        let client = crate::broadcast::ClientId::local();
        let mut frames = hub.register_reliable(client.clone());
        hub.subscribe(&client, vec!["thread-a".to_string()]);

        let manager: Arc<yi_agent_tools::ProcessManager> =
            yi_agent_tools::ProcessManager::new(std::env::temp_dir());
        let detected = empty_detected_urls();
        let task = tokio::spawn(watch_processes(
            Arc::clone(&hub),
            "thread-a".to_string(),
            Arc::clone(&manager),
            manager.subscribe(),
            Arc::clone(&detected),
        ));

        let started = manager
            .start(yi_agent_tools::ProcessStartOptions {
                command: "printf 'Server ready at http://localhost:5173/\\n'; sleep 30".into(),
                name: Some("vite".into()),
                cwd: None,
                env: Default::default(),
                on_exit: Default::default(),
                ready_pattern: None,
                ready_timeout_sec: None,
                prevent_idle_sleep: false,
            })
            .await
            .expect("the fake dev server starts");

        let frame = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let frame = frames.recv().await.expect("the client stays registered");
                if frame.get("method").and_then(|m| m.as_str()) == Some("process/updated")
                    && frame["params"]["state"] == serde_json::json!("running")
                {
                    break frame;
                }
            }
        })
        .await
        .expect("a newly detected URL must notify the client");
        assert_eq!(frame["params"]["process_id"], started.process_id);
        assert_eq!(
            detected
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&started.process_id)
                .cloned(),
            Some(vec!["http://localhost:5173/".to_string()]),
            "the URL must be cached for process/list to read after the banner scrolls out"
        );

        let _ = manager
            .kill(yi_agent_tools::ProcessSelector::Id(started.process_id))
            .await;
        task.abort();
        let _ = manager.shutdown().await;
    }
}
