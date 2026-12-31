# Reply Language Follows User Prompt Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Strengthen the built-in system prompt in `yi-agent-core` so models reply and narrate in the language of the user's own prompt rather than the language of attachments, images, referenced documents, or tool outputs (unless explicitly instructed otherwise).

**Architecture:** Edit the single-source-of-truth macros `prompt_tool_and_style!` and `progress_narration_section!` in `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` so both `DEFAULT_SYSTEM_PROMPT` and `CES_DEMO_SYSTEM_PROMPT` inherit the strengthened `Style` rule while `DEFAULT_SYSTEM_PROMPT` also carries the aligned `Progress narration` rule. Keep all existing contract substrings intact and add a focused unit test locking the new wording.

**Tech Stack:** Rust (`yi-agent-core`), `cargo nextest`, `just ci-fast` / `just ci`.

## Global Constraints

- Only modify built-in system prompt text and tests in `yi-agent-core` plus project management docs; do not modify `prompt_with_attachments` or custom user system prompts.
- Preserve existing contract substrings `"Always reply in the language the user writes in"` and `"in the language the user writes in"`.
- Both `DEFAULT_SYSTEM_PROMPT` and `CES_DEMO_SYSTEM_PROMPT` must receive the updated `Style` rule; `CES_DEMO_SYSTEM_PROMPT` must continue to omit `Progress narration:`.
- Run `cargo fmt --all`, `just ci-fast` before commit, and `just ci` before and after merging to `main`.

---

### Task 1: Strengthen Built-in System Prompt Language Rule (TDD)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs:19-42,80-92`
- Test: `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs` (`tests` module)

**Interfaces:**
- Consumes: `DEFAULT_SYSTEM_PROMPT`, `CES_DEMO_SYSTEM_PROMPT`
- Produces: Updated compile-time constants `DEFAULT_SYSTEM_PROMPT` and `CES_DEMO_SYSTEM_PROMPT` exported via `AgentConfig::default_system_prompt()` and `AgentConfig::ces_demo_system_prompt()`.

- [ ] **Step 1: Write the failing unit test in `system_prompt.rs`**

Add the following test inside `mod tests` in `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`:

```rust
    #[test]
    fn built_in_prompts_prioritize_user_prompt_language_over_attachments_and_outputs() {
        for prompt in [DEFAULT_SYSTEM_PROMPT, CES_DEMO_SYSTEM_PROMPT] {
            assert!(prompt.contains("Always reply in the language the user writes in"));
            assert!(prompt.contains(
                "following the user's own prompt rather than the language of attached files, images, referenced documents, or tool outputs"
            ));
            assert!(prompt.contains("unless the user explicitly asks for another language"));
        }
        assert!(DEFAULT_SYSTEM_PROMPT.contains(
            "- Narrate in the language the user writes in (matching the user's prompt, not attachments or tool outputs)."
        ));
    }
```

- [ ] **Step 2: Run the new test to verify it fails**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(built_in_prompts_prioritize_user_prompt_language_over_attachments_and_outputs)'
```
Expected: FAIL on assertion for `"following the user's own prompt rather than..."`.

- [ ] **Step 3: Update `prompt_tool_and_style!` and `progress_narration_section!`**

In `yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs`:

Replace in `prompt_tool_and_style!`:
```text
Style: Never use emoji. Plain text only. Always reply in the language the user writes in. When referencing or delivering workspace documents (Specs, Plans, reports, or source files), prefer relative Markdown links such as [Spec](docs/superpowers/specs/...) so desktop users can open them directly in the right-side panel.
```
with:
```text
Style: Never use emoji. Plain text only. Always reply in the language the user writes in, following the user's own prompt rather than the language of attached files, images, referenced documents, or tool outputs (unless the user explicitly asks for another language). When referencing or delivering workspace documents (Specs, Plans, reports, or source files), prefer relative Markdown links such as [Spec](docs/superpowers/specs/...) so desktop users can open them directly in the right-side panel.
```

Replace in `progress_narration_section!`:
```text
- Narrate in the language the user writes in.
```
with:
```text
- Narrate in the language the user writes in (matching the user's prompt, not attachments or tool outputs).
```

- [ ] **Step 4: Run targeted tests to verify pass**

Run:
```bash
cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-core -E 'test(built_in_prompts_prioritize_user_prompt_language_over_attachments_and_outputs) | test(default_system_prompt_contract) | test(ces_demo_system_prompt_uses_codex_gpt6_identity_and_omits_narration)'
```
Expected: 3 passed, 0 failed.

---

### Task 2: Update Project Management Docs and Run CI Verification

**Files:**
- Modify: `docs/project-management/yi-agent-core.md`
- Modify: `docs/project-management/README.md`

- [ ] **Step 1: Record the completed requirement in `docs/project-management/yi-agent-core.md` and update `docs/project-management/README.md` counts**

Add a `[x]` checklist item in `docs/project-management/yi-agent-core.md` referencing `crates/yi-agent-core/src/system_prompt.rs`, the test command, and links to the spec and plan. Increment `yi-agent-core` completed / total count in `docs/project-management/README.md` (`63 / 66` -> `64 / 67`) and link the spec & plan.

- [ ] **Step 2: Format and run `just ci-fast` and `just ci` in the worktree**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci-fast && just ci
```
Expected: all gates green, exit 0.

- [ ] **Step 3: Commit in worktree, merge into `main` with `--no-ff`, re-run `just ci`, and clean up worktree**

```bash
git add docs/superpowers/specs/2026-12-31-reply-language-follow-user-prompt-design.md \
        docs/superpowers/plans/2026-12-31-reply-language-follow-user-prompt.md \
        yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs \
        docs/project-management/yi-agent-core.md \
        docs/project-management/README.md
git commit -m "fix(core): prioritize user prompt language over attachments"
```
Then switch to repo root (`main`), merge with `git merge --no-ff fix/reply-language-follow-user-prompt`, run `cd yi-agent-rs && just ci`, and remove worktree & branch.
