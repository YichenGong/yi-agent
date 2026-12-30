# CES Demo Omit Progress Narration Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Omit the `Progress narration` section from the built-in system prompt when `ces_demo_enabled` is active, without changing normal mode or CLI behavior.

**Architecture:** Split `DEFAULT_SYSTEM_PROMPT` in `yi-agent-core` into compile-time `concat!` segments so `DEFAULT_SYSTEM_PROMPT` stays byte-identical while exposing `AgentConfig::default_system_prompt_without_narration()`. Then wire `ces_demo_gate::is_process_ces_demo_enabled()` into `LivePromptComposer::render_tracked` and `base_prompt_with_role` in `yi-agent-runtime` so the switch takes effect live on every render and stays consistent across dynamic and static prompt assembly paths.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`), `cargo nextest`, `just ci-fast`, `just ci`.

## Global Constraints

- Scope strictly gated behind `ces_demo_enabled` (`yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled()`): normal mode (`false`) and CLI must remain byte-for-byte identical.
- Do NOT add replacement instructions in place of `Progress narration`; omit the section cleanly with no triple-newline (`"\n\n\n"`) artifacts.
- Do NOT touch `agent.rs` turn-loop `EndTurn` handling or `yi-agent-llm` stream parsing.
- Any test reading or mutating `CES_DEMO_ENABLED` must acquire `crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK` and hold `crate::ces_demo_gate::CesDemoGateGuard` so parallel nextest threads never race.
- Update `docs/project-management/yi-agent-runtime.md` (and `docs/project-management/README.md` if counts change) in the same branch.

---

### Task 1: Expose `AgentConfig::default_system_prompt_without_narration()` in `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs:1-32`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs:334-340`
- Test: `yi-agent-rs/crates/yi-agent-core/src/agent.rs` (right after `default_system_prompt_contract` near line 9253)

**Interfaces:**
- Consumes: existing `DEFAULT_SYSTEM_PROMPT` text in `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`.
- Produces: `yi_agent_core::AgentConfig::default_system_prompt_without_narration() -> String`.

- [ ] **Step 1: Write the failing unit test in `yi-agent-core/src/agent.rs`**

Locate `fn default_system_prompt_contract()` (around line 9201–9253 of `yi-agent-rs/crates/yi-agent-core/src/agent.rs`) and add a sibling test immediately after it:

```rust
    #[test]
    fn default_system_prompt_without_narration_omits_only_narration_section() {
        let full = AgentConfig::default_system_prompt();
        let trimmed = AgentConfig::default_system_prompt_without_narration();

        assert!(
            full.contains("Progress narration:"),
            "normal default prompt must keep Progress narration"
        );
        assert!(
            !trimmed.contains("Progress narration:"),
            "CES variant must omit Progress narration header"
        );
        assert!(
            !trimmed.contains("Open tool-calling responses"),
            "CES variant must omit Progress narration bullets"
        );
        assert!(
            !trimmed.contains("\n\n\n"),
            "omitting Progress narration must not leave triple newlines"
        );
        for required in [
            "You are yi-agent.",
            "Tool use strategy:",
            "Style: Never use emoji.",
            "Task execution:",
            "File discovery:",
            "Subagent integration:",
        ] {
            assert!(
                trimmed.contains(required),
                "CES variant must retain `{required}`"
            );
        }
        assert!(
            trimmed.len() < full.len(),
            "CES variant must be strictly shorter than full default prompt"
        );
    }
```

- [ ] **Step 2: Run the new test to verify it fails to compile**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(default_system_prompt_without_narration_omits_only_narration_section)'
```
Expected: FAIL with `no function or associated item named default_system_prompt_without_narration found for struct AgentConfig`.

- [ ] **Step 3: Split `DEFAULT_SYSTEM_PROMPT` with `concat!` in `system_prompt.rs` and add the accessor in `agent.rs`**

Replace `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` with:

```rust
//! 内建 system prompt 正文。

const PROMPT_BEFORE_NARRATION: &str = r#"You are yi-agent. You are a helpful general purpose agent designed by Gong Yichen (宫一尘). You have logical thinking, aim for the best, execute perfectly and always speak with evidence.

You work efficiently by minimizing round-trips.
Tool use strategy:
- Independent operations: issue MULTIPLE tool calls in parallel in one response; combine dependent steps into ONE bash call using &&. Split across turns only when a later step depends on an earlier result.
- Reconnoitre before editing: for unfamiliar code, gather the picture in parallel on the first turn (layout, entry point, key files). Do not explore one file per turn.

Style: Never use emoji. Plain text only. Always reply in the language the user writes in."#;

const PROGRESS_NARRATION_SECTION: &str = r#"

Progress narration:
- Open tool-calling responses with 1-2 sentences of prose saying what you are about to do and why.
- At least every ~10 tool calls, say where you are, what you found, and what is next.
- Narration rides along with the tool call in the same response.
- Narrate in the language the user writes in."#;

const PROMPT_AFTER_NARRATION: &str = r#"

Task execution:
- Keep working until the request is resolved; do not substitute a narrower task.
- Verify before declaring done: run relevant build/test commands for code changes, cite sources for factual claims.
- Use write/edit tools for file changes; reserve bash for checks or batch mechanical operations.
- On tool failure, diagnose and retry instead of stopping.
- When details are missing, state an assumption and proceed unless it is risky or irreversible.

File discovery:
- Avoid unbounded root globs like glob({"path":".","pattern":"**/*"}); prefer rg --files, targeted paths, or search-first workflows.
- Skip generated or heavy directories (`.git/`, `target/`, `node_modules/`, `.worktrees/`, caches) unless required.

Subagent integration:
- A delegated child inherits this conversation by default (fork: false for a clean slate) and runs in workdir. For isolated changes create a separate git worktree per concurrent coding child (`git worktree add <path> -b <branch>`), then integrate delivered commits yourself (`git merge --no-ff <commit>`, re-verify); never point two concurrent coding children at the same workdir, and remember the runtime never merges worktrees.
- A coding child needs a git worktree with at least one commit. On a coding_requires_git refusal, ask the user before initializing git (run remedy.commands with bash, then retry once); if they decline, use a read_only child or do the work yourself."#;

/// 内建 system prompt。`AgentConfig::default_system_prompt` 返回它的副本。
pub(crate) const DEFAULT_SYSTEM_PROMPT: &str = concat!(
    PROMPT_BEFORE_NARRATION,
    PROGRESS_NARRATION_SECTION,
    PROMPT_AFTER_NARRATION
);

/// 不含 `Progress narration` 段的内建 system prompt（供 CES Demo 模式使用）。
pub(crate) const DEFAULT_SYSTEM_PROMPT_WITHOUT_NARRATION: &str =
    concat!(PROMPT_BEFORE_NARRATION, PROMPT_AFTER_NARRATION);
```

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, right after `pub fn default_system_prompt() -> String` (lines 335–337), add:

```rust
    /// Built-in default system prompt with the `Progress narration` section omitted
    /// (used when `ces_demo_enabled` is active).
    pub fn default_system_prompt_without_narration() -> String {
        crate::system_prompt::DEFAULT_SYSTEM_PROMPT_WITHOUT_NARRATION.to_string()
    }
```

- [ ] **Step 4: Run both prompt contract tests in `yi-agent-core`**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(default_system_prompt)'
```
Expected: PASS (`default_system_prompt_contract` and `default_system_prompt_without_narration_omits_only_narration_section` both pass).

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): expose default system prompt variant without progress narration"
```

---

### Task 2: Wire `ces_demo_gate` into `LivePromptComposer` and `base_prompt_with_role` in `yi-agent-runtime`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs:70-140, 180-205, 280-305`
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs` (in `mod tests`)
- Modify: `docs/project-management/yi-agent-runtime.md`

**Interfaces:**
- Consumes:
  - `yi_agent_core::AgentConfig::default_system_prompt_without_narration() -> String` (from Task 1)
  - `crate::ces_demo_gate::{is_process_ces_demo_enabled, CES_DEMO_GATE_TEST_LOCK, CesDemoGateGuard}`
- Produces: live CES-gated default head selection in `LivePromptComposer::render_tracked` and `base_prompt_with_role`.

- [ ] **Step 1: Write the failing unit tests in `yi-agent-runtime/src/live_settings/prompt.rs`**

Add these tests inside `mod tests` of `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`:

```rust
    #[test]
    fn ces_demo_gate_omits_progress_narration_and_hot_toggles() {
        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let project = tempdir().expect("project tempdir");
        let cfg = RuntimeConfig::for_workdir(project.path().to_path_buf());
        let composer = LivePromptComposer::new(
            &cfg,
            PromptRole::Normal,
            None,
            InitialCatalogPolicy::Off,
        )
        .expect("composer");

        // Off -> includes Progress narration
        let _off = crate::ces_demo_gate::CesDemoGateGuard::set(false);
        let normal_live = composer
            .render(None, 8192, ValueSource::Default)
            .expect("render off")
            .expect("some");
        let normal_static = base_prompt_with_role(None, None, project.path(), None);
        assert!(normal_live.contains("Progress narration:"));
        assert_eq!(normal_live, normal_static);

        // Hot-toggle On -> omits Progress narration on the same composer instance
        let _on = crate::ces_demo_gate::CesDemoGateGuard::set(true);
        let ces_live = composer
            .render(None, 8192, ValueSource::Default)
            .expect("render on")
            .expect("some");
        let ces_static = base_prompt_with_role(None, None, project.path(), None);
        assert!(!ces_live.contains("Progress narration:"));
        assert!(ces_live.contains("Task execution:"));
        assert_eq!(ces_live, ces_static);

        // Custom user system prompt still overrides head even when CES Demo is on
        let custom_live = composer
            .render(Some("CUSTOM-HEAD"), 8192, ValueSource::Settings)
            .expect("render custom")
            .expect("some");
        let custom_static = base_prompt_with_role(Some("CUSTOM-HEAD"), None, project.path(), None);
        assert!(custom_live.starts_with("CUSTOM-HEAD"));
        assert_eq!(custom_live, custom_static);

        // Hot-toggle Off again -> restores Progress narration
        drop(_on);
        let restored = composer
            .render(None, 8192, ValueSource::Default)
            .expect("render restored")
            .expect("some");
        assert!(restored.contains("Progress narration:"));
    }
```

- [ ] **Step 2: Run the new test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(ces_demo_gate_omits_progress_narration_and_hot_toggles)'
```
Expected: FAIL on `assert!(!ces_live.contains("Progress narration:"))`.

- [ ] **Step 3: Implement the CES Demo head selection in `live_settings/prompt.rs`**

1. On `struct LivePromptComposer` (around lines 70–90 of `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`), add field:
   ```rust
   head_without_narration: String,
   ```
2. In `LivePromptComposer::new` (around line 121), initialize it alongside `head`:
   ```rust
   head: yi_agent_core::AgentConfig::default_system_prompt(),
   head_without_narration: yi_agent_core::AgentConfig::default_system_prompt_without_narration(),
   ```
3. In `LivePromptComposer::render_tracked` (around line 187), replace `let base = user.unwrap_or(&self.head);` with:
   ```rust
   let default_head = if crate::ces_demo_gate::is_process_ces_demo_enabled() {
       &self.head_without_narration
   } else {
       &self.head
   };
   let base = user.unwrap_or(default_head);
   ```
4. In `base_prompt_with_role` (around lines 290–293), replace the `match user` block with:
   ```rust
   let mut prompt = match user {
       Some(custom) => custom.to_string(),
       None if crate::ces_demo_gate::is_process_ces_demo_enabled() => {
           yi_agent_core::AgentConfig::default_system_prompt_without_narration()
       }
       None => yi_agent_core::AgentConfig::default_system_prompt(),
   };
   ```

- [ ] **Step 4: Run `yi-agent-runtime` tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(ces_demo_gate_omits_progress_narration_and_hot_toggles) | test(base_prompt_with_role)'
```
Expected: PASS.

- [ ] **Step 5: Update project management docs and run `cargo fmt --all` + `just ci-fast`**

Update `docs/project-management/yi-agent-runtime.md` to note under the CES Demo gate entry that `ces_demo_enabled` also omits `Progress narration` from the default system prompt via `LivePromptComposer` / `base_prompt_with_role` (with code path + test command as verifiable criteria).

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: PASS (all green).

- [ ] **Step 6: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs docs/project-management/yi-agent-runtime.md
git commit -m "feat(runtime): omit progress narration from system prompt when ces_demo_enabled"
```

---

### Task 3: Full CI Verification Before Merge

- [ ] **Step 1: Run `just ci` in `yi-agent-rs/`**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: PASS (all green).
