//! The single side-conversation state machine every host drives.
//!
//! Both the app-server and the TUI used to carry their own lifecycle code: a
//! request ledger, a ticket machine, creation/leave races and a close path that
//! could claim success without proof. [`SideManager`] replaces all of it with one
//! small table — one slot per parent thread — so the two hosts share exactly the
//! same invariants:
//!
//! - **one side per parent**: a parent slot is `Creating`, `Open`, `Closing` or
//!   `ParentChanging`, and a second `open` for the same parent while one exists is a
//!   `side_busy` (an identical `(owner, request_id)` is idempotent),
//! - **bounded in memory**: at most [`SIDE_MAX_ACTIVE`] sides hold a permit from the
//!   in-memory [`SideQuota`]; the permit travels with the slot and is released by
//!   `Drop`, so a failed drain can never leak a slot,
//! - **single-owner**: only the client that opened a side may start, interrupt or
//!   close it; everything else is `not_owner`,
//! - **honest close**: a close that cannot prove the runner drained keeps the slot
//!   and does not emit `Closed`; a retry (or the idle sweep) finishes the job,
//! - **no poisoning**: `active_turn` is written only *after* `start_turn` succeeds,
//!   so a failed start never blocks the retry,
//! - **self-healing**: a 60-second sweep closes sides idle past
//!   [`SIDE_IDLE_TIMEOUT`], and a parent change can close a live side and fence out
//!   concurrent opens until it commits or drops.
//!
//! Every critical section here is short and synchronous: the `parents` map is a
//! [`std::sync::Mutex`] that is **never** held across an `.await`. Anything that
//! needs to await (a runner call) first clones the `Arc` it needs out of the map and
//! drops the guard.

use std::collections::HashMap;
use std::future::Future;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{Mutex as AsyncMutex, OwnedSemaphorePermit};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::resources::SideQuota;
use super::runner::{SideConversationRunner, SideStatus, SideUsage};
use super::source::EffectiveSideSource;
use super::transcript::{SideItem, SideTranscript};
use super::{CloseReason, SideError, SideErrorReason, SideResult};

/// How long `open` may spend resolving the source and building the runner.
pub const SIDE_OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a side may sit idle (no active turn) before the sweep closes it.
pub const SIDE_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// How often the idle sweep runs.
pub const SIDE_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Upper bound on how long a single close waits for the runner to drain.
///
/// Slightly above [`super::runner::SIDE_STOP_GRACE`] so the runner's own bounded
/// join expires first, and the manager only treats a genuinely stuck drain as a
/// failure.
pub const SIDE_CLOSE_WAIT: Duration = Duration::from_secs(6);

/// Longest question a side accepts, in bytes.
const SIDE_MAX_TURN_BYTES: usize = 32 * 1024;

/// What [`SideManager`] reports to a host when something changes.
///
/// The host maps each variant to one directed notification. `owner` (passed to
/// [`SideEventSink::emit`]) is the client that opened the side, so the host can
/// target the frame at that single connection.
#[derive(Debug, Clone)]
pub enum SideManagerEvent {
    /// One transcript item was created or updated.
    ItemUpdated {
        side_id: String,
        seq: u64,
        item: SideItem,
    },
    /// A turn ended (normally, by cancellation or by error).
    TurnCompleted {
        side_id: String,
        seq: u64,
        turn_id: String,
        status: SideStatus,
        usage: SideUsage,
        error: Option<String>,
    },
    /// The side left the table. Emitted exactly once, and only after a drain that
    /// was proven to succeed.
    Closed {
        side_id: String,
        parent_id: String,
        reason: CloseReason,
    },
}

/// Receives [`SideManagerEvent`]s, tagged with the owning client.
///
/// Implementations must not block: the manager calls them from both request
/// handlers and the pump task. A host typically spawns the actual delivery.
pub trait SideEventSink: Send + Sync {
    fn emit(&self, owner: &str, event: SideManagerEvent);
}

/// The honest result of a close request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseOutcome {
    /// The runner proved it drained; the slot is gone and quota released.
    Closed,
    /// The runner could not prove a drain; the slot is kept for a retry.
    Failed(String),
}

/// The summary `open` returns, mirroring the `side/open` response.
#[derive(Debug, Clone)]
pub struct OpenSideSummary {
    pub side_id: String,
    pub parent_id: String,
    pub status: SideStatus,
    pub model: String,
    pub usage: SideUsage,
}

/// The per-parent slot table. Guarded by one short-lived lock.
struct Parents {
    map: HashMap<String, ParentSlot>,
}

impl Parents {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
        }
    }
}

/// The single state a parent thread may be in.
enum ParentSlot {
    Creating(Creating),
    Open(Arc<OpenSide>),
    Closing(Closing),
    ParentChanging {
        #[allow(dead_code)]
        reason: CloseReason,
    },
}

/// A side whose source is still resolving.
struct Creating {
    side_id: String,
    owner: String,
    request_id: String,
    cancel: CancellationToken,
    permit: OwnedSemaphorePermit,
}

/// A side that is being drained.
struct Closing {
    side_id: String,
    owner: String,
}

/// The turn a side is currently running, if any.
struct ActiveTurn {
    request_id: String,
    turn_id: String,
}

/// A live, open side.
struct OpenSide {
    side_id: String,
    parent_id: String,
    owner: String,
    /// The `request_id` that opened the side, for idempotent re-opens.
    open_request_id: String,
    /// The inherited model, reported in the summary without touching the runner.
    model: String,
    runner: AsyncMutex<SideConversationRunner>,
    transcript: Mutex<SideTranscript>,
    active_turn: Mutex<Option<ActiveTurn>>,
    last_activity: Mutex<Instant>,
    seq: AtomicU64,
    /// Held purely so the quota stays honest; released when the slot drops.
    #[allow(dead_code)]
    permit: OwnedSemaphorePermit,
}

/// Bundled inputs for turning a `Creating` slot into an `Open` one.
struct BuildMeta {
    owner: String,
    request_id: String,
    model: String,
}

/// A borrowed snapshot of a slot, taken under the lock and acted on outside it.
enum Located {
    Open(Arc<OpenSide>),
    Creating { owner: String },
    Closing { owner: String },
    Missing,
}

/// What `close_key` should do once it has checked ownership.
enum CloseTarget {
    Open(Arc<OpenSide>),
    Creating,
    Closing,
}

/// A borrowed, lock-free snapshot of a slot for `drain_all`.
enum DrainTarget {
    Open(Arc<OpenSide>),
    Creating,
    Closing,
}

/// The one side-conversation lifecycle manager.
pub struct SideManager {
    sink: Arc<dyn SideEventSink>,
    quota: SideQuota,
    /// Held behind an `Arc` so a [`ParentChangeGuard`] can roll back after the
    /// method that created it returned.
    parents: Arc<Mutex<Parents>>,
    shutdown: CancellationToken,
    /// Test-only: make the next close report `Failed` without touching the runner,
    /// so the "keep the slot, do not emit Closed, retry succeeds" path is reachable.
    #[cfg(test)]
    fail_next_close: AtomicBool,
    /// Test-only: make the next `start_turn` fail before it reaches the runner, so
    /// "a failed start never poisons the retry" is reachable without a provider.
    #[cfg(test)]
    fail_next_start: AtomicBool,
    /// Test-only: an optional gate the close path parks on *after* winning the
    /// slot, so a test can force two closes to race past `locate` before either
    /// drains.
    #[cfg(test)]
    close_gate: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

impl SideManager {
    /// Build a manager and start its idle sweep.
    ///
    /// Returns an `Arc` because the sweep task needs a weak handle back to the
    /// manager, and hosts share it as an `Arc` anyway.
    pub fn new(sink: Arc<dyn SideEventSink>) -> Arc<Self> {
        let this = Arc::new(Self {
            sink,
            quota: SideQuota::host_default(),
            parents: Arc::new(Mutex::new(Parents::new())),
            shutdown: CancellationToken::new(),
            #[cfg(test)]
            fail_next_close: AtomicBool::new(false),
            #[cfg(test)]
            fail_next_start: AtomicBool::new(false),
            #[cfg(test)]
            close_gate: Mutex::new(None),
        });
        let weak = Arc::downgrade(&this);
        let shutdown = this.shutdown.clone();
        tokio::spawn(async move { sweep(weak, shutdown).await });
        this
    }

    fn lock(&self) -> MutexGuard<'_, Parents> {
        self.parents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// How many quota slots are free right now.
    pub fn available_sides(&self) -> usize {
        self.quota.available()
    }

    /// Open a side for `parent_id`, resolving its source inside this call.
    ///
    /// Idempotent for an identical `(owner, request_id)` while a side already
    /// exists. Any other live side on the same parent is `side_busy`; a parent
    /// mid-change is `parent_changing`. The whole resolution is bounded by
    /// [`SIDE_OPEN_TIMEOUT`], and a `close` landing mid-creation cancels it and
    /// discards the late result.
    pub async fn open<F>(
        &self,
        owner: String,
        parent_id: String,
        request_id: String,
        resolve: F,
    ) -> SideResult<OpenSideSummary>
    where
        F: Future<Output = Result<EffectiveSideSource, SideError>>,
    {
        // A shut-down host must never admit a new side: the sweep task is gone and
        // every live side was already drained, so a late request has to be refused.
        if self.shutdown.is_cancelled() {
            return Err(SideError::new(SideErrorReason::Cancelled, "管理器已关闭"));
        }

        // One cheap decision under the lock BEFORE acquiring quota: an idempotent
        // re-open of an existing side must succeed even when every permit is
        // already held, so it can never be masked by `side_limit`.
        match self.check_existing(&owner, &parent_id, &request_id) {
            Existing::Reuse(open) => return Ok(self.summary_of(&open).await),
            Existing::Conflict(error) => return Err(error),
            Existing::Absent => {}
        }

        // Acquire quota, then re-check and insert `Creating` atomically. The lock
        // work is a synchronous helper, so no guard is ever live across an await.
        let permit = self.quota.try_acquire()?;
        let side_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        match self.insert_creating(&owner, &parent_id, &request_id, &side_id, &cancel, permit) {
            InsertCreating::Inserted => {}
            InsertCreating::Reuse(open) => return Ok(self.summary_of(&open).await),
            InsertCreating::Conflict(error) => return Err(error),
        }
        // Cancellation-safety guard: if this `open()` future is dropped/aborted
        // while awaiting `resolve` (for instance during host shutdown or a caller
        // `select!`), `Drop` removes the `Creating` slot and returns its quota
        // permit instead of leaking the parent slot forever.
        let mut creating_guard = CreatingGuard {
            parents: Arc::clone(&self.parents),
            parent_id: parent_id.clone(),
            side_id: side_id.clone(),
            armed: true,
        };

        // 3. Resolve the source, racing the cancel token and the open timeout.
        let source = {
            let resolve = resolve;
            tokio::pin!(resolve);
            let joined = tokio::time::timeout(SIDE_OPEN_TIMEOUT, async {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        Err(SideError::new(SideErrorReason::Cancelled, "旁支创建已被取消"))
                    }
                    resolved = &mut resolve => resolved,
                }
            })
            .await;
            match joined {
                Ok(Ok(source)) => source,
                Ok(Err(error)) => {
                    creating_guard.disarm();
                    self.remove_creating(&parent_id, &side_id);
                    return Err(error);
                }
                Err(_elapsed) => {
                    creating_guard.disarm();
                    self.remove_creating(&parent_id, &side_id);
                    return Err(SideError::new(
                        SideErrorReason::SideCreating,
                        "旁支创建超时",
                    ));
                }
            }
        };

        // 4. Build the runner off-lock, then promote the slot under the lock.
        let model = source.config.model.clone();
        let runner = match SideConversationRunner::new(side_id.clone(), source) {
            Ok(runner) => runner,
            Err(error) => {
                creating_guard.disarm();
                self.remove_creating(&parent_id, &side_id);
                return Err(error);
            }
        };
        let meta = BuildMeta {
            owner,
            request_id,
            model,
        };
        creating_guard.disarm();
        match self.finish_creating(&parent_id, &side_id, meta, runner) {
            Some(open) => Ok(self.summary_of(&open).await),
            None => Err(SideError::new(
                SideErrorReason::Cancelled,
                "旁支创建已被取消",
            )),
        }
    }

    /// A cheap pre-quota check: reuse an identical side, refuse a conflicting one,
    /// or report the parent free so the caller can take quota and create.
    fn check_existing(&self, owner: &str, parent_id: &str, request_id: &str) -> Existing {
        let parents = self.lock();
        match parents.map.get(parent_id) {
            None => Existing::Absent,
            Some(ParentSlot::Open(open))
                if open.owner == owner && open.open_request_id == request_id =>
            {
                Existing::Reuse(Arc::clone(open))
            }
            Some(ParentSlot::ParentChanging { .. }) => Existing::Conflict(SideError::new(
                SideErrorReason::ParentChanging,
                "父会话正在变更",
            )),
            Some(ParentSlot::Creating(c)) if c.owner == owner && c.request_id == request_id => {
                Existing::Conflict(SideError::new(
                    SideErrorReason::SideCreating,
                    "旁支正在创建中",
                ))
            }
            Some(_) => Existing::Conflict(SideError::new(
                SideErrorReason::SideBusy,
                "该父会话已有旁支",
            )),
        }
    }

    /// Atomically re-check and insert a `Creating` slot (or report reuse/conflict).
    ///
    /// Purely synchronous, so it can never hold the lock across an await. `permit`
    /// is consumed on `Inserted` and dropped on the other two outcomes.
    fn insert_creating(
        &self,
        owner: &str,
        parent_id: &str,
        request_id: &str,
        side_id: &str,
        cancel: &CancellationToken,
        permit: OwnedSemaphorePermit,
    ) -> InsertCreating {
        let mut parents = self.lock();
        if let Some(slot) = parents.map.get(parent_id) {
            return match slot {
                ParentSlot::Open(open)
                    if open.owner == owner && open.open_request_id == request_id =>
                {
                    InsertCreating::Reuse(Arc::clone(open))
                }
                ParentSlot::ParentChanging { .. } => InsertCreating::Conflict(SideError::new(
                    SideErrorReason::ParentChanging,
                    "父会话正在变更",
                )),
                ParentSlot::Creating(c) if c.owner == owner && c.request_id == request_id => {
                    InsertCreating::Conflict(SideError::new(
                        SideErrorReason::SideCreating,
                        "旁支正在创建中",
                    ))
                }
                _ => InsertCreating::Conflict(SideError::new(
                    SideErrorReason::SideBusy,
                    "该父会话已有旁支",
                )),
            };
        }
        parents.map.insert(
            parent_id.to_string(),
            ParentSlot::Creating(Creating {
                side_id: side_id.to_string(),
                owner: owner.to_string(),
                request_id: request_id.to_string(),
                cancel: cancel.clone(),
                permit,
            }),
        );
        InsertCreating::Inserted
    }

    /// Remove a `Creating` slot for `side_id` and cancel it, if it is still there.
    fn remove_creating(&self, parent_id: &str, side_id: &str) {
        let mut parents = self.lock();
        let mine = matches!(
            parents.map.get(parent_id),
            Some(ParentSlot::Creating(c)) if c.side_id == side_id
        );
        if mine && let Some(ParentSlot::Creating(c)) = parents.map.remove(parent_id) {
            c.cancel.cancel();
            drop(c);
        }
    }

    /// Promote a `Creating` slot to `Open` if it is still ours and not cancelled.
    ///
    /// Drops `runner` (and the slot, releasing its permit) when the creation lost a
    /// race with a close or a parent change.
    fn finish_creating(
        &self,
        parent_id: &str,
        side_id: &str,
        meta: BuildMeta,
        runner: SideConversationRunner,
    ) -> Option<Arc<OpenSide>> {
        let mut parents = self.lock();
        let slot = parents.map.remove(parent_id);
        match slot {
            Some(ParentSlot::Creating(c)) if c.side_id == side_id && !c.cancel.is_cancelled() => {
                let open = Arc::new(OpenSide {
                    side_id: c.side_id.clone(),
                    parent_id: parent_id.to_string(),
                    owner: meta.owner,
                    open_request_id: meta.request_id,
                    model: meta.model,
                    runner: AsyncMutex::new(runner),
                    transcript: Mutex::new(SideTranscript::side_defaults()),
                    active_turn: Mutex::new(None),
                    last_activity: Mutex::new(Instant::now()),
                    seq: AtomicU64::new(0),
                    permit: c.permit,
                });
                parents
                    .map
                    .insert(parent_id.to_string(), ParentSlot::Open(Arc::clone(&open)));
                Some(open)
            }
            Some(other) => {
                // Not ours any more (cancelled/removed): put it back untouched and
                // drop the freshly built runner with the released permit.
                parents.map.insert(parent_id.to_string(), other);
                None
            }
            None => None,
        }
    }

    /// Read a live side's status/usage without holding the slot lock.
    async fn summary_of(&self, open: &Arc<OpenSide>) -> OpenSideSummary {
        let runner = open.runner.lock().await;
        OpenSideSummary {
            side_id: open.side_id.clone(),
            parent_id: open.parent_id.clone(),
            status: runner.status(),
            model: open.model.clone(),
            usage: runner.usage(),
        }
    }

    /// Start one turn, returning its id.
    ///
    /// `active_turn` is written only after the runner accepted the turn, so a
    /// failed start never poisons the retry. While a turn is live, the same
    /// `request_id` is idempotent and a different one is `turn_in_progress`.
    pub async fn start_turn(
        &self,
        owner: &str,
        side_id: &str,
        request_id: String,
        text: String,
    ) -> SideResult<String> {
        if self.shutdown.is_cancelled() {
            return Err(SideError::new(SideErrorReason::Cancelled, "管理器已关闭"));
        }
        if text.trim().is_empty() {
            return Err(SideError::new(
                SideErrorReason::InvalidParams,
                "旁支问题不能为空",
            ));
        }
        if text.len() > SIDE_MAX_TURN_BYTES {
            return Err(SideError::new(
                SideErrorReason::InvalidParams,
                "旁支问题过长",
            ));
        }
        let open = match self.locate(side_id) {
            Located::Open(open) => open,
            Located::Closing { owner: slot_owner } => {
                return Err(owner_checked(
                    slot_owner,
                    owner,
                    SideErrorReason::SideClosing,
                ));
            }
            Located::Creating { owner: slot_owner } => {
                return Err(owner_checked(
                    slot_owner,
                    owner,
                    SideErrorReason::SideCreating,
                ));
            }
            Located::Missing => {
                return Err(SideError::new(SideErrorReason::SideNotFound, "旁支不存在"));
            }
        };
        if open.owner != owner {
            return Err(SideError::new(
                SideErrorReason::NotOwner,
                "不是该旁支的拥有者",
            ));
        }

        let turn_id = Uuid::new_v4().to_string();
        // Serialize idempotency check + `runner.start_turn` + `active_turn` write
        // under `open.runner`: two concurrent retries with the same `request_id`
        // otherwise race past the pre-lock check and the second hits `runner`
        // with `TurnInProgress` instead of getting back the winner's `turn_id`.
        let stream = {
            let mut runner = open.runner.lock().await;
            {
                let active = open
                    .active_turn
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(turn) = active.as_ref() {
                    if turn.request_id == request_id {
                        return Ok(turn.turn_id.clone());
                    }
                    return Err(SideError::new(
                        SideErrorReason::TurnInProgress,
                        "旁支当前正在进行另一轮",
                    ));
                }
            }
            #[cfg(test)]
            if self.fail_next_start.swap(false, Ordering::SeqCst) {
                return Err(SideError::new(
                    SideErrorReason::TurnFailed,
                    "injected start failure",
                ));
            }
            let stream = runner.start_turn(turn_id.clone(), text.clone()).await?;
            {
                let mut active = open
                    .active_turn
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *active = Some(ActiveTurn {
                    request_id,
                    turn_id: turn_id.clone(),
                });
            }
            stream
        };
        self.touch(&open);

        let items = {
            let mut transcript = open
                .transcript
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            transcript.begin_turn(&turn_id, &text).unwrap_or_default()
        };
        self.emit_items(owner, &open, items);

        self.spawn_pump(
            Arc::clone(&open),
            Arc::clone(&self.parents),
            owner.to_string(),
            turn_id.clone(),
            stream,
        );
        Ok(turn_id)
    }

    /// Forward a turn's stream into the transcript and event sink, then clear
    /// `active_turn` and announce completion.
    ///
    /// `TurnCompleted` is emitted only while the side is still `Open` and the same
    /// side still owns this parent slot: once a close drained the runner, that
    /// close owns the terminal `Closed` event and a late `TurnCompleted` must not
    /// trail it.
    fn spawn_pump(
        &self,
        open: Arc<OpenSide>,
        parents: Arc<Mutex<Parents>>,
        owner: String,
        turn_id: String,
        mut stream: futures::stream::BoxStream<'static, super::runner::SideRunnerEvent>,
    ) {
        let sink = Arc::clone(&self.sink);
        tokio::spawn(async move {
            while let Some(event) = stream.next().await {
                let items = {
                    let mut transcript = open
                        .transcript
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    transcript.apply(&event.turn_id, event.event.event())
                };
                if let Ok(items) = items {
                    for item in items {
                        emit_item(&sink, &owner, &open, &item);
                    }
                }
            }
            {
                let mut active = open
                    .active_turn
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                *active = None;
            }
            *open
                .last_activity
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
            // Account the finished turn before reporting it: `usage()`/`status()`
            // only advance once the runner takes the turn's completion, and this
            // pump is what observes the stream end. `wait_quiescent` is a no-op if
            // the completion was already taken (e.g. by a concurrent `close`), so
            // usage is counted exactly once. A join it cannot confirm leaves the
            // turn `Closing` (the honest status); a later `close` retries the join.
            let (status, usage, error) = {
                let mut runner = open.runner.lock().await;
                let _ = runner.wait_quiescent().await;
                (
                    runner.status(),
                    runner.usage(),
                    runner.last_error().map(|e| e.message.clone()),
                )
            };
            // Only announce completion while this side is still the live `Open`
            // slot for its parent; a concurrent close that already flipped it to
            // `Closing`/removed it owns the terminal event.
            let still_open = {
                let parents = parents
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                matches!(
                    parents.map.get(&open.parent_id),
                    Some(ParentSlot::Open(current)) if Arc::ptr_eq(current, &open)
                )
            };
            if !still_open {
                return;
            }
            let seq = open.seq.fetch_add(1, Ordering::SeqCst) + 1;
            sink.emit(
                &owner,
                SideManagerEvent::TurnCompleted {
                    side_id: open.side_id.clone(),
                    seq,
                    turn_id,
                    status,
                    usage,
                    error,
                },
            );
        });
    }

    /// Emit each item as an `ItemUpdated`, bumping the side's sequence per frame.
    fn emit_items(&self, owner: &str, open: &Arc<OpenSide>, items: Vec<Arc<SideItem>>) {
        for item in items {
            emit_item(&self.sink, owner, open, &item);
        }
    }

    /// Refresh a side's idle clock.
    fn touch(&self, open: &Arc<OpenSide>) {
        *open
            .last_activity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Instant::now();
    }

    /// Stop the active turn without destroying the side.
    ///
    /// A side that is `Closing` refuses with `side_closing`; a non-owner with
    /// `not_owner`.
    pub async fn interrupt_turn(
        &self,
        owner: &str,
        side_id: &str,
        turn_id: Option<&str>,
    ) -> SideResult<bool> {
        let open = match self.locate(side_id) {
            Located::Open(open) => open,
            Located::Closing { owner: slot_owner } => {
                return Err(owner_checked(
                    slot_owner,
                    owner,
                    SideErrorReason::SideClosing,
                ));
            }
            Located::Creating { owner: slot_owner } => {
                return Err(owner_checked(
                    slot_owner,
                    owner,
                    SideErrorReason::SideCreating,
                ));
            }
            Located::Missing => {
                return Err(SideError::new(SideErrorReason::SideNotFound, "旁支不存在"));
            }
        };
        if open.owner != owner {
            return Err(SideError::new(
                SideErrorReason::NotOwner,
                "不是该旁支的拥有者",
            ));
        }
        let target = match turn_id {
            Some(id) => Some(id.to_string()),
            None => open
                .active_turn
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .map(|turn| turn.turn_id.clone()),
        };
        if let Some(id) = target {
            let mut runner = open.runner.lock().await;
            let delivered = runner.interrupt(&id).await?;
            // Only bump the idle clock when an interrupt was actually delivered;
            // otherwise a client looping `interrupt` on an idle side could defeat
            // the 30-minute sweep.
            if delivered {
                self.touch(&open);
            }
            return Ok(!delivered);
        }
        Ok(true)
    }

    /// Close a side by id or by parent, honoring ownership.
    ///
    /// An absent side is an idempotent `Closed`. A side held by another owner is
    /// `not_owner`.
    pub async fn close(
        &self,
        owner: &str,
        side_id: Option<&str>,
        parent_id: Option<&str>,
        reason: CloseReason,
    ) -> SideResult<CloseOutcome> {
        if side_id.is_none() && parent_id.is_none() {
            return Err(SideError::new(
                SideErrorReason::InvalidParams,
                "需要 sideId 或 parentThreadId",
            ));
        }
        let key = {
            let parents = self.lock();
            if let Some(sid) = side_id {
                match parents
                    .map
                    .iter()
                    .find(|(_, slot)| slot_side_id(slot) == Some(sid))
                {
                    Some((key, _)) => key.clone(),
                    None => return Ok(CloseOutcome::Closed),
                }
            } else if let Some(pid) = parent_id {
                if parents.map.contains_key(pid) {
                    pid.to_string()
                } else {
                    return Ok(CloseOutcome::Closed);
                }
            } else {
                return Ok(CloseOutcome::Closed);
            }
        };
        self.close_key(&key, owner, reason).await
    }

    /// Close one parent slot for its owner.
    async fn close_key(
        &self,
        key: &str,
        owner: &str,
        reason: CloseReason,
    ) -> SideResult<CloseOutcome> {
        let located = {
            let parents = self.lock();
            match parents.map.get(key) {
                Some(ParentSlot::Open(open)) => {
                    Some((open.owner.clone(), CloseTarget::Open(Arc::clone(open))))
                }
                Some(ParentSlot::Creating(c)) => Some((c.owner.clone(), CloseTarget::Creating)),
                Some(ParentSlot::Closing(c)) => Some((c.owner.clone(), CloseTarget::Closing)),
                Some(ParentSlot::ParentChanging { .. }) | None => None,
            }
        };
        let Some((slot_owner, target)) = located else {
            return Ok(CloseOutcome::Closed);
        };
        if slot_owner != owner {
            return Err(SideError::new(
                SideErrorReason::NotOwner,
                "不是该旁支的拥有者",
            ));
        }
        Ok(match target {
            CloseTarget::Open(open) => self.begin_close(key, &open, reason).await,
            CloseTarget::Creating => {
                self.cancel_creating(key);
                CloseOutcome::Closed
            }
            CloseTarget::Closing => self.wait_closing(key).await,
        })
    }

    /// Flip `key` to `Closing`, drain the runner, then finalize or restore.
    ///
    /// Only the call that actually wins the `Open -> Closing` transition drains
    /// and emits; a concurrent close that loses that transition must not call
    /// `runner.close()` a second time or emit a second `Closed` — it joins the
    /// winner via [`Self::wait_closing`].
    async fn begin_close(
        &self,
        key: &str,
        open: &Arc<OpenSide>,
        reason: CloseReason,
    ) -> CloseOutcome {
        let won = {
            let mut parents = self.lock();
            let is_this = matches!(
                parents.map.get(key),
                Some(ParentSlot::Open(current)) if Arc::ptr_eq(current, open)
            );
            if is_this {
                parents.map.insert(
                    key.to_string(),
                    ParentSlot::Closing(Closing {
                        side_id: open.side_id.clone(),
                        owner: open.owner.clone(),
                    }),
                );
            }
            is_this
        };
        if !won {
            return self.wait_closing(key).await;
        }

        // Test-only: park after winning the slot so a concurrent close can be
        // observed actually racing past `locate` before either drains.
        #[cfg(test)]
        {
            let gate = self
                .close_gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
        }

        #[cfg(test)]
        if self.fail_next_close.swap(false, Ordering::SeqCst) {
            self.restore_open(key, open);
            return CloseOutcome::Failed("injected close failure".to_string());
        }

        let outcome = match tokio::time::timeout(SIDE_CLOSE_WAIT, async {
            let mut runner = open.runner.lock().await;
            runner.close().await
        })
        .await
        {
            Ok(Ok(())) => CloseOutcome::Closed,
            Ok(Err(error)) => CloseOutcome::Failed(error.message),
            Err(_elapsed) => CloseOutcome::Failed("close timed out".to_string()),
        };

        match &outcome {
            CloseOutcome::Closed => self.finalize_close(key, open, reason),
            CloseOutcome::Failed(_) => self.restore_open(key, open),
        }
        outcome
    }

    /// Remove a drained slot and announce `Closed`. Releasing the slot drops the
    /// permit, returning quota.
    ///
    /// The `Closed` emit is gated on the same `still_closing` check that guards the
    /// removal, so a second closer that finds the slot already gone emits nothing.
    fn finalize_close(&self, key: &str, open: &Arc<OpenSide>, reason: CloseReason) {
        let removed = {
            let mut parents = self.lock();
            let still_closing = matches!(
                parents.map.get(key),
                Some(ParentSlot::Closing(slot)) if slot.side_id == open.side_id
            );
            if still_closing {
                parents.map.remove(key);
            }
            still_closing
        };
        if !removed {
            return;
        }
        self.sink.emit(
            &open.owner,
            SideManagerEvent::Closed {
                side_id: open.side_id.clone(),
                parent_id: open.parent_id.clone(),
                reason,
            },
        );
    }

    /// Put a slot back to `Open` after a close that could not prove a drain.
    fn restore_open(&self, key: &str, open: &Arc<OpenSide>) {
        let mut parents = self.lock();
        let still_closing = matches!(
            parents.map.get(key),
            Some(ParentSlot::Closing(slot)) if slot.side_id == open.side_id
        );
        if still_closing {
            parents
                .map
                .insert(key.to_string(), ParentSlot::Open(Arc::clone(open)));
        }
    }

    /// Cancel a `Creating` slot (its source resolution observes the token).
    fn cancel_creating(&self, key: &str) {
        let mut parents = self.lock();
        let is_creating = matches!(parents.map.get(key), Some(ParentSlot::Creating(_)));
        if is_creating && let Some(ParentSlot::Creating(c)) = parents.map.remove(key) {
            c.cancel.cancel();
            drop(c);
        }
    }

    /// Wait until a slot someone else is closing leaves the `Closing` state.
    ///
    /// Polls on a short sleep (not a bare `yield_now`, which would burn a core) and
    /// gives up after [`SIDE_CLOSE_WAIT`], matching the winner's own bound.
    async fn wait_closing(&self, key: &str) -> CloseOutcome {
        let deadline = tokio::time::Instant::now() + SIDE_CLOSE_WAIT;
        loop {
            let state = {
                let parents = self.lock();
                match parents.map.get(key) {
                    Some(ParentSlot::Closing(_)) => ClosingState::StillClosing,
                    Some(_) => ClosingState::LeftButOpen,
                    None => ClosingState::Gone,
                }
            };
            match state {
                ClosingState::StillClosing => {
                    if tokio::time::Instant::now() >= deadline {
                        return CloseOutcome::Failed("close did not complete".to_string());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                ClosingState::Gone => return CloseOutcome::Closed,
                ClosingState::LeftButOpen => {
                    return CloseOutcome::Failed("close did not complete".to_string());
                }
            }
        }
    }

    /// Close every side owned by `owner` (its connection went away).
    pub async fn close_for_owner(&self, owner: &str, reason: CloseReason) {
        let targets = {
            let parents = self.lock();
            parents
                .map
                .iter()
                .filter(|(_, slot)| slot_owner(slot) == Some(owner))
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>()
        };
        for key in targets {
            let _ = self.close_key(&key, owner, reason).await;
        }
    }

    /// Close every side (the feature was disabled).
    ///
    /// Re-entrant: the feature can be toggled off then on, so each call drains
    /// whatever is live *now* rather than latching after the first invocation.
    pub async fn close_all(&self, reason: CloseReason) {
        self.drain_all(reason).await;
    }

    /// Stop the sweep and close every side (host shutdown).
    ///
    /// Cancels the shutdown token, which both stops the sweep and fences further
    /// `open`/`start_turn` (see [`Self::open`]).
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        self.drain_all(CloseReason::HostShutdown).await;
    }

    /// Close every slot regardless of owner.
    async fn drain_all(&self, reason: CloseReason) {
        let targets = {
            let parents = self.lock();
            parents
                .map
                .iter()
                .filter_map(|(key, slot)| {
                    let target = match slot {
                        ParentSlot::Open(open) => DrainTarget::Open(Arc::clone(open)),
                        ParentSlot::Creating(_) => DrainTarget::Creating,
                        ParentSlot::Closing(_) => DrainTarget::Closing,
                        // `ParentChanging` is a fence held by an active parent-change
                        // guard, not a live side; nothing to drain here.
                        ParentSlot::ParentChanging { .. } => return None,
                    };
                    Some((key.clone(), target))
                })
                .collect::<Vec<_>>()
        };
        for (key, target) in targets {
            match target {
                DrainTarget::Open(open) => {
                    let _ = self.begin_close(&key, &open, reason).await;
                }
                DrainTarget::Creating => self.cancel_creating(&key),
                DrainTarget::Closing => {
                    let _ = self.wait_closing(&key).await;
                }
            }
        }
    }

    /// Fence a parent for a clear/delete: drain any live side, then block opens
    /// until the guard commits (permanent) or drops (rollback).
    pub async fn begin_parent_change(
        &self,
        parent_id: &str,
        reason: CloseReason,
    ) -> ParentChangeGuard {
        let existing = {
            let parents = self.lock();
            match parents.map.get(parent_id) {
                Some(ParentSlot::Open(open)) => Some(DrainTarget::Open(Arc::clone(open))),
                Some(ParentSlot::Creating(_)) => Some(DrainTarget::Creating),
                Some(ParentSlot::Closing(_)) => Some(DrainTarget::Closing),
                _ => None,
            }
        };
        match existing {
            Some(DrainTarget::Open(open)) => {
                let _ = self.begin_close(parent_id, &open, reason).await;
            }
            Some(DrainTarget::Creating) => self.cancel_creating(parent_id),
            Some(DrainTarget::Closing) => {
                let _ = self.wait_closing(parent_id).await;
            }
            None => {}
        }
        {
            let mut parents = self.lock();
            parents
                .map
                .insert(parent_id.to_string(), ParentSlot::ParentChanging { reason });
        }
        ParentChangeGuard {
            parents: Arc::clone(&self.parents),
            parent_id: parent_id.to_string(),
            armed: true,
        }
    }

    /// The idle sweep: close every open side idle past [`SIDE_IDLE_TIMEOUT`].
    async fn sweep_idle(&self) {
        let victims = {
            let parents = self.lock();
            parents
                .map
                .iter()
                .filter_map(|(key, slot)| match slot {
                    ParentSlot::Open(open) if side_is_idle(open) => {
                        Some((key.clone(), Arc::clone(open)))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for (key, open) in victims {
            let _ = self.begin_close(&key, &open, CloseReason::Expired).await;
        }
    }

    /// Find a slot by side id without holding the lock afterwards.
    fn locate(&self, side_id: &str) -> Located {
        let parents = self.lock();
        for slot in parents.map.values() {
            match slot {
                ParentSlot::Open(open) if open.side_id == side_id => {
                    return Located::Open(Arc::clone(open));
                }
                ParentSlot::Creating(c) if c.side_id == side_id => {
                    return Located::Creating {
                        owner: c.owner.clone(),
                    };
                }
                ParentSlot::Closing(c) if c.side_id == side_id => {
                    return Located::Closing {
                        owner: c.owner.clone(),
                    };
                }
                _ => {}
            }
        }
        Located::Missing
    }

    /// Test-only: force the next close to report `Failed`, exercising the
    /// "keep the slot, retry later" path without a stuck runner.
    #[cfg(test)]
    fn fail_next_close(&self) {
        self.fail_next_close.store(true, Ordering::SeqCst);
    }

    /// Test-only: force the next `start_turn` to fail before reaching the runner.
    #[cfg(test)]
    fn fail_next_start(&self) {
        self.fail_next_start.store(true, Ordering::SeqCst);
    }

    /// Test-only: install a gate the close path parks on after winning the slot,
    /// until the returned notifier is fired. Lets a test make two closes race past
    /// `locate` before either drains.
    #[cfg(test)]
    fn install_close_gate(&self, gate: Arc<tokio::sync::Notify>) {
        *self
            .close_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gate);
    }

    /// Test-only: move a live side straight into `Closing`, so an interrupt can be
    /// observed as `side_closing` deterministically.
    #[cfg(test)]
    fn mark_closing_for_test(&self, side_id: &str) {
        let mut parents = self.lock();
        let key = parents
            .map
            .iter()
            .find(|(_, slot)| slot_side_id(slot) == Some(side_id))
            .map(|(key, _)| key.clone());
        if let Some(key) = key
            && let Some(ParentSlot::Open(open)) = parents.map.remove(&key)
        {
            parents.map.insert(
                key,
                ParentSlot::Closing(Closing {
                    side_id: open.side_id.clone(),
                    owner: open.owner.clone(),
                }),
            );
        }
    }

    /// Test-only: how many transcript items a side has recorded so far.
    #[cfg(test)]
    fn transcript_len(&self, side_id: &str) -> Option<usize> {
        let open = match self.locate(side_id) {
            Located::Open(open) => open,
            _ => return None,
        };
        let transcript = open
            .transcript
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some(transcript.items().len())
    }
}

/// The outcome of the pre-quota `open` check.
enum Existing {
    Reuse(Arc<OpenSide>),
    Conflict(SideError),
    Absent,
}

/// The outcome of atomically inserting a `Creating` slot.
enum InsertCreating {
    Inserted,
    Reuse(Arc<OpenSide>),
    Conflict(SideError),
}

/// Where a `wait_closing` poll found the slot.
enum ClosingState {
    StillClosing,
    Gone,
    LeftButOpen,
}

/// Cancellation-safety guard for a `Creating` slot while `open()` awaits source
/// resolution.
///
/// If the `open()` future is dropped before `finish_creating` (e.g. caller abort
/// or `select!`), `Drop` removes the `Creating` entry and releases its quota
/// permit synchronously.
struct CreatingGuard {
    parents: Arc<Mutex<Parents>>,
    parent_id: String,
    side_id: String,
    armed: bool,
}

impl CreatingGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CreatingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut parents = self
            .parents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mine = matches!(
            parents.map.get(&self.parent_id),
            Some(ParentSlot::Creating(c)) if c.side_id == self.side_id
        );
        if mine && let Some(ParentSlot::Creating(c)) = parents.map.remove(&self.parent_id) {
            c.cancel.cancel();
            drop(c);
        }
    }
}

/// The guard returned by [`SideManager::begin_parent_change`].
///
/// While it is alive, the parent slot is `ParentChanging` and new opens are
/// refused. [`commit`](Self::commit) makes that permanent (the parent really was
/// cleared/deleted); dropping it without committing rolls the fence back so the
/// parent can open a side again.
pub struct ParentChangeGuard {
    parents: Arc<Mutex<Parents>>,
    parent_id: String,
    armed: bool,
}

impl ParentChangeGuard {
    /// Keep the fence: the parent change succeeded.
    pub fn commit(mut self) {
        self.armed = false;
        let mut parents = self
            .parents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            parents.map.get(&self.parent_id),
            Some(ParentSlot::ParentChanging { .. })
        ) {
            parents.map.remove(&self.parent_id);
        }
    }
}

impl Drop for ParentChangeGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Synchronous rollback under a plain lock: never a lock that can be lost
        // (`try_lock`), which the spec explicitly forbids here.
        let mut parents = self
            .parents
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(
            parents.map.get(&self.parent_id),
            Some(ParentSlot::ParentChanging { .. })
        ) {
            parents.map.remove(&self.parent_id);
        }
    }
}

/// The 60-second idle sweep, bound to the shutdown token.
async fn sweep(manager: Weak<SideManager>, shutdown: CancellationToken) {
    let mut ticker = tokio::time::interval(SIDE_SWEEP_INTERVAL);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = ticker.tick() => {}
        }
        let Some(manager) = manager.upgrade() else {
            return;
        };
        manager.sweep_idle().await;
    }
}

fn slot_side_id(slot: &ParentSlot) -> Option<&str> {
    match slot {
        ParentSlot::Open(open) => Some(&open.side_id),
        ParentSlot::Creating(c) => Some(&c.side_id),
        ParentSlot::Closing(c) => Some(&c.side_id),
        ParentSlot::ParentChanging { .. } => None,
    }
}

fn slot_owner(slot: &ParentSlot) -> Option<&str> {
    match slot {
        ParentSlot::Open(open) => Some(&open.owner),
        ParentSlot::Creating(c) => Some(&c.owner),
        ParentSlot::Closing(c) => Some(&c.owner),
        ParentSlot::ParentChanging { .. } => None,
    }
}

/// Emit one transcript item as an `ItemUpdated`, taking the next sequence number.
fn emit_item(sink: &Arc<dyn SideEventSink>, owner: &str, open: &OpenSide, item: &Arc<SideItem>) {
    let seq = open.seq.fetch_add(1, Ordering::SeqCst) + 1;
    sink.emit(
        owner,
        SideManagerEvent::ItemUpdated {
            side_id: open.side_id.clone(),
            seq,
            item: (**item).clone(),
        },
    );
}

/// `NotOwner` when the slot belongs to another client, else `reason`.
fn owner_checked(slot_owner: String, caller: &str, reason: SideErrorReason) -> SideError {
    if slot_owner == caller {
        SideError::new(reason, "旁支状态不允许该操作")
    } else {
        SideError::new(SideErrorReason::NotOwner, "不是该旁支的拥有者")
    }
}

fn side_is_idle(open: &OpenSide) -> bool {
    let idle = open
        .active_turn
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_none();
    if !idle {
        return false;
    }
    open.last_activity
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .elapsed()
        >= SIDE_IDLE_TIMEOUT
}

#[cfg(test)]
mod tests;
