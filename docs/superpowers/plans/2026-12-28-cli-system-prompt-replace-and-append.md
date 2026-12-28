# CLI `--system-prompt` 替换语义修正与 `--append-system-prompt` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix `--system-prompt` (and `agent.system_prompt`) to replace `DEFAULT_SYSTEM_PROMPT` instead of appending to it, add `--append-system-prompt` (and `YI_AGENT_APPEND_SYSTEM_PROMPT`) for appending instructions, keep skills catalog / project instructions / environment / date / role / side policy / tools intact, and prevent `run --naked` from being overwritten by live settings.

**Architecture:** `RuntimeConfig` and `ConfigOverrides` gain `append_system_prompt: Option<String>` alongside existing `system_prompt: Option<String>`. `LivePromptComposer` and `base_prompt_with_role` share one composition rule: `user` (`agent.system_prompt`) replaces `DEFAULT_SYSTEM_PROMPT` when non-blank, while `append_prompt` appends `\n\nUser-provided instructions:\n<append>` immediately after the base prompt, before `stable_tail` (`AGENTS.md` / `Environment` / `Current date`), skills catalog, `role_prompt`, and `side_system_prompt`. Tools remain on `ProviderRequest.tools` unaffected. `run_headless` uses `PromptRole::Naked` when `naked == true`.

**Tech Stack:** Rust, `clap`, `yi-agent-runtime`, `yi-agent` CLI, `cargo nextest` / `just`.

## Global Constraints

- **No changes to `settings.json` 16-field `FIELDS` schema or Desktop UI**: `append_system_prompt` is a CLI/env session-level config field, not a persisted runtime setting.
- **Keep test name `normal_role_orders_every_segment`**: Do not rename it (referenced by runtime settings consumer checks); update its assertions to cover the new semantics.
- **Single composition order (non-naked)**: `base (system_prompt or DEFAULT_SYSTEM_PROMPT)` → optional `\n\nUser-provided instructions:\n<append>` → `AGENTS.md` → `## Environment` → `Current date` → skills catalog → `role_prompt` → `side_system_prompt`.
- **Tools unaffected**: Builtin/process/Skill/MCP tools stay on `ProviderRequest.tools`.
- **Git & CI discipline**: Work in a dedicated worktree branch (never edit `main`), conventional commits without `Co-Authored-By`, `cargo fmt --all`, `just ci-fast` before commit, `just ci` before and after merge, and update `docs/project-management/` in the same branch.

---

### Task 1: Add `append_system_prompt` to `ConfigOverrides` and `RuntimeConfig`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Check callers constructing `RuntimeConfig` / `ConfigOverrides` across workspace (`yi-agent-rs/crates/`)

**Interfaces:**
- Produces:
  - `ConfigOverrides::append_system_prompt: Option<String>`
  - `RuntimeConfig::append_system_prompt: Option<String>`
  - Env fallback `YI_AGENT_APPEND_SYSTEM_PROMPT` (trimmed; blank → `None`; CLI override takes precedence)

- [ ] **Step 1: Write failing tests in `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`**

Add unit tests in the `#[cfg(test)] mod tests` block of `yi-agent-rs/crates/yi-agent-runtime/src/config.rs` verifying:
1. `ConfigOverrides { append_system_prompt: Some("extra".into()), ..Default::default() }` sets `cfg.append_system_prompt == Some("extra")`.
2. Blank `append_system_prompt` (`Some("   ".into())`) normalizes to `None`.
3. `YI_AGENT_APPEND_SYSTEM_PROMPT` is read when override is `None`, and overridden when `overrides.append_system_prompt` is `Some(...)`.

```rust
#[test]
fn append_system_prompt_override_and_blank_normalization() {
    let instance = TestInstance::new();
    let cfg = RuntimeConfig::load_lenient(&ConfigOverrides {
        append_system_prompt: Some("  extra rules  ".into()),
        ..Default::default()
    })
    .expect("load");
    assert_eq!(cfg.append_system_prompt.as_deref(), Some("extra rules"));

    let blank = RuntimeConfig::load_lenient(&ConfigOverrides {
        append_system_prompt: Some("   \n\t ".into()),
        ..Default::default()
    })
    .expect("load");
    assert_eq!(blank.append_system_prompt, None);
    drop(instance);
}
```
(Follow the exact env-lock / `TestInstance` helper convention already used in `config.rs` tests, and clear `YI_AGENT_APPEND_SYSTEM_PROMPT` in the shared test env cleanup helper alongside `YI_AGENT_SYSTEM_PROMPT`.)

- [ ] **Step 2: Run test to verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(append_system_prompt)'
```
Expected: FAIL to compile because `append_system_prompt` field does not exist yet.

- [ ] **Step 3: Implement `append_system_prompt` in `yi-agent-runtime/src/config.rs` and update struct literals**

1. Add `pub append_system_prompt: Option<String>,` to `RuntimeConfig` (next to `system_prompt` around line 169) and `ConfigOverrides` (around line 245).
2. In `load_with_sources` (around line 466), resolve:
```rust
let append_system_prompt = overrides
    .append_system_prompt
    .clone()
    .or_else(|| std::env::var("YI_AGENT_APPEND_SYSTEM_PROMPT").ok())
    .map(|value| value.trim().to_string())
    .filter(|value| !value.is_empty());
```
and pass `append_system_prompt` into the returned `RuntimeConfig`.
3. Add `append_system_prompt: None,` to `sample_config()` (around line 726) and any struct literal of `RuntimeConfig` / `ConfigOverrides` in `yi-agent-runtime`, `yi-agent-app-server`, `yi-agent-subagent`, or `yi-agent` (find via `cargo check --workspace --tests`).

- [ ] **Step 4: Run tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(append_system_prompt)' && just check-fast
```
Expected: PASS and workspace compiles cleanly.

- [ ] **Step 5: Commit**

```bash
git add -A
git commit -m "feat(runtime): add append_system_prompt to RuntimeConfig and ConfigOverrides"
```

---

### Task 2: Fix `LivePromptComposer` & `base_prompt_with_role` to replace on `system_prompt` and append on `append_system_prompt`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

**Interfaces:**
- Consumes: `RuntimeConfig::append_system_prompt: Option<String>` from Task 1.
- Produces:
  - `LivePromptComposer` storing `append_prompt: Option<String>` and rendering `base (user or head)` → optional `\n\nUser-provided instructions:\n<append>` → `tail` → `catalog` → `role_prompt` → `side`.
  - `pub(crate) fn base_prompt_with_role(user: Option<&str>, append: Option<&str>, workdir: &Path, role: Option<&str>) -> String`
  - `pub fn live_source_for_naked(cfg: &RuntimeConfig, binding: Option<&crate::live_settings::binding::RuntimeSettingsBinding>) -> Option<yi_agent_core::live_settings::SharedSettingsSource>`

- [ ] **Step 1: Write failing tests in `prompt.rs` and `bootstrap.rs`**

In `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`:
1. Update `normal_role_orders_every_segment` (KEEP THE EXACT TEST NAME) to verify:
   - With `cfg.append_system_prompt = Some("APPEND-SEGMENT".into())` and `render(None, ...)`: starts with `DEFAULT_SYSTEM_PROMPT`, followed by `User-provided instructions:\nAPPEND-SEGMENT` < `AGENTS.md` < `Current date` < catalog.
   - With `render(Some("REPLACE-HEAD"), ...)`: starts with `REPLACE-HEAD`, does NOT contain `DEFAULT_SYSTEM_PROMPT`, still followed by `User-provided instructions:\nAPPEND-SEGMENT` < `AGENTS.md` < `Current date` < catalog.
2. Add `user_segment_replaces_default_and_clearing_restores_default`:
   - `render(Some("Custom persona"), ...)` starts with `"Custom persona"` and `!rendered.contains(&AgentConfig::default_system_prompt())`, while still containing `## Environment`, `Current date:`, and skills catalog.
   - `render(None, ...)` / `render(Some("   "), ...)` restores `AgentConfig::default_system_prompt()`.
3. Add `base_prompt_with_role_matches_composer_for_replace_and_append`:
   - Verify `base_prompt_with_role(Some("R"), Some("A"), dir, Some("ROLE"))` equals `LivePromptComposer` output (without skills) byte-for-byte.

In `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`:
1. Update `resolve_system_prompt_custom_keeps_base_instructions` → replace with:
   - `resolve_system_prompt_custom_replaces_default_instructions` (asserts custom prompt starts the output, `!resolved.contains(&default)`, and still includes `AGENTS.md`, `## Environment`, `Current date:`).
   - `resolve_system_prompt_append_keeps_default_instructions` (asserts `default` starts the output, followed by `User-provided instructions:\n...` < `AGENTS.md` < `Current date:`).
   - `resolve_system_prompt_custom_and_append_compose_in_order` (asserts custom replaces default, append follows custom, then `AGENTS.md` < `Current date:`).
2. Add `live_source_for_naked_always_yields_none_system_prompt`:
   - Build a `RuntimeSettingsBinding` whose `agent.system_prompt` is `"SHOULD-NOT-APPEAR"` and `cfg.append_system_prompt = Some("ALSO-IGNORED".into())`, attach `live_source_for_naked`, call `snapshot()`, assert `snapshot.system_prompt.is_none()`.

- [ ] **Step 2: Run tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-runtime -E 'test(normal_role_orders_every_segment) | test(user_segment_replaces_default) | test(resolve_system_prompt_custom) | test(live_source_for_naked)'
```
Expected: FAIL (compile error for new signature/function or assertion failure because `DEFAULT_SYSTEM_PROMPT` is still present).

- [ ] **Step 3: Implement composer, static helper, and `live_source_for_naked`**

In `yi-agent-rs/crates/yi-agent-runtime/src/live_settings/prompt.rs`:
1. Add `append_prompt: Option<String>` to `LivePromptComposer`, initialized in `LivePromptComposer::new`:
```rust
append_prompt: cfg
    .append_system_prompt
    .as_deref()
    .map(str::trim)
    .filter(|value| !value.is_empty())
    .map(str::to_string),
```
2. Update `render_tracked`:
```rust
let base = user.unwrap_or(&self.head);
let mut prompt = String::with_capacity(base.len() + self.tail.len() + 256);
prompt.push_str(base);
if let Some(append) = &self.append_prompt {
    prompt.push_str("\n\nUser-provided instructions:\n");
    prompt.push_str(append);
}
prompt.push_str(&self.tail);
if !catalog.is_empty() {
    prompt.push_str("\n\n");
    prompt.push_str(&catalog);
}
if let Some(role) = &self.role_prompt {
    prompt.push_str("\n\n");
    prompt.push_str(role);
}
```
3. Update `base_prompt_with_role`:
```rust
pub(crate) fn base_prompt_with_role(
    user: Option<&str>,
    append: Option<&str>,
    workdir: &Path,
    role: Option<&str>,
) -> String {
    let user = user.map(str::trim).filter(|value| !value.is_empty());
    let mut prompt = match user {
        Some(custom) => custom.to_string(),
        None => yi_agent_core::AgentConfig::default_system_prompt(),
    };
    if let Some(append) = append.map(str::trim).filter(|value| !value.is_empty()) {
        prompt.push_str("\n\nUser-provided instructions:\n");
        prompt.push_str(append);
    }
    prompt.push_str(&stable_tail(workdir));
    if let Some(role) = role.map(str::trim).filter(|value| !value.is_empty()) {
        prompt.push_str("\n\n");
        prompt.push_str(role);
    }
    prompt
}
```
In `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`:
1. Update `resolve_system_prompt_with_role`:
```rust
fn resolve_system_prompt_with_role(cfg: &RuntimeConfig) -> Option<String> {
    Some(crate::live_settings::prompt::base_prompt_with_role(
        cfg.system_prompt.as_deref(),
        cfg.append_system_prompt.as_deref(),
        &cfg.workdir,
        cfg.role_prompt.as_deref(),
    ))
}
```
2. Update `#[cfg(test)] fn resolve_system_prompt` (or add `resolve_system_prompt_with_append`) to pass `None` / `append`.
3. Add `live_source_for_naked`:
```rust
pub fn live_source_for_naked(
    cfg: &RuntimeConfig,
    binding: Option<&crate::live_settings::binding::RuntimeSettingsBinding>,
) -> Option<yi_agent_core::live_settings::SharedSettingsSource> {
    let binding = binding?;
    let prompt = Arc::new(
        crate::live_settings::prompt::LivePromptComposer::new(
            cfg,
            crate::live_settings::prompt::PromptRole::Naked,
            None,
            crate::live_settings::prompt::InitialCatalogPolicy::Bounded,
        )
        .expect("a naked composer without skills cannot fail"),
    );
    Some(
        binding.agent_source(crate::live_settings::binding::AgentSettingsContext {
            model_context_length: cfg.model_context_length.filter(|&v| v > 0),
            prompt,
        }),
    )
}
```
4. Update any remaining tests in `prompt.rs` / `bootstrap.rs` / `binding.rs` that asserted the old "user appends after default" behavior (e.g., `clearing_the_user_segment_keeps_every_other_block` should assert clearing restores `DEFAULT_SYSTEM_PROMPT` while keeping `AGENTS.md` / `Current date` / catalog).

- [ ] **Step 4: Run full `yi-agent-runtime` test suite**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-runtime
```
Expected: ALL tests in `yi-agent-runtime` PASS.

- [ ] **Step 5: Commit**

```bash
git add -A
git commit -m "fix(runtime): make system_prompt replace default and add append_system_prompt composition"
```

---

### Task 3: Add `--append-system-prompt` CLI flag and wire `live_source_for_naked` in `yi-agent`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes:
  - `ConfigOverrides::append_system_prompt: Option<String>` from Task 1
  - `bootstrap::live_source_for_naked` from Task 2
- Produces:
  - CLI flag `--append-system-prompt <TEXT>` on `Cli`
  - Updated `--system-prompt` help text documenting replace semantics

- [ ] **Step 1: Write failing tests in `yi-agent/src/config.rs` and `yi-agent/src/main.rs`**

In `yi-agent-rs/crates/yi-agent/src/config.rs`:
1. Extend the CLI-to-`ConfigOverrides` adapter test (around line 601) to pass `"--append-system-prompt", "extra rules"` and assert `overrides.append_system_prompt.as_deref() == Some("extra rules")`.
2. Add a test parsing `--system-prompt "custom" --append-system-prompt "extra"` together and asserting both fields populate cleanly.

In `yi-agent-rs/crates/yi-agent/src/main.rs`:
1. Add tests for `build_headless_setup`:
   - `build_headless_setup_system_prompt_replaces_default_and_keeps_skills_and_tools`: configure `cfg.system_prompt = Some("CUSTOM-HEAD".into())`, verify `setup.system_prompt` starts with `"CUSTOM-HEAD"`, does NOT contain `AgentConfig::default_system_prompt()`, still contains `Current date:` and `## Skills` (when skills exist), and `setup.tools.schemas()` is non-empty.
   - `build_headless_setup_append_system_prompt_keeps_default`: configure `cfg.append_system_prompt = Some("EXTRA-NOTE".into())`, verify `setup.system_prompt` starts with `AgentConfig::default_system_prompt()` and contains `User-provided instructions:\nEXTRA-NOTE`.
   - `build_headless_setup_system_and_append_prompt_compose_together`: configure both, verify `"CUSTOM-HEAD"` at start, no default prompt, `"User-provided instructions:\nEXTRA-NOTE"` present.

- [ ] **Step 2: Run tests to verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent -E 'test(append_system_prompt) | test(build_headless_setup_system_prompt)'
```
Expected: FAIL to compile (`--append-system-prompt` / `append_system_prompt` missing on `Cli`).

- [ ] **Step 3: Implement CLI flag and `run_headless` naked live-source wiring**

In `yi-agent-rs/crates/yi-agent/src/config.rs`:
```rust
    /// Replace the built-in default system prompt (skills catalog, project instructions, and tools still apply)
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Append custom instructions after the system prompt
    #[arg(long)]
    pub append_system_prompt: Option<String>,
```
And in `impl From<&Cli> for yi_agent_runtime::config::ConfigOverrides`:
```rust
    system_prompt: cli.system_prompt.clone(),
    append_system_prompt: cli.append_system_prompt.clone(),
```

In `yi-agent-rs/crates/yi-agent/src/main.rs` (around line 2736):
```rust
    let live_settings = if naked {
        yi_agent_runtime::bootstrap::live_source_for_naked(&config, Some(&settings_binding))
    } else {
        yi_agent_runtime::bootstrap::live_source_for(
            &config,
            setup.catalog.as_ref(),
            Some(&settings_binding),
        )
    };
```

- [ ] **Step 4: Run `yi-agent` tests to verify they pass**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent
```
Expected: ALL tests in `yi-agent` PASS.

- [ ] **Step 5: Commit**

```bash
git add -A
git commit -m "feat(cli): add --append-system-prompt flag and wire naked live settings"
```

---

### Task 4: Cross-crate regression verification, docs update, and full CI gate

**Files:**
- Check/update if needed: `yi-agent-rs/crates/yi-agent-app-server/`, `yi-agent-rs/crates/yi-agent-subagent/`
- Modify: `docs/project-management/yi-agent-runtime.md` (and `docs/project-management/README.md` if counts change)

**Interfaces:**
- Consumes: Tasks 1–3 complete.
- Produces: Clean `just ci` pass across the entire workspace and up-to-date project-management documentation.

- [ ] **Step 1: Run downstream crate tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-app-server && just test-crate yi-agent-subagent
```
Expected: PASS. If any test in `app-server` or `subagent` explicitly asserted that `agent.system_prompt` kept `DEFAULT_SYSTEM_PROMPT`, update that assertion to match the new replace semantics.

- [ ] **Step 2: Update project progress docs**

Record the completed `--system-prompt` replace fix and `--append-system-prompt` flag with verifiable evidence (file paths + test commands) in `docs/project-management/yi-agent-runtime.md` (and sync `docs/project-management/README.md` counts if a new checkbox item is added).

- [ ] **Step 3: Format and run full CI gate**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all && just ci
```
Expected: 100% green (fmt, clippy, tests, secret-check).

- [ ] **Step 4: Commit**

```bash
git add -A
git commit -m "docs: record --system-prompt replace fix and --append-system-prompt"
```
