# Dead & Over-Engineered Abstraction Cleanup Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove 7 verified zero-consumer / zero-production-impl / dead-method abstractions across the Rust workspace and safely fold 2 over-engineered probe/wrapper layers (`yi-agent-power` probes and TUI 4-layer test wrappers) without losing any production behavior or behavioral test coverage.

**Architecture:** Execute Category A pure deletions first (Tasks 1–7, each scoped to a single crate or pair of crates with independent verification), followed by Category B structural folding (Tasks 8–9 for `yi-agent-power` + `yi-agent-app-server`, Tasks 10–11 for TUI `TuiTestHarness` migration and final workspace gate). All load-bearing boundaries listed in spec §2 (`WorkerWorkspaceService`, `Assertion`, `Clock` + `Stamp`, `EventSource`, etc.) remain untouched.

**Tech Stack:** Rust workspace (`yi-agent-rs/`), Cargo, `just` (`just test-crate`, `just ci`), `cargo fmt --all`, `rg`.

## Global Constraints

- Do not alter any production runtime behavior; every change is either dead-code removal or behavior-preserving refactoring.
- Never commit directly on `main`; all implementation runs inside a dedicated git worktree.
- Preserve all load-bearing boundaries listed in spec §2 (`ImageDownscaler`, `ProviderTurnGate`, `AgentSettingsSource`, `AdmissionLimitsSource`, `TaskModelRecorder`, `LiveSessionIndex`, `WorkerWorkspaceService`, `Assertion`, `Clock` + `Stamp`, `EventSource`, `ProbeIo`, `SessionLauncher`, `Dispatch`, `TraceSource` / `TraceRows`, `TitleSink`).
- Do not delete valid behavioral tests; only `yi-agent-mcp/tests/managed_stdio_process.rs` and `yi-agent/src/llm_prefix.rs` inline tests (which exclusively test removed dead abstractions) may be removed.
- Every commit uses conventional commits format, subject <= 72 chars, no `Co-Authored-By` line.
- Run `cargo fmt --all` (in `yi-agent-rs/`) before committing, and `just ci` (all 24 gates) after the final task.

---

### Task 1: Remove `PrefixExtractor` and `LlmPrefixExtractor`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/permission.rs:1,358-363`
- Delete: `yi-agent-rs/crates/yi-agent/src/llm_prefix.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:8`
- Modify: `docs/project-management/permission.md:15,31`

**Interfaces:**
- Consumes: none.
- Produces: `yi_agent_core::permission` no longer exports `PrefixExtractor`; `fallback_prefix` and `PermissionRequest.prefix_suggestion` remain unchanged.

- [ ] **Step 1: Verify zero production consumers before editing**

Run: `rg "PrefixExtractor|LlmPrefixExtractor|llm_prefix" yi-agent-rs/crates`
Expected: Matches only in `permission.rs:359`, `llm_prefix.rs`, and `main.rs:8`.

- [ ] **Step 2: Remove `PrefixExtractor` and unused `async_trait` import in `yi-agent-core`**

In `yi-agent-rs/crates/yi-agent-core/src/permission.rs`:
1. Delete line 1: `use async_trait::async_trait;`
2. Delete lines 358–363:
```rust
#[async_trait]
pub trait PrefixExtractor: Send + Sync {
    /// 从 bash 命令提取前缀。返回 None 表示 LLM 不可用或超时。
    async fn extract(&self, command: &str) -> Option<String>;
}
```
Keep `pub fn fallback_prefix(command: &str) -> Option<String>` immediately below untouched.

- [ ] **Step 3: Delete `llm_prefix.rs` and its module declaration in `yi-agent`**

1. Delete `yi-agent-rs/crates/yi-agent/src/llm_prefix.rs`.
2. In `yi-agent-rs/crates/yi-agent/src/main.rs`, delete line 8: `mod llm_prefix;`.

- [ ] **Step 4: Sync `docs/project-management/permission.md`**

In `docs/project-management/permission.md`:
- Line 15: change `- PrefixExtractor trait（从工具调用中提取命令前缀/路径）` to `- fallback_prefix 静态前缀提取（从工具调用中提取命令前缀/路径）`.
- Line 31: update the feature description to record that `fallback_prefix` in `permission.rs` provides prefix extraction and the unwired `PrefixExtractor` / `LlmPrefixExtractor` were removed.

- [ ] **Step 5: Run crate tests and format check**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-core && just test-crate yi-agent
```
Expected: Both crates compile cleanly without dead-code or unused-import warnings, and all tests pass.

- [ ] **Step 6: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-core/src/permission.rs yi-agent-rs/crates/yi-agent/src/llm_prefix.rs yi-agent-rs/crates/yi-agent/src/main.rs docs/project-management/permission.md
git commit -m "refactor(permission): remove unwired PrefixExtractor and LlmPrefixExtractor"
```

---

### Task 2: Remove `StdioLauncher` and `LaunchedStdio` from `yi-agent-mcp`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs:63-96,160-240,881-940,974,1021`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/lib.rs:23,90-120`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs:375-381`
- Delete: `yi-agent-rs/crates/yi-agent-mcp/tests/managed_stdio_process.rs`
- Modify: `docs/project-management/yi-agent-mcp.md:55,70-77`
- Modify: `docs/project-management/README.md:21`

**Interfaces:**
- Consumes: none.
- Produces:
  - `yi_agent_mcp::McpManager::empty() -> Arc<McpManager>`
  - `yi_agent_mcp::McpManager::load_and_probe(cfg: McpConfig, workdir: PathBuf) -> Result<Arc<McpManager>>`
  - `yi_agent_mcp::register_mcp_tools(registry: &mut ToolRegistry, workdir: &Path) -> Result<Option<Arc<McpManager>>>`
  - Removed symbols: `StdioLauncher`, `LaunchedStdio`, `empty_with_launcher`, `load_and_probe_with`, `register_mcp_tools_with`.

- [ ] **Step 1: Remove `StdioLauncher`, `LaunchedStdio`, and `launcher` plumbing in `manager.rs`**

In `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`:
1. Delete `pub trait StdioLauncher` and `pub struct LaunchedStdio` (lines 63–96).
2. Remove `launcher: Option<Arc<dyn StdioLauncher>>` from `McpManager` struct (line 160).
3. Remove `pub fn empty_with_launcher` and `fn launcher(&self)`; have `pub fn empty() -> Arc<Self>` construct `McpManager` directly without `launcher`.
4. Fold `pub async fn load_and_probe_with` into `pub async fn load_and_probe(cfg: McpConfig, workdir: PathBuf) -> Result<Arc<Self>>` (removing the `launcher` parameter).
5. Remove the `launcher` parameter from `async fn connect(cfg: &ServerConfig) -> Result<Client>`, `probe_tools`, and `acquire_client`, updating all internal callers.
6. Simplify `Transport::Stdio` in `connect` to direct spawn:
```rust
Transport::Stdio { command, args, env } => {
    use rmcp::transport::TokioChildProcess;

    let mut cmd = tokio::process::Command::new(&command);
    cmd.args(&args);
    for (k, v) in &env {
        cmd.env(k, v);
    }
    let transport = TokioChildProcess::new(cmd)?;
    Ok(().serve(transport).await?)
}
```

- [ ] **Step 2: Simplify `yi-agent-mcp/src/lib.rs` and `yi-agent-runtime/src/bootstrap.rs`**

1. In `yi-agent-rs/crates/yi-agent-mcp/src/lib.rs`:
   - Change line 23 to `pub use manager::{McpManager, now_unix};`.
   - Delete `pub fn register_mcp_tools_with` and fold its body directly into `pub fn register_mcp_tools(registry: &mut ToolRegistry, workdir: &Path) -> Result<Option<Arc<McpManager>>>` calling `McpManager::load_and_probe(cfg, workdir)`.
2. In `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs:375-381`:
```rust
    let mcp = match yi_agent_mcp::register_mcp_tools(&mut registry, &cfg.workdir) {
        Ok(Some(manager)) => manager,
        Ok(None) => yi_agent_mcp::McpManager::empty(),
        Err(error) => {
            tracing::warn!(%error, "failed to load MCP tools; continuing without them");
            yi_agent_mcp::McpManager::empty()
        }
    };
```

- [ ] **Step 3: Delete `tests/managed_stdio_process.rs` and update project-management docs**

1. Delete `yi-agent-rs/crates/yi-agent-mcp/tests/managed_stdio_process.rs`.
2. In `docs/project-management/yi-agent-mcp.md`:
   - Line 55: replace `McpManager::empty_with_launcher(launcher)` with `McpManager::empty()` and drop the obsolete managed-runtime sentence.
   - Line 70: change `- [x] 可注入的 stdio 启动接缝（StdioLauncher）` to `- [-] 可注入的 stdio 启动接缝（StdioLauncher） — 托管运行时移除后全仓恒传 None，已清理为直接 TokioChildProcess::new(cmd)（2026-12-13）`.
3. In `docs/project-management/README.md` line 21: update `yi-agent-mcp` count from `6 / 6` to `5 / 6` (matching `grep -cE "^- \[x\]"` / `grep -cE "^- \[( |x|-)\]"`).

- [ ] **Step 4: Run crate tests and verify zero leftover symbols**

Run:
```bash
rg "StdioLauncher|LaunchedStdio|empty_with_launcher|load_and_probe_with|register_mcp_tools_with" yi-agent-rs/crates || true
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-mcp && just test-crate yi-agent-runtime
```
Expected: `rg` returns 0 matches; both crates pass all tests.

- [ ] **Step 5: Commit**

```bash
git add -A yi-agent-rs/crates/yi-agent-mcp yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs docs/project-management/yi-agent-mcp.md docs/project-management/README.md
git commit -m "refactor(mcp): remove dead StdioLauncher and LaunchedStdio seam"
```

---

### Task 3: Remove Zero-Impl `DriverGate` from `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs:248-265`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs:139-149,182-189`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:1009,1240`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs:547`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs:309-310`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs:378`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/session_driver_tests.rs:97`

**Interfaces:**
- Consumes: none.
- Produces: `ServeLauncher` no longer has a `driver_gate` field; `session_driver::DriverGate` is removed.

- [ ] **Step 1: Delete `DriverGate` trait in `session_driver.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs`, delete the `pub(crate) trait DriverGate: Send + Sync` block (lines 258–264) and its dedicated doc comment directly above it. Keep `SessionLauncher` immediately below untouched.

- [ ] **Step 2: Remove `driver_gate` field and branch from `ServeLauncher`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/launcher.rs`:
1. Delete the `driver_gate` field and its doc comment (lines 139–148).
2. Delete lines 182–188:
```rust
                if let Some(gate) = self.driver_gate {
                    gate.may_launch(Path::new(workdir), plugin)
                        .map_err(|reason| anyhow::anyhow!(reason))?;
                }
```

- [ ] **Step 3: Remove all 6 `driver_gate: None` initializers**

Remove `driver_gate: None,` from:
- `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs` (lines 1009 and 1240)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/lead_actions.rs` (line 547)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs` (lines 309–310, including the obsolete comment)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs` (line 378)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/session_driver_tests.rs` (line 97)

- [ ] **Step 4: Verify zero references and run `yi-agent-app-server` tests**

Run:
```bash
rg "DriverGate|driver_gate" yi-agent-rs/crates || true
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-app-server
```
Expected: `rg` returns 0 matches; `yi-agent-app-server` tests pass.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(app-server): remove zero-impl DriverGate trait and field"
```

---

### Task 4: Remove Unused `UnavailableWorkspaceService` from `yi-agent-core`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs:838-866`

**Interfaces:**
- Consumes: none.
- Produces: `UnavailableWorkspaceService` removed; `WorkerWorkspaceService` trait preserved.

- [ ] **Step 1: Verify zero references**

Run: `rg "UnavailableWorkspaceService" yi-agent-rs/crates`
Expected: Only the struct definition and `impl WorkerWorkspaceService` in `worker.rs:842-865`.

- [ ] **Step 2: Delete `UnavailableWorkspaceService` and its impl**

In `yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs`, delete lines 838–865 (`/// The service installed where no workspace can exist...` through the closing `}` of `impl WorkerWorkspaceService for UnavailableWorkspaceService`).

- [ ] **Step 3: Run `yi-agent-core` tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-core
```
Expected: All `yi-agent-core` tests pass.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-core/src/subagent/worker.rs
git commit -m "refactor(core): remove unused UnavailableWorkspaceService"
```

---

### Task 5: Remove Dead Method `Clock::mono_trusted()` Across `yi-agent-power` and `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-power/src/clock.rs:105,199-203`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/supervisor.rs:153-155`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs:246-248,609-611`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs:933-935`

**Interfaces:**
- Consumes: none.
- Produces: `yi_agent_power::clock::Clock` has a single method `fn sample(&self) -> Option<Stamp>;`.

- [ ] **Step 1: Remove `mono_trusted` from `Clock` trait and `SystemClock`**

In `yi-agent-rs/crates/yi-agent-power/src/clock.rs`:
1. Delete `fn mono_trusted(&self) -> bool;` (line 105) and its doc comment if dedicated.
2. Delete `fn mono_trusted(&self) -> bool { ... }` in `impl Clock for SystemClock` (around line 199).
3. Keep `TrustGuard::trusted()` and unit tests `three_consecutive_suspects_flip_mono_trusted` and `trust_never_returns_after_a_flip` intact.

- [ ] **Step 2: Remove the 4 test impl stubs**

Delete `fn mono_trusted(&self) -> bool { ... }` from:
- `yi-agent-rs/crates/yi-agent-power/src/supervisor.rs:153`
- `yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs:246` and `:609`
- `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs:933`

- [ ] **Step 3: Verify and test both crates**

Run:
```bash
rg "fn mono_trusted|\.mono_trusted\(" yi-agent-rs/crates || true
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-power && just test-crate yi-agent-app-server
```
Expected: `rg` returns 0 matches; both crates pass all tests.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-power yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(power): remove dead Clock::mono_trusted method"
```

---

### Task 6: Simplify `yi-agent-store::deadline::Deadline` (Remove `Clock` and `MonotonicClock`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/deadline.rs:1-102`

**Interfaces:**
- Consumes: none.
- Produces: `yi_agent_store::deadline::Deadline` (`Clone, Copy, Debug`) with `after(Duration) -> Self`, `remaining(&self) -> Duration`, `clamp(&self, Duration) -> Duration`, `is_expired(&self) -> bool`. `Clock`, `MonotonicClock`, and `Deadline::with_clock` are removed.

- [ ] **Step 1: Replace `Arc<dyn Clock>` indirection with direct `Instant` and add unit tests**

Rewrite `yi-agent-rs/crates/yi-agent-store/src/deadline.rs`:
```rust
//! Monotonic total-budget accounting.
//!
//! Every deadline in this protocol is a *total* budget for a whole operation, not
//! a per-syscall timeout. One `Deadline` object is threaded through every hop of
//! an operation so budgets never multiply across retries or hops.

use std::time::{Duration, Instant};

/// A total budget for one operation, shared by every I/O hop inside it.
#[derive(Clone, Copy)]
pub struct Deadline {
    expires_at: Option<Instant>,
}

impl Deadline {
    /// A budget of `budget` starting now, on the process monotonic clock.
    pub fn after(budget: Duration) -> Self {
        Self {
            expires_at: Instant::now().checked_add(budget),
        }
    }

    /// Budget left, saturating at zero. Never negative, never panics on overflow.
    pub fn remaining(&self) -> Duration {
        match self.expires_at {
            Some(expires_at) => expires_at.saturating_duration_since(Instant::now()),
            None => Duration::MAX,
        }
    }

    /// `ask` capped by what is left. Callers pass their own per-hop timeout
    /// (the control channel's 2 seconds) and get whichever is smaller.
    pub fn clamp(&self, ask: Duration) -> Duration {
        let remaining = self.remaining();
        if ask < remaining { ask } else { remaining }
    }

    /// True when no budget remains, i.e. no further I/O may start.
    pub fn is_expired(&self) -> bool {
        self.remaining().is_zero()
    }
}

impl std::fmt::Debug for Deadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deadline")
            .field("remaining", &self.remaining())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_budget_is_immediately_expired() {
        let deadline = Deadline::after(Duration::ZERO);
        assert!(deadline.is_expired());
        assert_eq!(deadline.remaining(), Duration::ZERO);
        assert_eq!(deadline.clamp(Duration::from_secs(2)), Duration::ZERO);
    }

    #[test]
    fn clamp_caps_request_to_remaining_budget() {
        let deadline = Deadline::after(Duration::from_secs(10));
        assert!(!deadline.is_expired());
        assert_eq!(
            deadline.clamp(Duration::from_millis(50)),
            Duration::from_millis(50)
        );
        assert!(deadline.clamp(Duration::from_secs(60)) <= Duration::from_secs(10));
    }

    #[test]
    fn huge_budget_does_not_panic_on_overflow() {
        let deadline = Deadline::after(Duration::MAX);
        assert!(!deadline.is_expired());
        assert_eq!(
            deadline.clamp(Duration::from_secs(2)),
            Duration::from_secs(2)
        );
    }
}
```

- [ ] **Step 2: Run `yi-agent-store` tests and check downstream callers**

Run:
```bash
rg "MonotonicClock|deadline::Clock|Deadline::with_clock" yi-agent-rs/crates || true
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-store
```
Expected: `rg` returns 0 matches; `yi-agent-store` tests (including the 3 new `deadline::tests`) pass.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store/src/deadline.rs
git commit -m "refactor(store): remove unused Clock trait from Deadline"
```

---

### Task 7: Remove Redundant `CardsLen` Trait in `yi-agent-kanban-runner`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs:130,393-401`

**Interfaces:**
- Consumes: none.
- Produces: `migrate.rs` calls `read_legacy_board(&board_path)?.cards().len()` directly.

- [ ] **Step 1: Replace `.cards_len()` call and delete `trait CardsLen`**

In `yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs`:
1. Line 130: change `read_legacy_board(&board_path)?.cards_len()` to `read_legacy_board(&board_path)?.cards().len()`.
2. Delete lines 393–401 (`trait CardsLen` and `impl CardsLen for Board`).

- [ ] **Step 2: Run `yi-agent-kanban-runner` tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-kanban-runner
```
Expected: All tests in `yi-agent-kanban-runner` pass.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-kanban-runner/src/migrate.rs
git commit -m "refactor(kanban-runner): remove single-impl CardsLen trait"
```

---

### Task 8: Fold `PowerProbe` and `NetProbe` into `TickInput` in `yi-agent-power`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-power/src/probe.rs:12-15,44-49,110-138,193-215`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/supervisor.rs:1-661`

**Interfaces:**
- Consumes: `Clock` (without `mono_trusted` from Task 5).
- Produces:
  - `yi_agent_power::probe::SystemPowerProbe::on_ac(&self) -> bool` (inherent method)
  - `yi_agent_power::probe::SystemNetProbe::state(&self) -> NetworkState` (inherent method)
  - `yi_agent_power::supervisor::TickInput { pub busy: bool, pub enabled: bool, pub on_ac: bool, pub network: NetworkState }`
  - `yi_agent_power::supervisor::Supervisor::new(clock: Arc<dyn Clock>, assertion: Box<dyn Assertion>, enabled: bool) -> Self`
  - `yi_agent_power::supervisor::Supervisor::tick(&mut self, input: TickInput)`
  - Removed symbols: `PowerProbe`, `NetProbe`.

- [ ] **Step 1: Convert `SystemPowerProbe::on_ac` and `SystemNetProbe::state` to inherent methods**

In `yi-agent-rs/crates/yi-agent-power/src/probe.rs`:
1. Delete `pub trait PowerProbe` (lines 12–14) and `pub trait NetProbe` (lines 44–48).
2. Merge `on_ac` into `impl SystemPowerProbe`:
```rust
impl SystemPowerProbe {
    pub fn new() -> Self {
        Self
    }

    #[cfg(target_os = "macos")]
    pub fn on_ac(&self) -> bool {
        mac::providing_power_source_type()
            .map(|ty| is_on_ac(&ty))
            .unwrap_or(true)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn on_ac(&self) -> bool {
        true
    }
}
```
3. Merge `state` into `impl SystemNetProbe`:
```rust
impl SystemNetProbe {
    pub fn new() -> Self {
        Self
    }

    pub fn state(&self) -> NetworkState {
        // 采样失败（含无 unix 支持的构建）是 `Unknown`，不是 `Offline`。
        match collect_interfaces() {
            Some(interfaces) => network_state(&interfaces),
            None => NetworkState::Unknown,
        }
    }
}
```

- [ ] **Step 2: Introduce `TickInput` and simplify `Supervisor` in `supervisor.rs`**

In `yi-agent-rs/crates/yi-agent-power/src/supervisor.rs`:
1. Change import on line 8 to `use crate::probe::NetworkState;`.
2. Add `TickInput`:
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickInput {
    pub busy: bool,
    pub enabled: bool,
    pub on_ac: bool,
    pub network: NetworkState,
}
```
3. Update `Supervisor` struct, `new`, and `tick`:
```rust
pub struct Supervisor {
    clock: Arc<dyn Clock>,
    assertion: Box<dyn Assertion>,
    policy: Policy,
    /// 上一拍采到的网络状态，仅用于 Unknown 边沿日志。
    last_network_state: Option<NetworkState>,
}

impl Supervisor {
    pub fn new(
        clock: Arc<dyn Clock>,
        assertion: Box<dyn Assertion>,
        enabled: bool,
    ) -> Self {
        let mut policy = Policy::new();
        if !enabled {
            policy.on_disabled();
        }
        Self {
            clock,
            assertion,
            policy,
            last_network_state: None,
        }
    }

    pub fn set_windows(&mut self, grace: Duration, watchdog_slack: Duration) {
        self.policy.set_windows(grace, watchdog_slack);
    }

    pub fn tick(&mut self, input: TickInput) {
        if !input.enabled {
            self.policy.on_disabled();
            self.release_if_held();
            return;
        }
        self.policy.re_enable();

        let Some(now) = self.clock.sample() else {
            // 两条时钟都取不到：任何不确定都倒向「允许睡」。
            self.policy.on_disabled();
            self.release_if_held();
            return;
        };

        let state = input.network;
        if entered_unknown(self.last_network_state, state) {
            eprintln!(
                "[yi-agent-power] network state is unknown (no trustworthy interface snapshot); \
                 keeping the sleep assertion eligible while other conditions hold"
            );
        }
        self.last_network_state = Some(state);

        let snapshot = Snapshot {
            on_ac: input.on_ac,
            // 只有确认离线才不给资格；Unknown 仍是资格。策略本身不知道采样错误。
            online: state.eligible(),
            busy: input.busy,
        };
        match self.policy.decide(&snapshot, now) {
            Decision::Hold => {
                if !self.assertion.is_held() && !self.assertion.acquire() {
                    eprintln!(
                        "[yi-agent-power] could not create the power assertion; will retry on the next hold edge"
                    );
                }
            }
            Decision::Idle => self.release_if_held(),
        }
    }
```

- [ ] **Step 3: Update all `supervisor.rs` unit tests**

In `yi-agent-rs/crates/yi-agent-power/src/supervisor.rs` `mod tests`:
1. Delete `FixedPower`, `FixedNet`, and their `PowerProbe` / `NetProbe` impls.
2. Update all `Supervisor::new(...)` calls to pass `(clock, assertion, enabled)` only.
3. Update all `sup.tick(...)` calls to pass `TickInput { busy, enabled, on_ac, network }` (preserving every test scenario: AC vs battery, Online/Offline/Unknown transitions, grace window, watchdog slack, disabled early-return, drop release).

- [ ] **Step 4: Run `yi-agent-power` tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-power
```
Expected: All `yi-agent-power` unit tests pass. (Note: `yi-agent-app-server` will be updated in Task 9.)

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-power
git commit -m "refactor(power): fold PowerProbe and NetProbe traits into TickInput"
```

---

### Task 9: Adapt `yi-agent-app-server` `PowerGuard` to `TickInput` and Environment Sampler Closure

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs:1-805`

**Interfaces:**
- Consumes: `yi_agent_power::supervisor::{Supervisor, TickInput}`, `SystemPowerProbe::on_ac`, `SystemNetProbe::state` (from Task 8).
- Produces: `PowerGuard::spawn` (unchanged public signature) and `PowerGuard::spawn_with_factory` accepting `factory: FnOnce() -> (Supervisor, S)` where `S: FnMut() -> (bool, NetworkState)`.

- [ ] **Step 1: Update `PowerGuard::spawn`, `spawn_with_factory`, and `run_worker`**

In `yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs`:
1. Import `TickInput` from `yi_agent_power::supervisor` and `NetworkState` from `yi_agent_power::probe`.
2. Update `PowerGuard::spawn`:
```rust
    pub(crate) fn spawn(enabled: bool, grace_secs: u64) -> Self {
        let initial = GuardInputs {
            busy: false,
            enabled,
            grace_secs,
            stop: false,
        };
        Self::spawn_with_factory(
            initial,
            move || {
                let clock = Arc::new(SystemClock::new()) as Arc<dyn Clock>;
                let power = SystemPowerProbe::new();
                let net = SystemNetProbe::new();
                let supervisor =
                    Supervisor::new(clock, platform_assertion(ASSERTION_LABEL), enabled);
                let sample_env = move || (power.on_ac(), net.state());
                (supervisor, sample_env)
            },
            |_| {},
        )
    }
```
3. Update `spawn_with_factory` and `run_worker`:
```rust
    pub(crate) fn spawn_with_factory<F, S, A>(
        initial: GuardInputs,
        factory: F,
        after_tick: A,
    ) -> Self
    where
        F: FnOnce() -> (Supervisor, S) + Send + 'static,
        S: FnMut() -> (bool, NetworkState) + 'static,
        A: FnMut(GuardInputs) + Send + 'static,
    {
        let shared: SharedInputs = Arc::new((Mutex::new(initial), Condvar::new()));
        let shared_in = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("yi-agent-power".to_string())
            .spawn(move || run_worker(shared_in, factory, after_tick))
            .expect("spawn the power guard thread");
        Self {
            shared,
            handle: Some(handle),
        }
    }
```
In `run_worker`:
```rust
fn run_worker<F, S, A>(shared: SharedInputs, make_supervisor: F, mut after_tick: A)
where
    F: FnOnce() -> (Supervisor, S),
    S: FnMut() -> (bool, NetworkState),
    A: FnMut(GuardInputs),
{
    let (mut supervisor, mut sample_env) = make_supervisor();
    let (lock, cv) = &*shared;
    loop {
        let snapshot = *lock.lock().unwrap_or_else(|p| p.into_inner());
        if snapshot.stop {
            break;
        }
        let grace = Duration::from_secs(snapshot.grace_secs);
        supervisor.set_windows(grace, slack_for(grace));
        let input = if snapshot.enabled {
            let (on_ac, network) = sample_env();
            TickInput {
                busy: snapshot.busy,
                enabled: true,
                on_ac,
                network,
            }
        } else {
            TickInput {
                busy: snapshot.busy,
                enabled: false,
                on_ac: true,
                network: NetworkState::Unknown,
            }
        };
        supervisor.tick(input);
        after_tick(snapshot);
        // ... existing Condvar wait loop unchanged ...
    }
    drop(supervisor);
}
```

- [ ] **Step 2: Update `power_guard.rs` tests and preserve Drop-during-tick concurrency test**

In `yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs` `mod tests`:
1. Remove `PowerProbe` and `NetProbe` imports; delete `Battery`, `AlwaysOnline`, and `BlockingPower` structs.
2. Update `battery_online_supervisor` helper to return `(Supervisor, impl FnMut() -> (bool, NetworkState))` with `|| (false, NetworkState::Online)`.
3. Update `sleep_hardening_drop_during_blocked_tick_waits_and_releases_once`:
```rust
            move || {
                let mut entered = Some(entered_tx);
                let supervisor =
                    Supervisor::new(factory_clock, factory_assertion.handle(), true);
                let sample_env = move || {
                    if let Some(tx) = entered.take() {
                        let _ = tx.send(());
                        factory_barrier.wait();
                    }
                    (true, NetworkState::Online)
                };
                (supervisor, sample_env)
            },
```
4. Update all remaining `spawn_with_factory` calls in `power_guard.rs` tests to return `(Supervisor, sample_env)`.

- [ ] **Step 3: Verify zero `PowerProbe`/`NetProbe` references and run `yi-agent-app-server` tests**

Run:
```bash
rg "PowerProbe|NetProbe" yi-agent-rs/crates || true
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent-power && just test-crate yi-agent-app-server
```
Expected: `rg` returns 0 matches; both `yi-agent-power` and `yi-agent-app-server` pass all tests including `sleep_hardening_drop_during_blocked_tick_waits_and_releases_once`.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/power_guard.rs
git commit -m "refactor(app-server): adapt PowerGuard to TickInput and sampler closure"
```

---

### Task 10: Introduce `TuiTestHarness` and Migrate `run_tui_with_backend_and_events*` Calls

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs` (add `TuiTestHarness` & `TuiTestRun` under `#[cfg(test)]`)
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` (migrate the 33 `run_tui_with_backend_and_events` / `run_tui_with_backend_and_events_themed` call sites)

**Interfaces:**
- Consumes: `EventSource` (unchanged), `TuiApp::build`.
- Produces:
  - `TuiTestRun { pub(crate) dropped: usize, pub(crate) history: HistoryState, pub(crate) input: InputLine, pub(crate) title: TitleHandle }`
  - `TuiTestHarness::new(agent_rx, channels, is_running, config, catalog) -> Self`
  - Chainable setters: `.theme(...)`, `.model(...)`, `.history(...)`, `.input(...)`, `.title(...)`, `.process_manager(...)`, `.workdir(...)`, `.mcp(...)`, `.side_runtime(...)`, `.context_inspector(...)`, `.session_seed(...)`
  - `.run<B: Backend, E: EventSource>(self, terminal: &mut Terminal<B>, events: &E) -> std::io::Result<TuiTestRun>`

- [ ] **Step 1: Add `TuiTestHarness` and `TuiTestRun` in `yi-agent/src/tui/app/mod.rs`**

Add under `#[cfg(test)]` in `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`:
```rust
#[cfg(test)]
pub(crate) struct TuiTestRun {
    pub(crate) dropped: usize,
    pub(crate) history: HistoryState,
    pub(crate) input: InputLine,
    pub(crate) title: crate::tui::title::TitleHandle,
}

#[cfg(test)]
pub(crate) struct TuiTestHarness<'a> {
    agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
    channels: TuiChannels,
    is_running: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
    config: &'a TuiConfigSnapshot,
    catalog: &'a yi_agent_runtime::models::ModelCatalog,
    theme: TuiTheme,
    model: String,
    history: Option<HistoryState>,
    input: Option<InputLine>,
    title: crate::tui::title::TitleHandle,
    process_manager: Option<std::sync::Arc<yi_agent_tools::ProcessManager>>,
    workdir: Option<std::path::PathBuf>,
    mcp: Option<std::sync::Arc<yi_agent_mcp::McpManager>>,
    side_runtime: SideRuntime,
    context_inspector: Option<&'a std::sync::Arc<yi_agent_core::ContextInspector>>,
    session_seed: TuiSessionSeed,
}

#[cfg(test)]
impl<'a> TuiTestHarness<'a> {
    pub(crate) fn new(
        agent_rx: tokio::sync::mpsc::Receiver<AgentEvent>,
        channels: TuiChannels,
        is_running: &'a std::sync::Arc<std::sync::atomic::AtomicBool>,
        config: &'a TuiConfigSnapshot,
        catalog: &'a yi_agent_runtime::models::ModelCatalog,
    ) -> Self {
        Self {
            agent_rx,
            channels,
            is_running,
            config,
            catalog,
            theme: TuiTheme::DARK,
            model: "test-model".to_string(),
            history: None,
            input: None,
            title: crate::tui::title::TitleHandle::disabled(),
            process_manager: None,
            workdir: None,
            mcp: None,
            side_runtime: SideRuntime::disabled(),
            context_inspector: None,
            session_seed: TuiSessionSeed::default(),
        }
    }

    pub(crate) fn theme(mut self, theme: TuiTheme) -> Self {
        self.theme = theme;
        self
    }

    pub(crate) fn model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub(crate) fn history(mut self, history: HistoryState) -> Self {
        self.history = Some(history);
        self
    }

    pub(crate) fn input(mut self, input: InputLine) -> Self {
        self.input = Some(input);
        self
    }

    pub(crate) fn title(mut self, title: crate::tui::title::TitleHandle) -> Self {
        self.title = title;
        self
    }

    pub(crate) fn process_manager(
        mut self,
        process_manager: std::sync::Arc<yi_agent_tools::ProcessManager>,
    ) -> Self {
        self.process_manager = Some(process_manager);
        self
    }

    pub(crate) fn workdir(mut self, workdir: std::path::PathBuf) -> Self {
        self.workdir = Some(workdir);
        self
    }

    pub(crate) fn mcp(mut self, mcp: std::sync::Arc<yi_agent_mcp::McpManager>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    pub(crate) fn side_runtime(mut self, side_runtime: SideRuntime) -> Self {
        self.side_runtime = side_runtime;
        self
    }

    pub(crate) fn context_inspector(
        mut self,
        inspector: Option<&'a std::sync::Arc<yi_agent_core::ContextInspector>>,
    ) -> Self {
        self.context_inspector = inspector;
        self
    }

    pub(crate) fn session_seed(mut self, seed: TuiSessionSeed) -> Self {
        self.session_seed = seed;
        self
    }

    pub(crate) fn run<B: Backend, E: EventSource>(
        self,
        terminal: &mut Terminal<B>,
        events: &E,
    ) -> std::io::Result<TuiTestRun> {
        let workdir = self.workdir.unwrap_or_else(std::env::temp_dir);
        let process_manager = self
            .process_manager
            .unwrap_or_else(|| yi_agent_tools::ProcessManager::new(workdir.clone()));
        let mcp = self.mcp.unwrap_or_else(yi_agent_mcp::McpManager::empty);
        let mut app = TuiApp::build(
            self.agent_rx,
            self.channels,
            std::sync::Arc::clone(self.is_running),
            &self.model,
            process_manager,
            workdir,
            mcp,
            self.config,
            self.catalog,
            Vec::new(),
            self.side_runtime,
            self.theme,
            self.title,
            self.context_inspector.cloned(),
            &self.session_seed,
        );
        if let Some(history) = self.history {
            app.main_history = history;
        }
        if let Some(input) = self.input {
            app.main_input = input;
        }
        let dropped = app.run(terminal, events)?;
        Ok(TuiTestRun {
            dropped,
            history: app.main_history,
            input: app.main_input,
            title: app.io.title,
        })
    }
}
```

- [ ] **Step 2: Migrate all 33 `run_tui_with_backend_and_events*` calls in `tests.rs`**

In `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`:
- Replace every `run_tui_with_backend_and_events(&mut terminal, &mut agent_rx, &input_tx, &interrupt_tx, &kill_tx, &control_tx, &decision_tx, &is_running, &events, &config, &catalog)` with `TuiTestHarness::new(agent_rx, TuiChannels { input: input_tx.clone(), interrupt: interrupt_tx.clone(), kill: kill_tx.clone(), control: control_tx.clone(), decision: decision_tx.clone(), side: None }, &is_running, &config, &catalog).run(&mut terminal, &events)` (or a tiny test-local `test_channels(...)` helper in `tests.rs` if multiple tests share the same 5-channel construction).
- Replace the 1 `run_tui_with_backend_and_events_themed(..., theme)` call with `.theme(theme).run(&mut terminal, &events)`.
- Keep every single test assertion identical.

- [ ] **Step 3: Delete `run_tui_with_backend_and_events` and `run_tui_with_backend_and_events_themed` from `mod.rs`**

Delete lines 245–328 of `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`.

- [ ] **Step 4: Run `yi-agent` TUI tests**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just test-crate yi-agent
```
Expected: All `yi-agent` tests pass.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "refactor(tui): introduce TuiTestHarness and remove top two test wrappers"
```

---

### Task 11: Migrate `run_loop*` Calls, Delete Remaining Test Wrappers, and Run Full Workspace CI

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` (migrate the 18 `run_loop` / `run_loop_with_side` call sites)
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs` (delete `run_loop`, `run_loop_with_side`, and `TuiApp::for_test`)

**Interfaces:**
- Consumes: `TuiTestHarness` and `TuiTestRun` (from Task 10).
- Produces: Single test entry point `TuiTestHarness` in `tui/app/mod.rs`; zero `run_loop*` / `run_tui_with_backend_and_events*` / `TuiApp::for_test` wrappers remaining.

- [ ] **Step 1: Migrate all 18 `run_loop` and `run_loop_with_side` calls in `tests.rs`**

In `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs`:
- Replace every `run_loop(...)` and `run_loop_with_side(...)` call with `TuiTestHarness::new(...).history(...).input(...).model(...).process_manager(...).workdir(...).mcp(...).theme(...).title(...).side_runtime(...).context_inspector(...).session_seed(...).run(&mut terminal, &events)` (passing only the non-default setters each test needs).
- Read post-run assertions from the returned `TuiTestRun` (`run.dropped`, `run.history`, `run.input`, `run.title`).

- [ ] **Step 2: Delete `run_loop`, `run_loop_with_side`, and `TuiApp::for_test` from `mod.rs`**

In `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`:
1. Delete `fn run_loop` and `fn run_loop_with_side` (formerly lines 970–1064).
2. Delete `TuiApp::for_test` (formerly lines 1153–1186).
3. Verify `EventSource` trait remains intact.

- [ ] **Step 3: Verify global symbol zero-count across workspace**

Run:
```bash
rg "PrefixExtractor|LlmPrefixExtractor|StdioLauncher|LaunchedStdio|empty_with_launcher|load_and_probe_with|register_mcp_tools_with|DriverGate|driver_gate|UnavailableWorkspaceService|fn mono_trusted|\.mono_trusted\(|MonotonicClock|CardsLen|PowerProbe|NetProbe|run_tui_with_backend_and_events|run_loop_with_side|fn run_loop\b|TuiApp::for_test" yi-agent-rs/crates || true
```
Expected: 0 matches across all of `yi-agent-rs/crates/`.

- [ ] **Step 4: Run `cargo fmt --all` and full `just ci` gate**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: All 24 CI gates pass with exit code 0.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs
git commit -m "refactor(tui): remove run_loop wrappers and complete abstraction cleanup"
```
