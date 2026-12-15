# Remove TUI `--demo-4k` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Completely remove the `--demo-4k` CLI flag, TUI chat-only mode wiring, `yi_agent_core::AgentConfig.shared_context_budget` clamping mechanism, their unit tests, and the obsolete `--demo-4k` spec/plan docs without affecting any other functionality.

**Architecture:** The `--demo-4k` feature was introduced in commits `23391207..8642f203` across 4 Rust files (`agent.rs`, `compact.rs`, `config.rs`, `main.rs`) and 2 docs files, and no subsequent commits on `main` touched those 4 Rust files. Removing it cleanly restores each crate layer in bottom-up dependency order (`yi-agent-core` -> `yi-agent` -> obsolete docs), verifying each layer compiles and passes tests before moving on, then running full CI verification.

**Tech Stack:** Rust workspace (`yi-agent-rs`), `clap`, `just`, `cargo nextest`, `git`.

## Global Constraints

- **Worktree isolation:** Never edit or commit directly on `main`. All changes happen in `.worktrees/remove-demo-4k` on branch `refactor/remove-demo-4k`.
- **Exact restoration:** After Tasks 1 and 2, the 4 Rust files (`agent.rs`, `compact.rs`, `config.rs`, `main.rs`) must have zero diff against commit `23391207`.
- **Test runner:** Always run `yi-agent` tests via `just test-crate` / `just test-affected` / `just ci` (which use `cargo nextest`), and use sufficient command timeout (`>= 600s` for build/test runs).
- **Formatting & CI:** Run `cargo fmt --all` before committing and verify `just ci` passes before merging to `main`.
- **Commit style:** Conventional commits (`refactor(core): ...`, `refactor(cli): ...`, `docs: ...`), concise first line (`<= 72` chars), no `Co-Authored-By` trailer.

---

### Task 1: Remove `shared_context_budget` from `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/compact.rs`

**Dependencies:**
- Consumes: none
- Produces: `yi-agent-core` restored to pre-`--demo-4k` state (`23391207`)

- [ ] **Step 1: Remove `shared_context_budget` field, constants, helper, clamping, and tests in `agent.rs`**

In `.worktrees/remove-demo-4k/yi-agent-rs/crates/yi-agent-core/src/agent.rs`:
1. Delete `pub shared_context_budget: Option<u32>` (lines 224-231), `SHARED_BUDGET_SAFETY_MARGIN`, `SHARED_BUDGET_MIN_OUTPUT_TOKENS`, and `clamp_max_tokens_for_shared_budget` (lines 234-252).
2. Delete `shared_context_budget: None,` from `impl Default for AgentConfig` (line 297).
3. In `prepare_think_request` (line 1926), change `let mut request = ProviderRequest {` back to `let request = ProviderRequest {` and delete the `if let Some(budget) = effective.shared_context_budget { ... }` block (lines 1937-1943).
4. Change `pub(crate) fn estimate_prefill_tokens(` back to `fn estimate_prefill_tokens(` (line 3418).
5. Delete `shared_context_budget: None,` in the `AgentConfig` struct-literal test (line 8348).
6. Delete unit tests `shared_context_budget_clamps_max_tokens` and `shared_context_budget_applies_to_think_request` (lines 10045-10114).

- [ ] **Step 2: Remove `shared_context_budget` clamping and test in `compact.rs`**

In `.worktrees/remove-demo-4k/yi-agent-rs/crates/yi-agent-core/src/compact.rs`:
1. In `compact_session_with_budgets` (lines 497-513), replace the `summary_request` local + `if let Some(budget) = config.shared_context_budget` block with the original inline call:

```rust
    let response = provider
        .call(ProviderRequest {
            model: config.model.clone(),
            system: None,
            messages: vec![Message::user(build_summary_prompt(session.messages()))],
            tools: vec![],
            params: config.gen_params.clone(),
        })
        .await
        .map_err(AgentError::Provider)?;
```

2. Delete unit test `compact_session_clamps_max_tokens_under_shared_context_budget` (lines 1201-1257).

- [ ] **Step 3: Verify `yi-agent-core` diff and run crate tests**

Run:
```bash
cd .worktrees/remove-demo-4k && \
  git diff 23391207 -- yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/compact.rs && \
  cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-core
```
Expected: `git diff 23391207` outputs nothing; `just test-crate yi-agent-core` exits 0 with all tests passing.

- [ ] **Step 4: Commit Task 1**

```bash
cd .worktrees/remove-demo-4k && \
  git add yi-agent-rs/crates/yi-agent-core/src/agent.rs yi-agent-rs/crates/yi-agent-core/src/compact.rs && \
  git commit -m "refactor(core): remove shared_context_budget clamping"
```

---

### Task 2: Remove `--demo-4k` Flag and TUI Wiring from `yi-agent`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Dependencies:**
- Consumes: Task 1 (`AgentConfig.shared_context_budget` removed)
- Produces: `yi-agent` binary restored to pre-`--demo-4k` state (`23391207`)

- [ ] **Step 1: Remove `Cli.demo_4k` and its CLI parsing test in `config.rs`**

In `.worktrees/remove-demo-4k/yi-agent-rs/crates/yi-agent/src/config.rs`:
1. Delete the doc comment and `#[arg(long = "demo-4k")] pub demo_4k: bool,` field (lines 113-115).
2. Delete unit test `cli_parses_demo_4k_flag_for_tui_and_resume_and_fork` (lines 1050-1067).

- [ ] **Step 2: Remove all `--demo-4k` constants, helpers, TUI branches, and tests in `main.rs`**

In `.worktrees/remove-demo-4k/yi-agent-rs/crates/yi-agent/src/main.rs`:
1. Delete constants `DEMO_4K_CONTEXT_LENGTH`, `DEMO_4K_COMPACT_RATIO`, `DEMO_4K_COMPACT_USER_BUDGET_TOKENS`, `DEMO_4K_COMPACT_TOOL_BUDGET_TOKENS`, `DEMO_4K_SYSTEM_PROMPT` and functions `validate_demo_4k_command`, `apply_demo_4k_config`, `demo_4k_system_prompt`, `build_demo_4k_tui_setup` (lines 36-94).
2. In `main()` (line 98), delete `validate_demo_4k_command(&cli)?;`.
3. In `run_agent_with_seed`:
   - Change `let (mut config, restored_model_ref, restored_effort)` back to `let (config, restored_model_ref, restored_effort)` and delete `apply_demo_4k_config(&mut config, &cli);` (lines 1856-1863).
   - Remove the `if cli.demo_4k { ... } else { ... }` wrapper around tool/prompt/MCP/agent_config/live_settings setup (lines 1890-2002), keeping only the `else` body unindented, and pass `prompt.catalog` directly to `run_tui_agent` (line 2016).
4. In `LiveRebuild::apply_selection` (lines 2794-2796), delete:
   ```rust
   if self.config.shared_context_budget.is_some() {
       self.config.shared_context_budget = effective.model_context_length;
   }
   ```
5. In `run_tui_agent`:
   - Remove the `if !cli.demo_4k { ... }` wrapper and comment around `match attach_tui_runtime(...)` (lines 3384-3503).
   - Delete `if cli.demo_4k { continue; }` in `DriverControl::McpReload` (lines 3682-3684) and `DriverControl::McpRefresh` (lines 3710-3712).
   - In `DriverControl::SetModel` (lines 3737-3742), change `let mut effective = ...` back to `let effective = ...` and delete `apply_demo_4k_config(&mut effective, &cli);`.
   - In the turn-boundary MCP auto-reload check (lines 3917-3919), restore:
     ```rust
     if mcp_for_driver.needs_reload(&driver_workdir, yi_agent_mcp::now_unix())
         || mcp_for_driver.needs_registry_refresh(&current_tools)
     ```
6. Delete the 5 unit tests at the end of `mod tests` (lines 7557-7709):
   - `demo_4k_command_validation_accepts_tui_and_rejects_other_subcommands`
   - `demo_4k_config_sets_shared_4096_defaults_and_respects_explicit_flags`
   - `demo_4k_system_prompt_is_minimal_and_honors_override`
   - `demo_4k_tui_agent_config_has_zero_tools_minimal_prompt_and_4k_budget`
   - `demo_4k_model_switch_keeps_4096_shared_budget_and_threshold`

- [ ] **Step 3: Verify `yi-agent` diff and run crate tests**

Run:
```bash
cd .worktrees/remove-demo-4k && \
  git diff 23391207 -- yi-agent-rs/crates/yi-agent/src/config.rs yi-agent-rs/crates/yi-agent/src/main.rs && \
  cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent
```
Expected: `git diff 23391207` outputs nothing; `just test-crate yi-agent` exits 0 with all tests passing.

- [ ] **Step 4: Commit Task 2**

```bash
cd .worktrees/remove-demo-4k && \
  git add yi-agent-rs/crates/yi-agent/src/config.rs yi-agent-rs/crates/yi-agent/src/main.rs && \
  git commit -m "refactor(cli): remove --demo-4k flag and TUI chat-only mode"
```

---

### Task 3: Remove Obsolete `--demo-4k` Docs and Run Full Verification

**Files:**
- Delete: `docs/superpowers/specs/2026-12-15-tui-demo-4k-design.md`
- Delete: `docs/superpowers/plans/2026-12-15-tui-demo-4k.md`

**Dependencies:**
- Consumes: Tasks 1 and 2
- Produces: Clean worktree with zero `--demo-4k` / `shared_context_budget` references and green CI

- [ ] **Step 1: Delete obsolete `--demo-4k` spec and plan docs**

```bash
cd .worktrees/remove-demo-4k && \
  git rm docs/superpowers/specs/2026-12-15-tui-demo-4k-design.md \
         docs/superpowers/plans/2026-12-15-tui-demo-4k.md && \
  git commit -m "docs: remove obsolete --demo-4k spec and plan"
```

- [ ] **Step 2: Run residual-reference scan and CLI smoke check**

```bash
cd .worktrees/remove-demo-4k && \
  ! rg -n "demo_4k|demo-4k|DEMO_4K|shared_context_budget" yi-agent-rs/ && \
  cd yi-agent-rs && \
  (! cargo run -p yi-agent -- --demo-4k 2>&1 | grep -q "only supported in interactive TUI") && \
  (! cargo run -p yi-agent -- --help | grep -q "demo-4k")
```
Expected:
- `rg` finds 0 matches in `yi-agent-rs/`.
- `yi-agent --demo-4k` fails with clap's unexpected argument error (not the old custom validation message).
- `yi-agent --help` does not list `--demo-4k`.

- [ ] **Step 3: Run full `just ci` gate in worktree**

```bash
cd .worktrees/remove-demo-4k/yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 CI gates pass (exit 0).

- [ ] **Step 4: Handoff to `finishing-a-development-branch`**

Once `just ci` is green, merge `refactor/remove-demo-4k` back into `main` via `git merge --no-ff refactor/remove-demo-4k`, re-run `just ci` on `main`, remove `.worktrees/remove-demo-4k` and branch `refactor/remove-demo-4k`, and remind the user to run `./scripts/rebuild.sh cli` if they want the locally installed global `yi-agent` binary refreshed.
