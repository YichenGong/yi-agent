# Fix `/side` `ParentNotStarted` During Live Turn After `refresh()` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ensure `LiveParentSource::refresh` keeps sharing the live `Agent`'s `Arc<Mutex<Session>>` instead of replacing it with a detached snapshot clone, so `/side` sees in-flight messages during a running turn (especially kanban sessions running their first long turn).

**Architecture:** `source_from_live_agent` will clone the committed messages under a brief session lock, drop the lock, run `measure_messages` outside the lock, and return an `EffectiveSideSource` bound to `bindings.session`. `LiveParentSource::refresh` will delegate directly to `source_from_live_agent`, eliminating the buggy `source_from_history` helper that detached the session handle.

**Tech Stack:** Rust (`yi-agent-app-server`, `yi-agent-runtime`, `yi-agent-core`), `cargo nextest`, `just ci`.

## Global Constraints

- Work strictly inside the assigned git worktree; never modify or commit directly on `main`.
- Commit messages must follow conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.
- Before committing code changes, run `cargo fmt --all` and `just ci` (from `yi-agent-rs/`) until green.
- Preserve lock hygiene: never hold the parent's `Session` mutex while `measure_messages` serializes history.
- Do not change `SideSourcePublisher::snapshot()`, `forkable_messages()`, cold parent resolution, or frontend `/side` logic.

---

### Task 1: Reproduce the bug with failing unit tests in `live_parents.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs:349-447`

**Interfaces:**
- Consumes: `LiveParentSource::install`, `LiveParentSource::refresh`, `SideSourcePublisher::snapshot`, `parent_agent` helper in `live_parents::tests`.
- Produces: Two regression unit tests that fail before the fix and pass after Task 2.

- [ ] **Step 1: Add the two failing regression tests in `live_parents.rs`**

Append the following two tests inside `mod tests` (right before the closing `}` of `mod tests`) in `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs`:

```rust
    /// Regression for kanban/live first-turn `/side`: `turn_driver` calls
    /// `refresh(&agent)` right before the first turn starts (e.g. skills
    /// catalog or MCP refresh) while the session is still empty. Messages
    /// committed by the running agent during that turn must be visible to
    /// `snapshot()` without waiting for the turn to finish and call `refresh`
    /// again.
    #[tokio::test]
    async fn refresh_before_first_turn_keeps_tracking_live_session_progress() {
        let parents = Arc::new(LiveSideParents::new());
        let agent = parent_agent(false);
        let installed = LiveParentSource::install(
            Arc::clone(&parents),
            "kanban-1",
            &agent,
            std::path::Path::new("/tmp"),
        )
        .expect("an empty live parent still publishes");

        // Pre-turn skills/MCP refresh happens while history is still empty.
        installed.refresh(&agent);

        // The first turn starts and commits user + assistant messages into the
        // live agent's session while the turn is still running.
        {
            let handle = agent.session_handle();
            let mut guard = handle.lock().unwrap();
            guard.push(yi_agent_core::Message::user("执行看板卡片任务"));
            guard.push(yi_agent_core::Message::assistant(vec![
                yi_agent_core::ContentBlock::Text("已完成第一步分析".into()),
            ]));
        }

        let snapshot = installed
            .publisher()
            .snapshot()
            .await
            .expect("snapshot must see messages committed after a pre-turn refresh");
        let messages = snapshot.session.lock().unwrap().messages().to_vec();
        let serialized = serde_json::to_string(&messages).unwrap();
        assert!(
            serialized.contains("执行看板卡片任务") && serialized.contains("已完成第一步分析"),
            "snapshot must include live in-turn messages: {serialized}"
        );
    }

    /// Even after a mid-session `refresh`, later messages committed to the same
    /// agent's session must remain visible to subsequent snapshots without
    /// requiring another `refresh`.
    #[tokio::test]
    async fn refresh_keeps_live_session_attached_for_subsequent_commits() {
        let parents = Arc::new(LiveSideParents::new());
        let agent = parent_agent(true);
        let installed = LiveParentSource::install(
            Arc::clone(&parents),
            "p-live",
            &agent,
            std::path::Path::new("/tmp"),
        )
        .expect("history publishes");

        installed.refresh(&agent);

        agent
            .session_handle()
            .lock()
            .unwrap()
            .push(yi_agent_core::Message::assistant(vec![
                yi_agent_core::ContentBlock::Text("刷新后本轮新增内容".into()),
            ]));

        let snapshot = installed
            .publisher()
            .snapshot()
            .await
            .expect("snapshot must succeed");
        let messages = snapshot.session.lock().unwrap().messages().to_vec();
        let serialized = serde_json::to_string(&messages).unwrap();
        assert!(
            serialized.contains("刷新后本轮新增内容"),
            "snapshot must see commits pushed after refresh: {serialized}"
        );
    }
```

- [ ] **Step 2: Run the new tests and verify they fail for the expected reason**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(refresh_before_first_turn_keeps_tracking_live_session_progress) | test(refresh_keeps_live_session_attached_for_subsequent_commits)'
```
Expected:
- `refresh_before_first_turn_keeps_tracking_live_session_progress` FAILS with `ParentNotStarted` (`当前对话还没有内容，请先发送一条消息后再使用旁支`).
- `refresh_keeps_live_session_attached_for_subsequent_commits` FAILS because `serialized` does not contain `"刷新后本轮新增内容"`.

---

### Task 2: Fix `source_from_live_agent` lock hygiene and delegate `LiveParentSource::refresh` to it

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs:306-354`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs:161-240`

**Interfaces:**
- Consumes: `yi_agent_core::Agent::snapshot_bindings`, `yi_agent_core::measure_messages`, `yi_agent_core::ManagedRunLimits::side_defaults`.
- Produces: `source_from_live_agent(agent: &Agent, primary: impl Into<PathBuf>) -> SideResult<EffectiveSideSource>` (measuring outside the session lock, returning `session: bindings.session`) and `LiveParentSource::refresh(&self, agent: &yi_agent_core::Agent)` delegating to it.

- [ ] **Step 1: Measure outside the session lock in `source_from_live_agent`**

In `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs`, replace lines 310–329 inside `source_from_live_agent`:

```rust
    let bindings = agent.snapshot_bindings();
    // Clone under the lock and measure outside: `measure_messages` serialises
    // every message, and holding the parent's session lock for that would stall
    // its next turn. The returned source still shares `bindings.session` so
    // commits during an in-flight turn remain visible to `/side`.
    let history = {
        let guard = bindings
            .session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.messages().to_vec()
    };
    yi_agent_core::measure_messages(&history, &yi_agent_core::ManagedRunLimits::side_defaults())
        .map_err(|error| {
            SideError::new(
                SideErrorReason::SnapshotTooLarge,
                format!("父会话历史超出旁支预算：{error}"),
            )
        })?;
```

- [ ] **Step 2: Delegate `LiveParentSource::refresh` to `source_from_live_agent` and remove `source_from_history`**

In `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs`, replace `LiveParentSource::refresh` and delete the now-unused `source_from_history` function:

```rust
    /// Republish the parent's current provider/config/session bindings.
    ///
    /// A failed rebuild (its history exceeds the side budget) marks the
    /// published source unavailable with the same reason a reader would have
    /// got, so later opens fail with a real cause instead of silently serving
    /// the previous state.
    ///
    /// The published source keeps sharing the live `agent`'s `Session` `Arc`
    /// (budget measurement runs outside the lock on a temporary clone inside
    /// `source_from_live_agent`), so messages committed during an in-flight
    /// turn remain immediately visible to `/side`.
    pub fn refresh(&self, agent: &yi_agent_core::Agent) {
        let next = match source_from_live_agent(agent, self.primary.clone()) {
            Ok(source) => source,
            Err(error) => {
                self.publisher.mark_unavailable(error.reason);
                return;
            }
        };
        let Ok(update) = self.publisher.begin_update() else {
            // Another update is in flight; the writer that holds the mark will
            // publish a source derived from the same agent. Forcing a commit here
            // would let a reader observe two sources racing.
            return;
        };
        update.commit(next);
    }
```

- [ ] **Step 3: Run all `live_parents` and `side_conversation` tests**

Run from `yi-agent-rs/`:
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(live_parents) | test(side_conversation)'
```
Expected: All tests PASS, including the two new regression tests and `an_empty_parent_publishes_but_snapshots_as_not_started`.

- [ ] **Step 4: Format and run full crate tests + CI**

Run from `yi-agent-rs/`:
```bash
cargo fmt --all
just test-crate yi-agent-app-server
just ci
```
Expected: Formatting clean, `yi-agent-app-server` tests green, and `just ci` green.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/live_parents.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs
git commit -m "fix(app-server): keep live session attached after side source refresh"
```
