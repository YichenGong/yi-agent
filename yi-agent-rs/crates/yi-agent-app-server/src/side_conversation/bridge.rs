//! The app-server's thin adapter over the runtime [`SideManager`].
//!
//! This is the whole of the host's side-conversation glue: it exposes the four
//! RPCs, maps the manager's events to three **directed** notifications, and wires
//! the lifecycle hooks (parent change, disconnect, feature flag, shutdown).
//!
//! # Why an async emitter for a synchronous sink
//!
//! [`SideEventSink::emit`] is called from request handlers *and* from the runner's
//! pump task, and is documented as non-blocking. Delivering a frame is `async`
//! (`Broadcaster::reply` awaits enqueue so a slow consumer applies backpressure).
//! So `emit` never awaits: it serialises the frame and `tokio::spawn`s the send.
//! The `side/closed` send is additionally wrapped in
//! [`SIDE_CLOSED_NOTIFY_BUDGET`]: a dead connection must not keep the resource
//! alive past its close.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use tokio::sync::mpsc;

use yi_agent_runtime::side_conversation::{
    CloseOutcome, CloseReason, OpenSideSummary, ParentChangeGuard, SideEventSink, SideManager,
    SideManagerEvent, SideResult,
};

use crate::broadcast::{Broadcaster, ClientId};
use crate::protocol::{
    Notification, NotificationEnvelope, SideClosedNotification, SideItemUpdatedNotification,
    SideOpenResult, SideStatusWire, SideTurnCompletedNotification, SideTurnStartResult,
    SideUsageWire,
};
use crate::side_conversation::{LiveSideParents, ParentResolver};

/// How long the host may spend delivering a `side/closed` frame before it gives up
/// and lets the resource go.
///
/// The frame is the only notification whose *delivery* is on the release path: a
/// notification whose connection is dead must not hold a quota permit hostage.
pub const SIDE_CLOSED_NOTIFY_BUDGET: Duration = Duration::from_secs(1);

/// The host half of one side-conversation deployment.
///
/// Holds everything the RPCs and lifecycle hooks need. Cheap to clone (`Arc`
/// inside) so it can travel into a `serve()` loop, a spawned handler and a test
/// harness without threading a borrow.
#[derive(Clone)]
pub struct SideAppBridge {
    manager: Arc<SideManager>,
    hub: Arc<Broadcaster>,
    live: Arc<LiveSideParents>,
    resolver: ParentResolver,
    store: Arc<crate::thread_store::ThreadStore>,
}

impl SideAppBridge {
    /// Build the bridge and the manager that reports to it.
    ///
    /// The manager's sink is a weak-ish handle to the same bridge (only the hub and
    /// nothing that would form a cycle): events arrive before `SideAppBridge`
    /// itself is finished being constructed, so the sink is a dedicated type
    /// rather than the bridge.
    pub fn new(
        hub: Arc<Broadcaster>,
        live: Arc<LiveSideParents>,
        resolver: ParentResolver,
        store: Arc<crate::thread_store::ThreadStore>,
    ) -> Arc<Self> {
        let sink = Arc::new(BridgeSink::new(Arc::clone(&hub)));
        let manager = SideManager::new(sink);
        Arc::new(Self {
            manager,
            hub,
            live,
            resolver,
            store,
        })
    }

    /// Rebuild a bridge over an already-constructed manager (tests inject one).
    pub fn from_parts(
        manager: Arc<SideManager>,
        hub: Arc<Broadcaster>,
        live: Arc<LiveSideParents>,
        resolver: ParentResolver,
        store: Arc<crate::thread_store::ThreadStore>,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager,
            hub,
            live,
            resolver,
            store,
        })
    }

    pub fn manager(&self) -> &Arc<SideManager> {
        &self.manager
    }

    pub fn live_parents(&self) -> &Arc<LiveSideParents> {
        &self.live
    }

    pub fn hub(&self) -> &Arc<Broadcaster> {
        &self.hub
    }

    pub fn store(&self) -> &Arc<crate::thread_store::ThreadStore> {
        &self.store
    }

    /// `side/open`: bind `owner` as the side's client and resolve its source.
    ///
    /// Idempotent for an identical `(owner, request_id)`; any other live side on
    /// the same parent is `side_busy`. Returns the response shape, not the runtime
    /// summary, so the RPC layer has nothing to translate.
    pub async fn open(
        &self,
        owner: &str,
        parent_id: &str,
        request_id: String,
    ) -> SideResult<SideOpenResult> {
        let resolver = self.resolver.clone();
        let parent = parent_id.to_string();
        let summary = self
            .manager
            .open(owner.to_string(), parent.clone(), request_id, async move {
                resolver.resolve(&parent).await
            })
            .await?;
        Ok(open_result(&summary))
    }

    /// `side/turnStart`: delegate to the manager (idempotent per request id).
    pub async fn turn_start(
        &self,
        owner: &str,
        side_id: &str,
        request_id: String,
        text: String,
    ) -> SideResult<SideTurnStartResult> {
        let turn_id = self
            .manager
            .start_turn(owner, side_id, request_id, text)
            .await?;
        Ok(SideTurnStartResult {
            side_id: side_id.to_string(),
            turn_id,
        })
    }

    /// `side/turnInterrupt`: stop the current turn without destroying the side.
    pub async fn interrupt(
        &self,
        owner: &str,
        side_id: &str,
        turn_id: Option<&str>,
    ) -> SideResult<bool> {
        self.manager.interrupt_turn(owner, side_id, turn_id).await
    }

    /// `side/close`: close by side id and/or parent id.
    pub async fn close(
        &self,
        owner: &str,
        side_id: Option<&str>,
        parent_id: Option<&str>,
        reason: CloseReason,
    ) -> SideResult<CloseOutcome> {
        self.manager.close(owner, side_id, parent_id, reason).await
    }

    /// Fence `parent_id` for a destructive operation (`thread/clear`/`thread/delete`).
    ///
    /// Closes any live side for the parent and blocks a concurrent `open` until the
    /// guard commits (on success) or drops (rollback). The caller must also drop
    /// the live-parent publisher so a later cold read cannot see a half-cleared
    /// thread.
    pub async fn begin_parent_change(
        &self,
        parent_id: &str,
        reason: CloseReason,
    ) -> ParentChangeGuard {
        self.manager.begin_parent_change(parent_id, reason).await
    }

    /// A connection went away: destroy the sides it owned.
    pub async fn close_for_owner(&self, owner: &str, reason: CloseReason) {
        self.manager.close_for_owner(owner, reason).await;
    }

    /// The feature was switched off: destroy every live side.
    pub async fn close_all(&self, reason: CloseReason) {
        self.manager.close_all(reason).await;
    }

    /// Host shutdown: stop the sweep and drain everything.
    pub async fn shutdown(&self) {
        self.manager.shutdown().await;
    }

    /// The sides currently holding a quota permit (diagnostics / tests).
    pub fn available_sides(&self) -> usize {
        self.manager.available_sides()
    }
}

/// The manager's event sink: funnels each owner's frames through one ordered
/// delivery task so a directed notification can never overtake an earlier one.
///
/// Ordering is load-bearing, not cosmetic: the client applies a side frame only
/// when `seq > lastSeq` (spec D-P0-3). If `side/turnCompleted` (seq N+1) reaches
/// the wire before an earlier `side/itemUpdated` (seq ≤ N), the client drops the
/// item and silently loses the turn's final streamed text. A per-frame
/// `tokio::spawn` has no happens-before between its tasks, so on the multi-thread
/// runtime completions *can* overtake item frames. Instead every frame for an
/// owner is pushed onto that owner's queue, and a single task drains it in FIFO
/// order, so enqueue order is wire order.
struct BridgeSink {
    hub: Arc<Broadcaster>,
    /// One queue per owner `ClientId` wire string, created on first emit. A drain
    /// task removes its own entry once the queue is closed (sender dropped). The
    /// `Arc` is shared with each drain task so it can reap its own entry without a
    /// cycle back to the whole sink.
    senders: Arc<StdMutex<HashMap<String, mpsc::UnboundedSender<Frame>>>>,
}

/// One queued notification, with an optional delivery budget (`side/closed`).
struct Frame {
    notification: Notification,
    budget: Option<Duration>,
}

impl BridgeSink {
    fn new(hub: Arc<Broadcaster>) -> Self {
        Self {
            hub,
            senders: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// The ordered queue for `owner`, starting its drain task the first time the
    /// owner is seen.
    fn sender_for(&self, owner: &str) -> mpsc::UnboundedSender<Frame> {
        let mut senders = self
            .senders
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(sender) = senders.get(owner) {
            return sender.clone();
        }
        let (tx, rx) = mpsc::unbounded_channel::<Frame>();
        let hub = Arc::clone(&self.hub);
        let client = ClientId::from_wire(owner);
        let reaper = Arc::clone(&self.senders);
        let key = owner.to_string();
        tokio::spawn(async move {
            drain_ordered(hub, client, rx).await;
            // The owner's sender(s) are gone; drop the stale queue so a later
            // reconnect with the same id starts fresh rather than reusing it.
            reaper
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&key);
        });
        senders.insert(owner.to_string(), tx.clone());
        tx
    }

    fn deliver(&self, owner: &str, notification: Notification, budget: Option<Duration>) {
        // Enqueue is synchronous and ordered; the drain task is the only sender to
        // the connection, so FIFO order here is wire order there. A closed queue
        // means the owner's connection is already gone: the manager's own events
        // are the authority on closing, so dropping here is correct.
        let _ = self.sender_for(owner).send(Frame {
            notification,
            budget,
        });
    }
}

/// Send one owner's queued frames to its connection in FIFO order, then return.
///
/// The map keeps every live queue's sender alive, so `recv()` never yields `None`
/// while the owner is known. The loop therefore ends when `reply` reports the
/// connection is gone (or a `side/closed` send is abandoned): at that point the
/// owner is unreachable and the task reaps its queue so a later reuse of the id
/// starts clean. Exit is the only way to reap, so it must cover every leave path.
async fn drain_ordered(
    hub: Arc<Broadcaster>,
    client: ClientId,
    mut rx: mpsc::UnboundedReceiver<Frame>,
) {
    let mut connected = true;
    while connected {
        let Some(frame) = rx.recv().await else {
            // Unreachable while the map holds a sender, but if it ever happens the
            // owner has no queue left to serve.
            break;
        };
        let wire = match serde_json::to_value(NotificationEnvelope::new(&frame.notification)) {
            Ok(wire) => wire,
            Err(error) => {
                // Serialising our own protocol type failed: nothing a client can do,
                // and panicking here would kill this owner's delivery task.
                tracing::error!(%error, "side notification failed to serialize");
                continue;
            }
        };
        let send = hub.reply(&client, wire);
        let delivered = match frame.budget {
            Some(budget) => matches!(tokio::time::timeout(budget, send).await, Ok(Ok(()))),
            None => send.await.is_ok(),
        };
        // A failed directed reply means the connection is closed. Stop draining so
        // the task exits and reaps this owner's queue; otherwise it would live for
        // the process lifetime holding a dead channel.
        connected = delivered;
    }
}

impl SideEventSink for BridgeSink {
    fn emit(&self, owner: &str, event: SideManagerEvent) {
        match event {
            SideManagerEvent::ItemUpdated { side_id, seq, item } => {
                let wire = match crate::side_conversation::wire_item(&item) {
                    Ok(wire) => wire,
                    Err(error) => {
                        // An oversized item cannot be represented; the client will
                        // see the gap on the next full turn frame. Never panic here:
                        // this runs on the runner's pump task.
                        tracing::warn!(reason = error.reason.as_str(), "side item dropped");
                        return;
                    }
                };
                self.deliver(
                    owner,
                    Notification::SideItemUpdated {
                        payload: SideItemUpdatedNotification {
                            side_id,
                            seq,
                            item: wire,
                        },
                    },
                    None,
                );
            }
            SideManagerEvent::TurnCompleted {
                side_id,
                seq,
                turn_id,
                status,
                usage,
                error,
            } => {
                self.deliver(
                    owner,
                    Notification::SideTurnCompleted {
                        payload: SideTurnCompletedNotification {
                            side_id,
                            turn_id,
                            status: SideStatusWire::from_runtime(status),
                            error,
                            usage: SideUsageWire::from_runtime(&usage),
                            seq,
                        },
                    },
                    None,
                );
            }
            SideManagerEvent::Closed {
                side_id,
                parent_id,
                reason,
            } => {
                self.deliver(
                    owner,
                    Notification::SideClosed {
                        payload: SideClosedNotification {
                            side_id,
                            parent_thread_id: parent_id,
                            reason: reason.as_str().to_string(),
                        },
                    },
                    Some(SIDE_CLOSED_NOTIFY_BUDGET),
                );
            }
        }
    }
}

/// Render the runtime `open` summary as the wire response.
fn open_result(summary: &OpenSideSummary) -> SideOpenResult {
    SideOpenResult {
        side_id: summary.side_id.clone(),
        parent_thread_id: summary.parent_id.clone(),
        status: SideStatusWire::from_runtime(summary.status),
        model: summary.model.clone(),
        usage: SideUsageWire::from_runtime(&summary.usage),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use yi_agent_runtime::side_conversation::{
        SideItem, SideItemContent, SideManagerEvent, SideStatus, SideUsage,
    };

    fn item(seq: u64) -> SideItem {
        SideItem {
            id: format!("turn-1/agent/{seq}"),
            turn_id: "turn-1".to_string(),
            ordinal: seq,
            content: SideItemContent::AgentMessage {
                text: format!("chunk {seq}"),
            },
        }
    }

    /// The load-bearing ordering property (spec D-P0-3): every `side/itemUpdated`
    /// for a turn must reach the wire BEFORE its `side/turnCompleted`. A client
    /// that applies frames only when `seq > lastSeq` would otherwise drop the
    /// turn's final item silently. With one `spawn` per frame this is racy on the
    /// multi-thread runtime; the per-owner FIFO drain must make it deterministic.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn item_frames_precede_the_turn_completed_frame() {
        let hub = Arc::new(Broadcaster::new());
        let owner = ClientId::ws(uuid::Uuid::from_u128(7));
        let mut rx = hub.register(owner.clone());
        let sink = BridgeSink::new(Arc::clone(&hub));

        // Emit a burst of item frames, then the completion, from one task — exactly
        // the order the manager's pump produces them.
        const ITEMS: u64 = 64;
        let owner_wire = owner.as_str().to_string();
        let sink2 = Arc::new(sink);
        {
            let sink = Arc::clone(&sink2);
            tokio::spawn(async move {
                for seq in 1..=ITEMS {
                    sink.emit(
                        &owner_wire,
                        SideManagerEvent::ItemUpdated {
                            side_id: "side-1".into(),
                            seq,
                            item: item(seq),
                        },
                    );
                }
                sink.emit(
                    &owner_wire,
                    SideManagerEvent::TurnCompleted {
                        side_id: "side-1".into(),
                        seq: ITEMS + 1,
                        turn_id: "turn-1".into(),
                        status: SideStatus::Idle,
                        usage: SideUsage::default(),
                        error: None,
                    },
                );
            });
        }

        // Drain until the completion arrives; record the method of each frame.
        let mut methods = Vec::new();
        let mut completed_seen_at = None;
        while completed_seen_at.is_none() {
            let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("notification did not arrive in time")
                .expect("hub channel closed before completion");
            let method = frame["method"].as_str().unwrap_or_default().to_string();
            if method == "side/turnCompleted" {
                completed_seen_at = Some(methods.len());
            }
            methods.push(method);
        }

        let completed_idx = completed_seen_at.unwrap();
        assert_eq!(
            completed_idx, ITEMS as usize,
            "every item frame must precede the completion; got order {methods:?}"
        );
        assert!(
            methods[..completed_idx]
                .iter()
                .all(|m| m == "side/itemUpdated"),
            "no non-item frame may interleave before the completion: {methods:?}"
        );
    }
}
