//! 轮次重放与收尾：分块回放、结算未完成的子代理回复、客户端响应路由。
//!
//! 从 `server.rs` 逐字搬出（wave2 C2 batch 6）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

// 这些项仍由 `server.rs`（或其子模块经其 re-export）提供。
use crate::protocol::{ClientResponse, RequestId};
use crate::server::{TurnEvent, parse_client_decision};
use crate::session::ThreadSession;
use crate::workspace_index::WorkspaceIndex;
use tokio::sync::{Mutex, mpsc, oneshot};
use yi_agent_core::permission::Decision;

/// 回放分块的字节软预算（256 KiB）。单帧序列化后须**远小于**
/// `MAX_FRAME_BYTES = 1 MiB`,故留足余量。
pub(crate) const REPLAY_CHUNK_BYTES: usize = 256 * 1024;
/// 回放分块的条数上限，兜住「海量极小 item」把帧数压不下来的极端。
pub(crate) const REPLAY_CHUNK_MAX_ITEMS: usize = 200;
/// 把历史 items 切成回放帧的块：顺序保持；累计序列化字节超过
/// [`REPLAY_CHUNK_BYTES`] 或条数达到 [`REPLAY_CHUNK_MAX_ITEMS`] 即切块。
/// 单条自身超预算时它单独成块（容积为 1），不在此函数内再切分。
pub(crate) fn chunk_items_for_replay(
    items: Vec<crate::protocol::Item>,
) -> Vec<Vec<crate::protocol::Item>> {
    let mut chunks: Vec<Vec<crate::protocol::Item>> = Vec::new();
    let mut cur: Vec<crate::protocol::Item> = Vec::new();
    let mut cur_bytes = 0usize;
    for item in items {
        let approx = serde_json::to_vec(&item).map(|v| v.len()).unwrap_or(64);
        // 字节预算：当前块非空且再加一条会超预算 → 先结块。
        if !cur.is_empty() && cur_bytes + approx > REPLAY_CHUNK_BYTES {
            chunks.push(std::mem::take(&mut cur));
            cur_bytes = 0;
        }
        cur.push(item);
        cur_bytes += approx;
        // 条数上限：达到上限即结块（与字节预算互为兜底）。
        if cur.len() >= REPLAY_CHUNK_MAX_ITEMS {
            chunks.push(std::mem::take(&mut cur));
            cur_bytes = 0;
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}
/// 把客户端对反向请求的响应路由到等待中的 driver。
///
/// 返回 `Some(decision)` 表示本次响应**首次**命中;`None` 表示该审批已被别的
/// 客户端处理(或根本不存在)。后者不是错误:双端同时点"允许"时,后到者是
/// no-op 成功,而不是报错——报错会让另一端弹出一个无意义的失败提示。
pub(crate) async fn route_client_response(
    resp: ClientResponse,
    pending: &Mutex<HashMap<String, oneshot::Sender<Decision>>>,
) -> Option<(String, Decision)> {
    let RequestId::Str(key) = resp.id else {
        tracing::warn!("ignoring client response with non-string id");
        return None;
    };
    let Some(tx) = pending.lock().await.remove(&key) else {
        // 已被先到的应答取走:安静地当作 no-op,不 warn(双答是预期场景)。
        tracing::debug!("approval {key} was already resolved");
        return None;
    };
    let decision = parse_client_decision(resp.result.as_ref());
    let _ = tx.send(decision.clone());
    Some((key, decision))
}
/// 构造一个 `TurnEvent::Finished`,避免在 driver 里重复拼字段。
pub(crate) fn finished_event(thread_id: &str, turn_id: &str) -> TurnEvent {
    TurnEvent::Finished {
        thread_id: thread_id.to_string(),
        turn_id: turn_id.to_string(),
    }
}
/// A held pause prevents any old-driver write while lifecycle code touches storage.
/// Early returns resume the original session. Success explicitly stops its driver.
pub(crate) struct PausedWriter(Option<oneshot::Sender<bool>>);
impl PausedWriter {
    pub(crate) fn stop(mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(true);
        }
    }
}
impl Drop for PausedWriter {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(false);
        }
    }
}

/// 等待落盘的结果。
///
/// 单独区分**超时**与**失败**，是因为两个调用方要的处理不同：
/// - `thread/delete` 必须拒绝变更（超时也算失败，会话保留）；
/// - `lead_close_thread` 只释放运行态、不销毁历史，超时后可以记 warn 继续释放，
///   否则组长关会话会被一次卡住的落盘拖成硬错误。
///
/// 把超时从 `Err` 里分出来，是为了让后者能实现自己的策略，而不是靠再套一层
/// `timeout` 去猜——内层已经自带 5 秒上限，外层再包一层永远不会先到期。
pub(crate) enum PersistWait {
    /// 已暂停写入，可以安全改动存储。
    Settled(Option<PausedWriter>),
    /// 超时仍未落盘；会话保持原样。
    TimedOut,
    /// 通道关闭 / 写入器无响应等真实失败，带用户可读文案。
    Failed(String),
}

/// Interrupt, settle matching execution, then pause the writer at its idle boundary.
/// Timeouts, closed channels and unsaved content refuse mutation, retaining the session.
pub(crate) async fn interrupt_and_wait_for_persist(
    threads: &mut HashMap<String, ThreadSession>,
    turn_rx: &mut mpsc::Receiver<TurnEvent>,
    thread_id: &str,
) -> Result<Option<PausedWriter>, String> {
    match interrupt_and_wait_for_persist_within(
        threads,
        turn_rx,
        thread_id,
        std::time::Duration::from_secs(5),
    )
    .await
    {
        PersistWait::Settled(paused) => Ok(paused),
        PersistWait::TimedOut => {
            Err("timed out waiting for safe persistence; session retained, retry later".to_string())
        }
        PersistWait::Failed(error) => Err(error),
    }
}

/// [`interrupt_and_wait_for_persist`] 的可调超时版本，把「超时」与「失败」分开上报。
pub(crate) async fn interrupt_and_wait_for_persist_within(
    threads: &mut HashMap<String, ThreadSession>,
    turn_rx: &mut mpsc::Receiver<TurnEvent>,
    thread_id: &str,
    limit: std::time::Duration,
) -> PersistWait {
    if !threads.contains_key(thread_id) {
        return PersistWait::Settled(None);
    }
    let barrier = async {
        if let Some(tid) = threads
            .get(thread_id)
            .and_then(|s| s.active_turn_id.clone())
        {
            if let Some(s) = threads.get(thread_id) {
                let _ = s.interrupt_tx.try_send(tid.clone());
            }
            loop {
                let Some(TurnEvent::Finished {
                    thread_id: done_id,
                    turn_id: done_turn,
                }) = turn_rx.recv().await
                else {
                    return Err(
                        "completion stream closed before the writer settled; retry later".into(),
                    );
                };
                if let Some(s) = threads.get_mut(&done_id) {
                    s.finish_turn(&done_turn);
                }
                if done_id == thread_id && done_turn == tid {
                    break;
                }
            }
        }
        let session = threads.get(thread_id).ok_or("session disappeared")?;
        let (reply, answer) = oneshot::channel();
        session
            .session_tx
            .send(crate::session::SessionCommand::PauseWriter { reply })
            .await
            .map_err(|_| "writer unavailable; session retained".to_string())?;
        let control = answer
            .await
            .map_err(|_| "writer did not acknowledge pause; retry later".to_string())??;
        Ok::<_, String>(Some(PausedWriter(Some(control))))
    };
    match tokio::time::timeout(limit, barrier).await {
        Ok(Ok(paused)) => PersistWait::Settled(paused),
        Ok(Err(error)) => PersistWait::Failed(error),
        Err(_) => PersistWait::TimedOut,
    }
}
/// 解析某主根当前关联的附属根：取索引里的记录，丢掉已不存在的目录。
///
/// 静默丢弃（而非报错）是有意的：附属根是能力增量，它消失不该让会话打不开；
/// `cwd` 本身已删仍照既有行为报错（`resolve_thread_cwd` / resume 的守卫），
/// 因为那是权威基点。
///
/// `WorkspaceIndex::children` 返回的已是 canonical 绝对路径（`link` 写入前
/// canonicalize 过），故此处无需再规范化。
///
/// 可见性:`thread/start` 的臂已搬进 [`crate::rpc::thread`],故与
/// [`resolve_thread_cwd`] 同样放宽到 `pub(crate)`(只放宽可见性,值/行为不变)。
pub(crate) fn linked_extra_roots(workspaces: &WorkspaceIndex, cwd: &str) -> Vec<PathBuf> {
    workspaces
        .children(Path::new(cwd))
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .collect()
}
