//! 服务端 → 客户端的扇出中心。
//!
//! 所有出站帧（通知、反向请求、响应）都经此转发。stdio 传输只注册一个
//! `local` 客户端，语义与改造前的单流写一致；WS 传输注册多个客户端并扇出。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use serde_json::Value;
use tokio::sync::mpsc;

/// 每个客户端的出站队列容量。写满即视为慢消费者,`broadcast` 会摘除它
/// 而不是阻塞其它客户端。
pub const CLIENT_QUEUE: usize = 256;

/// 历史/关键帧等待 WebSocket 出口腾出空位的上限；持续停滞则断开重同步。
const WS_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 必达内容帧（`ItemStarted` / `ItemCompleted` 等）等待出口腾出空位的上限；
/// 瞬时拥塞走背压排队，超过预算仍无法入队则断开该客户端触发重连恢复。
const REQUIRED_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 一个客户端可订阅的 thread 上限（防止"订阅全部"退化成"全收"）。
pub const MAX_SUBSCRIPTIONS: usize = 16;

/// 一个客户端的订阅状态。
#[derive(Default)]
enum Feed {
    /// 未订阅：收全部内容通知（今天的桌面行为）。
    #[default]
    All,
    /// 已订阅：只收这些 thread 的内容通知（可为空集）。
    Only(HashSet<String>),
}

impl Feed {
    /// `key`＝帧所属 thread（`None`＝全局帧，恒放行）。
    fn accepts(&self, key: Option<&str>) -> bool {
        match (self, key) {
            (Feed::All, _) => true,
            (Feed::Only(_), None) => true,
            (Feed::Only(set), Some(t)) => set.contains(t),
        }
    }
}

/// 定向回复失败:客户端已注销或其出站队列已关闭。
#[derive(Debug, PartialEq, Eq)]
pub struct Closed;

/// 一个已连接客户端的身份。
///
/// stdio 传输固定为 `local`(全进程唯一);WS 传输每个连接一个 `ws-<uuid>`。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClientId(String);

impl ClientId {
    /// stdio 传输的唯一客户端。
    pub fn local() -> Self {
        Self("local".to_string())
    }

    /// 一个 WS 连接。
    pub fn ws(uuid: uuid::Uuid) -> Self {
        Self(format!("ws-{uuid}"))
    }

    /// 一条 Unix Domain Socket 连接（远端常驻 `app-server` 的每个 UDS 连接）。
    ///
    /// 与 `ws-` 同形：每个连接一枚独立 id，故一个连接断连与另一个重连互不
    /// 干扰（常驻进程可能同时挂着桌面与多条 SSH `attach` 转发）。
    pub fn unix(uuid: uuid::Uuid) -> Self {
        Self(format!("unix-{uuid}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Rebuild an id from the string the side manager recorded as an owner.
    ///
    /// The manager only ever sees a `&str` (it is transport-agnostic), so the host
    /// hands back the exact string it passed to `open`. This is an identity
    /// constructor on purpose: parsing would be a second, divergent notion of what
    /// a client id is.
    pub fn from_wire(wire: &str) -> Self {
        Self(wire.to_string())
    }
}

/// 一个客户端的出站帧是否压缩。
///
/// 由客户端在 `initialize` 里显式协商（`params.compression` 含 `"gzip"`）；未协商
/// 的老客户端与桌面 stdio 恒为 [`OutboundCompression::None`]，因此线上帧逐字节
/// 不变。压缩只发生在 WS 出口泵（`ws::encode_ws_frame`），stdio 侧不使用该字段。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutboundCompression {
    /// 纯文本 JSON 帧（`Message::Text`）。
    #[default]
    None,
    /// `>= ws::GZIP_MIN_BYTES` 的帧 gzip 后以 `Message::Binary` 发送。
    Gzip,
}

/// 一个客户端在 hub 里的登记项。
struct Client {
    tx: mpsc::Sender<Value>,
    /// 本地 stdio：逐字流拥塞可丢弃；最终材料无法入队则显式断连。
    /// 见 [`Broadcaster::broadcast`]。
    reliable: bool,
    feed: Feed,
    /// 该客户端的出站压缩方式。默认不压缩。
    compression: OutboundCompression,
}

/// 服务端 → 客户端的扇出中心。
///
/// 锁只在插入/摘除/取 sender 时短暂持有,绝不跨 `.await`,因此 `broadcast`
/// 与 `reply` 可以并发调用。
/// 注销钩子:某个 `ClientId` 从扇出中心被摘除时同步调用一次。
pub type DisconnectHook = Arc<dyn Fn(ClientId) + Send + Sync>;

pub struct Broadcaster {
    clients: StdMutex<HashMap<ClientId, Client>>,
    /// 注销钩子:某个 `ClientId` 真的从表里被摘除时同步调用一次。
    ///
    /// 存在的理由是「旁支归 owner 所有」这条规则要在**每一条**拆连路径上成立:
    /// ws 连接收尾发生在 `ws.rs` 自己的 task 里(`teardown_ws_client`),拿不到
    /// 主循环持有的旁支桥接。把钩子挂在扇出中心上,拆连方只需调 `unregister`,
    /// 钩子自己去 `close_for_owner`。
    ///
    /// 钩子由 [`Broadcaster::on_unregister`] 装入,必须以 `Weak` 持有桥接:
    /// 强引用会让「hub → 钩子 → 桥接 → hub」成环,进程退出也释放不掉旁支。
    disconnect: StdMutex<Option<DisconnectHook>>,
    /// 历史/关键帧等待 WS 出口腾出空位的上限。生产恒为 [`WS_SEND_TIMEOUT`],
    /// 测试可注入更短的值。
    ws_send_timeout: std::time::Duration,
}

impl Default for Broadcaster {
    fn default() -> Self {
        Self::new()
    }
}

impl Broadcaster {
    pub fn new() -> Self {
        Self {
            clients: StdMutex::new(HashMap::new()),
            disconnect: StdMutex::new(None),
            ws_send_timeout: WS_SEND_TIMEOUT,
        }
    }

    /// 测试注入:用比生产更短的 WS 发送期限构造扇出中心,免得用例等满
    /// [`WS_SEND_TIMEOUT`]。
    #[cfg(test)]
    fn with_ws_send_timeout(timeout: std::time::Duration) -> Self {
        Self {
            ws_send_timeout: timeout,
            ..Self::new()
        }
    }

    /// 装入「客户端被摘除」钩子。重复调用是替换,不是叠加。
    ///
    /// 钩子必须轻、必须不阻塞:它在 `unregister` 的调用者线程上同步执行
    /// (那可能是 ws 收尾 task 或主循环),真正的收尾要自己 `spawn` 出去。
    pub fn on_unregister(&self, hook: DisconnectHook) {
        *self.disconnect.lock().unwrap_or_else(|p| p.into_inner()) = Some(hook);
    }

    /// 注册一个客户端,返回它专属的出站接收端。
    ///
    /// 普通客户端:队列写满即被判定为慢消费者,`broadcast` 会摘除它(适合可
    /// 容忍断连的 ws 连接)。
    pub fn register(&self, id: ClientId) -> mpsc::Receiver<Value> {
        self.register_inner(id, false)
    }

    /// 注册一个**可靠**客户端(仅 stdio 的 `local` 使用)。
    ///
    /// Delta frames may be dropped under transient pressure; replies and historical
    /// replay retain backpressure. Final material uses `broadcast_required`, which
    /// applies bounded backpressure (waiting for the outbound queue to drain) before
    /// disconnecting a persistently stalled client for recovery.
    pub fn register_reliable(&self, id: ClientId) -> mpsc::Receiver<Value> {
        self.register_inner(id, true)
    }

    fn register_inner(&self, id: ClientId, reliable: bool) -> mpsc::Receiver<Value> {
        let (tx, rx) = mpsc::channel(CLIENT_QUEUE);
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                id,
                Client {
                    tx,
                    reliable,
                    feed: Feed::default(),
                    compression: OutboundCompression::default(),
                },
            );
        rx
    }

    /// 摘除一个客户端(断连时)。
    ///
    /// 幂等:只有真的从表里移除了才触发注销钩子,重复摘除不会重复关闭它开过的
    /// 旁支(那本身也是幂等的,但少一次调度更好)。
    pub fn unregister(&self, id: &ClientId) {
        let removed = self
            .clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id)
            .is_some();
        if !removed {
            return;
        }
        // 先取钩子再调用:钩子自己可能碰 hub,不能让它在本函数的锁里跑。
        let hook = self
            .disconnect
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(id.clone());
        }
    }

    /// 当前已注册客户端数(测试与单连接准入用)。
    pub fn client_count(&self) -> usize {
        self.clients.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 当前已注册的客户端 id 快照。
    pub fn clients(&self) -> Vec<ClientId> {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// 该客户端是否仍注册着。
    pub fn is_connected(&self, id: &ClientId) -> bool {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(id)
    }

    /// 设置该客户端的订阅集合（**整体替换**）。未注册则无操作。
    pub fn subscribe(&self, id: &ClientId, thread_ids: Vec<String>) {
        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(client) = guard.get_mut(id) {
            client.feed = Feed::Only(thread_ids.into_iter().collect());
        }
    }

    /// 该客户端的 feed 是否为「全收」（`Feed::All`，即从未 `thread/subscribe`）。
    ///
    /// 重连重放的准入判据：只有全收的客户端（桌面 / UDS 常驻连接）才在
    /// `initialize` 后拿到全部未决审批，已收窄订阅的客户端要等
    /// `thread/subscribe` 命中对应会话才拿得到。未注册按 `false` 处理。
    pub fn feed_is_all(&self, id: &ClientId) -> bool {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .is_some_and(|c| matches!(c.feed, Feed::All))
    }

    /// 设置该客户端的出站压缩方式。未注册则无操作。
    ///
    /// 只在 `initialize` 的压缩协商落定后调用（见 `server/transport`）：协商之外
    /// 的路径不碰它，未声明的客户端因此恒为 [`OutboundCompression::None`]。
    pub fn set_compression(&self, id: &ClientId, mode: OutboundCompression) {
        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(client) = guard.get_mut(id) {
            client.compression = mode;
        }
    }

    /// 该客户端的出站压缩方式；未注册（已被摘除）按不压缩处理。
    ///
    /// WS 出口泵每帧查一次：连接被摘除后仍可能排空已在队列里的帧，此时按
    /// `None` 发纯文本，与断连前的旧客户端行为一致。
    pub fn compression_for(&self, id: &ClientId) -> OutboundCompression {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .map(|c| c.compression)
            .unwrap_or_default()
    }

    /// 是否存在已订阅的客户端（决定逐字流是否合并）。
    pub fn has_subscribed_clients(&self) -> bool {
        self.clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .any(|c| matches!(c.feed, Feed::Only(_)))
    }

    /// 广播给所有客户端（无 thread 键，恒放行）。等价于 `broadcast_for(None, …)`。
    pub fn broadcast(&self, frame: Value) {
        self.broadcast_for(None, frame);
    }

    /// 按 thread 键广播：`Feed::All` 与订阅命中的客户端收到，其余跳过。
    ///
    /// 背压/可靠客户端语义与旧 `broadcast` 完全一致（见其文档）。
    pub fn broadcast_for(&self, key: Option<&str>, frame: Value) {
        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        guard.retain(|_, client| {
            if !client.feed.accepts(key) {
                return true; // 未命中：跳过投递，但保留登记。
            }
            if client.reliable {
                let _ = client.tx.try_send(frame.clone());
                true
            } else {
                client.tx.try_send(frame.clone()).is_ok()
            }
        });
    }

    /// Final material cannot be dropped while pretending the connection is healthy.
    /// Admission waits up to [`REQUIRED_SEND_TIMEOUT`] for outbound backpressure to
    /// clear, and disconnects only clients that stay stalled past the budget or whose
    /// channel is already closed. Follows the same subscription scope as deltas.
    pub async fn broadcast_required(&self, key: Option<&str>, frame: Value) {
        self.broadcast_required_with_timeout(key, frame, REQUIRED_SEND_TIMEOUT)
            .await;
    }

    /// Testable bounded-timeout implementation of [`Self::broadcast_required`].
    ///
    /// Reliable (local stdio) clients are never disconnected here: after the
    /// timeout budget they log a warning and keep waiting for queue space (or
    /// channel closure), mirroring [`Self::broadcast_await`]. Non-reliable
    /// clients keep the bounded timeout + disconnect-for-resync semantics.
    pub async fn broadcast_required_with_timeout(
        &self,
        key: Option<&str>,
        frame: Value,
        timeout: std::time::Duration,
    ) {
        let targets: Vec<(ClientId, bool, mpsc::Sender<Value>)> = {
            let guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .iter()
                .filter(|(_, c)| c.feed.accepts(key))
                .map(|(id, c)| (id.clone(), c.reliable, c.tx.clone()))
                .collect()
        };
        let results = futures::future::join_all(targets.into_iter().map(|(id, reliable, tx)| {
            let frame = frame.clone();
            async move {
                if reliable {
                    // reliable（本地 stdio）客户端绝不可因背压超时摘除：
                    // 摘除 local 会导致主循环写响应拿到 Closed，整个 sidecar 异常退出。
                    // 先等待 timeout，若仍未入队则打印诊断日志，随后继续等待直到入队或通道关闭。
                    let failure = match tokio::time::timeout(timeout, tx.reserve()).await {
                        Ok(Ok(permit)) => {
                            permit.send(frame);
                            None
                        }
                        Ok(Err(_)) => Some("closed"),
                        Err(_) => {
                            tracing::warn!(
                                client = id.as_str(),
                                timeout_ms = timeout.as_millis() as u64,
                                "reliable client stalled past required_send_timeout; continuing to wait without disconnecting"
                            );
                            match tx.send(frame).await {
                                Ok(()) => None,
                                Err(_) => Some("closed"),
                            }
                        }
                    };
                    return (id, reliable, tx, failure);
                }
                let failure = match tokio::time::timeout(timeout, tx.send(frame)).await {
                    Ok(Ok(())) => None,
                    Ok(Err(_)) => Some("closed"),
                    Err(_) => Some("timeout"),
                };
                (id, reliable, tx, failure)
            }
        }))
        .await;

        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        for (id, reliable, tx, failure) in results {
            let Some(reason) = failure else {
                continue;
            };
            if reliable {
                // reliable 客户端即使底层通道已关闭，也交由主循环自然收尾，不在广播路径主动摘除。
                continue;
            }
            if guard.get(&id).is_some_and(|c| c.tx.same_channel(&tx)) {
                guard.remove(&id);
                tracing::warn!(
                    client = id.as_str(),
                    reason,
                    timeout_ms = timeout.as_millis() as u64,
                    "final material not admitted; disconnecting for recovery"
                );
            }
        }
    }

    /// 历史/关键帧按 thread 键带背压扇出：本地 reliable 客户端等待入队，
    /// WebSocket 客户端最多等待十秒，持续停滞才摘除并由 ws 连接循环关闭。
    /// 实时流仍用 [`Self::broadcast_for`]，不改变其慢消费者策略。
    ///
    /// 各客户端并发入队，不持注册表锁等待；返回 `Err(Closed)` 仅表示
    /// reliable 客户端出口已关闭，WebSocket 失败不终止其他客户端的通知。
    pub async fn broadcast_await(&self, key: Option<&str>, frame: Value) -> Result<(), Closed> {
        let targets: Vec<(ClientId, bool, mpsc::Sender<Value>)> = {
            let guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .iter()
                .filter(|(_, c)| c.feed.accepts(key))
                .map(|(id, c)| (id.clone(), c.reliable, c.tx.clone()))
                .collect()
        };
        let results = futures::future::join_all(targets.into_iter().map(|(id, reliable, tx)| {
            let frame = frame.clone();
            let ws_send_timeout = self.ws_send_timeout;
            async move {
                let delivered = if reliable {
                    tx.send(frame).await.is_ok()
                } else {
                    matches!(
                        tokio::time::timeout(ws_send_timeout, tx.send(frame)).await,
                        Ok(Ok(()))
                    )
                };
                (id, reliable, tx, delivered)
            }
        }))
        .await;
        let mut closed = false;
        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        for (id, reliable, tx, delivered) in results {
            if delivered {
                continue;
            }
            if reliable {
                closed = true;
            } else if guard.get(&id).is_some_and(|c| c.tx.same_channel(&tx)) {
                // 不能误删等待期间同 id 重新注册的连接。
                guard.remove(&id);
                tracing::warn!(
                    client = id.as_str(),
                    "critical delivery stalled or closed; disconnecting for resync"
                );
            }
        }
        if closed { Err(Closed) } else { Ok(()) }
    }

    /// 只发给指定客户端。
    ///
    /// 与 `broadcast` 不同,这里 `await` 到**入队**成功为止——即等到帧进入该
    /// 客户端的 mpsc 出站 channel,而不是等到对端从 socket 读走;真正的写由该
    /// 客户端的出口泵任务(`pump_stdout` / ws 出口泵)完成。队列有界,故入队
    /// 仍提供背压。客户端已注销或队列关闭时返回 `Err(Closed)`,调用方据此终止
    /// 会话。
    pub async fn reply(&self, id: &ClientId, frame: Value) -> Result<(), Closed> {
        let target = self
            .clients
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .map(|c| (c.tx.clone(), c.reliable));
        let Some((tx, reliable)) = target else {
            return Err(Closed);
        };
        let delivered = if reliable {
            tx.send(frame).await.is_ok()
        } else {
            matches!(
                tokio::time::timeout(self.ws_send_timeout, tx.send(frame)).await,
                Ok(Ok(()))
            )
        };
        if delivered {
            return Ok(());
        }
        let mut guard = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        if guard.get(id).is_some_and(|c| c.tx.same_channel(&tx)) {
            guard.remove(id);
        }
        Err(Closed)
    }

    /// 把仍未决的审批请求重放给某个客户端（重连恢复，spec §4.2.2）。
    ///
    /// `filter_threads` 为 `None` 时重放全部未决审批（刚 `initialize` 的
    /// `Feed::All` 客户端，如桌面 / UDS 常驻连接）；`Some(set)` 时只重放
    /// `thread_id` 落在集合内的条目（`thread/subscribe` 之后）。
    ///
    /// 投递顺序按 `perm_id` 的序号递增，使客户端看到的弹窗顺序与它们被触发的
    /// 顺序一致；同一客户端只收到每一帧一次——重放只走 `reply`（定向），不再
    /// 广播，故不会给其它连接制造重复弹窗。`pending` 的锁只在取快照时持有，
    /// 逐帧投递前已释放，避免背压等待期间挡住审批响应路由。
    ///
    /// 底层队列已关闭（连接已注销）时停止重放：调用方本就只是"尽力补一帧"，
    /// 客户端的收尾由它自己的断连路径负责。
    pub(crate) async fn replay_pending_approvals(
        &self,
        client: &ClientId,
        pending: &crate::server::PendingApprovals,
        filter_threads: Option<&HashSet<String>>,
    ) {
        let frames: Vec<Value> = {
            let guard = pending.lock().await;
            let mut entries: Vec<(&String, &crate::server::PendingApproval)> = guard
                .iter()
                .filter(|(_, entry)| match filter_threads {
                    None => true,
                    Some(set) => set.contains(&entry.thread_id),
                })
                .collect();
            entries.sort_by(|a, b| approval_order(a.0, b.0));
            entries.into_iter().map(|(_, e)| e.frame.clone()).collect()
        };
        for frame in frames {
            if self.reply(client, frame).await.is_err() {
                tracing::warn!(
                    client = client.as_str(),
                    "pending approval replay stopped: outbound queue closed"
                );
                return;
            }
        }
    }
}

/// 未决审批的投递顺序：按 `perm-<seq>` 的序号递增（`perm-10` 排在 `perm-2`
/// 之后）。非该形状的 key 退回字典序，保持全序不丢条目。
fn approval_order(a: &str, b: &str) -> std::cmp::Ordering {
    let seq = |id: &str| id.strip_prefix("perm-").and_then(|n| n.parse::<u64>().ok());
    match (seq(a), seq(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => a.cmp(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn broadcast_reaches_every_registered_client() {
        let hub = Broadcaster::new();
        let mut a = hub.register(ClientId::ws(uuid::Uuid::nil()));
        let mut b = hub.register(ClientId::local());
        hub.broadcast(serde_json::json!({"method": "ping"}));
        assert_eq!(a.recv().await.unwrap()["method"], "ping");
        assert_eq!(b.recv().await.unwrap()["method"], "ping");
    }

    #[tokio::test]
    async fn reply_targets_only_the_addressed_client() {
        let hub = Broadcaster::new();
        let id_a = ClientId::ws(uuid::Uuid::nil());
        let mut a = hub.register(id_a.clone());
        let mut b = hub.register(ClientId::local());
        hub.reply(&id_a, serde_json::json!({"id": 7}))
            .await
            .unwrap();
        assert_eq!(a.recv().await.unwrap()["id"], 7);
        // b 不应收到任何东西。
        assert!(
            tokio::time::timeout(Duration::from_millis(50), b.recv())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn reply_to_an_unknown_client_is_closed() {
        let hub = Broadcaster::new();
        assert!(
            hub.reply(&ClientId::local(), serde_json::json!({}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unregister_stops_delivery() {
        let hub = Broadcaster::new();
        let id = ClientId::local();
        let mut rx = hub.register(id.clone());
        hub.unregister(&id);
        assert_eq!(hub.client_count(), 0);
        hub.broadcast(serde_json::json!({"method": "ping"}));
        // 注销即把 sender 移出注册表并丢弃,该客户端的出站队列随之关闭：
        // broadcast 无法再投递,recv 立即返回 None 而非阻塞。
        assert!(rx.recv().await.is_none());
    }

    #[tokio::test]
    async fn a_slow_consumer_is_dropped_without_blocking_others() {
        let hub = Broadcaster::new();
        let slow_id = ClientId::ws(uuid::Uuid::nil());
        let _slow = hub.register(slow_id.clone()); // 从不 recv
        let mut fast = hub.register(ClientId::local());
        // 慢消费者永不 recv,每帧都堆进它的队列;其余消费者必须保持被排空。
        // 灌满并超过慢消费者的队列容量。
        for i in 0..(CLIENT_QUEUE + 8) {
            hub.broadcast(serde_json::json!({ "n": i }));
            // 除最后一帧外,fast 边收边丢,模拟它的写任务持续抽干队列——否则
            // 它自己也会因队列写满而被当作慢消费者摘除。
            if i + 1 < CLIENT_QUEUE + 8 {
                let _ = fast.try_recv();
            }
        }
        // 慢消费者被摘除,快消费者仍注册着。
        assert_eq!(hub.client_count(), 1);
        // 最后一帧已成功入队且发送从未阻塞,fast 取到的就是它。
        assert_eq!(fast.try_recv().unwrap()["n"], CLIENT_QUEUE + 7);
    }

    /// 回归:可靠客户端(stdio 的 `local`)的队列被灌满时**不得**被摘除。
    ///
    /// 摘除它会让主循环随后写响应得到 `Closed`、整个 sidecar 以错误退出——桌面
    /// host 一旦来不及读 stdout(`try_send` 在满队列上失败)就会触发。可靠客户端
    /// 只会被丢弃当前帧(背压),登记必须保留。
    #[tokio::test]
    async fn a_reliable_client_keeps_its_registration_when_its_queue_is_full() {
        let hub = Broadcaster::new();
        let local = ClientId::local();
        let mut rx = hub.register_reliable(local.clone()); // 从不 recv → 队列必满
        for i in 0..(CLIENT_QUEUE + 8) {
            hub.broadcast(serde_json::json!({ "n": i }));
        }
        assert!(
            hub.is_connected(&local),
            "the stdio local client must survive a full outbound queue"
        );
        // 队列里保留的是最早入队的那批帧(满后新帧被丢弃),而不是被清空。
        assert_eq!(rx.try_recv().unwrap()["n"], 0);
    }

    /// 可靠客户端的**出口泵**若真的停了(接收端被丢弃),`broadcast` 也不摘除它;
    /// 断连只由 [`Broadcaster::unregister`] 显式完成(pump_stdout 写失败时调用)。
    ///
    /// 这条钉死「满队列 ≠ 断连」与「接收端丢失 ≠ 断连」两个判据分离,避免再次
    /// 把「读得慢」误判成「对端没了」。
    #[tokio::test]
    async fn a_reliable_client_is_only_unregistered_explicitly() {
        let hub = Broadcaster::new();
        let local = ClientId::local();
        let rx = hub.register_reliable(local.clone());
        drop(rx); // 出口泵停了:接收端不复存在
        hub.broadcast(serde_json::json!({"method": "ping"}));
        assert!(
            hub.is_connected(&local),
            "a dropped receiver must not silently drop the local registration"
        );
        hub.unregister(&local);
        assert!(!hub.is_connected(&local));
    }

    #[tokio::test]
    async fn clients_lists_registered_ids() {
        let hub = Broadcaster::new();
        let id = ClientId::ws(uuid::Uuid::nil());
        let _a = hub.register(id.clone());
        let _b = hub.register(ClientId::local());
        let mut ids = hub.clients();
        ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        assert_eq!(ids.len(), 2);
        assert!(hub.is_connected(&id));
        assert!(hub.is_connected(&ClientId::local()));
    }

    #[tokio::test]
    async fn is_connected_is_false_after_unregister() {
        let hub = Broadcaster::new();
        let id = ClientId::local();
        let _rx = hub.register(id.clone());
        hub.unregister(&id);
        assert!(!hub.is_connected(&id));
    }

    /// `Feed::All`（默认）收全部；`None` 键（全局帧）对谁都放行。
    #[tokio::test]
    async fn a_default_client_receives_everything() {
        let hub = Broadcaster::new();
        let mut rx = hub.register(ClientId::ws(uuid::Uuid::nil()));
        hub.broadcast_for(Some("t1"), serde_json::json!({"n": 1}));
        hub.broadcast_for(None, serde_json::json!({"n": 2}));
        assert_eq!(rx.recv().await.unwrap()["n"], 1);
        assert_eq!(rx.recv().await.unwrap()["n"], 2);
    }

    /// 订阅后只收集合内 thread 的内容通知；全局帧仍放行。
    #[tokio::test]
    async fn a_subscribed_client_only_gets_its_threads() {
        let hub = Broadcaster::new();
        let id = ClientId::ws(uuid::Uuid::nil());
        let mut rx = hub.register(id.clone());
        hub.subscribe(&id, vec!["t1".to_string()]);

        hub.broadcast_for(Some("t1"), serde_json::json!({"n": 1})); // 命中
        hub.broadcast_for(Some("t2"), serde_json::json!({"n": 2})); // 未命中 → 丢
        hub.broadcast_for(None, serde_json::json!({"n": 3})); // 全局 → 放行

        assert_eq!(rx.recv().await.unwrap()["n"], 1);
        assert_eq!(rx.recv().await.unwrap()["n"], 3);

        // 未命中那一帧确实没进来：队列里没有 n=2。
        assert!(rx.try_recv().is_err());
    }

    /// 订阅（`Only`）与未订阅（`All`）混在一起时各取所需。
    #[tokio::test]
    async fn subscription_narrows_one_client_without_affecting_another() {
        let hub = Broadcaster::new();
        let sub_id = ClientId::ws(uuid::Uuid::from_u128(1));
        let all_id = ClientId::local();
        let mut sub = hub.register(sub_id.clone());
        let mut all = hub.register(all_id.clone());
        hub.subscribe(&sub_id, vec!["t1".to_string()]);

        hub.broadcast_for(Some("t2"), serde_json::json!({"n": 9}));
        assert_eq!(all.recv().await.unwrap()["n"], 9, "All 客户端必须收到 t2");
        assert!(sub.try_recv().is_err(), "订阅 t1 的客户端不该收到 t2");
        assert!(hub.has_subscribed_clients());
    }

    /// 空订阅＝只收全局帧。
    #[tokio::test]
    async fn an_empty_subscription_receives_only_global_frames() {
        let hub = Broadcaster::new();
        let id = ClientId::ws(uuid::Uuid::nil());
        let mut rx = hub.register(id.clone());
        hub.subscribe(&id, vec![]);
        hub.broadcast_for(Some("t1"), serde_json::json!({"n": 1}));
        hub.broadcast_for(None, serde_json::json!({"n": 2}));
        assert_eq!(rx.recv().await.unwrap()["n"], 2);
        assert!(rx.try_recv().is_err());
    }

    /// 回归（Stop 点不动）：逐字流把 256 格出站队列灌满时，`turn/completed`
    /// 这类**关键帧**不得被静默丢弃。
    ///
    /// 桌面端是 `Feed::All` 且从不 `thread/subscribe`，故逐字流不会被合并；一条
    /// bash 命令每 4 KiB 输出就产生一帧，构建日志能瞬间填满队列。旧实现让关键帧
    /// 与逐字流走同一条 `try_send` 路径，队列满即丢当前帧——`turn/completed` 一丢，
    /// 前端 `turnActive` 就永远停在 true，Stop 从此点了没有任何效果（服务端
    /// `active_turn_id` 已清），只能重启 App。
    ///
    /// 判据是**投递语义**而不是时序巧合：队列满且**无人读取**时，关键帧的写入
    /// 必须停在背压上等空位，而不是立刻返回。旧实现的 `try_send` 会瞬间返回
    /// （帧被丢掉），于是下面的 `is_finished()` 会立刻为真——测试变红。用"边发
    /// 边收"去断言送达是不行的：读方一抽干就有空位，旧实现也能蒙混过关。
    #[tokio::test]
    async fn a_critical_notification_survives_a_full_outbound_queue() {
        for reliable in [true, false] {
            let hub = Arc::new(Broadcaster::new());
            let mut rx = if reliable {
                hub.register_reliable(ClientId::local())
            } else {
                hub.register(ClientId::ws(uuid::Uuid::new_v4()))
            };
            // 灌满队列：模拟宿主读得慢时 bash 大量输出把 256 格填满。
            for i in 0..CLIENT_QUEUE {
                hub.broadcast(serde_json::json!({ "n": i }));
            }
            // 此刻**故意不读**：队列是满的。关键帧必须在这里等，而不是被丢掉。
            let h = Arc::clone(&hub);
            let sender = tokio::spawn(async move {
                crate::server::write_notification(
                    &h,
                    &crate::protocol::Notification::TurnCompleted {
                        thread_id: "t1".to_string(),
                        turn_id: "u1".to_string(),
                        status: crate::protocol::TurnStatus::Completed,
                        error: None,
                        completed_at: None,
                        started_at: None,
                        duration_ms: None,
                    },
                )
                .await
                .unwrap();
            });
            // 给它充分的机会去跑完（旧实现会瞬间跑完并丢掉这一帧）。
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(
                !sender.is_finished(),
                "a load-bearing frame must wait for queue space instead of being dropped"
            );

            // 让读方抽一帧出来腾出空位：写入应当随即完成，且这一帧必须真的送到。
            let _ = rx.recv().await;
            tokio::time::timeout(Duration::from_secs(2), sender)
                .await
                .expect("the blocked write must resume once the queue drains")
                .unwrap();

            let mut saw_completed = false;
            for _ in 0..(CLIENT_QUEUE + 16) {
                match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
                    Ok(Some(v)) => {
                        if v.get("method").and_then(|m| m.as_str()) == Some("turn/completed") {
                            saw_completed = true;
                            break;
                        }
                    }
                    _ => break,
                }
            }
            assert!(
                saw_completed,
                "turn/completed must reach the client even when the queue is full"
            );
        }
    }

    #[tokio::test]
    async fn a_stalled_ws_is_removed_after_fast_clients_receive_the_critical_frame() {
        // 注入的期限只缩短这个用例的等待；生产默认值必须是 10s。
        assert_eq!(WS_SEND_TIMEOUT, Duration::from_secs(10));
        let hub = Arc::new(Broadcaster::with_ws_send_timeout(Duration::from_millis(50)));
        let slow = ClientId::ws(uuid::Uuid::new_v4());
        let _slow_rx = hub.register(slow.clone());
        for i in 0..CLIENT_QUEUE {
            hub.broadcast(serde_json::json!({"n": i}));
        }
        let fast = ClientId::ws(uuid::Uuid::new_v4());
        let mut fast_rx = hub.register(fast.clone());
        let h = Arc::clone(&hub);
        let sender = tokio::spawn(async move {
            h.broadcast_await(None, serde_json::json!({"critical": true}))
                .await
        });
        let frame = tokio::time::timeout(Duration::from_secs(1), fast_rx.recv())
            .await
            .expect("a stalled WS must not delay this frame to a fast client")
            .unwrap();
        assert_eq!(frame["critical"], true);
        assert!(hub.is_connected(&slow));
        tokio::time::timeout(WS_SEND_TIMEOUT + Duration::from_secs(2), sender)
            .await
            .expect("a stalled WS must have a bounded delivery deadline")
            .unwrap()
            .unwrap();
        assert!(!hub.is_connected(&slow));
        assert!(hub.is_connected(&fast));
    }

    /// 关键帧走背压，但**出口泵真死时不能永久挂住**。
    ///
    /// 这是把 List/Global 层从 `try_send` 改成 `broadcast_await` 的代价边界：
    /// 队列满时等待是对的（等出口泵抽干），可一旦接收端没了（`pump_stdout` 写
    /// 失败、进程被杀），等待必须立刻变成 `Err(Closed)`，否则 driver 会卡死在
    /// 一条永远不会被读的帧上，turn 再也收不了尾。
    #[tokio::test]
    async fn broadcast_await_reports_closed_instead_of_hanging() {
        let hub = Arc::new(Broadcaster::new());
        let local = ClientId::local();
        let rx = hub.register_reliable(local.clone());
        // 灌满队列后再丢掉接收端：模拟出口泵已死、队列仍是满的。
        for i in 0..CLIENT_QUEUE {
            hub.broadcast(serde_json::json!({ "n": i }));
        }
        drop(rx);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            hub.broadcast_await(None, serde_json::json!({"method": "turn/completed"})),
        )
        .await
        .expect("a dead pump must not block the driver forever");
        assert_eq!(result, Err(Closed));
    }

    #[tokio::test]
    async fn broadcast_await_does_not_drop_frames_for_a_reliable_client() {
        let hub = Broadcaster::new();
        let id = ClientId::local();
        // reliable:队列满时必须背压等待,而不是丢帧。
        let mut rx = hub.register_reliable(id);
        let total = CLIENT_QUEUE + 32;
        let hub2 = Arc::new(hub);
        let h = Arc::clone(&hub2);
        // 边发边收另一路:把发送放到任务里,主测线程持续收,模拟 pump 抽干队列。
        let sender = tokio::spawn(async move {
            for i in 0..total {
                h.broadcast_await(None, serde_json::json!({ "n": i }))
                    .await
                    .unwrap();
            }
        });
        let mut got = Vec::new();
        for _ in 0..total {
            got.push(rx.recv().await.unwrap()["n"].as_u64().unwrap());
        }
        sender.await.unwrap();
        assert_eq!(got.len(), total, "reliable client must receive every frame");
        assert_eq!(got[0], 0);
        assert_eq!(*got.last().unwrap(), (total - 1) as u64);
    }
    #[tokio::test]
    async fn directed_reply_evicts_only_a_stalled_ws() {
        // 注入的期限只缩短这个用例的等待；生产默认值必须是 10s。
        assert_eq!(WS_SEND_TIMEOUT, Duration::from_secs(10));
        let hub = Broadcaster::with_ws_send_timeout(Duration::from_millis(50));
        let slow = ClientId::ws(uuid::Uuid::new_v4());
        let _slow_rx = hub.register(slow.clone());
        for n in 0..CLIENT_QUEUE {
            hub.reply(&slow, serde_json::json!({"n":n})).await.unwrap();
        }
        let fast = ClientId::ws(uuid::Uuid::new_v4());
        let mut fast_rx = hub.register(fast.clone());
        let result = tokio::time::timeout(
            WS_SEND_TIMEOUT + Duration::from_secs(1),
            hub.reply(&slow, serde_json::json!({"reply":true})),
        )
        .await;
        assert_eq!(
            result,
            Ok(Err(Closed)),
            "a directed WS response must have a deadline"
        );
        assert!(!hub.is_connected(&slow));
        hub.reply(&fast, serde_json::json!({"ok":true}))
            .await
            .unwrap();
        assert_eq!(fast_rx.recv().await.unwrap()["ok"], true);
    }

    /// A full queue must never silently lose a final item while the connection
    /// stays healthy. Admission now waits for backpressure to clear, so the test
    /// drains the queue while `write_notification` is pending: the final frame
    /// arrives in order and the client is never evicted.
    #[tokio::test]
    async fn final_content_is_delivered_or_the_connection_explicitly_fails() {
        for reliable in [true, false] {
            let hub = Arc::new(Broadcaster::new());
            let id = if reliable {
                ClientId::local()
            } else {
                ClientId::ws(uuid::Uuid::new_v4())
            };
            let mut rx = if reliable {
                hub.register_reliable(id.clone())
            } else {
                hub.register(id.clone())
            };
            for n in 0..CLIENT_QUEUE {
                hub.broadcast(serde_json::json!({"n":n}));
            }
            let hub_send = Arc::clone(&hub);
            let send_task = tokio::spawn(async move {
                crate::server::write_notification(
                    &hub_send,
                    &crate::protocol::Notification::ItemCompleted {
                        thread_id: "t1".into(),
                        item: crate::protocol::Item::AgentMessage {
                            id: "answer".into(),
                            text: "complete answer".into(),
                        },
                    },
                )
                .await
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut found = false;
            for _ in 0..(CLIENT_QUEUE + 1) {
                let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .expect("rx recv timed out")
                    .expect("rx closed unexpectedly");
                if frame["method"] == "item/completed" {
                    found = true;
                    break;
                }
            }
            send_task.await.unwrap().unwrap();
            assert!(found, "full queue must not silently lose a final item");
            assert!(
                hub.is_connected(&id),
                "a transiently full queue must not evict the client (reliable={reliable})"
            );
        }
    }

    #[tokio::test]
    async fn required_content_preserves_subscription_filtering() {
        let hub = Broadcaster::new();
        let wanted = ClientId::ws(uuid::Uuid::new_v4());
        let other = ClientId::ws(uuid::Uuid::new_v4());
        let mut wanted_rx = hub.register(wanted.clone());
        let _other_rx = hub.register(other.clone());
        hub.subscribe(&wanted, vec!["t1".into()]);
        hub.subscribe(&other, vec!["t2".into()]);
        for n in 0..CLIENT_QUEUE {
            hub.broadcast_for(Some("t2"), serde_json::json!({"n":n}));
        }
        hub.broadcast_required(Some("t1"), serde_json::json!({"final":"answer"}))
            .await;
        assert_eq!(wanted_rx.recv().await.unwrap()["final"], "answer");
        assert!(
            hub.is_connected(&other),
            "a full non-subscriber must not be evicted"
        );
    }

    #[tokio::test]
    async fn broadcast_required_waits_for_backpressure_and_delivers_when_drained() {
        for reliable in [true, false] {
            let hub = Arc::new(Broadcaster::new());
            let id = if reliable {
                ClientId::local()
            } else {
                ClientId::ws(uuid::Uuid::new_v4())
            };
            let mut rx = if reliable {
                hub.register_reliable(id.clone())
            } else {
                hub.register(id.clone())
            };
            for n in 0..CLIENT_QUEUE {
                hub.broadcast(serde_json::json!({"n": n}));
            }

            let hub_send = Arc::clone(&hub);
            let send_task = tokio::spawn(async move {
                hub_send
                    .broadcast_required_with_timeout(
                        Some("t1"),
                        serde_json::json!({"method": "item/completed", "final": true}),
                        Duration::from_secs(2),
                    )
                    .await;
            });

            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut found = false;
            for _ in 0..(CLIENT_QUEUE + 1) {
                let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .expect("rx recv timed out")
                    .expect("rx closed unexpectedly");
                if frame["method"] == "item/completed" {
                    found = true;
                    break;
                }
            }
            send_task.await.unwrap();
            assert!(found, "required frame must be delivered once queue drains");
            assert!(
                hub.is_connected(&id),
                "client must remain connected after transient backpressure (reliable={reliable})"
            );
        }
    }

    /// 非 reliable 客户端持续停滞时按超时预算摘除；reliable 客户端的对应语义
    /// 由 `broadcast_required_with_timeout_preserves_reliable_client_past_timeout` 钉死。
    #[tokio::test]
    async fn broadcast_required_disconnects_on_timeout_when_stalled() {
        let hub = Broadcaster::new();
        let id = ClientId::ws(uuid::Uuid::new_v4());
        let _rx = hub.register(id.clone());
        for n in 0..CLIENT_QUEUE {
            hub.broadcast(serde_json::json!({"n": n}));
        }

        let started = std::time::Instant::now();
        hub.broadcast_required_with_timeout(
            Some("t1"),
            serde_json::json!({"method": "item/completed"}),
            Duration::from_millis(50),
        )
        .await;

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stalled required broadcast must respect timeout budget"
        );
        assert!(
            !hub.is_connected(&id),
            "persistently stalled non-reliable client must be disconnected for recovery"
        );
    }

    /// 非 reliable 客户端接收端已关闭时立即摘除；reliable 客户端的对应语义由
    /// `broadcast_required_with_timeout_does_not_hang_when_reliable_receiver_dropped` 钉死。
    #[tokio::test]
    async fn broadcast_required_disconnects_immediately_when_receiver_closed() {
        let hub = Broadcaster::new();
        let id = ClientId::ws(uuid::Uuid::new_v4());
        let rx = hub.register(id.clone());
        drop(rx);

        let started = std::time::Instant::now();
        hub.broadcast_required(Some("t1"), serde_json::json!({"method": "item/completed"}))
            .await;

        assert!(
            started.elapsed() < Duration::from_millis(500),
            "closed receiver must disconnect immediately without waiting for timeout"
        );
        assert!(!hub.is_connected(&id));
    }

    #[tokio::test]
    async fn broadcast_required_does_not_evict_reconnected_same_id() {
        let hub = Arc::new(Broadcaster::new());
        let id = ClientId::ws(uuid::Uuid::new_v4());
        let _old_rx = hub.register(id.clone());
        for n in 0..CLIENT_QUEUE {
            hub.broadcast(serde_json::json!({"n": n}));
        }

        let hub_send = Arc::clone(&hub);
        let send_task = tokio::spawn(async move {
            hub_send
                .broadcast_required_with_timeout(
                    Some("t1"),
                    serde_json::json!({"method": "item/completed"}),
                    Duration::from_millis(100),
                )
                .await;
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        let _new_rx = hub.register(id.clone());

        send_task.await.unwrap();
        assert!(
            hub.is_connected(&id),
            "timeout on old channel must not evict a re-registered connection with the same id"
        );
    }

    /// reliable（本地 stdio）客户端绝不因 required 广播超时被摘除；
    /// 非 reliable 的慢 WS 客户端仍按超时摘除。
    #[tokio::test]
    async fn broadcast_required_with_timeout_preserves_reliable_client_past_timeout() {
        let hub = Arc::new(Broadcaster::new());
        let local = ClientId::local();
        let ws = ClientId::ws(uuid::Uuid::new_v4());
        let mut local_rx = hub.register_reliable(local.clone());
        let _ws_rx = hub.register(ws.clone());
        for n in 0..CLIENT_QUEUE {
            hub.broadcast(serde_json::json!({ "n": n }));
        }

        let hub_send = Arc::clone(&hub);
        let send_task = tokio::spawn(async move {
            hub_send
                .broadcast_required_with_timeout(
                    None,
                    serde_json::json!({"method": "item/completed"}),
                    Duration::from_millis(20),
                )
                .await;
        });

        // 超过 20ms 超时预算后再开始消费：reliable 客户端必须仍在等待背压。
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            !send_task.is_finished(),
            "reliable client must wait for backpressure past the timeout budget"
        );

        for _ in 0..CLIENT_QUEUE {
            local_rx
                .recv()
                .await
                .expect("local rx must yield queued frames");
        }
        tokio::time::timeout(Duration::from_secs(2), send_task)
            .await
            .expect("broadcast must complete once the reliable queue drains")
            .expect("broadcast task must not panic");

        let last = tokio::time::timeout(Duration::from_secs(2), local_rx.recv())
            .await
            .expect("reliable client must receive the final frame")
            .expect("reliable client must stay open");
        assert_eq!(last["method"], "item/completed");
        assert!(
            hub.is_connected(&local),
            "reliable client must never be evicted on timeout"
        );
        assert!(
            !hub.is_connected(&ws),
            "stalled non-reliable client must be disconnected on timeout"
        );
    }

    /// reliable 客户端接收端已丢弃时不得永久挂起。
    #[tokio::test]
    async fn broadcast_required_with_timeout_does_not_hang_when_reliable_receiver_dropped() {
        let hub = Broadcaster::new();
        let local = ClientId::local();
        let rx = hub.register_reliable(local.clone());
        drop(rx);

        let started = std::time::Instant::now();
        tokio::time::timeout(
            Duration::from_secs(1),
            hub.broadcast_required_with_timeout(
                None,
                serde_json::json!({"method": "item/completed"}),
                Duration::from_millis(20),
            ),
        )
        .await
        .expect("a closed reliable receiver must not hang broadcast_required");

        assert!(
            started.elapsed() < Duration::from_millis(500),
            "a closed reliable receiver must fail fast instead of waiting for timeout"
        );
        assert!(
            hub.is_connected(&local),
            "a reliable client is only unregistered explicitly, never from the broadcast path"
        );
    }

    /// 压缩方式默认关闭：未协商的连接（桌面 stdio、老客户端）一个字节都不变；
    /// 未注册的 id 读压缩方式也不 panic，按不压缩处理。
    #[tokio::test]
    async fn compression_defaults_to_none() {
        let hub = Broadcaster::new();
        let id = ClientId::ws(uuid::Uuid::nil());
        let _rx = hub.register(id.clone());
        assert_eq!(hub.compression_for(&id), OutboundCompression::None);
        assert_eq!(
            hub.compression_for(&ClientId::ws(uuid::Uuid::nil())),
            OutboundCompression::None,
            "an unknown client id must read as uncompressed, never panic"
        );
    }

    /// 协商后该连接转为 gzip，且不影响同一 hub 上的其它连接。
    #[tokio::test]
    async fn set_compression_applies_to_one_client_only() {
        let hub = Broadcaster::new();
        let phone = ClientId::ws(uuid::Uuid::nil());
        let desktop = ClientId::local();
        let _phone_rx = hub.register(phone.clone());
        let _desktop_rx = hub.register(desktop.clone());
        hub.set_compression(&phone, OutboundCompression::Gzip);
        assert_eq!(hub.compression_for(&phone), OutboundCompression::Gzip);
        assert_eq!(hub.compression_for(&desktop), OutboundCompression::None);
    }
}
