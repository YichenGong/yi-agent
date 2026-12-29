# Kanban AutoMerge Setting Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a global `auto_merge` toggle in the kanban settings page (labeled 「自动合并」 in zh-CN and `AutoMerge` in en) so that when enabled, the kanban daemon automatically enqueues `AwaitingMerge` cards into `MergeQueued` while respecting manual `merge_cancel` opt-outs.

**Architecture:** Store `auto_merge: bool` (default `false`) in the existing global `ConcurrencyCalendar` (`~/.yi-agent/.../superpowers-kanban.toml`) so it flows through `kanban/settingsRead` and `kanban/settingsWrite` atomically with zero extra daemon disk reads. Track per-card manual cancel opt-out via `Card.auto_merge_opt_out: bool` (default `false`, omitted when false in `board.json`), set on `merge_cancel` and cleared on `merge_request` or `set_state(..., Running)`. Run `enqueue_auto_merges()` inside `BoardService::driver_step_with_loaded` right before `promote_merge_queue`.

**Tech Stack:** Rust (`yi-agent-kanban-core`, `yi-agent-kanban-runner`, `yi-agent-app-server`), TypeScript/React (`desktop`), Vitest, `just` / `cargo nextest`.

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-30-kanban-auto-merge-design.md`
- Default value of `auto_merge` is `false` (off). When off, manual merge flow is unchanged.
- Chinese UI copy must use 「自动合并」; English UI copy must use `AutoMerge`.
- Old `superpowers-kanban.toml` and `board.json` files without the new fields must deserialize cleanly with default `false`.
- Old clients omitting `auto_merge` in `kanban/settingsWrite` must preserve the existing `auto_merge` value on disk; non-boolean `auto_merge` must be rejected with `invalid_params` and zero disk writes.
- When `auto_merge` is enabled, existing `AwaitingMerge` cards (not opted out) are enqueued automatically on daemon tick; `merge_cancel` opts a card out until manually requested via `merge_request` or moved back to `Running` via `set_state`.
- Never commit directly to `main`; run `cargo fmt --all` and `just ci-fast` (under `yi-agent-rs/`) before committing, and `cd desktop && npx vitest run` for frontend tests.

---

### Task 1: Core config (`ConcurrencyCalendar.auto_merge`) and card opt-out flag (`Card.auto_merge_opt_out`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/board.rs` (update `Card { ... }` struct literals)
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/dispatch.rs` (update `ConcurrencyCalendar { ... }` struct literal if present)
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/quota.rs` (update `ConcurrencyCalendar { ... }` struct literal if present)
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs` (update `ConcurrencyCalendar { ... }` struct literals if present)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs` (update `ConcurrencyCalendar { ... }` struct literal in tests)

**Interfaces:**
- Produces:
  - `yi_agent_kanban_core::calendar::ConcurrencyCalendar { ..., pub auto_merge: bool }`
  - `ConcurrencyCalendar::settings_json(&self) -> serde_json::Value` (includes `"auto_merge": self.auto_merge`)
  - `ConcurrencyCalendar::from_settings_json(value: &serde_json::Value) -> Result<Self, SettingsError>`
  - `ConcurrencyCalendar::from_global_patch_json(&self, value: &serde_json::Value) -> Result<Self, SettingsError>`
  - `yi_agent_kanban_core::card::Card { ..., pub auto_merge_opt_out: bool }`

- [ ] **Step 1: Write failing unit tests in `calendar.rs` and `card.rs`**

In `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs` (inside `#[cfg(test)] mod tests`), add tests covering:
- `auto_merge` defaults to `false` on `Default::default()` and when omitted in TOML.
- `to_toml()` / `from_toml()` round-trips `auto_merge = true`.
- `load_merged_in()` takes `auto_merge` from global config (ignoring project layer).
- `settings_json()` emits `"auto_merge"`.
- `from_global_patch_json()` updates `auto_merge` when boolean, preserves `self.auto_merge` when omitted or `null`, and returns `Err(SettingsError)` when given a non-boolean (e.g. `"yes"` or `1`).

```rust
#[test]
fn auto_merge_defaults_false_and_roundtrips_toml_and_global_merge() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();

    let default_cal = ConcurrencyCalendar::default();
    assert!(!default_cal.auto_merge);

    let parsed_legacy = ConcurrencyCalendar::from_toml("default_max_tasks = 4\n").unwrap();
    assert!(!parsed_legacy.auto_merge);

    let enabled = ConcurrencyCalendar {
        auto_merge: true,
        ..ConcurrencyCalendar::default()
    };
    let toml_text = enabled.to_toml();
    assert!(toml_text.contains("auto_merge = true"));
    let roundtripped = ConcurrencyCalendar::from_toml(&toml_text).unwrap();
    assert!(roundtripped.auto_merge);
    assert_eq!(roundtripped.settings_json()["auto_merge"], true);

    enabled.save_global_in(&home).unwrap();
    std::fs::write(
        state.join("superpowers-kanban.toml"),
        "interval_secs = 15\nauto_merge = false\n",
    )
    .unwrap();
    let merged = ConcurrencyCalendar::load_merged_in(&state, &home);
    assert!(merged.auto_merge, "auto_merge must come from global layer");
    assert_eq!(merged.interval_secs, 15);
}

#[test]
fn from_global_patch_json_updates_preserves_and_validates_auto_merge() {
    let base = ConcurrencyCalendar {
        auto_merge: true,
        ..ConcurrencyCalendar::default()
    };

    // Omitted auto_merge preserves existing value
    let preserved = base
        .from_global_patch_json(&serde_json::json!({
            "default_max_tasks": 2,
            "windows": []
        }))
        .unwrap();
    assert!(preserved.auto_merge);

    // Explicit boolean updates value
    let disabled = base
        .from_global_patch_json(&serde_json::json!({
            "default_max_tasks": 2,
            "windows": [],
            "auto_merge": false
        }))
        .unwrap();
    assert!(!disabled.auto_merge);

    // Non-boolean is rejected
    let err = base
        .from_global_patch_json(&serde_json::json!({
            "default_max_tasks": 2,
            "windows": [],
            "auto_merge": "yes"
        }))
        .unwrap_err();
    assert!(err.to_string().contains("auto_merge must be a boolean"));
}
```

In `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs` (inside `#[cfg(test)] mod tests`), add a test:

```rust
#[test]
fn auto_merge_opt_out_defaults_false_and_skips_serializing_when_false() {
    const BASE: &str = r#"{"id":"a","spec_path":"a.spec.md","plan_path":"a.plan.md","state":"awaiting_merge","enqueued_at":"2026-10-01T00:00:00+08:00","order":0}"#;
    let mut card: Card = serde_json::from_str(BASE).unwrap();
    assert!(!card.auto_merge_opt_out);
    let serialized = serde_json::to_string(&card).unwrap();
    assert!(!serialized.contains("auto_merge_opt_out"));

    card.auto_merge_opt_out = true;
    let serialized_true = serde_json::to_string(&card).unwrap();
    assert!(serialized_true.contains(r#""auto_merge_opt_out":true"#));
    let roundtripped: Card = serde_json::from_str(&serialized_true).unwrap();
    assert!(roundtripped.auto_merge_opt_out);
}
```

- [ ] **Step 2: Run tests to verify compilation fails on missing fields**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-core`
Expected: FAIL with compile errors (`no field auto_merge`, `no field auto_merge_opt_out`).

- [ ] **Step 3: Implement `auto_merge` in `calendar.rs` and `auto_merge_opt_out` in `card.rs`**

1. In `yi-agent-rs/crates/yi-agent-kanban-core/src/calendar.rs`:
   - Add `pub auto_merge: bool` to `ConcurrencyCalendar` (default `false` in `Default::default()`).
   - Add `#[serde(default)] auto_merge: bool` to `CalendarFile`.
   - Set `auto_merge: file.auto_merge` in `from_toml()`.
   - In `load_merged_in()`, set `auto_merge: global.auto_merge`.
   - In `load_merged()` (`None` branch), set `auto_merge: false`.
   - In `to_toml()`, append `auto_merge = {}\n` alongside `default_max_tasks` / `interval_secs` / `archive_grace_hours` / `instance_wait_secs`.
   - In `settings_json()`, include `"auto_merge": self.auto_merge`.
   - Add a helper:
     ```rust
     fn parse_optional_auto_merge(
         value: &serde_json::Value,
         default: bool,
     ) -> Result<bool, SettingsError> {
         match value.get("auto_merge") {
             None | Some(serde_json::Value::Null) => Ok(default),
             Some(raw) => raw
                 .as_bool()
                 .ok_or_else(|| SettingsError("auto_merge must be a boolean".into())),
         }
     }
     ```
   - Use `parse_optional_auto_merge(value, false)?` in `from_settings_json()` and `parse_optional_auto_merge(value, self.auto_merge)?` in `from_global_patch_json()`.

2. In `yi-agent-rs/crates/yi-agent-kanban-core/src/card.rs`:
   - Add helper `fn is_false(value: &bool) -> bool { !*value }`.
   - Add field to `Card`:
     ```rust
     /// 用户在自动合并开启期间手动取消合并后置 `true`，daemon 不再自动将其拉回合并队列。
     /// 手动再次请求合并或重新进入 `Running` 开发后清零。旧版 board.json 缺失时默认 `false`。
     #[serde(default, skip_serializing_if = "is_false")]
     pub auto_merge_opt_out: bool,
     ```
   - Update every `Card { ... }` literal in `board.rs` and `card.rs` to include `auto_merge_opt_out: false`.

3. Update any existing `ConcurrencyCalendar { ... }` struct literals in `yi-agent-kanban-runner` (`dispatch.rs`, `service/quota.rs`, `service/tests.rs`) and `yi-agent-app-server` (`rpc/kanban/mod.rs`) to include `auto_merge: false` (or `..Default::default()`).

- [ ] **Step 4: Run tests to verify `yi-agent-kanban-core` passes and workspace compiles**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-core && just check-fast`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-core yi-agent-rs/crates/yi-agent-kanban-runner yi-agent-rs/crates/yi-agent-app-server
git commit -m "feat(kanban-core): add auto_merge setting and card opt-out flag"
```

---

### Task 2: Daemon auto-enqueue and manual cancel opt-out lifecycle (`yi-agent-kanban-runner`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`
- Test: `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`

**Interfaces:**
- Consumes:
  - `ConcurrencyCalendar.auto_merge` (from Task 1)
  - `Card.auto_merge_opt_out` (from Task 1)
- Produces:
  - `BoardService::enqueue_auto_merges(&self)` (internal helper in `service/merge_queue.rs`)
  - Updated `BoardService::driver_step_with_loaded` calling `enqueue_auto_merges()` when `enabled && calendar.auto_merge`
  - Updated `merge_cancel` (sets `auto_merge_opt_out = true`), `merge_request` (clears `auto_merge_opt_out = false`), `set_state` (clears `auto_merge_opt_out = false` when `state == CardState::Running`)

- [ ] **Step 1: Write failing unit tests in `service/tests.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/tests.rs`:
1. `auto_merge_disabled_leaves_awaiting_merge_cards_alone`: with `auto_merge = false`, an `AwaitingMerge` card stays `AwaitingMerge` after `driver_step`.
2. `auto_merge_enabled_enqueues_existing_awaiting_merge_cards_in_order`: with `auto_merge = true` saved in global config (`home`), two pre-existing `AwaitingMerge` cards (`card-1`, `card-2`) are transitioned to `MergeQueued` on `driver_step` (with `budget = 0` or `capabilities = default` so we can verify queue state directly, and another assertion with `budget > 0` verifying the first card is promoted to `Running` in the same tick).
3. `merge_cancel_opts_card_out_of_auto_merge_until_running_or_manual_request`:
   - Enable `auto_merge = true`.
   - `driver_step` enqueues `card-1` into `MergeQueued`.
   - Call `service.merge_cancel("card-1")`: card becomes `AwaitingMerge` with `auto_merge_opt_out == true`.
   - Call `driver_step` again: `card-1` stays `AwaitingMerge` (not re-enqueued).
   - Call `service.set_state("card-1", CardState::Running, None)` then `service.set_state("card-1", CardState::AwaitingMerge, None)`: `auto_merge_opt_out` is cleared, and the next `driver_step` enqueues `card-1` into `MergeQueued`.
   - Also verify manual `merge_request` clears `auto_merge_opt_out` on an opted-out card.
4. `auto_merge_does_not_enqueue_when_board_switch_is_disabled`: with `superpowers_kanban = false` in project `preferences.json` and `auto_merge = true`, `driver_step` returns `Ok(None)` and `card-1` remains `AwaitingMerge`.

```rust
#[test]
fn auto_merge_disabled_leaves_awaiting_merge_cards_alone() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();

    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());

    let board = persist::read_board(&service.state_dir);
    assert_eq!(
        board.get(&CardId::new("card-1")).unwrap().state,
        CardState::AwaitingMerge
    );
}

#[test]
fn auto_merge_enabled_enqueues_existing_awaiting_merge_cards() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    // Set default_max_tasks = 0 so promote_merge_queue does not consume MergeQueued yet,
    // allowing direct verification of enqueue_auto_merges ordering.
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();

    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();

    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());

    let board = persist::read_board(&service.state_dir);
    let card = board.get(&CardId::new("card-1")).unwrap();
    assert_eq!(card.state, CardState::MergeQueued);
    assert!(card.merge_queued_at.is_some());
}

#[test]
fn merge_cancel_opts_card_out_of_auto_merge_until_running_or_manual_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();

    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::MergeQueued
    );

    // Manual cancel opts the card out of auto-merge
    service.merge_cancel("card-1").unwrap();
    let after_cancel = persist::read_board(&service.state_dir)
        .get(&CardId::new("card-1"))
        .unwrap()
        .clone();
    assert_eq!(after_cancel.state, CardState::AwaitingMerge);
    assert!(after_cancel.auto_merge_opt_out);

    // Subsequent tick must NOT re-enqueue it
    service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::AwaitingMerge
    );

    // Moving back to Running clears opt-out; returning to AwaitingMerge re-enables auto-merge
    service
        .set_state("card-1", CardState::Running, None)
        .unwrap();
    assert!(
        !persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .auto_merge_opt_out
    );
    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::MergeQueued
    );

    // Manual merge_request also clears opt-out
    service.merge_cancel("card-1").unwrap();
    assert!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .auto_merge_opt_out
    );
    assert!(matches!(
        service.merge_request("card-1").unwrap(),
        MergeRequest::Queued { position: 0 }
    ));
    assert!(
        !persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .auto_merge_opt_out
    );
}

#[test]
fn auto_merge_does_not_enqueue_when_board_switch_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let root = project_with_worktree(dir.path());
    let service = service_with_card(&root);
    yi_agent_kanban_core::calendar::ConcurrencyCalendar {
        default_max_tasks: 0,
        auto_merge: true,
        ..Default::default()
    }
    .save_global_in(&root.join("home"))
    .unwrap();
    yi_agent_kanban_core::switch::write_layer(
        &root.join(".yi-agent/preferences.json"),
        yi_agent_kanban_core::switch::SwitchValue::Disabled,
    )
    .unwrap();

    service
        .set_state("card-1", CardState::AwaitingMerge, None)
        .unwrap();
    let action = service
        .driver_step(&[], &[], Some(0), &DriverCapabilities::default())
        .unwrap();
    assert!(action.is_none());
    assert_eq!(
        persist::read_board(&service.state_dir)
            .get(&CardId::new("card-1"))
            .unwrap()
            .state,
        CardState::AwaitingMerge
    );
}
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner -E 'test(auto_merge)'`
Expected: FAIL (auto_merge does not enqueue yet, `merge_cancel` does not set `auto_merge_opt_out`).

- [ ] **Step 3: Implement `enqueue_auto_merges()` and opt-out state updates**

1. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/merge_queue.rs`:
   - Add `pub(super) fn enqueue_auto_merges(&self)`:
     ```rust
     /// 自动合并开启时，把所有未手动退队的 `AwaitingMerge` 卡片按 `(order, id)` 顺序排进合并队列。
     ///
     /// 先用只读严格读检查是否有候选卡，没有就直接返回，避免每拍空转写盘。
     pub(super) fn enqueue_auto_merges(&self) {
         let board = match persist::load_board_strict(&self.state_dir.join("board.json")) {
             Ok(board) => board,
             Err(error) => {
                 eprintln!("yi-agent kanban: {error}");
                 return;
             }
         };
         let has_candidate = board
             .cards()
             .iter()
             .any(|card| card.state == CardState::AwaitingMerge && !card.auto_merge_opt_out);
         if !has_candidate {
             return;
         }
         let now = chrono::Local::now();
         if let Err(error) = persist::with_board(&self.state_dir, |board| {
             let mut ids: Vec<(i64, CardId)> = board
                 .cards()
                 .iter()
                 .filter(|card| card.state == CardState::AwaitingMerge && !card.auto_merge_opt_out)
                 .map(|card| (card.order, card.id.clone()))
                 .collect();
             ids.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
             for (_, id) in ids {
                 board
                     .transition(&id, CardState::MergeQueued)
                     .map_err(|error| error.to_string())?;
                 if let Some(card) = board.get_mut(&id) {
                     card.mark_merge_queued(now);
                 }
             }
             Ok(())
         }) {
             eprintln!("yi-agent kanban: auto-merge enqueue failed: {error}");
         }
     }
     ```
   - In `merge_request()`: after `card.mark_merge_queued(chrono::Local::now());`, set `card.auto_merge_opt_out = false;`.
   - In `merge_cancel()`: after `card.clear_merge_queued();`, set `card.auto_merge_opt_out = true;`.

2. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/mod.rs`:
   - In `set_state()`: if `state == CardState::Running`, clear `card.auto_merge_opt_out = false` inside the `persist::with_board` closure.

3. In `yi-agent-rs/crates/yi-agent-kanban-runner/src/service/driver_step.rs`:
   - Replace `let limit = self.calendar().limit_at(chrono::Local::now());` with:
     ```rust
     let calendar = self.calendar();
     let limit = calendar.limit_at(chrono::Local::now());
     ```
   - Right after `if !enabled { return Ok(None); }` and right before `promote_merge_queue`:
     ```rust
     if calendar.auto_merge {
         self.enqueue_auto_merges();
     }
     ```

- [ ] **Step 4: Run `yi-agent-kanban-runner` tests**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-kanban-runner`
Expected: PASS (all existing + new auto_merge tests).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner
git commit -m "feat(kanban-runner): auto-enqueue awaiting_merge cards when auto_merge is enabled"
```

---

### Task 3: App-server RPC (`kanban/settingsRead` & `kanban/settingsWrite`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`

**Interfaces:**
- Consumes:
  - `ConcurrencyCalendar.auto_merge` and `ConcurrencyCalendar::from_global_patch_json` (from Task 1)
- Produces:
  - `kanban/settingsRead` JSON response includes `"auto_merge": bool`
  - `kanban/settingsWrite` accepts optional `"auto_merge": bool`, validates, persists, and returns `"auto_merge": bool`

- [ ] **Step 1: Write failing unit tests in `yi-agent-app-server/src/rpc/kanban/mod.rs`**

In `#[cfg(test)] mod tests` of `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`:
- Update `settings_read_defaults_when_missing_and_reports_running_sessions` to assert `assert_eq!(value["auto_merge"], false);`.
- Add test `settings_write_updates_auto_merge_preserves_when_omitted_and_rejects_invalid`:
  ```rust
  #[test]
  fn settings_write_updates_auto_merge_preserves_when_omitted_and_rejects_invalid() {
      let dir = tempfile::tempdir().unwrap();
      let now = chrono::Local::now();

      // Enable auto_merge
      let written = write_global_settings_in(
          Some(dir.path()),
          &serde_json::json!({
              "default_max_tasks": 3,
              "windows": [],
              "auto_merge": true
          }),
          now,
          0,
      )
      .unwrap();
      assert_eq!(written["auto_merge"], true);

      let reloaded = read_global_settings_in(Some(dir.path()), now, 0);
      assert_eq!(reloaded["auto_merge"], true);

      // Omitting auto_merge preserves true
      let preserved = write_global_settings_in(
          Some(dir.path()),
          &serde_json::json!({
              "default_max_tasks": 4,
              "windows": []
          }),
          now,
          0,
      )
      .unwrap();
      assert_eq!(preserved["auto_merge"], true);

      // Invalid type is rejected with invalid_params (-32602) and does not overwrite
      let err = write_global_settings_in(
          Some(dir.path()),
          &serde_json::json!({
              "default_max_tasks": 4,
              "windows": [],
              "auto_merge": "true"
          }),
          now,
          0,
      )
      .unwrap_err();
      assert_eq!(err.code, -32602);
      assert_eq!(
          read_global_settings_in(Some(dir.path()), now, 0)["auto_merge"],
          true
      );
  }
  ```

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(settings_)'`
Expected: FAIL (`value["auto_merge"]` is `Null`, not `false`/`true`).

- [ ] **Step 3: Update `settings_payload` in `rpc/kanban/mod.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs`, add `"auto_merge": calendar.auto_merge` to the JSON object returned by `settings_payload()`:

```rust
serde_json::json!({
    "default_max_tasks": default_max_tasks,
    "windows": windows,
    "auto_merge": calendar.auto_merge,
    "effective_limit": calendar.limit_at(now),
    "running_sessions": running_sessions,
})
```

- [ ] **Step 4: Run `yi-agent-app-server` kanban RPC tests**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::kanban)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban/mod.rs
git commit -m "feat(app-server): expose auto_merge in kanban settings RPC"
```

---

### Task 4: Desktop/Mobile Settings UI, i18n, and project-management docs

**Files:**
- Modify: `desktop/src/lib/kanbanSettings.ts`
- Modify: `desktop/src/lib/kanbanSettings.test.ts`
- Modify: `desktop/src/components/SettingsKanbanTab.tsx`
- Modify: `desktop/src/components/SettingsKanbanTab.test.tsx`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes:
  - `kanban/settingsRead` response field `auto_merge?: boolean` (from Task 3)
  - `kanban/settingsWrite` request field `auto_merge: boolean` (from Task 3)
- Produces:
  - `KanbanConcurrencySettings.auto_merge: boolean`
  - `KanbanSettingsDraft.auto_merge: boolean`
  - `SettingsKanbanTab` checkbox labeled 「自动合并」 (zh-CN) / `AutoMerge` (en)

- [ ] **Step 1: Write failing unit tests in `kanbanSettings.test.ts` and `SettingsKanbanTab.test.tsx`**

1. In `desktop/src/lib/kanbanSettings.test.ts`:
   - Update existing `parseKanbanSettings` / `writeKanbanSettings` assertions to include `auto_merge: false`.
   - Add test verifying `parseKanbanSettings` defaults missing or non-boolean `auto_merge` to `false`, parses `true` as `true`, and `writeKanbanSettings` sends `auto_merge: true`:
     ```ts
     it("parses auto_merge safely and sends it on write", async () => {
       expect(parseKanbanSettings({}).auto_merge).toBe(false);
       expect(parseKanbanSettings({ auto_merge: "yes" }).auto_merge).toBe(false);
       expect(parseKanbanSettings({ auto_merge: true }).auto_merge).toBe(true);

       const call = vi.fn().mockResolvedValue({
         default_max_tasks: 3,
         windows: [],
         auto_merge: true,
         effective_limit: 3,
         running_sessions: 0,
       });
       await writeKanbanSettings(call, {
         default_max_tasks: 3,
         windows: [],
         auto_merge: true,
       });
       expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
         default_max_tasks: 3,
         windows: [],
         auto_merge: true,
       });
     });
     ```

2. In `desktop/src/components/SettingsKanbanTab.test.tsx`:
   - Update existing `kanban/settingsWrite` expectations to include `auto_merge: false`.
   - Add test for toggling AutoMerge (both zh-CN 「自动合并」 and en `AutoMerge`):
     ```tsx
     it("toggles auto_merge and saves it via kanban/settingsWrite", async () => {
       const call = vi
         .fn()
         .mockResolvedValueOnce({
           default_max_tasks: 3,
           windows: [],
           auto_merge: false,
           effective_limit: 3,
           running_sessions: 0,
         })
         .mockResolvedValueOnce({
           default_max_tasks: 3,
           windows: [],
           auto_merge: true,
           effective_limit: 3,
           running_sessions: 0,
         });

       render(<SettingsKanbanTab call={call} />);
       const checkbox = (await screen.findByRole("checkbox", {
         name: "自动合并",
       })) as HTMLInputElement;
       expect(checkbox.checked).toBe(false);

       fireEvent.click(checkbox);
       expect(checkbox.checked).toBe(true);

       fireEvent.click(screen.getByRole("button", { name: "保存" }));
       await waitFor(() => {
         expect(call).toHaveBeenCalledWith("kanban/settingsWrite", {
           default_max_tasks: 3,
           windows: [],
           auto_merge: true,
         });
       });
     });

     it("renders AutoMerge label in English locale", async () => {
       setActiveLocale("en");
       const call = vi.fn().mockResolvedValueOnce({
         default_max_tasks: 3,
         windows: [],
         auto_merge: true,
         effective_limit: 3,
         running_sessions: 0,
       });

       render(
         <I18nProvider locale="en">
           <SettingsKanbanTab call={call} />
         </I18nProvider>,
       );
       const checkbox = (await screen.findByRole("checkbox", {
         name: "AutoMerge",
       })) as HTMLInputElement;
       expect(checkbox.checked).toBe(true);
     });
     ```

- [ ] **Step 2: Run Vitest to verify new tests fail**

Run: `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts src/components/SettingsKanbanTab.test.tsx`
Expected: FAIL (`auto_merge` missing from parsed object and UI checkbox not found).

- [ ] **Step 3: Implement frontend data layer, UI toggle, and i18n copy**

1. In `desktop/src/lib/i18n/messages/zh/settings.ts` (under `settings.kanban.*`):
   ```ts
   "settings.kanban.autoMerge.title": "自动合并",
   "settings.kanban.autoMerge.label": "自动合并",
   "settings.kanban.autoMerge.hint":
     "开启后，待合并的卡片会自动加入合并队列；关闭时需手动加入合并队列。",
   ```
2. In `desktop/src/lib/i18n/messages/en/settings.ts` (under `settings.kanban.*`):
   ```ts
   "settings.kanban.autoMerge.title": "AutoMerge",
   "settings.kanban.autoMerge.label": "AutoMerge",
   "settings.kanban.autoMerge.hint":
     "When enabled, cards awaiting merge are automatically added to the merge queue. When disabled, you add them manually.",
   ```
3. In `desktop/src/lib/kanbanSettings.ts`:
   - Add `auto_merge: boolean;` to `KanbanConcurrencySettings` and `KanbanSettingsDraft`.
   - In `parseKanbanSettings()`, set `auto_merge: record.auto_merge === true`.
   - In `writeKanbanSettings()`, pass `auto_merge: draft.auto_merge` in params.
4. In `desktop/src/components/SettingsKanbanTab.tsx`:
   - Add `auto_merge: boolean;` to `EditableSettings`, set `auto_merge: false` in `EMPTY_DRAFT`.
   - Map `auto_merge: settings.auto_merge` in `toDraft()` and `auto_merge: draft.auto_merge` in `toPayload()`.
   - Between the 「默认并发数」 block and 「时段并发规则」 block, render:
     ```tsx
     <h2 className="mt-8 text-sm font-medium text-fg">
       {tr("settings.kanban.autoMerge.title")}
     </h2>
     <div className="mt-3 rounded-md border border-line bg-panel p-4">
       <label className="flex cursor-pointer select-none items-center gap-2 text-sm text-fg">
         <Checkbox
           aria-label={tr("settings.kanban.autoMerge.label")}
           checked={draft.auto_merge}
           touchTarget={isMobile}
           onChange={(next) => {
             setDraft((prev) => ({ ...prev, auto_merge: next }));
             setToast(null);
           }}
         />
         {tr("settings.kanban.autoMerge.label")}
       </label>
       <p className="mt-3 text-xs text-fg-subtle">
         {tr("settings.kanban.autoMerge.hint")}
       </p>
     </div>
     ```

- [ ] **Step 4: Run frontend tests and typecheck**

Run: `cd desktop && npx vitest run src/lib/kanbanSettings.test.ts src/components/SettingsKanbanTab.test.tsx src/components/SettingsDialog.test.tsx && npm run typecheck`
Expected: PASS.

- [ ] **Step 5: Update project management docs and run full Rust fast CI**

1. Add a completed `[x]` item to `docs/project-management/superpowers-kanban.md` with verifiable criteria and update counts in `docs/project-management/README.md`.
2. Run Rust formatting and fast CI:
   `cd yi-agent-rs && cargo fmt --all && just ci-fast`
   Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop docs/project-management
git commit -m "feat(desktop): add AutoMerge toggle to kanban settings tab"
```
