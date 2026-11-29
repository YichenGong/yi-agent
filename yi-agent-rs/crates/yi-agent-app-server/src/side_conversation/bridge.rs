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

use std::sync::Arc;
use std::time::Duration;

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
        let sink = Arc::new(BridgeSink {
            hub: Arc::clone(&hub),
        });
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
    ) -> SideResult<()> {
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

/// The manager's event sink: serialises a directed frame and spawns its delivery.
struct BridgeSink {
    hub: Arc<Broadcaster>,
}

impl BridgeSink {
    fn deliver(&self, owner: &str, notification: Notification, budget: Option<Duration>) {
        let frame = match serde_json::to_value(NotificationEnvelope::new(&notification)) {
            Ok(frame) => frame,
            Err(error) => {
                // Serialising our own protocol type failed: nothing a client can do,
                // and the alternative (panicking on the runner's task) would kill the
                // side. Log and drop.
                tracing::error!(%error, "side notification failed to serialize");
                return;
            }
        };
        // `owner` is a `ClientId` on the wire (`local` for stdio, `ws-<uuid>` for
        // a WebSocket). Rebuild it for `reply`; it is the same string the manager
        // was handed at `open`.
        let client = ClientId::from_wire(owner);
        let hub = Arc::clone(&self.hub);
        // Directed: `reply` targets this one connection, never a broadcast.
        let send = async move {
            let _ = hub.reply(&client, frame).await;
        };
        // `emit` runs on the manager's tasks; it must never block on delivery.
        tokio::spawn(async move {
            match budget {
                Some(budget) => {
                    let _ = tokio::time::timeout(budget, send).await;
                }
                None => send.await,
            }
        });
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
