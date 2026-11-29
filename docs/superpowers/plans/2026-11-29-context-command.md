# `/context` Command Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement the `/context` slash command across `yi-agent-core`, `yi-agent-app-server`, `yi-agent` (TUI), and `desktop` so users can inspect current context utilization, breakdown, and policy summary at any time (including during an active turn and for cold persisted threads).

**Architecture:** `yi-agent-core::context_status` provides the single source of truth for context token estimation and `ContextInspector` (holding `Arc<Mutex<Session>>` + `Arc<RwLock<ContextMetadata>>` for lock-short, zero-queue reads). `yi-agent-app-server` exposes `thread/context/read` (live + cold fallback) with ts-rs generated `ThreadContextStatus` wire types; `yi-agent` TUI and `desktop` each consume the same snapshot shape to render a Markdown report and a structured `ContextCard` respectively.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`, `yi-agent-app-server`, `yi-agent`), ts-rs bindings, React + TypeScript + Tailwind (`desktop`), Vitest + `cargo nextest`.

## Global Constraints

- Worktree only: all work happens in `.worktrees/context-command` on branch `feat/context-command`; never commit directly on `main`.
- No `Co-Authored-By` trailers; conventional commits (`feat:`, `docs:`, etc.); run `cargo fmt --all` before Rust commits.
- `yi-agent-core` does not depend on `ts-rs`: keep `TS` derives in `yi-agent-app-server/src/protocol.rs` as parallel wire structs (`ThreadContextStatus` and sub-structs) exported to `../../../../desktop/src/lib/generated/`.
- Cold-thread `thread/context/read` uses `used_source = Estimated` (from persisted messages + estimated system prompt, tools = 0) and `is_cold = true`, running `ThreadStore::load` inside `tokio::task::spawn_blocking`.
- Fallback context window constant: reuse `yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH` (`200_000`).
- `ContentBlock::Image` (both user images and `ToolResult` nested images) must be counted ONLY in the `images` bucket (`IMAGE_TOKEN_ESTIMATE = 1844`), never double-counted in `user_messages` or `tool_activity`.
- All 7 buckets sum strictly to `estimated_total_tokens`.
- `compact_threshold` of `None` or `Some(0)` normalizes to `None` (auto-compact disabled).
- `just ci` (24 gates, including `bindings-check`, `fmt-check`, `lint`, `test`) and `desktop` `npm test` + `npm run build` must be green before merging.

---

## File Map & Parallelism

Tasks are split along clean crate/layer boundaries so Tasks 2, 3, and 4 can execute in parallel once Task 1 lands (with Task 4 consuming the `ThreadContextStatus` TS type produced by Task 2, so **Task 1 -> (Task 2 + Task 3 in parallel) -> Task 4 -> Task 5**):

- **Task 1 (`yi-agent-core`)**: Create `crates/yi-agent-core/src/context_status.rs` + export in `crates/yi-agent-core/src/lib.rs`.
- **Task 2 (`yi-agent-app-server`)**: Add `ThreadContextStatus` wire types in `protocol.rs` + regenerate ts-rs bindings; wire `ContextInspector` into `ThreadSession`, `start.rs`, `driver_resume.rs`, `turn_driver.rs`, `command.rs`; add `rpc/thread/content/context_read.rs`, register in `content/mod.rs`, `thread/mod.rs`, and `thread_methods_baseline.txt`.
- **Task 3 (`yi-agent` TUI)**: Create `crates/yi-agent/src/tui/context.rs`; register `SlashCommand::Context` in `tui/slash.rs`; wire `ContextInspector` through `main.rs` -> `run_tui` -> `run_loop_with_side` -> `RuntimeContext` -> `execute_slash_command`.
- **Task 4 (`desktop`)**: Export `ThreadContextStatus` in `desktop/src/lib/protocol.ts`; register `context` in `slash.ts`, `sideCommands.ts`, `session.ts`; create `desktop/src/components/ContextCard.tsx`; wire `ChatView.tsx` and `App.tsx`; add Vitest coverage + visual verification via `ui-screenshot`.
- **Task 5 (Progress docs & final verification)**: Update `docs/project-management/{yi-agent-core,yi-agent-app-server,yi-agent-tui,desktop,README}.md`, run `cargo fmt --all`, `just ci`, `npm test`, `npm run build`.

---

### Task 1: Core Context Status & `ContextInspector` (`yi-agent-core`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-core/src/context_status.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/lib.rs:18-65`

**Interfaces:**
- Consumes:
  - `crate::agent::Session` (`messages()`, `last_input_tokens()`, `last_output_tokens()`)
  - `crate::message::{ContentBlock, Message, Role}`
  - `crate::token_estimate::{IMAGE_TOKEN_ESTIMATE, estimate_text_tokens, estimate_thinking_tokens}`
  - `crate::tool::ToolSchema`
- Produces:
  - `pub enum ContextUsageSource { Measured, Estimated }`
  - `pub struct ContextBucket { pub tokens: u32, pub count: u32 }`
  - `pub struct AssistantContextBucket { pub tokens: u32, pub thinking_tokens: u32, pub count: u32 }`
  - `pub struct ContextBreakdown { pub system_prompt_tokens: u32, pub builtin_tools: ContextBucket, pub mcp_tools: ContextBucket, pub user_messages: ContextBucket, pub assistant_messages: AssistantContextBucket, pub tool_activity: ContextBucket, pub images: ContextBucket }`
  - `pub struct ContextMetadata { pub model: String, pub context_window: u32, pub context_window_is_default: bool, pub compact_threshold: Option<u32>, pub compact_ratio: Option<u32>, pub request_max_images: Option<u32>, pub preserve_thinking: bool, pub system_prompt_tokens: u32, pub builtin_tools: ContextBucket, pub mcp_tools: ContextBucket }`
  - `pub struct ContextStatus { pub model: String, pub used_tokens: u32, pub used_source: ContextUsageSource, pub estimated_total_tokens: u32, pub context_window: u32, pub context_window_is_default: bool, pub compact_threshold: Option<u32>, pub compact_ratio: Option<u32>, pub remaining_to_window: u32, pub remaining_to_compact: Option<u32>, pub request_max_images: Option<u32>, pub preserve_thinking: bool, pub message_count: u32, pub breakdown: ContextBreakdown }`
  - `pub fn summarize_tools(schemas: &[ToolSchema]) -> (ContextBucket, ContextBucket)`
  - `pub fn compute_context_status(session: &Session, metadata: &ContextMetadata) -> ContextStatus`
  - `pub struct ContextInspector` with `new(session: Arc<Mutex<Session>>, metadata: ContextMetadata) -> Self`, `snapshot(&self) -> ContextStatus`, `update_metadata(&self, f: impl FnOnce(&mut ContextMetadata))`

- [ ] **Step 1: Write unit tests and module skeleton in `context_status.rs`**

Create `yi-agent-rs/crates/yi-agent-core/src/context_status.rs` with all structs, `summarize_tools`, `compute_context_status`, `ContextInspector`, and comprehensive unit tests covering:
1. Empty session: returns static baseline (`system_prompt + builtin_tools + mcp_tools`), `used_source == Estimated`, `message_count == 0`.
2. Measured precedence: when `session.last_input_tokens()` is `Some(10_000)` and `last_output_tokens()` is `Some(500)`, `used_tokens == 10_500`, `used_source == Measured`, while `estimated_total_tokens` equals exact sum of the 7 buckets.
3. 7-bucket mutual exclusion:
   - User message with text + `ContentBlock::Image` puts text in `user_messages` and image (`1844`) ONLY in `images` (never in `user_messages`).
   - Assistant message with text + `Thinking` + `ToolUse` puts text + thinking in `assistant_messages` (`thinking_tokens` records thinking portion), and `ToolUse` in `tool_activity` (`count` increments per `ToolUse`).
   - `Role::Tool` `ToolResult` with text + nested `ContentBlock::Image` puts text in `tool_activity` and nested image ONLY in `images`.
   - `summarize_tools` classifies `mcp__*` into `mcp_tools` and others into `builtin_tools`.
   - Invariant assertion: sum of all 7 bucket `tokens` == `estimated_total_tokens`.
4. Edge cases:
   - `compact_threshold: Some(0)` normalizes to `None`, `remaining_to_compact == None`.
   - `used_tokens > context_window` saturates `remaining_to_window` to `0` and `remaining_to_compact` to `Some(0)`.
5. `ContextInspector`: `snapshot()` reflects live `Session` mutations and `update_metadata()` changes without holding nested locks.

- [ ] **Step 2: Export `context_status` in `yi-agent-rs/crates/yi-agent-core/src/lib.rs`**

Add `pub mod context_status;` after `pub mod token_estimate;` and re-export:
```rust
pub use context_status::{
    AssistantContextBucket, ContextBreakdown, ContextBucket, ContextInspector, ContextMetadata,
    ContextStatus, ContextUsageSource, compute_context_status, summarize_tools,
};
```

- [ ] **Step 3: Run `yi-agent-core` tests**

Run: `cd .worktrees/context-command/yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(context_status)'`
Expected: All `context_status` unit tests pass.

- [ ] **Step 4: Format and commit**

```bash
cd .worktrees/context-command/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-core/src/context_status.rs yi-agent-rs/crates/yi-agent-core/src/lib.rs
git commit -m "feat(core): add context_status snapshot computation and ContextInspector"
```

---

### Task 2: App-Server RPC `thread/context/read` & Metadata Sync (`yi-agent-app-server`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs` (after `ThreadStatus`, ~L1294)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs` (`ThreadSession`, ~L224)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs` (~L280-309)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs` (~L344-374)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs` (thread `inspector: Arc<ContextInspector>` into driver + 3 `apply_session_command` calls at L215, L1256, L1284)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/command.rs` (`apply_session_command` signature + sync in `SetModel`, `ReloadMcp`, `SetPreserveThinking`, `HotApplyImageLimit`)
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/context_read.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/content/mod.rs` (`mod context_read`, `owns()`, `handle()` pre-dispatch)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/mod.rs` (L74 baseline count `27` -> `28`)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread_methods_baseline.txt` (add `thread/context/read` in alphabetical order between `thread/compact` and `thread/delete`)
- Modify existing tests calling `apply_session_command` (`server/tests/turn.rs`, `server/tests/model_settings.rs`, `server/tests/thread_lifecycle.rs`)
- Generate: `desktop/src/lib/generated/ThreadContextStatus.ts` (and sub-struct `.ts` files via `export_bindings`)

**Interfaces:**
- Consumes: `yi_agent_core::context_status::{ContextInspector, ContextMetadata, ContextStatus, summarize_tools}`, `yi_agent_core::token_estimate::estimate_text_tokens`, `yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH`
- Produces:
  - RPC method `thread/context/read` accepting `{ threadId: string }` and returning `ThreadContextStatus`
  - Generated TS bindings in `desktop/src/lib/generated/ThreadContextStatus.ts` (and `ContextUsageSourceWire.ts`, `ContextBucketWire.ts`, `AssistantContextBucketWire.ts`, `ContextBreakdownWire.ts`)

- [ ] **Step 1: Add wire types in `protocol.rs` and regenerate ts-rs bindings**

Add `ContextUsageSourceWire`, `ContextBucketWire`, `AssistantContextBucketWire`, `ContextBreakdownWire`, `ThreadContextStatus` with `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]` and `#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]` (snake_case fields matching spec §3.1 + `is_cold: bool`), plus `ThreadContextStatus::from_core(status: yi_agent_core::ContextStatus, is_cold: bool) -> Self`.

- [ ] **Step 2: Add `build_context_metadata` helper and wire `ContextInspector` into `ThreadSession`, `start.rs`, `driver_resume.rs`, `turn_driver.rs`, `command.rs`**

1. Create a small helper (in `server/turn/command.rs` or `session.rs`) `build_context_metadata(cfg: &RuntimeConfig, agent: &yi_agent_core::Agent) -> ContextMetadata`:
   - `context_window = cfg.model_context_length.filter(|&v| v > 0).unwrap_or(FALLBACK_MODEL_CONTEXT_LENGTH)`
   - `context_window_is_default = cfg.model_context_length.filter(|&v| v > 0).is_none()`
   - `compact_threshold = agent.config().compact_threshold.filter(|&v| v > 0)`
   - `compact_ratio = Some(cfg.compact_ratio)`
   - `request_max_images = agent.config().request_max_images.map(|v| v as u32)`
   - `preserve_thinking = agent.config().preserve_thinking`
   - `system_prompt_tokens = agent.config().system_prompt.as_deref().map(estimate_text_tokens).unwrap_or(0) as u32`
   - `(builtin_tools, mcp_tools) = summarize_tools(&agent.tools().schemas())`
2. Add `pub context_inspector: Arc<yi_agent_core::ContextInspector>` to `ThreadSession`.
3. In `start.rs` and `driver_resume.rs`, construct `let context_inspector = Arc::new(ContextInspector::new(agent.session_handle(), build_context_metadata(cfg, &agent)));`, pass a clone into `spawn_turn_driver` and store one on `ThreadSession`.
4. Extend `apply_session_command` to accept `inspector: Option<&Arc<ContextInspector>>` (using `Option` keeps existing unit tests concise while driver always passes `Some(&inspector)`):
   - `SetModel` (after `agent = rebuilt;`): update `model`, `context_window`, `context_window_is_default`, `compact_threshold`, `compact_ratio`, `request_max_images`.
   - `ReloadMcp` (after `agent = rebuilt;`): recompute `(builtin_tools, mcp_tools)` from `agent.tools().schemas()`.
   - `SetPreserveThinking` (after `persist_and_finish_turn`): update `preserve_thinking = preserve`.
   - `HotApplyImageLimit` (after `agent = rebuilt;`): update `request_max_images = Some(max_images)`.

- [ ] **Step 3: Implement `rpc/thread/content/context_read.rs` and wire routing + baseline**

In `context_read.rs`:
1. `require_thread_id` + `require_known_thread` (same guard as `diff_read.rs`).
2. **Active thread path** (`state.threads.get(&thread_id)`):
   - If `state.live_settings` is `Some(binding)`, refresh live `compact_ratio` / `compact_threshold` (using current `context_window`) and latest system prompt tokens into `inspector` if available.
   - Call `let status = session.context_inspector.snapshot();` and return `ThreadContextStatus::from_core(status, false)`.
3. **Cold thread path** (not in `state.threads`):
   - Resolve `store` via `store_lookup`, then `tokio::task::spawn_blocking` to call `store.load(&thread_id)`.
   - Resolve effective `RuntimeConfig` using `load_catalog_from(models_path)` + `resolve_effective(cfg, &catalog, loaded.meta.model_ref.as_deref())`.
   - Build `Session::from_messages(loaded.messages)` (no `last_input_tokens` -> `used_source = Estimated`).
   - Estimate system prompt for `loaded.meta.cwd` via `yi_agent_runtime::bootstrap::build_system_prompt(&effective, &cwd_path)` (or `resolve_system_prompt`), `builtin_tools = 0`, `mcp_tools = 0`.
   - Compute `compute_context_status(&session, &metadata)` and return `ThreadContextStatus::from_core(status, true)`.
4. Register `context_read` in `rpc/thread/content/mod.rs` (`mod`, `owns()`, `handle()`), add `thread/context/read` to `rpc/thread_methods_baseline.txt`, update `rpc/thread/mod.rs` assertion `27` -> `28`.

- [ ] **Step 4: Add integration/unit tests in `yi-agent-app-server`**

Add tests covering:
- Active thread `thread/context/read` returns `is_cold: false`, accurate breakdown and live metadata.
- Cold persisted thread `thread/context/read` returns `is_cold: true`, `used_source: Estimated`, persisted messages counted.
- Unknown thread returns error.
- `apply_session_command` for `SetModel`, `ReloadMcp`, `SetPreserveThinking`, `HotApplyImageLimit` updates `ContextInspector` metadata.
- Regenerate bindings and verify:
  ```bash
  cd .worktrees/context-command/yi-agent-rs
  cargo nextest run --all-features -p yi-agent-app-server export_bindings
  cargo nextest run --all-features -p yi-agent-app-server -E 'test(context_read) | test(owns_coverage)'
  ```

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/context-command/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server desktop/src/lib/generated
git commit -m "feat(app-server): add thread/context/read RPC and ContextInspector sync"
```

---

### Task 3: TUI `/context` Command & Renderer (`yi-agent`)

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/context.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` (add `pub mod context;`)
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` (add `SlashCommand::Context`, update `control_spec`, `name`, `description`, `all`, and existing catalog assertions)
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs` (thread `Option<Arc<ContextInspector>>` through `run_tui` -> `run_loop_with_side` -> `RuntimeContext` -> `execute_slash_command`; handle `SlashCommand::Context`)
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs` (create `Arc<ContextInspector>` at agent assembly ~L3841, pass to `run_tui`, update on `SetModel` / `McpReload` / `McpRefresh`)

**Interfaces:**
- Consumes: `yi_agent_core::context_status::{ContextInspector, ContextMetadata, ContextStatus, ContextUsageSource, summarize_tools}`, `yi_agent_core::token_estimate::estimate_text_tokens`, `yi_agent_runtime::live_settings::binding::FALLBACK_MODEL_CONTEXT_LENGTH`, `super::statusbar::format_thousands`
- Produces:
  - `pub fn render_context_status(status: &ContextStatus) -> String` in `tui/context.rs`
  - `SlashCommand::Context` in `tui/slash.rs`

- [ ] **Step 1: Implement `tui/context.rs` with unit tests**

Create `yi-agent-rs/crates/yi-agent/src/tui/context.rs`:
- `render_context_status(status: &ContextStatus) -> String`:
  - Title: `上下文状态` + source tag (`实测` / `估算`) + default window tag (`默认窗口` if `context_window_is_default`).
  - 20-char ASCII progress bar (`█` / `░`), clamped to 20 chars when > 100%, showing real percentage and `used / window`.
  - Auto-compact status line: remaining to compact + remaining to window, or warning if `used >= compact_threshold`, or `自动压缩已关闭`.
  - Markdown table with 7 rows (`分类 | 数量 | 估算 Token | 占比`): System Prompt, 内置工具, MCP 工具, 用户消息, 助手消息 (append `(含 thinking X)` if `thinking_tokens > 0`), 工具调用与结果, 图片, plus bold `估算总计` row.
  - Policy summary line: 模型、自动压缩阈值（含比例 % 或「已关闭」）、图片上限（`当前 N / 上限 M 张` 或 `当前 N 张`）、保留思考（开/关）、消息总数.
- Unit tests: normal measured state, empty session estimated baseline, auto-compact disabled (`None`), over-window (>100%) saturation, assistant thinking annotation.

- [ ] **Step 2: Add `SlashCommand::Context` in `tui/slash.rs` and update catalog tests**

- Add `Context` variant to `SlashCommand` (after `Config`).
- Add to `control_spec()` local `return None` list, `name() => "context"`, `description() => "查看当前上下文占用与组成"`, `all()` after `Config`.
- Update any exact-list assertions in `slash.rs` tests and add test verifying `/context` parses, completes, and appears in `/help`.

- [ ] **Step 3: Wire `ContextInspector` into `tui/app.rs` and `main.rs`**

- Add `context_inspector: Option<Arc<yi_agent_core::ContextInspector>>` to `run_tui`, `run_loop_with_side`, `RuntimeContext`, and `execute_slash_command` (keeping `Option` so existing TUI unit tests pass `None` cleanly with minimal churn).
- In `execute_slash_command`:
  ```rust
  SlashCommand::Context => {
      if args.is_some() {
          history.push(
              HistoryCell::Separator {
                  label: Some("用法: /context".to_string()),
              },
              width,
          );
      } else if let Some(inspector) = context_inspector {
          // Refresh live compact ratio/threshold if live settings exist
          if let Some(live) = &config.live {
              let view = live.view();
              inspector.update_metadata(|m| {
                  let ratio = view.compact_ratio;
                  m.compact_ratio = Some(ratio);
                  m.compact_threshold = (ratio > 0).then(|| m.context_window.saturating_mul(ratio) / 100);
              });
          }
          let status = inspector.snapshot();
          let text = crate::tui::context::render_context_status(&status);
          history.push(HistoryCell::Markdown { text }, width);
      } else {
          history.push(
              HistoryCell::Separator {
                  label: Some("当前会话暂无法读取上下文状态".to_string()),
              },
              width,
          );
      }
      KeyOutcome::None
  }
  ```
- In `main.rs`: create `Arc<ContextInspector>` at ~L3841, pass `Some(Arc::clone(&context_inspector))` to `run_tui`, and update metadata in `DriverControl::SetModel`, `DriverControl::McpReload`, and `DriverControl::McpRefresh`.
- Add TUI unit test verifying `/context` renders Markdown cell even while `is_running == true` and `/context extra` prints `用法: /context`.

- [ ] **Step 4: Run `yi-agent` TUI tests**

Run: `cd .worktrees/context-command/yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(context) | test(slash)'`
Expected: All pass.

- [ ] **Step 5: Format and commit**

```bash
cd .worktrees/context-command/yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent
git commit -m "feat(tui): add /context slash command and markdown renderer"
```

---

### Task 4: Desktop `/context` Command & `ContextCard` (`desktop/`)

**Files:**
- Modify: `desktop/src/lib/protocol.ts` (re-export `ThreadContextStatus`, `ContextUsageSourceWire`, `ContextBucketWire`, `AssistantContextBucketWire`, `ContextBreakdownWire`)
- Modify: `desktop/src/lib/slash.ts` (add `context` to `SLASH_COMMANDS` with `availableDuringTurn: true`, add `"context"` to `HELP_GROUPS` 状态 group)
- Modify: `desktop/src/lib/sideCommands.ts` (add `"context"` to `SIDE_SAFE_COMMANDS`)
- Modify: `desktop/src/lib/session.ts` (add `context` variant to `NoticeBody` and `context: true` to `CARD_KINDS`)
- Create: `desktop/src/components/ContextCard.tsx`
- Create: `desktop/src/components/ContextCard.test.tsx`
- Modify: `desktop/src/components/ChatView.tsx` (import & render `ContextCard` in exhaustive `switch`)
- Modify: `desktop/src/App.tsx` (handle `case "context"` calling `thread/context/read`)
- Update tests: `desktop/src/lib/slash.test.ts`, `desktop/src/lib/sideCommands.test.ts`, `desktop/src/components/ChatView.test.tsx`, `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `ThreadContextStatus` from `desktop/src/lib/generated/ThreadContextStatus.ts` (produced by Task 2)
- Produces: `<ContextCard data={ThreadContextStatus | null} error={string | null} />` and `/context` slash command dispatch.

- [ ] **Step 1: Wire protocol, slash catalog, sideCommands, and session `NoticeBody`**

1. Re-export `ThreadContextStatus` and sub-types in `desktop/src/lib/protocol.ts`.
2. Add `context` to `SLASH_COMMANDS` (after `usage`, `availableDuringTurn: true`) and `HELP_GROUPS` (`["config", "usage", "context"]`) in `desktop/src/lib/slash.ts`.
3. Add `"context"` to `SIDE_SAFE_COMMANDS` in `desktop/src/lib/sideCommands.ts`.
4. Add `| { kind: "context"; data: ThreadContextStatus | null; error: string | null }` to `NoticeBody` and `context: true` to `CARD_KINDS` in `desktop/src/lib/session.ts`.

- [ ] **Step 2: Create `desktop/src/components/ContextCard.tsx`**

Match `UsageCard` / `ConfigCard` container (`data-testid="context-card"`, `my-2 self-stretch rounded-lg border border-line-strong bg-surface px-3 py-2 text-sm`):
- Error state: `读取上下文状态失败: ${error}` (`text-red-300`).
- Header: `上下文状态` + badges (`实测` / `估算`, optional `历史快照` when `is_cold`).
- Overview:
  - Main line: `${thousands(used_tokens)} / ${thousands(context_window)} (${pct.toFixed(1)}%)` (warn color if `pct >= 100`, optional `默认窗口` suffix when `context_window_is_default`).
  - Segmented horizontal bar (`h-2 rounded-full bg-surface-muted overflow-hidden relative`): 7 colored segments proportional to `breakdown` over `estimated_total_tokens` scaled by `Math.min(used_tokens / context_window, 1)`, plus a vertical threshold tick at `(compact_threshold / context_window) * 100%` when enabled and `< context_window`.
  - Headroom line: remaining to compact + remaining to window, or auto-compact imminent notice, or `自动压缩已关闭`.
- Breakdown list: 7 aligned rows (color dot + label, count, `thousands(tokens)`, percentage of `estimated_total_tokens`), with assistant row annotating `含 thinking X` when `thinking_tokens > 0`.
- Policy summary footer: 模型、自动压缩阈值（含比例 % 或「已关闭」）、图片上限（`当前 N / 上限 M 张` 或 `当前 N 张`）、保留思考（开/关）、消息总数.

- [ ] **Step 3: Wire `ChatView.tsx` and `App.tsx`**

1. In `ChatView.tsx`: add `case "context": return <ContextCard data={body.data} error={body.error} />;`.
2. In `App.tsx` `onSlashCommand`:
   ```ts
   case "context":
     try {
       const data = await c.request<ThreadContextStatus>(
         "thread/context/read",
         { threadId: id },
       );
       session.noticeBody({ kind: "context", data, error: null });
     } catch (e) {
       accepted = false;
       session.noticeBody({
         kind: "context",
         data: null,
         error: formatError(e),
       });
     }
     break;
   ```

- [ ] **Step 4: Write/update Vitest tests and verify**

- Create `desktop/src/components/ContextCard.test.tsx` covering: normal measured view + threshold tick, estimated empty session + default window badge, cold snapshot badge, compact disabled, over-100% warning, thinking annotation, error state.
- Update `slash.test.ts`, `sideCommands.test.ts`, `ChatView.test.tsx`, `App.test.tsx` (including running `/context` during an active turn).
- Run: `cd .worktrees/context-command/desktop && npm test && npm run build`
- Expected: All Vitest tests pass and Vite build succeeds.

- [ ] **Step 5: Commit**

```bash
cd .worktrees/context-command
git add desktop
git commit -m "feat(desktop): add /context slash command and ContextCard"
```

---

### Task 5: Progress Docs, Visual Check & Full CI Gate

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/yi-agent-tui.md`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Update `docs/project-management/` module docs and `README.md` counts**

Record `[x]` items with exact verifiable file:line / command criteria in each of the 4 module files and update the 4 completion counts + spec link in `docs/project-management/README.md`.

- [ ] **Step 2: Commit docs**

```bash
cd .worktrees/context-command
git add docs/project-management
git commit -m "docs: record /context command progress across core, app-server, tui, and desktop"
```

- [ ] **Step 3: Run full CI gate in worktree**

```bash
cd .worktrees/context-command/yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npm test && npm run build
```
Expected: All 24 `just ci` gates pass, desktop tests & build pass.
