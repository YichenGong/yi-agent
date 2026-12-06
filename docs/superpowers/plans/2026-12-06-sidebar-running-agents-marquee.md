# Sidebar Running Agents Marquee Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Upgrade the sidebar footer running-session indicator into a 3-second vertical marquee that alternates between running main sessions (`N 个会话运行中`) and total running agents including subagents (`M 个智能体运行中`), fed by server-side `BusySampler` sampling and global list-layer notifications.

**Architecture:** The Rust app-server extends `power_busy::BusySampler` to count strictly `running` non-root subagent tasks during its existing 500ms daemon poll (zero extra IPC), exposes the snapshot in `thread/listAll` (`running_subagents`, excluded from ETag hashing), and broadcasts `agent/runningCount/updated` (`Delivery::List`) whenever the count changes. The desktop frontend extends `runningSessions.ts` with pure label/item builders, wires the count through `useSessionState`, `useNotificationRouter`, and `App.tsx` into `ThreadSidebar`'s `ActiveSessionCount`, which reuses `lib/island/marquee.ts` for 3000ms upward page-flip transitions with hover-pause and reduced-motion support.

**Tech Stack:** Rust (`yi-agent-app-server`, `tokio::sync::watch`, `ts-rs`, `serde_json`), TypeScript / React (`desktop`, Vitest + Testing Library), `just` (`bindings-check`, `desktop-check`, `ci`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-06-sidebar-running-agents-marquee-design.md`.
- Strictly `running` semantics for both main sessions (`status === "running"`) and subagents (`!task.is_root && task.state == "running"`). Do NOT count `awaiting_approval`, `waiting_for_*`, `queued`, `paused`, or terminal states.
- Exact copy:
  - Main sessions: `${N} 个会话运行中`
  - Total agents: `${M} 个智能体运行中`
  - Static summary (`aria-label` / `title`):
    - Main only: `${N} 个会话运行中`
    - Subagents only: `${K} 个智能体运行中`
    - Both: `${N} 个会话运行中，共 ${N + K} 个智能体运行中`
    - Append `（可能过期）` to `title` when `stale === true`.
- Marquee timing: `3000ms` interval, `260ms ease` upward `translateY(-1lh)` flip, hover pause, `prefersReducedMotion()` instant swap.
- State matrix:
  - `0 / 0` → render nothing (`null`).
  - `N > 0 / 0` → static `[N 个会话运行中]`, no interval timer.
  - `0 / K > 0` → static `[K 个智能体运行中]`, no interval timer.
  - `N > 0 / K > 0` → 2-item marquee `[N 个会话运行中, (N + K) 个智能体运行中]`.
- `thread/listAll` ETag (`compute_list_etag`) MUST NOT include `running_subagents`, so subagent churn does not invalidate list caches.
- Old server compatibility: missing `running_subagents` defaults to `0`; indicator degrades cleanly to existing static behavior.
- Before committing Rust changes: run `cargo fmt --all` in `yi-agent-rs/`. Before finishing: verify `just bindings-check`, `just desktop-check`, and `just ci` pass.

---

### Task 1: Extend `power_busy` Sampling to Count Running Subagents and Emit Change Events

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs` (inline `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `yi_agent_store::ipc::IpcTaskSummary`, `crate::server::ProjectRuntimes`, `crate::broadcast::Broadcaster`, `crate::protocol::Notification` (wired in Task 2; Task 1 exposes `watch::Receiver<usize>`).
- Produces:
  - `pub(crate) struct DaemonSample { pub(crate) busy: bool, pub(crate) running_subagents: usize }`
  - `pub(crate) fn count_running_subagents(tasks: &[yi_agent_store::ipc::IpcTaskSummary]) -> usize`
  - `pub(crate) fn daemon_sample(runtimes: &ProjectRuntimes) -> DaemonSample`
  - `pub(crate) fn daemon_busy(runtimes: &ProjectRuntimes) -> bool` (thin wrapper around `daemon_sample`)
  - `BusySampler::running_subagents(&self) -> usize`
  - `BusySampler::subscribe_running_subagents(&self) -> tokio::sync::watch::Receiver<usize>`

- [ ] **Step 1: Write failing unit tests in `power_busy.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs` under `mod tests` for `count_running_subagents` (covering root exclusion, strict `"running"` only, excluding `waiting_for_*`, `queued`, `paused`, and terminal states):

```rust
    fn summary_fixture(is_root: bool, state: &str) -> yi_agent_store::ipc::IpcTaskSummary {
        yi_agent_store::ipc::IpcTaskSummary {
            task_id: format!("task-{is_root}-{state}"),
            parent_task_id: (!is_root).then(|| "root".into()),
            is_root,
            state: state.into(),
            objective: None,
            last_step: None,
            thread_id: Some("t1".into()),
            usage: Default::default(),
            subagent_role: None,
            model: None,
        }
    }

    #[test]
    fn count_running_subagents_counts_only_non_root_running_tasks() {
        let tasks = vec![
            summary_fixture(true, "running"),
            summary_fixture(false, "running"),
            summary_fixture(false, "running"),
            summary_fixture(false, "waiting_for_permission"),
            summary_fixture(false, "waiting_for_children"),
            summary_fixture(false, "waiting_for_resource"),
            summary_fixture(false, "queued"),
            summary_fixture(false, "paused"),
            summary_fixture(false, "completed"),
            summary_fixture(false, "failed"),
        ];
        assert_eq!(count_running_subagents(&tasks), 2);
    }

    #[test]
    fn count_running_subagents_returns_zero_for_empty_or_root_only() {
        assert_eq!(count_running_subagents(&[]), 0);
        assert_eq!(
            count_running_subagents(&[summary_fixture(true, "running")]),
            0
        );
    }
```

Note: Check the exact fields of `yi_agent_store::ipc::IpcTaskSummary` before compiling and adjust fixture fields if needed.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib power_busy::tests::count_running_subagents`
Expected: FAIL with `cannot find function 'count_running_subagents' in this scope`.

- [ ] **Step 3: Implement `DaemonSample`, `count_running_subagents`, `daemon_sample`, and `BusySampler` updates**

In `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`:

1. Add `DaemonSample` and `count_running_subagents`:

```rust
/// 一次 daemon 采样的汇总结果：防休眠用的 `busy` 与侧栏展示用的 `running_subagents`
/// 共享同一轮 `ListTaskSummaries` IPC，不增加额外往返。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DaemonSample {
    pub(crate) busy: bool,
    pub(crate) running_subagents: usize,
}

/// 统计严格处于 `running` 态的非 root 子任务数。
///
/// 与主会话的 `countRunningSessions` 同一口径：只数正在干活的，不数
/// `waiting_for_*`、`queued`、`paused` 或终态。
pub(crate) fn count_running_subagents(
    tasks: &[yi_agent_store::ipc::IpcTaskSummary],
) -> usize {
    tasks
        .iter()
        .filter(|task| !task.is_root && task.state == "running")
        .count()
}
```

2. Replace `daemon_busy` body with `daemon_sample` (iterating ALL bindings without short-circuiting so `running_subagents` sums across all mounted projects) and keep `daemon_busy` as a thin wrapper:

```rust
pub(crate) fn daemon_sample(runtimes: &ProjectRuntimes) -> DaemonSample {
    let bindings: Vec<Arc<RuntimeBinding>> = runtimes
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .values()
        .filter_map(|entry| entry.as_ref().ok().cloned())
        .collect();

    let mut sample = DaemonSample::default();
    for binding in &bindings {
        let Ok(handle) = binding.current_handle_no_touch() else {
            continue;
        };
        let response = yi_agent_store::ipc::send_request_with_version_timeout(
            &handle.socket_path,
            yi_agent_store::ipc::PROTOCOL_VERSION,
            yi_agent_store::ipc::IpcRequest::ListTaskSummaries {
                session_id: None,
                active_only: true,
                thread_id: None,
            },
            DAEMON_PROBE_TIMEOUT,
        );
        if let Ok(yi_agent_store::ipc::IpcResponse::TaskSummaries { tasks }) = response {
            if tasks.iter().any(|task| state_counts_as_busy(&task.state)) {
                sample.busy = true;
            }
            sample.running_subagents = sample
                .running_subagents
                .saturating_add(count_running_subagents(&tasks));
        }
    }
    sample
}

pub(crate) fn daemon_busy(runtimes: &ProjectRuntimes) -> bool {
    daemon_sample(runtimes).busy
}
```

3. Update `BusySampler` to store `DaemonSample` and publish `running_subagents` changes through a `tokio::sync::watch::Sender<usize>`:

```rust
pub(crate) struct BusySampler {
    latest: Arc<StdMutex<DaemonSample>>,
    running_tx: tokio::sync::watch::Sender<usize>,
    stop: Arc<AtomicBool>,
}

impl BusySampler {
    pub(crate) fn spawn(runtimes: ProjectRuntimes) -> Self {
        let latest = Arc::new(StdMutex::new(DaemonSample::default()));
        let (running_tx, _rx) = tokio::sync::watch::channel(0usize);
        let stop = Arc::new(AtomicBool::new(false));
        let writer = Arc::clone(&latest);
        let tx = running_tx.clone();
        let stop_flag = Arc::clone(&stop);
        tokio::task::spawn_blocking(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                let sample = daemon_sample(&runtimes);
                *writer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = sample;
                tx.send_if_modified(|current| {
                    if *current == sample.running_subagents {
                        false
                    } else {
                        *current = sample.running_subagents;
                        true
                    }
                });
                std::thread::sleep(DAEMON_PROBE_TIMEOUT);
            }
        });
        Self {
            latest,
            running_tx,
            stop,
        }
    }

    pub(crate) fn latest(&self) -> bool {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .busy
    }

    pub(crate) fn running_subagents(&self) -> usize {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .running_subagents
    }

    pub(crate) fn subscribe_running_subagents(&self) -> tokio::sync::watch::Receiver<usize> {
        self.running_tx.subscribe()
    }
}
```

- [ ] **Step 4: Run tests and format**

Run: `cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server --lib power_busy`
Expected: PASS (all existing + new `power_busy` tests green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs
git commit -m "feat(app-server): sample running subagent count in BusySampler"
```

---

### Task 2: Add `agent/runningCount/updated` Notification, Broadcast Pump, `thread/listAll` Snapshot, and TS Bindings

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Regenerate: `desktop/src/lib/generated/Notification.ts`, `desktop/src/lib/generated/NotificationEnvelope.ts` (via `export_bindings`)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`, `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`

**Interfaces:**
- Consumes: `BusySampler::running_subagents(&self) -> usize`, `BusySampler::subscribe_running_subagents(&self) -> tokio::sync::watch::Receiver<usize>`.
- Produces:
  - Wire notification: `{ "method": "agent/runningCount/updated", "params": { "count": number } }` (`Delivery::List`, `thread_key() == None`).
  - `thread/listAll` response (non-`unchanged`): includes `"running_subagents": number` at top level, excluded from `compute_list_etag`.
  - Updated TS bindings in `desktop/src/lib/generated/`.

- [ ] **Step 1: Write failing protocol and `list_all` ETag tests**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` (inside `#[cfg(test)] mod tests`), add:

```rust
    #[test]
    fn agent_running_count_updated_serializes_and_routes_to_list_delivery() {
        let notif = Notification::AgentRunningCountUpdated { count: 3 };
        let v = serde_json::to_value(&notif).expect("serialize");
        assert_eq!(v["method"], "agent/runningCount/updated");
        assert_eq!(v["params"]["count"], 3);
        assert_eq!(notif.thread_key(), None);
        assert_eq!(notif.delivery(), Delivery::List);
    }
```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs` (inside `#[cfg(test)] mod tests` — add `#[cfg(test)] mod tests` if not already present), add:

```rust
    #[test]
    fn attach_running_subagents_does_not_change_etag() {
        let base = json!({ "groups": [], "pinned": [] });
        let first = apply_list_etag_with_subagents(base.clone(), None, 0);
        let second = apply_list_etag_with_subagents(base.clone(), None, 5);
        assert_eq!(first["etag"], second["etag"]);
        assert_eq!(first["running_subagents"], 0);
        assert_eq!(second["running_subagents"], 5);

        let etag = first["etag"].as_str().unwrap();
        let unchanged = apply_list_etag_with_subagents(base, Some(etag), 9);
        assert_eq!(unchanged["unchanged"], true);
    }
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib agent_running_count_updated_serializes_and_routes_to_list_delivery`
Expected: FAIL with `no variant named 'AgentRunningCountUpdated' found for enum 'Notification'`.

- [ ] **Step 3: Implement protocol variant, pump task, `AppState` wiring, and `list_all` field**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`:
   - Add variant to `Notification`:
     ```rust
     /// 全局运行中的 subagent 总数发生变化（跨所有已挂载项目 daemon 汇总）。
     ///
     /// 走 `Delivery::List` 恒推：侧栏底部走马灯需要全局实时总数，与客户端当前
     /// 打开或订阅了哪条会话无关。
     #[serde(rename = "agent/runningCount/updated", rename_all = "camelCase")]
     AgentRunningCountUpdated {
         #[ts(type = "number")]
         count: usize,
     },
     ```
   - In `Notification::thread_key()`: match `Notification::AgentRunningCountUpdated { .. }` in the `=> None` arm.
   - In `Notification::delivery()`: match `Notification::AgentRunningCountUpdated { .. }` in the `=> Delivery::List` arm.

2. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`:
   - Add `pub(crate) running_subagents: usize,` to `AppState<'a>` (a cheap `Copy` snapshot from `busy_sampler.running_subagents()`).

3. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs`:
   - Read `let running_subagents = state.running_subagents;` before spawning the blocking task.
   - Add `apply_list_etag_with_subagents(mut payload: serde_json::Value, if_none_match: Option<&str>, running_subagents: usize) -> serde_json::Value`:
     - Computes `etag = compute_list_etag(&payload)` BEFORE inserting `running_subagents`.
     - If `if_none_match` matches `etag`, returns `json!({ "unchanged": true, "etag": etag })`.
     - Otherwise inserts `"etag"` and `"running_subagents": running_subagents` into `payload` and returns it.
   - Keep `apply_list_etag` if referenced elsewhere, or delegate to the same helper.

4. In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`:
   - Right after `let busy_sampler = crate::power_busy::BusySampler::spawn(Arc::clone(&runtimes));`, spawn a pump task watching `busy_sampler.subscribe_running_subagents()`:
     ```rust
     let mut running_subagents_rx = busy_sampler.subscribe_running_subagents();
     let running_hub = Arc::clone(&hub);
     tokio::spawn(async move {
         while running_subagents_rx.changed().await.is_ok() {
             let count = *running_subagents_rx.borrow_and_update();
             let notification = crate::protocol::Notification::AgentRunningCountUpdated { count };
             if crate::server::write_notification(&running_hub, &notification)
                 .await
                 .is_err()
             {
                 break;
             }
         }
     });
     ```
   - In `AppState { ... }` construction (~line 626), pass `running_subagents: busy_sampler.running_subagents(),`.

- [ ] **Step 4: Regenerate TS bindings and run Rust tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server --lib protocol::tests::agent_running_count_updated && cargo test -p yi-agent-app-server --lib rpc::thread::content::list_all && just bindings-check
```
Expected: PASS, and `git diff desktop/src/lib/generated/` shows `"agent/runningCount/updated"` with `{ count: number }`.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/list_all.rs \
  yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs \
  desktop/src/lib/generated/
git commit -m "feat(app-server): broadcast agent/runningCount/updated and include snapshot in thread/listAll"
```

---

### Task 3: Extend Pure Indicator Logic in `desktop/src/lib/runningSessions.ts`

**Files:**
- Modify: `desktop/src/lib/runningSessions.ts`
- Test: `desktop/src/lib/runningSessions.test.ts`

**Interfaces:**
- Consumes: `ThreadStatus` from `./protocol`.
- Produces:
  - `countRunningSessions(statuses: ReadonlyMap<string, ThreadStatus>): number` (unchanged)
  - `runningSessionsLabel(n: number): string` (`${n} 个会话运行中`)
  - `runningAgentsLabel(n: number): string` (`${n} 个智能体运行中`)
  - `runningIndicatorItems(sessionCount: number, subagentCount: number): string[]`
  - `runningIndicatorSummary(sessionCount: number, subagentCount: number): string`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/runningSessions.test.ts`**

Add tests covering all four combinations (`0/0`, `N/0`, `0/K`, `N/K`) and negative/defensive inputs:

```ts
import {
  countRunningSessions,
  runningAgentsLabel,
  runningIndicatorItems,
  runningIndicatorSummary,
  runningSessionsLabel,
} from "./runningSessions";

describe("runningAgentsLabel", () => {
  it("renders the exact copy", () => {
    expect(runningAgentsLabel(5)).toBe("5 个智能体运行中");
    expect(runningAgentsLabel(1)).toBe("1 个智能体运行中");
  });
});

describe("runningIndicatorItems", () => {
  it("returns empty array when neither sessions nor subagents are running", () => {
    expect(runningIndicatorItems(0, 0)).toEqual([]);
  });

  it("returns only the session label when no subagents are running", () => {
    expect(runningIndicatorItems(2, 0)).toEqual(["2 个会话运行中"]);
  });

  it("returns only the agents label when only subagents are running", () => {
    expect(runningIndicatorItems(0, 3)).toEqual(["3 个智能体运行中"]);
  });

  it("returns both session and total-agent labels when both are running", () => {
    expect(runningIndicatorItems(2, 3)).toEqual(["2 个会话运行中", "5 个智能体运行中"]);
  });
});

describe("runningIndicatorSummary", () => {
  it("returns empty string when nothing is running", () => {
    expect(runningIndicatorSummary(0, 0)).toBe("");
  });

  it("matches the single label when only one kind is running", () => {
    expect(runningIndicatorSummary(2, 0)).toBe("2 个会话运行中");
    expect(runningIndicatorSummary(0, 3)).toBe("3 个智能体运行中");
  });

  it("combines both figures when both are running", () => {
    expect(runningIndicatorSummary(2, 3)).toBe("2 个会话运行中，共 5 个智能体运行中");
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/runningSessions.test.ts`
Expected: FAIL because `runningAgentsLabel`, `runningIndicatorItems`, and `runningIndicatorSummary` are not exported.

- [ ] **Step 3: Implement the functions in `desktop/src/lib/runningSessions.ts`**

```ts
export function runningAgentsLabel(n: number): string {
  return `${n} 个智能体运行中`;
}

/**
 * 侧栏底部运行中指示器要展示的文案列表：
 * - 两者都为 0 → `[]`（隐藏）
 * - 仅主会话 → `[N 个会话运行中]`（静止）
 * - 仅 subagent → `[K 个智能体运行中]`（静止）
 * - 两者皆有 → `[N 个会话运行中, (N + K) 个智能体运行中]`（3 秒走马灯）
 */
export function runningIndicatorItems(sessionCount: number, subagentCount: number): string[] {
  const sessions = Math.max(0, Math.floor(sessionCount));
  const subagents = Math.max(0, Math.floor(subagentCount));
  if (sessions === 0 && subagents === 0) return [];
  if (subagents === 0) return [runningSessionsLabel(sessions)];
  if (sessions === 0) return [runningAgentsLabel(subagents)];
  return [runningSessionsLabel(sessions), runningAgentsLabel(sessions + subagents)];
}

/**
 * `aria-label` 与 `title` 用的静态摘要：不随 3 秒走马灯切换，避免读屏反复播报。
 */
export function runningIndicatorSummary(sessionCount: number, subagentCount: number): string {
  const sessions = Math.max(0, Math.floor(sessionCount));
  const subagents = Math.max(0, Math.floor(subagentCount));
  if (sessions === 0 && subagents === 0) return "";
  if (subagents === 0) return runningSessionsLabel(sessions);
  if (sessions === 0) return runningAgentsLabel(subagents);
  return `${runningSessionsLabel(sessions)}，共 ${runningAgentsLabel(sessions + subagents)}`;
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/runningSessions.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/runningSessions.ts desktop/src/lib/runningSessions.test.ts
git commit -m "feat(desktop): add runningIndicatorItems and summary helpers"
```

---

### Task 4: Wire `runningSubagents` Through Protocol Types, `useSessionState`, `useNotificationRouter`, and `App.tsx`

**Files:**
- Modify: `desktop/src/lib/protocol.ts`
- Modify: `desktop/src/hooks/useSessionState.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/hooks/useNotificationRouter.test.ts`

**Interfaces:**
- Consumes: `Notification` (`agent/runningCount/updated`) from `desktop/src/lib/generated/Notification.ts`, `ListAllResponse` from `desktop/src/lib/protocol.ts`.
- Produces:
  - `ListAllResponse` non-unchanged variant gains `running_subagents?: number`.
  - `useSessionState` returns `runningSubagents: number` and `setRunningSubagents: Dispatch<SetStateAction<number>>`.
  - `useNotificationRouter` updates `sess.setRunningSubagents(n.params.count)` on `agent/runningCount/updated`.
  - `App.tsx` passes `runningSubagents={sess.runningSubagents}` to `<ThreadSidebar />` (and resets to `0` on environment slot switch if not already covered by `pairingVersion`).

- [ ] **Step 1: Write failing test in `desktop/src/hooks/useNotificationRouter.test.ts`**

Add a test in `desktop/src/hooks/useNotificationRouter.test.ts` verifying that `agent/runningCount/updated` calls `sess.setRunningSubagents`:

```ts
  it("updates runningSubagents on agent/runningCount/updated", () => {
    const { handlers, sess } = harness();

    handlers.notification!({
      method: "agent/runningCount/updated",
      params: { count: 4 },
    });

    expect(sess.setRunningSubagents).toHaveBeenCalledWith(4);
  });
```

(Also add `setRunningSubagents: vi.fn()` to the `sess` mock object inside `harness()`.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useNotificationRouter.test.ts`
Expected: FAIL (`sess.setRunningSubagents` not called).

- [ ] **Step 3: Implement wiring across `protocol.ts`, `useSessionState.ts`, `useNotificationRouter.ts`, and `App.tsx`**

1. In `desktop/src/lib/protocol.ts`:
   Add `running_subagents?: number;` to the non-unchanged arm of `ListAllResponse`:
   ```ts
   export type ListAllResponse =
     | { unchanged: true; etag?: string }
     | {
         unchanged?: false;
         groups: WorkspaceGroup[];
         pinned?: ThreadSummary[];
         etag?: string;
         /** 全局运行中的 subagent 总数；旧服务端缺省视为 0。 */
         running_subagents?: number;
       };
   ```

2. In `desktop/src/hooks/useSessionState.ts`:
   - Add `const [runningSubagents, setRunningSubagents] = useState(0);`
   - In the `pairingVersion` reset `useEffect`, add `setRunningSubagents(0);`.
   - In `refreshThreads()`, after receiving a full `ListAllResponse` (i.e. `r.unchanged !== true`), add:
     ```ts
     if (typeof r.running_subagents === "number") {
       setRunningSubagents(r.running_subagents);
     }
     ```
   - Export `runningSubagents` and `setRunningSubagents` in the hook's return object.

3. In `desktop/src/hooks/useNotificationRouter.ts`:
   - Inside the notification handler (near `agent/children/updated`), handle `agent/runningCount/updated`:
     ```ts
     if (n.method === "agent/runningCount/updated") {
       sess.setRunningSubagents(n.params.count);
       return;
     }
     ```
   - On connection `exited` status (where `setListSynced(false)` is called), also reset `sess.setRunningSubagents(0)` so a dead process does not leave a stale subagent count.

4. In `desktop/src/App.tsx`:
   - Pass `runningSubagents={sess.runningSubagents}` to `<ThreadSidebar ... />` (Task 5 will add the optional prop to `ThreadSidebar`; to keep Task 4 compiling standalone, either add the optional prop stub `runningSubagents?: number` on `ThreadSidebar` here or accept it in Task 4 and render it in Task 5 — add `runningSubagents?: number` to `ThreadSidebar` props in this task so `tsc` stays green between commits).
   - Where environment slot switches clear session state, also call `sess.setRunningSubagents(0)`.

- [ ] **Step 4: Run tests and typecheck**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/hooks/useNotificationRouter.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/protocol.ts \
  desktop/src/hooks/useSessionState.ts \
  desktop/src/hooks/useNotificationRouter.ts \
  desktop/src/App.tsx \
  desktop/src/components/ThreadSidebar.tsx \
  desktop/src/hooks/useNotificationRouter.test.ts
git commit -m "feat(desktop): wire runningSubagents from listAll and agent/runningCount/updated"
```

---

### Task 5: Upgrade `ActiveSessionCount` in `ThreadSidebar.tsx` to a 3-Second Upward-Flip Marquee

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes:
  - `runningIndicatorItems`, `runningIndicatorSummary` from `../lib/runningSessions`
  - `marqueeRows`, `nextMarqueeIndex`, `safeMarqueeIndex`, `type MarqueePhase` from `../lib/island/marquee`
  - `prefersReducedMotion` from `../lib/prefersReducedMotion`
- Produces:
  - `ThreadSidebar` prop `runningSubagents?: number` (default `0`).
  - `ActiveSessionCount` renders 0 / 1 (static) / 2 (3000ms marquee) rows with hover pause, reduced-motion fallback, and static `aria-label` / `title`.

- [ ] **Step 1: Write failing tests in `desktop/src/components/ThreadSidebar.test.tsx`**

Add tests next to the existing running-session tests (around line 898):

```tsx
  it("stays static when only main sessions are running (no subagents)", () => {
    vi.useFakeTimers();
    try {
      const statuses = new Map<string, ThreadStatus>([
        ["1", "running"],
        ["2", "running"],
      ]);
      renderSidebar({ statuses, runningSubagents: 0 });

      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
      expect(screen.queryByText(/智能体运行中/)).toBeNull();
      act(() => {
        vi.advanceTimersByTime(9000);
      });
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
      expect(screen.queryByText(/智能体运行中/)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows only the agents label when only subagents are running", () => {
    renderSidebar({
      statuses: new Map([["1", "idle"]]),
      runningSubagents: 3,
    });

    const status = screen.getByRole("status");
    expect(status.getAttribute("aria-label")).toBe("3 个智能体运行中");
    expect(screen.getByText("3 个智能体运行中")).toBeTruthy();
  });

  it("alternates between session count and total agent count every 3 seconds", () => {
    vi.useFakeTimers();
    try {
      const statuses = new Map<string, ThreadStatus>([
        ["1", "running"],
        ["2", "running"],
      ]);
      const { container } = renderSidebar({ statuses, runningSubagents: 3 });

      const status = screen.getByRole("status");
      expect(status.getAttribute("aria-label")).toBe("2 个会话运行中，共 5 个智能体运行中");
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();

      // 3000ms triggers moving phase (both current and next row rendered)
      act(() => {
        vi.advanceTimersByTime(3000);
      });
      const track = container.querySelector("[data-sidebar-marquee-track]")!;
      expect(track.textContent).toContain("2 个会话运行中");
      expect(track.textContent).toContain("5 个智能体运行中");

      // Completing transition lands on second item
      fireEvent.transitionEnd(track);
      expect(screen.getByText("5 个智能体运行中")).toBeTruthy();

      // Hover pauses rotation
      fireEvent.mouseEnter(status);
      act(() => {
        vi.advanceTimersByTime(6000);
      });
      expect(screen.getByText("5 个智能体运行中")).toBeTruthy();

      // Mouse leave resumes rotation back to first item
      fireEvent.mouseLeave(status);
      act(() => {
        vi.advanceTimersByTime(3000 + 360);
      });
      expect(screen.getByText("2 个会话运行中")).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "alternates between session count"`
Expected: FAIL.

- [ ] **Step 3: Implement marquee in `ActiveSessionCount` (`desktop/src/components/ThreadSidebar.tsx`)**

Add constants and update `ActiveSessionCount`:

```tsx
const SIDEBAR_MARQUEE_INTERVAL_MS = 3000;
const SIDEBAR_MARQUEE_DURATION_MS = 260;

function ActiveSessionCount({
  count,
  subagentCount = 0,
  stale = false,
}: {
  count: number;
  subagentCount?: number;
  stale?: boolean;
}) {
  const items = runningIndicatorItems(count, subagentCount);
  const summary = runningIndicatorSummary(count, subagentCount);
  const visible = items.length > 0;
  const rotating = items.length > 1;

  const ref = useRef<HTMLSpanElement>(null);
  useSpinPhase(ref, visible);

  const [index, setIndex] = useState(0);
  const [phase, setPhase] = useState<MarqueePhase>("idle");
  const [paused, setPaused] = useState(false);

  // 条数退化为 <= 1 时归零并回到静止态；维持 2 条仅数字变化时不打断当前展示项。
  useEffect(() => {
    if (!rotating) {
      setIndex(0);
      setPhase("idle");
    }
  }, [rotating]);

  // 兜底：transitionend 可能在隐藏/无动画环境中不触发。
  useEffect(() => {
    if (phase !== "moving") return;
    const timer = setTimeout(() => {
      setIndex((current) => nextMarqueeIndex(current, items.length));
      setPhase("idle");
    }, SIDEBAR_MARQUEE_DURATION_MS + 100);
    return () => clearTimeout(timer);
  }, [phase, items.length]);

  useEffect(() => {
    if (!rotating || paused || phase === "moving") return;
    const timer = setInterval(() => {
      if (prefersReducedMotion()) {
        setIndex((current) => nextMarqueeIndex(current, items.length));
        return;
      }
      setPhase("moving");
    }, SIDEBAR_MARQUEE_INTERVAL_MS);
    return () => clearInterval(timer);
  }, [rotating, paused, phase, items.length]);

  if (!visible) return null;

  const shownIndex = safeMarqueeIndex(index, items.length);
  const rows = marqueeRows(items, shownIndex, phase === "moving");
  const reduced = prefersReducedMotion();
  const cssFallback = !supportsWaapi();

  const advance = () => {
    setIndex((current) => nextMarqueeIndex(current, items.length));
    setPhase("idle");
  };

  return (
    <span
      role="status"
      aria-live="polite"
      aria-label={summary}
      title={stale ? `${summary}（可能过期）` : summary}
      onMouseEnter={rotating ? () => setPaused(true) : undefined}
      onMouseLeave={rotating ? () => setPaused(false) : undefined}
      className={`ml-2 flex min-w-0 flex-1 items-center gap-1.5 text-xs text-fg-subtle ${
        stale ? "opacity-40" : ""
      }`}
    >
      <span
        ref={ref}
        aria-hidden="true"
        className={`shrink-0 rounded-full ${cssFallback ? "animate-spin" : ""} size-3 border-2 border-line-strong border-t-fg`}
      />
      {rotating ? (
        <span
          aria-hidden="true"
          className="relative min-w-0 flex-1 overflow-hidden"
          style={{ height: "1lh" }}
        >
          <span
            data-sidebar-marquee-track=""
            className="block"
            style={{
              transform: phase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
              transition:
                reduced || phase !== "moving"
                  ? "none"
                  : `transform ${SIDEBAR_MARQUEE_DURATION_MS}ms ease`,
            }}
            onTransitionEnd={phase === "moving" ? advance : undefined}
          >
            {rows.map((text, i) => (
              <span key={`${shownIndex}-${i}`} className="block truncate" style={{ height: "1lh" }}>
                {text}
              </span>
            ))}
          </span>
        </span>
      ) : (
        <span className="truncate">{items[0]}</span>
      )}
    </span>
  );
}
```

Pass `subagentCount={runningSubagents}` at `<ActiveSessionCount count={runningCount} subagentCount={runningSubagents} stale={statusStale} />`.

- [ ] **Step 4: Run frontend tests**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/lib/runningSessions.test.ts`
Expected: PASS (all existing and new sidebar tests green).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): animate sidebar running indicator marquee with total agent count"
```

---

### Task 6: Final Verification

**Files:**
- None (verification only)

- [ ] **Step 1: Run desktop full check**

Run: `cd yi-agent-rs && just desktop-check`
Expected: PASS (typecheck + vitest + build).

- [ ] **Step 2: Run full CI gate**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: All 24 CI checks pass.
