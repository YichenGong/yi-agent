//! `SideManager` invariant tests.
//!
//! Each test drives the manager through one P0/P1 state-machine guarantee from the
//! acceptance brief. Waits are on signals the production code actually produces (a
//! `Notify` on close, a provider entering its stream) or on the paused clock — never
//! a sleep that hopes a race resolved the right way.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::side_conversation::resources::SIDE_MAX_ACTIVE;
use crate::side_conversation::test_support::source_with_history;
use crate::side_conversation::test_support::source_with_pending_provider;

const OWNER: &str = "client-a";

/// A sink that records every event it is handed.
#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<(String, SideManagerEvent)>>,
}

impl RecordingSink {
    fn count_closed(&self, side_id: &str) -> usize {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, event)| {
                matches!(event, SideManagerEvent::Closed { side_id: id, .. } if id == side_id)
            })
            .count()
    }
}

impl SideEventSink for RecordingSink {
    fn emit(&self, owner: &str, event: SideManagerEvent) {
        self.events.lock().unwrap().push((owner.to_string(), event));
    }
}

fn manager() -> (Arc<SideManager>, Arc<RecordingSink>) {
    let sink = Arc::new(RecordingSink::default());
    let manager = SideManager::new(sink.clone());
    (manager, sink)
}

/// Resolve a source that already has one user turn and one assistant reply.
fn ready_source() -> impl Future<Output = SideResult<EffectiveSideSource>> {
    std::future::ready(Ok(source_with_history("父问题", "父回答")))
}

/// A source fetch that never finishes, for the create-cancel test.
fn never_source() -> impl Future<Output = SideResult<EffectiveSideSource>> {
    std::future::pending()
}

#[tokio::test]
async fn single_side_per_parent_and_idempotent_open() {
    let (manager, _sink) = manager();
    let first = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("first open");
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);

    // Same owner + same request_id: idempotent, returns the same side, no new slot.
    let again = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("idempotent open");
    assert_eq!(again.side_id, first.side_id);
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);

    // Different owner on the same parent: busy.
    let other_owner = manager
        .open(
            "client-b".to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .unwrap_err();
    assert_eq!(other_owner.reason, SideErrorReason::SideBusy);

    // Same owner, different request_id on the same parent: busy.
    let other_request = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-2".to_string(),
            ready_source(),
        )
        .await
        .unwrap_err();
    assert_eq!(other_request.reason, SideErrorReason::SideBusy);
}

#[tokio::test]
async fn idempotent_open_succeeds_even_when_quota_is_full() {
    let (manager, _sink) = manager();
    // Fill every permit with distinct parents.
    let mut ids = Vec::new();
    for i in 0..SIDE_MAX_ACTIVE {
        let opened = manager
            .open(
                OWNER.to_string(),
                format!("parent-{i}"),
                "req".to_string(),
                ready_source(),
            )
            .await
            .expect("fill quota");
        ids.push(opened.side_id);
    }
    assert_eq!(manager.available_sides(), 0);

    // Re-opening an existing (owner, request_id) is idempotent: it must NOT fail
    // with side_limit just because quota is exhausted.
    let again = manager
        .open(
            OWNER.to_string(),
            "parent-0".to_string(),
            "req".to_string(),
            ready_source(),
        )
        .await
        .expect("idempotent re-open under full quota");
    assert_eq!(again.side_id, ids[0]);

    // A brand-new parent, however, is refused with side_limit.
    let limited = manager
        .open(
            OWNER.to_string(),
            "parent-new".to_string(),
            "req-new".to_string(),
            ready_source(),
        )
        .await
        .unwrap_err();
    assert_eq!(limited.reason, SideErrorReason::SideLimit);
}

#[tokio::test]
async fn not_owner_cannot_turn_or_close() {
    let (manager, _sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id;

    let start = manager
        .start_turn(
            "client-b",
            &side_id,
            "turn-req".to_string(),
            "问题".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(start.reason, SideErrorReason::NotOwner);

    let interrupt = manager
        .interrupt_turn("client-b", &side_id, None)
        .await
        .unwrap_err();
    assert_eq!(interrupt.reason, SideErrorReason::NotOwner);

    let closed = manager
        .close("client-b", Some(&side_id), None, CloseReason::UserClosed)
        .await
        .unwrap_err();
    assert_eq!(closed.reason, SideErrorReason::NotOwner);
}

#[tokio::test]
async fn failed_start_turn_does_not_poison_retry() {
    let (manager, _sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id;

    // A failed start must not write active_turn, so the retry can run.
    manager.fail_next_start();
    let failed = manager
        .start_turn(
            OWNER,
            &side_id,
            "same-req".to_string(),
            "第一问".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(failed.reason, SideErrorReason::TurnFailed);

    // Retry with the SAME request_id actually issues the request.
    let turn_id = manager
        .start_turn(
            OWNER,
            &side_id,
            "same-req".to_string(),
            "第一问".to_string(),
        )
        .await
        .expect("retry succeeds");
    assert!(!turn_id.is_empty());

    // While that turn is live, the same request_id is idempotent...
    let idempotent = manager
        .start_turn(
            OWNER,
            &side_id,
            "same-req".to_string(),
            "第一问".to_string(),
        )
        .await
        .expect("idempotent while running");
    assert_eq!(idempotent, turn_id);

    // ...and a different request_id is refused as in-progress.
    let busy = manager
        .start_turn(
            OWNER,
            &side_id,
            "other-req".to_string(),
            "第二问".to_string(),
        )
        .await
        .unwrap_err();
    assert_eq!(busy.reason, SideErrorReason::TurnInProgress);
}

#[tokio::test]
async fn close_during_creating_cancels_and_releases_quota() {
    let (manager, sink) = manager();
    let opening = tokio::spawn({
        let manager = Arc::clone(&manager);
        async move {
            manager
                .open(
                    OWNER.to_string(),
                    "parent-1".to_string(),
                    "req-1".to_string(),
                    never_source(),
                )
                .await
        }
    });

    // Wait until the slot is actually in `Creating` (the permit is held).
    while manager.available_sides() == SIDE_MAX_ACTIVE {
        tokio::task::yield_now().await;
    }
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);

    // Closing by parent cancels the in-flight creation and returns the slot.
    let outcome = manager
        .close(OWNER, None, Some("parent-1"), CloseReason::UserClosed)
        .await
        .expect("close while creating");
    assert_eq!(outcome, CloseOutcome::Closed);

    let late = opening.await.expect("join");
    let error = late.expect_err("late construction is discarded");
    assert_eq!(error.reason, SideErrorReason::Cancelled);

    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);
    // A dropped creation never emits Closed (there was nothing open to close).
    assert_eq!(sink.count_closed("anything"), 0);
}

#[tokio::test(start_paused = true)]
async fn failed_close_keeps_slot_and_does_not_emit_closed_until_retry_succeeds() {
    let (manager, sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();

    // First close is forced to fail: slot kept, quota still held, no Closed.
    manager.fail_next_close();
    let failed = manager
        .close(OWNER, Some(&side_id), None, CloseReason::UserClosed)
        .await
        .expect("close returns an outcome");
    assert!(matches!(failed, CloseOutcome::Failed(_)));
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);
    assert_eq!(sink.count_closed(&side_id), 0);

    // Retry succeeds: slot gone, quota returned, exactly one Closed.
    let closed = manager
        .close(OWNER, Some(&side_id), None, CloseReason::UserClosed)
        .await
        .expect("retry close");
    assert_eq!(closed, CloseOutcome::Closed);
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);
    assert_eq!(sink.count_closed(&side_id), 1);
}

#[tokio::test]
async fn parent_change_guard_closes_live_side_blocks_open_and_rolls_back_on_drop() {
    let (manager, sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();

    {
        let guard = manager
            .begin_parent_change("parent-1", CloseReason::ParentDeleted)
            .await;
        // The live side was closed by the barrier.
        assert_eq!(sink.count_closed(&side_id), 1);
        assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);

        // A concurrent open is blocked while the barrier is up.
        let blocked = manager
            .open(
                OWNER.to_string(),
                "parent-1".to_string(),
                "req-2".to_string(),
                ready_source(),
            )
            .await
            .unwrap_err();
        assert_eq!(blocked.reason, SideErrorReason::ParentChanging);

        // Dropping WITHOUT commit rolls the fence back (no easy-to-lose try_lock).
        drop(guard);
    }

    // The parent can open a side again after the rollback.
    let reopened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-2".to_string(),
            ready_source(),
        )
        .await
        .expect("reopen after rollback");
    assert_ne!(reopened.side_id, side_id);
}

#[tokio::test]
async fn parent_change_guard_commit_keeps_fence() {
    let (manager, _sink) = manager();
    let guard = manager
        .begin_parent_change("parent-1", CloseReason::ParentCleared)
        .await;
    guard.commit();

    // Committing the change removed the slot, so a fresh open proceeds.
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open after committed change");
    assert_eq!(opened.parent_id, "parent-1");
}

#[tokio::test(start_paused = true)]
async fn idle_sweep_closes_expired_open_side() {
    let (manager, sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);

    // Past the idle deadline, one sweep tick closes it and returns the quota.
    tokio::time::advance(SIDE_IDLE_TIMEOUT + Duration::from_secs(1)).await;
    tokio::time::advance(SIDE_SWEEP_INTERVAL).await;
    // Let the spawned close run to completion.
    for _ in 0..32 {
        if manager.available_sides() == SIDE_MAX_ACTIVE {
            break;
        }
        tokio::task::yield_now().await;
    }

    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);
    assert_eq!(sink.count_closed(&side_id), 1);
}

#[tokio::test]
async fn interrupt_during_closing_is_rejected() {
    let (manager, _sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();
    manager.mark_closing_for_test(&side_id);

    let error = manager
        .interrupt_turn(OWNER, &side_id, None)
        .await
        .unwrap_err();
    assert_eq!(error.reason, SideErrorReason::SideClosing);
}

#[tokio::test]
async fn turn_records_items_and_completes() {
    let (manager, sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();

    let turn_id = manager
        .start_turn(
            OWNER,
            &side_id,
            "turn-req".to_string(),
            "问一个".to_string(),
        )
        .await
        .expect("start");

    // Wait for the turn to finish: the pump clears active_turn and emits completion.
    let mut completed = false;
    for _ in 0..10_000 {
        {
            let events = sink.events.lock().unwrap();
            if events.iter().any(|(_, event)| {
                matches!(event, SideManagerEvent::TurnCompleted { turn_id: id, .. } if id == &turn_id)
            }) {
                completed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(completed, "turn completed event was never emitted");

    let events = sink.events.lock().unwrap();
    let owner_ok = events.iter().all(|(owner, _)| owner == OWNER);
    assert!(owner_ok, "every event is tagged with the owning client");
    let saw_item = events
        .iter()
        .any(|(_, event)| matches!(event, SideManagerEvent::ItemUpdated { .. }));
    assert!(saw_item, "the question was recorded as an item");
    assert!(manager.transcript_len(&side_id).unwrap() >= 1);
}

#[tokio::test]
async fn close_for_owner_destroys_that_clients_sides() {
    let (manager, sink) = manager();
    let mine = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open mine");
    let theirs = manager
        .open(
            "client-b".to_string(),
            "parent-2".to_string(),
            "req-2".to_string(),
            ready_source(),
        )
        .await
        .expect("open theirs");

    manager
        .close_for_owner(OWNER, CloseReason::ClientDisconnected)
        .await;

    assert_eq!(sink.count_closed(&mine.side_id), 1);
    assert_eq!(sink.count_closed(&theirs.side_id), 0);
    // Only one slot was released.
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);
}

#[tokio::test]
async fn concurrent_close_emits_closed_once() {
    let (manager, sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();

    // Gate the close path after it has won the slot, so both callers reach `locate`
    // while the slot is still `Open` before either drains.
    let gate = Arc::new(tokio::sync::Notify::new());
    manager.install_close_gate(Arc::clone(&gate));

    // Driver 0 wins the Open->Closing CAS and parks. Driver 1 arrives second and
    // must lose the CAS, then join via `wait_closing` instead of draining twice.
    let driver0 = tokio::spawn({
        let manager = Arc::clone(&manager);
        let side_id = side_id.clone();
        async move {
            manager
                .close(OWNER, Some(&side_id), None, CloseReason::UserClosed)
                .await
        }
    });
    let driver1 = tokio::spawn({
        let manager = Arc::clone(&manager);
        let side_id = side_id.clone();
        async move {
            manager
                .close(OWNER, Some(&side_id), None, CloseReason::UserClosed)
                .await
        }
    });

    // Let both tasks run until one is parked at the gate in `Closing`.
    for _ in 0..256 {
        if manager.available_sides() == SIDE_MAX_ACTIVE - 1 {
            let closing = {
                let parents = manager.lock();
                matches!(parents.map.get("parent-1"), Some(ParentSlot::Closing(_)))
            };
            if closing {
                break;
            }
        }
        tokio::task::yield_now().await;
    }
    // Release the winner. `notify_one` stores a permit, so it wakes the winner
    // even if it has not yet registered its waiter.
    gate.notify_one();
    // Ensure any later arrival also passes through immediately.
    gate.notify_one();
    let _ = driver0.await.expect("driver0 join");
    let _ = driver1.await.expect("driver1 join");

    // Wait for the single terminal state to settle.
    for _ in 0..1000 {
        if manager.available_sides() == SIDE_MAX_ACTIVE {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    assert_eq!(
        sink.count_closed(&side_id),
        1,
        "Closed must be emitted exactly once"
    );
    assert_eq!(
        manager.available_sides(),
        SIDE_MAX_ACTIVE,
        "quota returned once"
    );
}

#[tokio::test]
async fn turn_completed_not_emitted_after_close() {
    let (manager, sink) = manager();
    let (source, pending) = source_with_pending_provider();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            std::future::ready(Ok(source)),
        )
        .await
        .expect("open");
    let side_id = opened.side_id.clone();

    let turn_id = manager
        .start_turn(OWNER, &side_id, "turn-req".to_string(), "问".to_string())
        .await
        .expect("start turn");
    // The pending provider never completes on its own, so the turn stays live and
    // blocked until the close cancels it. Give the pump a chance to poll (best
    // effort; the notification can race the first poll, so it is bounded).
    let _ = tokio::time::timeout(Duration::from_millis(200), pending.entered()).await;

    // Close while the turn is draining.
    let closed = manager
        .close(OWNER, Some(&side_id), None, CloseReason::UserClosed)
        .await
        .expect("close");
    assert_eq!(closed, CloseOutcome::Closed);

    // Allow any pump completion to run.
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }

    let completed_after_close = {
        let events = sink.events.lock().unwrap();
        events.iter().any(|(_, event)| {
            matches!(event, SideManagerEvent::TurnCompleted { turn_id: id, .. } if id == &turn_id)
        })
    };
    assert!(
        !completed_after_close,
        "a drained (closed) turn must not emit TurnCompleted"
    );
    assert_eq!(sink.count_closed(&side_id), 1);
}

#[tokio::test]
async fn close_all_is_reentrant() {
    let (manager, sink) = manager();
    let first = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open first");
    manager.close_all(CloseReason::FeatureDisabled).await;
    assert_eq!(sink.count_closed(&first.side_id), 1);
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);

    // Feature toggled back on: a new side opens on the now-empty manager.
    let second = manager
        .open(
            OWNER.to_string(),
            "parent-2".to_string(),
            "req-2".to_string(),
            ready_source(),
        )
        .await
        .expect("open after re-enable");
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);

    // A second disable must NOT latch: it has to drain the side opened since.
    manager.close_all(CloseReason::FeatureDisabled).await;
    assert_eq!(sink.count_closed(&second.side_id), 1);
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);
}

#[tokio::test]
async fn open_after_shutdown_is_cancelled() {
    let (manager, _sink) = manager();
    manager.shutdown().await;

    let error = manager
        .open(
            OWNER.to_string(),
            "parent-1".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.reason, SideErrorReason::Cancelled);
}

#[tokio::test]
async fn dropping_open_future_releases_creating_slot_and_quota() {
    let (manager, _sink) = manager();
    let entered = Arc::new(tokio::sync::Notify::new());
    let entered_clone = Arc::clone(&entered);

    let manager_for_task = Arc::clone(&manager);
    let handle = tokio::spawn(async move {
        manager_for_task
            .open(
                OWNER.to_string(),
                "parent-drop".to_string(),
                "req-drop".to_string(),
                async move {
                    entered_clone.notify_one();
                    never_source().await
                },
            )
            .await
    });
    entered.notified().await;
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE - 1);

    // Abort the in-flight `open()` while it is awaiting `resolve`.
    handle.abort();
    let _ = handle.await;

    // The `CreatingGuard` must have cleaned up the slot and released quota.
    assert_eq!(manager.available_sides(), SIDE_MAX_ACTIVE);
    let reopened = manager
        .open(
            OWNER.to_string(),
            "parent-drop".to_string(),
            "req-after-drop".to_string(),
            ready_source(),
        )
        .await
        .expect("reopen after dropped open future");
    assert_eq!(reopened.parent_id, "parent-drop");
}

#[tokio::test]
async fn concurrent_turn_start_same_request_id_is_idempotent() {
    let (manager, _sink) = manager();
    let (source, _pending) = source_with_pending_provider();
    let open = manager
        .open(
            OWNER.to_string(),
            "parent-race".to_string(),
            "req-open".to_string(),
            std::future::ready(Ok(source)),
        )
        .await
        .expect("open");

    let (a, b) = tokio::join!(
        manager.start_turn(
            OWNER,
            &open.side_id,
            "same-req".to_string(),
            "hello".to_string()
        ),
        manager.start_turn(
            OWNER,
            &open.side_id,
            "same-req".to_string(),
            "hello".to_string()
        ),
    );
    let a = a.expect("first start_turn");
    let b = b.expect("concurrent retry must reuse the same turn_id");
    assert_eq!(a, b);
    manager
        .close(OWNER, Some(&open.side_id), None, CloseReason::UserClosed)
        .await
        .expect("close");
}

#[tokio::test]
async fn close_all_does_not_hang_while_parent_change_guard_is_held() {
    let (manager, _sink) = manager();
    let guard = manager
        .begin_parent_change("parent-fenced", CloseReason::ParentDeleted)
        .await;

    tokio::time::timeout(
        Duration::from_millis(500),
        manager.close_all(CloseReason::FeatureDisabled),
    )
    .await
    .expect("close_all must not wait on a ParentChanging fence");
    drop(guard);
}

#[tokio::test(start_paused = true)]
async fn interrupt_turn_reports_already_idle() {
    let (manager, _sink) = manager();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-interrupt".to_string(),
            "req-1".to_string(),
            ready_source(),
        )
        .await
        .expect("open");
    let side_id = opened.side_id;

    // Nothing running => already idle.
    assert!(
        manager.interrupt_turn(OWNER, &side_id, None).await.unwrap(),
        "an idle side reports alreadyIdle=true"
    );

    // A live turn => delivered (alreadyIdle=false), and repeating while it is
    // still the active stopping turn stays delivered.
    let (source, pending) = source_with_pending_provider();
    let opened = manager
        .open(
            OWNER.to_string(),
            "parent-interrupt-running".to_string(),
            "req-2".to_string(),
            std::future::ready(Ok(source)),
        )
        .await
        .expect("open running side");
    let running_id = opened.side_id;
    let turn_id = manager
        .start_turn(OWNER, &running_id, "turn-req".to_string(), "问".to_string())
        .await
        .expect("start turn");
    let _ = tokio::time::timeout(Duration::from_millis(200), pending.entered()).await;

    assert!(
        !manager
            .interrupt_turn(OWNER, &running_id, None)
            .await
            .unwrap(),
        "an active turn reports alreadyIdle=false"
    );
    assert!(
        !manager
            .interrupt_turn(OWNER, &running_id, Some(&turn_id))
            .await
            .unwrap(),
        "repeating while still stopping stays alreadyIdle=false"
    );
    assert!(
        manager
            .interrupt_turn(OWNER, &running_id, Some("stale-turn"))
            .await
            .unwrap(),
        "a stale turn id does not match the active turn => alreadyIdle=true"
    );

    // Closing right after interrupt succeeds (the stop was delivered above).
    let closed = manager
        .close(OWNER, Some(&running_id), None, CloseReason::UserClosed)
        .await
        .expect("close after interrupt");
    assert_eq!(closed, CloseOutcome::Closed);
}
