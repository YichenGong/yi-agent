# Max Context Length Settings Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add two-layer max context length configuration (model-level `ModelEntry.context_length` + global live-updatable soft cap `compact.max_context_length`) across Rust backend (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-subagent`, `yi-agent-app-server`, `yi-agent`) and Desktop UI (`desktop/`), with full `/context` live consistency.

**Architecture:**
- Introduce a single source of truth `combine_context_length(user_max, model_window)` in `yi-agent-runtime::config` using soft-cap semantics (`(Some(u), Some(m)) => u.min(m)`, `(Some(u), None) => u`, `(None, Some(m)) => m`, `(None, None) => 200_000`).
- Wire `compact.max_context_length` through `settings.rs`, `live_settings/sources.rs`, `live_settings/binding.rs`, `config.rs`, `models.rs`, and `scripts/runtime-settings-consumers.json`.
- Expose and preserve `ModelEntry.context_length` in `model/list`, `model/upsert` (3-state: omit=keep, null=clear, int=set), and `model/importEnv`, and keep `ContextMetadata.model_context_length` so `/context` dynamically reflects live tightening, loosening, and clearing.
- Expose both controls in Desktop Settings (`SettingsModelForm` + `SettingsRuntimeTab`) with complete zh/en i18n.

**Tech Stack:** Rust workspace (`yi-agent-rs`), TypeScript + React + Vitest (`desktop/`).

## Global Constraints

- Valid range for context length (both model-level and global-level): `1_000 ..= 10_000_000` (`CONTEXT_LENGTH_MIN` / `CONTEXT_LENGTH_MAX`).
- Fallback default context length when neither model nor global is set: `FALLBACK_MODEL_CONTEXT_LENGTH = 200_000`.
- `Some(0)` is normalized to `None` in `combine_context_length` and `context_window_is_default` checks.
- `YI_AGENT_MODEL_CONTEXT_LENGTH` remains model-injection layer (`RuntimeConfig.model_context_length`); global soft cap env var is `YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH`.
- `context_length` does NOT enter model probe fingerprint (`reasoning_capabilities` / `limits` are preserved when only `context_length` changes).
- All work happens in `.worktrees/max-context-length` on branch `feat/max-context-length`; before committing code changes, run `cargo fmt --all` and relevant tests; before merging, run `just ci` and `cd desktop && npm test`.

---

### Task 1: Runtime Core Merge Logic, `compact.max_context_length`, and Live Binding

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings/document.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/sources.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/worker_launch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/attach.rs`
- Modify: `yi-agent-rs/crates/yi-agent-subagent/src/binding.rs`
- Modify: Any test struct literals constructing `RuntimeConfig` (e.g., `yi-agent-app-server`, `yi-agent`)

**Interfaces:**
- Produces:
  - `yi_agent_runtime::config::{CONTEXT_LENGTH_MIN, CONTEXT_LENGTH_MAX, combine_context_length, compact_threshold_for}`
  - `RuntimeConfig::max_context_length: Option<u32>` and `RuntimeConfig::effective_context_length(&self) -> u32`
  - `CompactSettings::max_context_length: Option<u32>` and `FIELDS` entry `"compact.max_context_length"`
  - `RuntimeSettingsBinding::max_context_length(&self) -> Option<u32>`
  - `AgentSettingsContext::model_context_length: Option<u32>`

- [ ] **Step 1: Add constants & `combine_context_length` + `compact_threshold_for` in `config.rs`**

In `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`:
- Define:
  ```rust
  pub const CONTEXT_LENGTH_MIN: u32 = 1_000;
  pub const CONTEXT_LENGTH_MAX: u32 = 10_000_000;

  pub fn combine_context_length(user_max: Option<u32>, model_window: Option<u32>) -> u32 {
      let user = user_max.filter(|&v| v > 0);
      let model = model_window.filter(|&v| v > 0);
      match (user, model) {
          (Some(u), Some(m)) => u.min(m),
          (Some(u), None) => u,
          (None, Some(m)) => m,
          (None, None) => crate::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH,
      }
  }

  pub fn compact_threshold_for(effective_window: u32, ratio: u32) -> u32 {
      if ratio == 0 {
          return 0;
      }
      (u64::from(effective_window) * u64::from(ratio) / 100).min(u64::from(u32::MAX)) as u32
  }
  ```
- Add `pub max_context_length: Option<u32>` to `RuntimeConfig` and `pub fn effective_context_length(&self) -> u32 { combine_context_length(self.max_context_length, self.model_context_length) }`.
- In `RuntimeConfig::load_inner`, read `max_context_length` from `resolved.values.get("compact.max_context_length")`, compute `effective_context_length = combine_context_length(max_context_length, model_context_length)` and `compact_threshold = compact_threshold_for(effective_context_length, compact_ratio)`.
- In `models.rs::resolve_effective`, update threshold recomputation to use `out.effective_context_length()` and `compact_threshold_for(out.effective_context_length(), out.compact_ratio)`.
- Update `default_value_strings` (in `config.rs` / `settings.rs`) to include `("compact.max_context_length", String::new())`.

- [ ] **Step 2: Register `compact.max_context_length` in `settings.rs`, `settings/document.rs`, and `live_settings/sources.rs`**

- `settings.rs`:
  - Add `pub max_context_length: Option<u32>` with `#[serde(default, deserialize_with = "de_optional_u32")]` to `CompactSettings`.
  - Add `FieldSpec` for `"compact.max_context_length"` under group `"compact"` with `min: Some(CONTEXT_LENGTH_MIN as i64)`, `max: Some(CONTEXT_LENGTH_MAX as i64)`, `field_type: FieldType::Number`.
  - Add `clamp!("compact.max_context_length", self.compact.max_context_length);` in `normalized()`.
  - Add `"compact.max_context_length" => self.compact.max_context_length.map(Value::from)` in `get_value()`.
- `settings/document.rs`:
  - Update `FIELDS.len()` assertion from `18` to `19`.
- `live_settings/sources.rs`:
  - Parse optional env `YI_AGENT_COMPACT_MAX_CONTEXT_LENGTH` with `env_parse_in_range(..., CONTEXT_LENGTH_MIN, CONTEXT_LENGTH_MAX)`.
  - Add `"compact.max_context_length"` to `number_fits_key` (`u32::try_from(value).is_ok()`), `default_value_for` (`Value::Null`), and test helper tables.

- [ ] **Step 3: Update `live_settings/binding.rs`, `bootstrap.rs`, `yi-agent-subagent`, and `RuntimeConfig` callsites**

- `binding.rs`:
  - Change `AgentSettingsContext.model_context_length` to `Option<u32>`.
  - Add `max_context_length: Option<u32>` to `ResolvedOperation` and parse `"compact.max_context_length"` in `resolve_operation`.
  - Add `pub fn max_context_length(&self) -> Option<u32>` to `RuntimeSettingsBinding`.
  - In `SessionSettingsSource::finish` and `compact_snapshot`, compute `let window = combine_context_length(operation.max_context_length, self.context.model_context_length);` and `compact_threshold_for(window, operation.compact_ratio)`.
- `bootstrap.rs`: pass `model_context_length: cfg.model_context_length.filter(|&v| v > 0)`.
- `yi-agent-subagent/src/lib.rs` & `worker_launch.rs`: store `model_context_length: Option<u32>` in `WorkerParts` and `live_static`.
- Update all `RuntimeConfig { ... }` test literals across workspace to include `max_context_length: None`.

- [ ] **Step 4: Write unit tests for Task 1 and run crate tests**

Add unit tests covering:
- `config::tests::combine_context_length_four_combinations_and_zero`
- `settings::tests::compact_max_context_length_roundtrip_clear_and_bounds`
- `live_settings::binding::tests::live_max_context_length_updates_compact_threshold_for_declared_and_undeclared_models`

Run:
```bash
cd .worktrees/max-context-length/yi-agent-rs && just test-crate yi-agent-runtime && just test-crate yi-agent-subagent
```
Expected: PASS.

- [ ] **Step 5: Commit Task 1**

```bash
cd .worktrees/max-context-length && git add -A && git commit -m "feat(runtime): add compact.max_context_length and soft-cap merge"
```

---

### Task 2: Model-Level `context_length` in `yi-agent-app-server` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs`

**Interfaces:**
- Consumes: `yi_agent_runtime::config::{CONTEXT_LENGTH_MIN, CONTEXT_LENGTH_MAX}`
- Produces:
  - `model/list` JSON wire fields: `entries[].context_length` and `effective.context_length`
  - `model/upsert` 3-state `context_length` handling
  - `model/importEnv` preservation of `cfg.model_context_length`

- [ ] **Step 1: Expose `context_length` in `entry_view` and `effective_view`**

- Add `"context_length": entry.context_length` to `entry_view` and `effective_view` (`catalog` branch).
- Add `"context_length": cfg.model_context_length` to `effective_view` (`env` branch).

- [ ] **Step 2: Implement 3-state `context_length_field` in `ops.rs` and wire into `upsert` & `import_env`**

- Add:
  ```rust
  enum ContextLengthInput {
      Keep,
      Clear,
      Set(u32),
  }

  fn context_length_field(params: &Value) -> Result<ContextLengthInput, RpcError> {
      let Some(obj) = params.as_object() else {
          return Ok(ContextLengthInput::Keep);
      };
      let Some(raw) = obj.get("context_length") else {
          return Ok(ContextLengthInput::Keep);
      };
      if raw.is_null() {
          return Ok(ContextLengthInput::Clear);
      }
      let Some(n) = raw.as_u64() else {
          return Err(RpcError::invalid_model(format!(
              "context_length must be an integer between {} and {}",
              yi_agent_runtime::config::CONTEXT_LENGTH_MIN,
              yi_agent_runtime::config::CONTEXT_LENGTH_MAX,
          )));
      };
      let Ok(value) = u32::try_from(n) else {
          return Err(RpcError::invalid_model(format!(
              "context_length must be between {} and {}",
              yi_agent_runtime::config::CONTEXT_LENGTH_MIN,
              yi_agent_runtime::config::CONTEXT_LENGTH_MAX,
          )));
      };
      if !(yi_agent_runtime::config::CONTEXT_LENGTH_MIN
          ..=yi_agent_runtime::config::CONTEXT_LENGTH_MAX)
          .contains(&value)
      {
          return Err(RpcError::invalid_model(format!(
              "context_length must be between {} and {}",
              yi_agent_runtime::config::CONTEXT_LENGTH_MIN,
              yi_agent_runtime::config::CONTEXT_LENGTH_MAX,
          )));
      }
      Ok(ContextLengthInput::Set(value))
  }
  ```
- In `upsert`: resolve `context_length` from `context_length_input` (`Keep` preserves existing `catalog.models[i].context_length` or `None` for new entry; `Clear` -> `None`; `Set(v)` -> `Some(v)`). Do NOT include `context_length` in `changed` check for `reasoning_capabilities` / `limits`.
- In `import_env`: set `context_length: cfg.model_context_length.filter(|&v| (CONTEXT_LENGTH_MIN..=CONTEXT_LENGTH_MAX).contains(&v))`.

- [ ] **Step 3: Add unit tests in `ops.rs` and run `yi-agent-app-server` tests**

Add tests for:
- `entry_view` / `effective_view` include `context_length`
- `upsert` set, explicit `null` clear, omitted key preserves existing `context_length`, out-of-range/non-integer rejected without writing disk
- `upsert` changing only `context_length` preserves `reasoning_capabilities` and `limits`
- `import_env` inherits valid `cfg.model_context_length`

Run:
```bash
cd .worktrees/max-context-length/yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(rpc::model::ops)'
```
Expected: PASS.

- [ ] **Step 4: Commit Task 2**

```bash
cd .worktrees/max-context-length && git add -A && git commit -m "feat(app-server): expose and preserve model context_length in model RPCs"
```

---

### Task 3: `/context` Live Consistency and Consumer Manifest Test

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/context_status.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/context_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/binding.rs`
- Modify: `yi-agent-rs/scripts/runtime-settings-consumers.json`
- Modify: Any other `ContextMetadata` struct literals (`yi-agent/src/main.rs`, `yi-agent/src/tui/app/tests.rs`, `yi-agent-app-server/src/server/tests/model_settings.rs`, `yi-agent-core/src/context_status.rs` tests)

**Interfaces:**
- Consumes: `combine_context_length`, `compact_threshold_for`, `RuntimeSettingsBinding::max_context_length`
- Produces:
  - `ContextMetadata::model_context_length: Option<u32>`
  - Live-consistent `/context` response for hot & cold paths
  - `runtime-settings-consumers.json` entry for `compact.max_context_length`

- [ ] **Step 1: Add `model_context_length: Option<u32>` to `ContextMetadata` and update all callsites**

- In `yi-agent-core/src/context_status.rs`: add `#[serde(default)] pub model_context_length: Option<u32>` to `ContextMetadata`.
- In `server/turn/command.rs`:
  - `build_context_metadata`: compute `model_window = cfg.model_context_length.filter(|&v| v > 0)`, `user_max = cfg.max_context_length.filter(|&v| v > 0)`, `window = combine_context_length(user_max, model_window)`, `context_window_is_default = user_max.is_none() && model_window.is_none()`, and store `model_context_length: model_window`.
  - `sync_model_metadata`: update `m.model_context_length = model_window`, recompute `m.context_window`, `m.context_window_is_default`, `m.compact_threshold` using `combine_context_length` (with live `max_context_length` if available, or `cfg.max_context_length`).
- In `rpc/thread/content/context_read.rs`:
  - **Hot path**: read both `compact.ratio` and `compact.max_context_length` from `binding.live.refresh()` -> `binding.sources.resolve(...)`; compute `window = combine_context_length(live_max_context, metadata.model_context_length)`, `is_default = live_max_context.filter(|&v| v > 0).is_none() && metadata.model_context_length.filter(|&v| v > 0).is_none()`, and update `metadata.context_window`, `metadata.context_window_is_default`, `metadata.compact_ratio`, `metadata.compact_threshold`.
  - **Cold path**: capture `live_max_context = state.live_settings.map(|b| b.max_context_length()).unwrap_or(cfg.max_context_length)` and `live_compact_ratio` (if binding exists) before `spawn_blocking`, then compute `combine_context_length(live_max_context, effective.model_context_length)` and `compact_threshold_for(context_window, ratio)`.

- [ ] **Step 2: Add real consumer test in `binding.rs` and register in `runtime-settings-consumers.json`**

- In `yi-agent-runtime/src/live_settings/binding.rs`, add a real `Agent` + mock provider test `live_max_context_length_triggers_auto_compaction_at_next_safe_point` that starts with a large window (no auto-compact), commits `compact.max_context_length` to a smaller value via `live.commit(...)`, runs the next turn, and asserts that auto-compaction actually fires on the real agent session.
- Add the corresponding entry for `"compact.max_context_length"` to `yi-agent-rs/scripts/runtime-settings-consumers.json`.

- [ ] **Step 3: Add hot & cold `/context` tests in `context_read.rs` tests and run Rust tests**

Add tests verifying:
- Hot path: tightening `compact.max_context_length`, loosening it, and clearing it (`null`) each immediately update `context_window`, `context_window_is_default`, and `compact_threshold`.
- Cold path: `compact.max_context_length` combines with model `context_length` via soft-cap semantics.

Run:
```bash
cd .worktrees/max-context-length/yi-agent-rs && just test-crate yi-agent-core && just test-crate yi-agent-runtime && just test-crate yi-agent-app-server && just test-crate yi-agent
```
Expected: PASS.

- [ ] **Step 4: Commit Task 3**

```bash
cd .worktrees/max-context-length && git add -A && git commit -m "feat(context): reflect live compact.max_context_length in /context and compaction"
```

---

### Task 4: Desktop UI (`SettingsModelForm`, `SettingsRuntimeTab`, `models.ts`, i18n)

**Files:**
- Modify: `desktop/src/lib/models.ts`
- Modify: `desktop/src/components/SettingsModelsTab.tsx`
- Modify: `desktop/src/components/SettingsModelForm.tsx`
- Modify: `desktop/src/components/SettingsRuntimeTab.tsx`
- Modify: `desktop/src/lib/i18n/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/en/settings.ts`
- Test: `desktop/src/components/SettingsModelsTab.test.tsx` (or `SettingsModelForm.test.tsx`)
- Test: `desktop/src/components/SettingsRuntimeTab.test.tsx`

**Interfaces:**
- Consumes: `model/list` (`context_length`), `model/upsert` (`context_length: number | null`), `settings/read` (`compact.max_context_length`)

- [ ] **Step 1: Update `desktop/src/lib/models.ts` types**

- Add `context_length?: number | null;` to `ModelEntryView`, `EffectiveModel`, and `ModelUpsertInput`.

- [ ] **Step 2: Add `context_length` field to `ModelDraft`, `SettingsModelsTab.tsx`, and `SettingsModelForm.tsx`**

- `SettingsModelsTab.tsx`:
  - Add `context_length: string` to `ModelDraft`.
  - Initialize to `""` in `startAdd`, and `entry.context_length != null ? String(entry.context_length) : ""` in `startEdit`.
  - In `saveDraft`:
    - Trim `draft.context_length`.
    - If empty, set `input.context_length = null`.
    - Otherwise validate `/^\d+$/` and `1000 <= n && n <= 10_000_000`; if invalid, set `actionError` to `t("settings.models.form.contextLengthInvalid")` and return without calling RPC.
    - If valid, set `input.context_length = n`.
- `SettingsModelForm.tsx`:
  - In section 3 (`推理与高级`), add a numeric input for `context_length` (`min={1000}`, `max={10000000}`, `step={1000}`, `inputMode="numeric"`, placeholder from i18n).

- [ ] **Step 3: Add `compact.max_context_length` to `SettingsRuntimeTab.tsx` and zh/en i18n**

- `SettingsRuntimeTab.tsx`:
  - Add `compact.max_context_length` branch in `fieldLabel` and `fieldDescription`.
- `zh/settings.ts` and `en/settings.ts`:
  - Add keys:
    - `settings.runtime.field.compact.max_context_length.label`
    - `settings.runtime.field.compact.max_context_length.description`
    - `settings.models.form.contextLength`
    - `settings.models.form.contextLengthPlaceholder`
    - `settings.models.form.contextLengthInvalid`

- [ ] **Step 4: Add Desktop Vitest tests and run `npm test`**

- Add tests covering:
  - Model edit form pre-fills `context_length`, saves valid integer, clears to `null` when emptied, rejects out-of-range value client-side.
  - `SettingsRuntimeTab` renders localized label/description for `compact.max_context_length`.
- Run:
  ```bash
  cd .worktrees/max-context-length/desktop && npm test
  ```
Expected: PASS (including `i18nCoverage.test.ts`).

- [ ] **Step 5: Commit Task 4**

```bash
cd .worktrees/max-context-length && git add -A && git commit -m "feat(desktop): add max context length settings in model and runtime tabs"
```

---

### Task 5: Full CI Verification & Merge to `main`

- [ ] **Step 1: Format and run full CI in worktree**

```bash
cd .worktrees/max-context-length/yi-agent-rs && cargo fmt --all && just ci
cd .worktrees/max-context-length/desktop && npm test
```
Expected: All checks green.

- [ ] **Step 2: Merge into `main` with `--no-ff`, re-verify `just ci` on `main`, and clean up worktree**

```bash
git merge --no-ff feat/max-context-length -m "merge: add max context length settings (model and global)"
cd yi-agent-rs && just ci
cd .. && git worktree remove .worktrees/max-context-length && git branch -d feat/max-context-length
```
Expected: `just ci` passes on `main` and worktree is cleanly removed.
