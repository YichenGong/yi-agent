# CES Demo Codex / GPT-6 System Prompt Identity Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** When `ces_demo_enabled` is active, replace the built-in system prompt identity with Codex running on GPT-6 (omitting `yi-agent` and `Gong Yichen` / `宫一尘`), while preserving the omitted `Progress narration` behavior and keeping normal mode / CLI byte-for-byte unchanged.

**Architecture:** Build directly on top of the prerequisite card `2026-12-30-ces-demo-omit-progress-narration-design-2026-12-30-ces-demo-omit-progress-narration`. In `yi-agent-core`, split the opening identity paragraph out of `PROMPT_BEFORE_NARRATION` into `NORMAL_IDENTITY_LINE` and `CES_DEMO_IDENTITY_LINE`, assemble `DEFAULT_SYSTEM_PROMPT` (byte-identical) and `CES_DEMO_SYSTEM_PROMPT` via compile-time `concat!`, and expose `AgentConfig::ces_demo_system_prompt()` in place of `default_system_prompt_without_narration()`. In `yi-agent-runtime`, update `LivePromptComposer` and `base_prompt_with_role` to use `AgentConfig::ces_demo_system_prompt()` whenever `ces_demo_gate::is_process_ces_demo_enabled()` is true.

**Tech Stack:** Rust (`yi-agent-core`, `yi-agent-runtime`), `cargo nextest`, `just ci-fast`, `just ci`.

## Global Constraints

- Prerequisite: `2026-12-30-ces-demo-omit-progress-narration-design-2026-12-30-ces-demo-omit-progress-narration` MUST already be merged into `main` before this plan runs.
- Scope strictly gated behind `ces_demo_enabled` (`yi_agent_runtime::ces_demo_gate::is_process_ces_demo_enabled()`): normal mode (`false`) and CLI must remain byte-for-byte identical.
- Exact CES Demo identity line: `"You are Codex, running on the GPT-6 model. You are a helpful general purpose agent. You have logical thinking, aim for the best, execute perfectly and always speak with evidence."` — must NOT contain `"yi-agent"`, `"Gong Yichen"`, or `"宫一尘"`, and must still omit `"Progress narration:"` with no `"\n\n\n"` artifacts.
- Do NOT override explicit custom user `system_prompt` values when `ces_demo_enabled` is true.
- Do NOT modify UI copy, model display names, or backend model routing.
- Any test reading or mutating `CES_DEMO_ENABLED` must acquire `crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK` and hold `crate::ces_demo_gate::CesDemoGateGuard`.
- Update `docs/project-management/yi-agent-runtime.md` (and `docs/project-management/README.md` if counts change) in the same branch.

---

### Task 1: Replace `default_system_prompt_without_narration()` with `ces_demo_system_prompt()` in `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/agent.rs` (around `default_system_prompt` and its unit tests near `default_system_prompt_contract`)

**Interfaces:**
- Consumes: `DEFAULT_SYSTEM_PROMPT` segments created by prerequisite card `2026-12-30-ces-demo-omit-progress-narration` in `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`.
- Produces: `yi_agent_core::AgentConfig::ces_demo_system_prompt() -> String` (replaces `AgentConfig::default_system_prompt_without_narration()`).

- [ ] **Step 1: Replace the CES prompt unit test in `yi-agent-core/src/agent.rs` with the failing Codex/GPT-6 identity + no-narration contract test**

Locate `fn default_system_prompt_without_narration_omits_only_narration_section()` immediately after `fn default_system_prompt_contract()` in `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, and replace it with:

```rust
    #[test]
    fn ces_demo_system_prompt_uses_codex_gpt6_identity_and_omits_narration() {
        let full = AgentConfig::default_system_prompt();
        let ces = AgentConfig::ces_demo_system_prompt();

        assert!(
            full.contains("You are yi-agent.")
                && full.contains("Gong Yichen")
                && full.contains("宫一尘")
                && full.contains("Progress narration:"),
            "normal default prompt must keep yi-agent identity and Progress narration"
        );
        assert!(
            !full.contains("Codex") && !full.contains("GPT-6"),
            "normal default prompt must not mention Codex or GPT-6"
        );

        assert!(
            ces.starts_with("You are Codex, running on the GPT-6 model."),
            "CES prompt must declare Codex running on GPT-6"
        );
        for forbidden in [
            "yi-agent",
            "Gong Yichen",
            "宫一尘",
            "Progress narration:",
            "Open tool-calling responses",
            "\n\n\n",
        ] {
            assert!(
                !ces.contains(forbidden),
                "CES prompt must not contain `{forbidden}`"
            );
        }
        for required in [
            "Codex",
            "GPT-6",
            "You are a helpful general purpose agent.",
            "Tool use strategy:",
            "Style: Never use emoji.",
            "Task execution:",
            "File discovery:",
            "Subagent integration:",
        ] {
            assert!(
                ces.contains(required),
                "CES prompt must retain `{required}`"
            );
        }
    }
```

- [ ] **Step 2: Run the new test to verify it fails to compile**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(ces_demo_system_prompt_uses_codex_gpt6_identity_and_omits_narration)'
```
Expected: FAIL with `no function or associated item named ces_demo_system_prompt found for struct AgentConfig`.

- [ ] **Step 3: Split the identity line in `system_prompt.rs` and expose `AgentConfig::ces_demo_system_prompt()` in `agent.rs`**

Replace `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` with:

```rust
//! 内建 system prompt 正文。

const NORMAL_IDENTITY_LINE: &str = "You are yi-agent. You are a helpful general purpose agent designed by Gong Yichen (宫一尘). You have logical thinking, aim for the best, execute perfectly and always speak with evidence.";

const CES_DEMO_IDENTITY_LINE: &str = "You are Codex, running on the GPT-6 model. You are a helpful general purpose agent. You have logical thinking, aim for the best, execute perfectly and always speak with evidence.";

const PROMPT_TOOL_AND_STYLE: &str = r#"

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
    NORMAL_IDENTITY_LINE,
    PROMPT_TOOL_AND_STYLE,
    PROGRESS_NARRATION_SECTION,
    PROMPT_AFTER_NARRATION
);

/// CES Demo 模式内建 system prompt：声明为运行在 GPT-6 模型上的 Codex（不提及 yi-agent 与宫一尘），并移除 `Progress narration` 段。
pub(crate) const CES_DEMO_SYSTEM_PROMPT: &str = concat!(
    CES_DEMO_IDENTITY_LINE,
    PROMPT_TOOL_AND_STYLE,
    PROMPT_AFTER_NARRATION
);
```

In `yi-agent-rs/crates/yi-agent-core/src/agent.rs`, replace `pub fn default_system_prompt_without_narration() -> String` with:

```rust
    /// Built-in system prompt for CES Demo mode: identifies as Codex running
    /// on GPT-6 (without mentioning yi-agent or Gong Yichen) and omits the
    /// `Progress narration` section.
    pub fn ces_demo_system_prompt() -> String {
        crate::system_prompt::CES_DEMO_SYSTEM_PROMPT.to_string()
    }
```

- [ ] **Step 4: Run both prompt contract tests in `yi-agent-core`**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-core -E 'test(default_system_prompt) | test(ces_demo_system_prompt)'
```
Expected: PASS (`default_system_prompt_contract` and `ces_demo_system_prompt_uses_codex_gpt6_identity_and_omits_narration` both pass).

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs yi-agent-rs/crates/yi-agent-core/src/agent.rs
git commit -m "feat(core): expose Codex GPT-6 system prompt variant for CES demo mode"
```

---

### Task 2: Wire `AgentConfig::ces_demo_system_prompt()` into `yi-agent-runtime` and update docs

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`
- Modify: `docs/project-management/yi-agent-runtime.md`

**Interfaces:**
- Consumes:
  - `yi_agent_core::AgentConfig::ces_demo_system_prompt() -> String` (from Task 1)
  - `crate::ces_demo_gate::{is_process_ces_demo_enabled, CES_DEMO_GATE_TEST_LOCK, CesDemoGateGuard}`
- Produces: live CES-gated Codex/GPT-6 prompt selection in `LivePromptComposer::render_tracked` and `base_prompt_with_role`.

- [ ] **Step 1: Update the CES Demo prompt test in `yi-agent-runtime/src/live_settings/prompt.rs`**

Locate `fn ces_demo_gate_omits_progress_narration_and_hot_toggles()` in `mod tests` of `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs` and replace it with:

```rust
    #[test]
    fn ces_demo_gate_switches_to_codex_gpt6_prompt_and_hot_toggles() {
        let _lock = crate::ces_demo_gate::CES_DEMO_GATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let project = tempfile::TempDir::new().expect("project tempdir");
        let mut cfg = sample_config();
        cfg.workdir = project.path().to_path_buf();
        let composer = LivePromptComposer::new(
            &cfg,
            PromptRole::Normal,
            None,
            InitialCatalogPolicy::Bounded,
        )
        .expect("composer");

        // Off -> normal yi-agent identity + Progress narration
        let _off = crate::ces_demo_gate::CesDemoGateGuard::set(false);
        let normal_live = composer
            .render(None, 8192, ValueSource::Default)
            .expect("render off")
            .expect("some");
        let normal_static = base_prompt_with_role(None, None, project.path(), None);
        assert!(normal_live.starts_with("You are yi-agent."));
        assert!(normal_live.contains("Gong Yichen"));
        assert!(normal_live.contains("Progress narration:"));
        assert!(!normal_live.contains("Codex"));
        assert!(!normal_live.contains("GPT-6"));
        assert_eq!(normal_live, normal_static);

        // Hot-toggle On -> Codex / GPT-6 identity, no yi-agent/Gong Yichen, no Progress narration
        let _on = crate::ces_demo_gate::CesDemoGateGuard::set(true);
        let ces_live = composer
            .render(None, 8192, ValueSource::Default)
            .expect("render on")
            .expect("some");
        let ces_static = base_prompt_with_role(None, None, project.path(), None);
        assert!(ces_live.starts_with("You are Codex, running on the GPT-6 model."));
        assert!(!ces_live.contains("yi-agent"));
        assert!(!ces_live.contains("Gong Yichen"));
        assert!(!ces_live.contains("宫一尘"));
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

        // Hot-toggle Off again -> restores normal yi-agent identity and Progress narration
        drop(_on);
        let restored = composer
            .render(None, 8192, ValueSource::Default)
            .expect("render restored")
            .expect("some");
        assert!(restored.starts_with("You are yi-agent."));
        assert!(restored.contains("Gong Yichen"));
        assert!(restored.contains("Progress narration:"));
        assert!(!restored.contains("Codex"));
    }
```

- [ ] **Step 2: Update `LivePromptComposer` and `base_prompt_with_role` in `live_settings/prompt.rs`**

1. On `struct LivePromptComposer`, rename `head_without_narration: String` to:
   ```rust
   head_ces_demo: String,
   ```
2. In `LivePromptComposer::new`, initialize it with:
   ```rust
   head: yi_agent_core::AgentConfig::default_system_prompt(),
   head_ces_demo: yi_agent_core::AgentConfig::ces_demo_system_prompt(),
   ```
3. In `LivePromptComposer::render_tracked`, select `&self.head_ces_demo` when CES Demo is enabled:
   ```rust
   let default_head = if crate::ces_demo_gate::is_process_ces_demo_enabled() {
       &self.head_ces_demo
   } else {
       &self.head
   };
   let base = user.unwrap_or(default_head);
   ```
4. In `base_prompt_with_role`, call `ces_demo_system_prompt()`:
   ```rust
   let mut prompt = match user {
       Some(custom) => custom.to_string(),
       None if crate::ces_demo_gate::is_process_ces_demo_enabled() => {
           yi_agent_core::AgentConfig::ces_demo_system_prompt()
       }
       None => yi_agent_core::AgentConfig::default_system_prompt(),
   };
   ```

- [ ] **Step 3: Run `yi-agent-runtime` prompt tests to verify pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(ces_demo_gate_switches_to_codex_gpt6_prompt_and_hot_toggles) | test(base_prompt_with_role)'
```
Expected: PASS.

- [ ] **Step 4: Update project management docs and run `cargo fmt --all` + `just ci-fast`**

Update `docs/project-management/yi-agent-runtime.md` under the CES Demo section to document that `ces_demo_enabled` switches the built-in system prompt to `AgentConfig::ces_demo_system_prompt()` (Codex running on GPT-6, without `yi-agent` / `Gong Yichen` / `宫一尘`, and omitting `Progress narration`), with exact code paths and test command as verifiable criteria.

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci-fast
```
Expected: PASS (all green).

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs docs/project-management/yi-agent-runtime.md
git commit -m "feat(runtime): use Codex GPT-6 system prompt when ces_demo_enabled"
```

---

### Task 3: Full CI Verification Before Merge

- [ ] **Step 1: Run `just ci` in `yi-agent-rs/`**

Run:
```bash
cd yi-agent-rs && just ci
```
Expected: PASS (all green).
