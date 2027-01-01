# Bash Foreground Wait Budget, Auto-Backgrounding & Hardening Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace `bash`'s 120s hard-kill timeout and dead `expected_timeout_sec` idle watchdog with a 60s default foreground wait budget (1–600s) that seamlessly hands still-running commands over to `ProcessManager` (`process_id` + `next_cursor`), add blocking `wait_sec` support to `process_read`, and harden `bash` (fix `biased;` starvation, 2s reader drain, unified `SIGTERM -> 3s -> SIGKILL`, non-interactive default env vars, TUI cleanup).

**Architecture:** `BashTool` gains an optional `Arc<ProcessManager>` injected from `yi-agent-runtime/src/bootstrap.rs` (the same instance already backing `process_start`/`list`/`read`/`kill`). When `bash`'s foreground wait budget expires and `kill_on_timeout` is `false`, `BashTool` transfers the live `Child`, Windows `WinJobHandle`, buffered output, active stream channels, and `StdoutStreamFilter` to `ProcessManager::adopt`, returning `ToolResult::text` without emitting `ToolEvent::Timeout` or `ToolEvent::Exit`. `ProcessReadTool` gains `wait_sec` backed by a subscribe-before-check `ProcessManager::read_wait`.

**Tech Stack:** Rust (`yi-agent-tools`, `yi-agent-runtime`, `yi-agent`), `tokio` (`process`, `sync::broadcast`, `sync::mpsc`, `time`), `serde` / `serde_json`, `cargo nextest`, `just`.

**Global Constraints:**
- Never emit `ToolEvent::Timeout` or `ToolEvent::Exit` on the auto-backgrounding path (both `app-server/src/translate.rs` and `tui/state.rs` rely on `ToolResult { is_error: false }` with no prior timeout/exit event to mark the call `Completed` / `Done`).
- Never drop `expected_timeout_sec` compatibility: `BashArgs` must NOT use `#[serde(deny_unknown_fields)]`, so legacy callers passing `expected_timeout_sec` continue to deserialize cleanly.
- On `ProcessManager::adopt` failure (capacity full or shutting down), ownership of `Child`, Windows `WinJobHandle`, and reader handles MUST be returned to `BashTool` so the process group is cleanly terminated with zero leaks.
- `ProcessManager::read_wait` MUST call `self.subscribe()` BEFORE checking the process table under the mutex, avoiding missed `Output`/`Exited`/`Killed` events.
- Do not modify `bash`'s normal-exit process-group cleanup (`drop(pgid_guard)` before `reader_wait`).
- Do not touch `app-server` protocol types or desktop frontend files.
- All commands below run from `yi-agent-rs/` unless stated otherwise.

---

### Task 1: Expose `StdoutStreamFilter` and Add `ProcessManager::adopt`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs` (make `StdoutStreamFilter` `pub(crate)`)
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (raise slot cap to `MAX_MANAGED_PROCESSES = 32`, add `ProcessAdoptRequest`, `ProcessAdoptResult`, `ProcessAdoptError`, `ProcessManager::adopt`, and channel-forwarding reader helper)

**Interfaces:**
- `pub(crate) struct StdoutStreamFilter` in `crate::shell::bash` with `pub(crate) fn new()`, `push(&mut self, data: &[u8]) -> Vec<u8>`, `finish(&mut self) -> Vec<u8>`.
- `pub(crate) const MAX_MANAGED_PROCESSES: usize = 32;` in `crate::process::manager`.
- `pub(crate) fn adopt(self: &Arc<Self>, req: ProcessAdoptRequest) -> Result<ProcessAdoptResult, ProcessAdoptError>` on `ProcessManager`.

- [ ] **Step 1: Write failing unit tests for `ProcessManager::adopt`**

Add tests in `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (`mod tests`):
1. `adopt_transfers_live_process_initial_buffers_and_streams_further_output`: spawns a short shell command (`printf 'before\n'; sleep 0.3; printf 'after\n'`), reads initial output into a buffer + channel, calls `manager.adopt(...)`, asserts `next_cursor == initial_stdout.len() as u64`, then polls `manager.read(Id, Some(next_cursor), 4096)` until exited and asserts `"after\n"` is received without duplicating `"before\n"`.
2. `adopt_returns_handles_on_shutting_down_without_leaking`: calls `manager.shutdown().await`, then calls `manager.adopt(...)`, asserts `Err(err)` with `err.reason.contains("shutting down")` and terminates `err.child` cleanly.
3. `adopt_respects_max_managed_processes_cap`: verifies the cap constant is `32` and returns `ProcessAdoptError` when full.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cargo nextest run -p yi-agent-tools -E 'test(adopt_)'
```
Expected: compile error (`adopt` and `ProcessAdoptRequest` do not exist yet).

- [ ] **Step 3: Implement `pub(crate) StdoutStreamFilter` and `ProcessManager::adopt`**

1. In `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`, change `struct StdoutStreamFilter` and its `new`/`push`/`finish` methods to `pub(crate)`.
2. In `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`:
   - Add `pub(crate) const MAX_MANAGED_PROCESSES: usize = 32;` and replace the hardcoded `16` in `ProcessManager::start` with `MAX_MANAGED_PROCESSES`.
   - Define `ProcessAdoptRequest`, `ProcessAdoptResult`, and `ProcessAdoptError`:
     ```rust
     pub(crate) struct ProcessAdoptRequest {
         pub command: String,
         pub cwd: PathBuf,
         pub pid: Option<u32>,
         pub child: tokio::process::Child,
         #[cfg(windows)]
         pub job: Option<WinJobHandle>,
         pub start_time: Instant,
         pub initial_stdout: Vec<u8>,
         pub initial_stderr: Vec<u8>,
         pub stdout_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
         pub stderr_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>>,
         pub stdout_filter: crate::shell::bash::StdoutStreamFilter,
         pub stdout_reader: tokio::task::JoinHandle<()>,
         pub stderr_reader: tokio::task::JoinHandle<()>,
         pub on_exit: OnExitPolicy,
         pub prevent_idle_sleep: bool,
     }

     pub(crate) struct ProcessAdoptResult {
         pub process_id: String,
         pub next_cursor: u64,
     }

     pub(crate) struct ProcessAdoptError {
         pub reason: String,
         pub child: tokio::process::Child,
         #[cfg(windows)]
         pub job: Option<WinJobHandle>,
         pub stdout_reader: tokio::task::JoinHandle<()>,
         pub stderr_reader: tokio::task::JoinHandle<()>,
     }
     ```
   - Implement `ProcessManager::adopt(self: &Arc<Self>, req: ProcessAdoptRequest) -> Result<ProcessAdoptResult, ProcessAdoptError>`:
     - Under `self.lock_processes()`:
       - If `self.shutting_down.load(Ordering::SeqCst)` -> return `Err(ProcessAdoptError { reason: "process manager is shutting down".into(), child: req.child, #[cfg(windows)] job: req.job, stdout_reader: req.stdout_reader, stderr_reader: req.stderr_reader })`.
       - Prune terminal processes without live job trees (exact same `processes.retain(...)` as `start`).
       - If `processes.len() >= MAX_MANAGED_PROCESSES` -> return `Err(ProcessAdoptError { reason: "maximum managed process count reached".into(), ... })`.
       - Generate `process_id = self.next_process_id()`.
       - Seed `StreamRingBuffer`s with `req.initial_stdout` and `req.initial_stderr`, advancing `output_cursor` for each non-empty slice:
         ```rust
         let mut stdout = StreamRingBuffer::new(DEFAULT_STREAM_CAP_BYTES);
         let mut stderr = StreamRingBuffer::new(DEFAULT_STREAM_CAP_BYTES);
         let mut output_cursor: u64 = 0;
         if !req.initial_stdout.is_empty() {
             stdout.push_at(output_cursor, &req.initial_stdout);
             output_cursor = output_cursor.saturating_add(req.initial_stdout.len() as u64);
         }
         if !req.initial_stderr.is_empty() {
             stderr.push_at(output_cursor, &req.initial_stderr);
             output_cursor = output_cursor.saturating_add(req.initial_stderr.len() as u64);
         }
         ```
       - Insert `ManagedProcess` with `status: ProcessStatus::Running`, `ready: false`, `child: Some(SpawnedChild { child: req.child })`, `#[cfg(windows)] job: req.job`, `start_time: req.start_time`, `on_exit: req.on_exit`, `prevent_idle_sleep: req.prevent_idle_sleep`.
     - Outside lock:
       - Spawn stdout channel forwarder holding `Weak<ProcessManager>` + `req.stdout_filter` + `req.stdout_reader.abort_handle()`: reads chunks from `stdout_rx`, pushes through `stdout_filter.push(&chunk)`, calls `manager.append_output(&process_id, StreamKind::Stdout, &filtered)` if non-empty; on EOF calls `stdout_filter.finish()` and appends remaining bytes; aborts `stdout_reader` if manager dropped.
       - Spawn stderr channel forwarder holding `Weak<ProcessManager>` + `req.stderr_reader.abort_handle()`: reads chunks from `stderr_rx` and calls `manager.append_output(&process_id, StreamKind::Stderr, &chunk)`; aborts `stderr_reader` if manager dropped.
       - Call `self.spawn_waiter(process_id.clone())` and `self.emit(ProcessEvent::Started { process_id: process_id.clone() })`.
       - Return `Ok(ProcessAdoptResult { process_id, next_cursor: output_cursor })`.

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cargo nextest run -p yi-agent-tools -E 'test(adopt_)'
```
Expected: all 3 tests pass.

- [ ] **Step 5: Commit Task 1**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs
git commit -m "feat(tools): add ProcessManager::adopt for live process handoff"
```

---

### Task 2: Add Blocking `wait_sec` Support to `ProcessManager` & `ProcessReadTool`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (add `MAX_READ_WAIT_SEC = 300`, `ProcessManager::read_wait`)
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs` (add `wait_sec: Option<u64>` to `ProcessReadArgs`, update schema & description, route to `read_wait`)

**Interfaces:**
- `pub const MAX_READ_WAIT_SEC: u64 = 300;` in `crate::process::manager` (re-exported in `process/mod.rs`).
- `pub async fn read_wait(&self, selector: ProcessSelector, cursor: Option<u64>, max_bytes: usize, wait: Duration) -> Result<ProcessReadResult, String>` on `ProcessManager`.
- `ProcessReadArgs.wait_sec: Option<u64>` (default `0`, clamped to `0..=MAX_READ_WAIT_SEC`).

- [ ] **Step 1: Write failing unit tests for `read_wait` and `ProcessReadTool` `wait_sec`**

Add tests in `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` and `process/tools.rs`:
1. `read_wait_returns_immediately_when_output_already_available`: output already buffered after cursor -> returns in < 200ms even with `wait = 5s`.
2. `read_wait_blocks_until_new_output_arrives`: process sleeps 200ms then prints `"hello\n"` -> `read_wait(..., Some(cursor), 4096, Duration::from_secs(5))` returns `"hello\n"` well before 5s.
3. `read_wait_blocks_until_process_exits_without_output`: process sleeps 200ms then exits silently -> `read_wait` wakes on `ProcessEvent::Exited` and returns `status: Exited { code: Some(0) }` well before 5s.
4. `read_wait_returns_empty_result_on_timeout`: process sleeps 5s silently -> `read_wait(..., Duration::from_millis(200))` returns `Ok(result)` with `status: Running`, empty `stdout`/`stderr` after ~200ms.
5. `process_read_tool_schema_exposes_wait_sec_and_clamps_high_values`: validates schema property `wait_sec` and that `wait_sec: 0` behaves identically to omitted.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cargo nextest run -p yi-agent-tools -E 'test(read_wait_) | test(process_read_tool_schema_exposes_wait_sec)'
```
Expected: compile error (`read_wait` does not exist yet).

- [ ] **Step 3: Implement `ProcessManager::read_wait` and wire `ProcessReadTool`**

1. In `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`:
   ```rust
   pub const MAX_READ_WAIT_SEC: u64 = 300;
   ```
   Implement `read_wait`:
   ```rust
   pub async fn read_wait(
       &self,
       selector: ProcessSelector,
       cursor: Option<u64>,
       max_bytes: usize,
       wait: Duration,
   ) -> Result<ProcessReadResult, String> {
       if wait.is_zero() || cursor.is_none() {
           return self.read(selector, cursor, max_bytes).await;
       }
       if max_bytes == 0 {
           return Err("max_bytes must be greater than 0".into());
       }
       let process_id = self.selector_to_id(&selector)?;
       // Subscribe BEFORE reading so we cannot miss an Output/Exited/Killed
       // broadcast that lands between the initial check and entering recv().
       let mut events = self.subscribe();
       let initial = self
           .read(ProcessSelector::Id(process_id.clone()), cursor, max_bytes)
           .await?;
       if !initial.stdout.is_empty()
           || !initial.stderr.is_empty()
           || is_terminal(&initial.status)
       {
           return Ok(initial);
       }

       let clamped = wait.min(Duration::from_secs(MAX_READ_WAIT_SEC));
       let deadline = time::Instant::now()
           .checked_add(clamped)
           .unwrap_or_else(|| time::Instant::now() + Duration::from_secs(MAX_READ_WAIT_SEC));

       loop {
           let remaining = deadline.saturating_duration_since(time::Instant::now());
           if remaining.is_zero() {
               return self
                   .read(ProcessSelector::Id(process_id), cursor, max_bytes)
                   .await;
           }
           match time::timeout(remaining, events.recv()).await {
               Ok(Ok(event)) => {
                   let matches_id = match &event {
                       ProcessEvent::Output { process_id: id }
                       | ProcessEvent::Exited { process_id: id, .. }
                       | ProcessEvent::Killed { process_id: id } => id == &process_id,
                       ProcessEvent::Started { .. } | ProcessEvent::Ready { .. } => false,
                   };
                   if !matches_id {
                       continue;
                   }
                   let next = self
                       .read(ProcessSelector::Id(process_id.clone()), cursor, max_bytes)
                       .await?;
                   if !next.stdout.is_empty()
                       || !next.stderr.is_empty()
                       || is_terminal(&next.status)
                   {
                       return Ok(next);
                   }
               }
               Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                   let next = self
                       .read(ProcessSelector::Id(process_id.clone()), cursor, max_bytes)
                       .await?;
                   if !next.stdout.is_empty()
                       || !next.stderr.is_empty()
                       || is_terminal(&next.status)
                   {
                       return Ok(next);
                   }
               }
               Ok(Err(broadcast::error::RecvError::Closed)) | Err(_) => {
                   return self
                       .read(ProcessSelector::Id(process_id), cursor, max_bytes)
                       .await;
               }
           }
       }
   }
   ```
2. In `yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs`:
   - Add `wait_sec: Option<u64>` to `ProcessReadArgs`.
   - Add `"wait_sec"` to `ProcessReadTool::schema()` (`"type": "integer"`, `"minimum": 0`, `"maximum": MAX_READ_WAIT_SEC`, `"default": 0`, clear description explaining blocking wait until new output, process exit, or `wait_sec` expires).
   - Update `ProcessReadTool::description()` to mention optional `wait_sec`.
   - In `ProcessReadTool::call`: compute `let wait_sec = args.wait_sec.unwrap_or(0).min(MAX_READ_WAIT_SEC);` and call `self.manager.read_wait(selector, args.cursor, max_bytes, Duration::from_secs(wait_sec)).await`.

- [ ] **Step 4: Run tests to verify they pass**

Run:
```bash
cargo nextest run -p yi-agent-tools -E 'test(read_wait_) | test(process_read_tool_schema_exposes_wait_sec)'
```
Expected: all 5 tests pass.

- [ ] **Step 5: Commit Task 2**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs yi-agent-rs/crates/yi-agent-tools/src/process/mod.rs
git commit -m "feat(tools): add blocking wait_sec support to process_read"
```

---

### Task 3: Redesign `BashTool` Timeout, Auto-Backgrounding & Hardening

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/tests/bash_stream.rs` (update any tests asserting old 120s / `expected_timeout_sec` behavior and add new tests)

**Interfaces:**
- `pub const DEFAULT_TIMEOUT: u64 = 60;`
- `pub const MIN_TIMEOUT: u64 = 1;`
- `pub const MAX_TIMEOUT: u64 = 600;`
- `BashTool::with_process_manager(mut self, manager: Arc<ProcessManager>) -> Self`
- `BashArgs { command: String, timeout: Option<u64>, kill_on_timeout: Option<bool> }`

- [ ] **Step 1: Write failing tests for the new `BashTool` behaviors**

Add tests in `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs` (and `tests/bash_stream.rs`):
1. `bash_auto_backgrounds_on_timeout_and_hands_off_to_process_manager`:
   - Construct `BashTool::new(ctx).with_process_manager(manager.clone())`.
   - Run `bash` with `command: "printf 'part1\\n'; sleep 2; printf 'part2\\n'"` and `timeout: 1`.
   - Assert `result.is_error == false`, output contains `status: running (moved to background after 1s)`, `process_id:`, `next_cursor:`, and `part1`.
   - Assert captured `ToolEvent`s contain NO `ToolEvent::Timeout` and NO `ToolEvent::Exit`.
   - Parse `process_id` and `next_cursor`, call `manager.read_wait(Id(process_id), Some(next_cursor), 4096, Duration::from_secs(5))` in a loop until `Exited { code: Some(0) }`, assert `"part2\n"` is received cleanly and `"part1"` is not duplicated.
2. `bash_kill_on_timeout_terminates_gracefully_and_emits_timeout_event`:
   - Run `bash` with `kill_on_timeout: true`, `timeout: 1`, and a script that traps `SIGTERM` (writes a marker file and exits 0) on Unix.
   - Assert `result.is_error == true`, `ToolEvent::Timeout` was emitted, error text contains `command timeout after 1s`, and the `SIGTERM` marker file exists.
3. `bash_timeout_does_not_starve_under_continuous_output`:
   - Run a tight loop printing lines continuously (`while true; do echo spam; done` on Unix) with `timeout: 1`, `kill_on_timeout: true`.
   - Assert `call_stream` returns within 6s (strictly proving `biased;` starvation is gone).
4. `bash_falls_back_to_kill_when_adopt_fails`:
   - Shut down `manager` before running `bash(..., timeout: 1)`, assert it falls back to terminating the process and returns `ToolResult::error` mentioning `could not move to background`.
5. `bash_accepts_legacy_expected_timeout_sec_and_clamps_timeout`:
   - Pass `{"command": "echo ok", "expected_timeout_sec": 300, "timeout": 0}` -> succeeds without error.
   - Pass `{"command": "echo ok", "timeout": 999999999999}` -> succeeds without panic.
6. `bash_injects_default_non_interactive_env_without_overriding_session_env`:
   - Verify `PAGER=cat`, `GIT_PAGER=cat`, `GIT_TERMINAL_PROMPT=0`, `DEBIAN_FRONTEND=noninteractive`, `PIP_NO_INPUT=1`, `CARGO_TERM_PROGRESS_WHEN=never` are present by default, and that an explicit `session_env` entry like `("PAGER", "less")` wins over the default.

- [ ] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cargo nextest run -p yi-agent-tools -E 'test(bash_auto_backgrounds) | test(bash_kill_on_timeout) | test(bash_timeout_does_not_starve) | test(bash_falls_back_to_kill) | test(bash_accepts_legacy) | test(bash_injects_default_non_interactive)'
```
Expected: compile/test failures.

- [ ] **Step 3: Implement `BashTool` changes in `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`**

1. Update constants:
   ```rust
   pub const DEFAULT_TIMEOUT: u64 = 60;
   pub const MIN_TIMEOUT: u64 = 1;
   pub const MAX_TIMEOUT: u64 = 600;
   const READER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
   const KILL_GRACE: Duration = Duration::from_secs(3);
   const KILL_REAP_WAIT: Duration = Duration::from_secs(2);

   const DEFAULT_NON_INTERACTIVE_ENV: &[(&str, &str)] = &[
       ("PAGER", "cat"),
       ("GIT_PAGER", "cat"),
       ("GIT_TERMINAL_PROMPT", "0"),
       ("DEBIAN_FRONTEND", "noninteractive"),
       ("PIP_NO_INPUT", "1"),
       ("CARGO_TERM_PROGRESS_WHEN", "never"),
   ];
   ```
2. Add `process_manager: Option<Arc<crate::ProcessManager>>` to `BashTool` (initialized to `None` in `new` / `with_sandbox`), plus:
   ```rust
   pub fn with_process_manager(mut self, manager: Arc<crate::ProcessManager>) -> Self {
       self.process_manager = Some(manager);
       self
   }
   ```
3. Add `take_job(&mut self) -> Option<WinJobHandle>` to `ProcessGroupGuard` and `disarm(&mut self)` to `ReaderAbortGuard` (storing `armed: bool` so `Drop` only aborts when armed).
4. Update `BashArgs`:
   ```rust
   #[derive(Deserialize)]
   struct BashArgs {
       command: String,
       #[serde(default)]
       timeout: Option<u64>,
       #[serde(default)]
       kill_on_timeout: Option<bool>,
   }
   ```
5. Update `BashTool::description()` and `BashTool::schema()` to document:
   - `timeout`: foreground wait budget in seconds, default `60`, range `1..=600`. When reached and `kill_on_timeout` is `false` (default), the running command is moved to background management (`process_id` + `next_cursor`) instead of killed.
   - `kill_on_timeout`: boolean, default `false`. If `true`, terminate the process group (`SIGTERM` then `SIGKILL`) when `timeout` expires instead of moving to background.
   - Remove `expected_timeout_sec` from schema.
6. Inject `DEFAULT_NON_INTERACTIVE_ENV` on `cmd`: for each `(k, v)`, set `cmd.env(k, v)` only if `std::env::var_os(k).is_none()` AND `!session_env.iter().any(|(ek, _)| ek == k)`.
7. Replace `hard_deadline` / `next_idle_deadline` in `call_stream`:
   - `let wait_secs = args.timeout.unwrap_or(DEFAULT_TIMEOUT).clamp(MIN_TIMEOUT, MAX_TIMEOUT);`
   - `let kill_on_timeout = args.kill_on_timeout.unwrap_or(false);`
   - `let start_time = std::time::Instant::now();`
   - `let deadline = tokio::time::Instant::now().checked_add(Duration::from_secs(wait_secs)).unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(MAX_TIMEOUT));`
   - Track filtered stdout bytes for handoff (`filtered_stdout_buf: Vec<u8>` updated with `streamed` bytes from `stdout_stream_filter.push(&data)` on every stdout chunk, capped at `DEFAULT_STREAM_CAP_BYTES` or using the already-filtered slice so Windows cwd sentinel never leaks into `ProcessManager`).
   - In `tokio::select!`: remove `next_idle_deadline` completely and place `_ = tokio::time::sleep_until(deadline) => { ... }` BEFORE `stdout_recv` / `stderr_recv` (with `biased;`, or without `biased;`) so high-volume output can NEVER starve the deadline!
   - On deadline:
     - If `!kill_on_timeout` and `let Some(manager) = &self.process_manager`:
       - Build `ProcessAdoptRequest` moving `child`, `pgid_guard.take_job()`, `stdout_rx`, `stderr_rx`, `stdout_stream_filter`, `stdout_reader`, `stderr_reader`, `initial_stdout: filtered_stdout_buf`, `initial_stderr: stderr_buf.clone()`, `start_time`, `on_exit: OnExitPolicy::Kill`, `prevent_idle_sleep: false`.
       - Match `manager.adopt(req)`:
         - `Ok(adopted)`:
           - `pgid_guard.disarm();`
           - `reader_guard.disarm();`
           - Flush `stdout_decoder.finish()` / `stderr_decoder.finish()` as `ToolEvent::OutputDelta` if non-empty.
           - Do NOT emit `ToolEvent::Timeout` or `ToolEvent::Exit`.
           - Return `ToolResult::text(format!("cwd: {}\nstatus: running (moved to background after {}s)\nprocess_id: {}\nnext_cursor: {}\nhint: Command is still running in the background. Use process_read(process_id=\"{}\", cursor={}, wait_sec=30) to wait for more output or completion, or process_kill(process_id=\"{}\") to stop it.\nstdout:\n{}\nstderr:\n{}", ...))`.
         - `Err(err)`:
           - Restore `child = err.child`, restore `job` into `pgid_guard`, record `adopt_err = Some(err.reason)`, and fall through to graceful termination (`stop_local`), emit `ToolEvent::Timeout`, `pgid_guard.disarm()`, drain readers within `READER_DRAIN_TIMEOUT`, emit `ToolEvent::Exit { code: None }`, and return `ToolResult::error(...)` including `could not move to background: <reason>`.
     - Else (`kill_on_timeout == true` or no `ProcessManager`):
       - Call `stop_local(&mut child, pgid_guard.job.as_ref()).await`, emit `ToolEvent::Timeout`, `pgid_guard.disarm()`, `timed_out = true`, break.
8. Update `reader_wait` after the loop to use `READER_DRAIN_TIMEOUT` (2s) instead of `idle_limit`.
9. Upgrade `stop_local` on Unix to `SIGTERM` process group -> poll up to `KILL_GRACE` (3s) until leader exited & group drained -> `SIGKILL` process group + `child.start_kill()` -> wait up to `KILL_REAP_WAIT` (2s). (Keep Windows Job Object / `taskkill /T` + `start_kill()` + wait.)
10. Update timeout error message to report `wait_secs` (actual clamped wait seconds) rather than raw `args.timeout.unwrap_or(120)`.

- [ ] **Step 4: Run all `yi-agent-tools` tests**

Run:
```bash
cargo nextest run -p yi-agent-tools
```
Expected: all unit & integration tests pass (update any pre-existing test in `bash.rs` or `tests/bash_stream.rs` that explicitly asserted `expected_timeout_sec` or `120` default).

- [ ] **Step 5: Commit Task 3**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs yi-agent-rs/crates/yi-agent-tools/tests/bash_stream.rs
git commit -m "feat(tools): replace bash hard timeout with auto-background wait budget and hardening"
```

---

### Task 4: Wire Shared `Arc<ProcessManager>` into `BashTool` via `yi-agent-tools` & `yi-agent-runtime`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`

**Interfaces:**
- Add `pub fn register_builtin_tools_with_process_manager(...)` in `yi-agent-tools/src/lib.rs` (keeping `register_builtin_tools_with_controller_env_and_image_dim` delegating with `process_manager: None` so existing callers remain 100% compatible).
- `yi-agent-runtime/src/bootstrap.rs` constructs `process_manager` BEFORE registering builtin tools and passes `Some(Arc::clone(&process_manager))` to `register_builtin_tools_with_process_manager`.

- [ ] **Step 1: Write a failing integration test in `yi-agent-tools/src/lib.rs`**

Add `builtin_registration_with_process_manager_enables_bash_auto_background`:
- Create a `ProcessManager::new(dir)` and call `register_builtin_tools_with_process_manager(&mut registry, ..., Some(Arc::clone(&pm)))`.
- Invoke the registered `bash` tool with `command: "sleep 3"`, `timeout: 1`.
- Assert the result is `Ok`, contains `process_id:`, and `pm.list()` contains 1 running process; then `pm.shutdown().await`.

- [ ] **Step 2: Run the test to verify it fails**

Run:
```bash
cargo nextest run -p yi-agent-tools -E 'test(builtin_registration_with_process_manager)'
```
Expected: compile error (`register_builtin_tools_with_process_manager` does not exist yet).

- [ ] **Step 3: Implement wiring in `lib.rs` and `bootstrap.rs`**

1. In `yi-agent-rs/crates/yi-agent-tools/src/lib.rs`:
   - Add `process_manager: Option<Arc<ProcessManager>>` parameter to internal `register_builtin_tools_with_options`.
   - When constructing `BashTool`:
     ```rust
     let mut bash = BashTool::with_sandbox(ctx, sandbox);
     if let Some(manager) = process_manager {
         bash = bash.with_process_manager(manager);
     }
     registry.register(Arc::new(bash));
     ```
   - Add `pub fn register_builtin_tools_with_process_manager(...)` delegating to `register_builtin_tools_with_options`, and keep `register_builtin_tools_with_controller_env_and_image_dim` passing `None`.
2. In `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs` (around L342-357):
   - Move `let process_manager = yi_agent_tools::ProcessManager::with_controller(primary, controller.clone(), sandbox_writable.clone());` above `register_builtin_tools_*`.
   - Call `yi_agent_tools::register_builtin_tools_with_process_manager(&mut registry, roots.to_vec(), controller.clone(), sandbox_writable, session_env.clone(), image_max_dim, Some(Arc::clone(&process_manager)));`.
   - Keep `yi_agent_tools::register_process_tools(&mut registry, Arc::clone(&process_manager));`.

- [ ] **Step 4: Run tests for `yi-agent-tools` and `yi-agent-runtime`**

Run:
```bash
cargo nextest run -p yi-agent-tools -p yi-agent-runtime
```
Expected: all tests pass.

- [ ] **Step 5: Commit Task 4**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/lib.rs yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs
git commit -m "feat(runtime): share ProcessManager with BashTool for auto-backgrounding"
```

---

### Task 5: TUI Cleanup & Project Management Docs Update

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/state.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs`
- Modify: `docs/project-management/yi-agent-tools.md`

- [ ] **Step 1: Update TUI state, input routing, and bash popup**

1. In `yi-agent-rs/crates/yi-agent/src/tui/state.rs`:
   - Rename `expected_timeout_sec: u32` -> `timeout_sec: u64` on `TaskState` and `RunningTaskRegistry::on_tool_call`.
   - Remove `exceeds_expected()` (or replace with `timeout_sec` display only, since hitting `timeout` moves the command to background rather than indicating a stuck process).
   - Update unit tests in `tui/state.rs`.
2. In `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs` (around L1070-1077):
   - Read `timeout` instead of `expected_timeout_sec`, defaulting to `yi_agent_tools::shell::bash::DEFAULT_TIMEOUT` (60), clamped to `MIN_TIMEOUT..=MAX_TIMEOUT`.
3. In `yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs` (around L261-273):
   - Render `" bash {} {} {:.1}s (wait {}s)"` using `task.timeout_sec` and remove the `" ! exceeds expected timeout"` warning line.
   - Update any snapshot/unit tests in `tui/bash_popup.rs`.

- [ ] **Step 2: Update `docs/project-management/yi-agent-tools.md`**

Update the `BashTool` timeout/backgrounding and `process_read` `wait_sec` entries (around line 93) to reflect the new 60s foreground wait budget (1–600s), auto-background handoff to `ProcessManager`, `kill_on_timeout`, and `process_read(wait_sec)` with verifiable code paths and test commands.

- [ ] **Step 3: Run `yi-agent` crate tests**

Run:
```bash
cargo nextest run -p yi-agent -E 'test(tui)'
```
Expected: all TUI tests pass.

- [ ] **Step 4: Commit Task 5**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/state.rs yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs yi-agent-rs/crates/yi-agent/src/tui/bash_popup.rs docs/project-management/yi-agent-tools.md
git commit -m "chore(tui): replace removed expected_timeout_sec display with bash wait budget"
```

---

### Task 6: Final Verification

**Files:** none (verification only)

- [ ] **Step 1: Format and run `just ci-fast`**

Run from `yi-agent-rs/`:
```bash
cargo fmt --all && just ci-fast
```
Expected: formatting clean, clippy clean, affected tests green, secret-check green.

- [ ] **Step 2: Verify no stale `expected_timeout_sec` references remain in Rust source**

Run from repo root:
```bash
rg "expected_timeout_sec" yi-agent-rs/crates/
```
Expected: 0 matches outside compatibility test cases that explicitly verify legacy arguments are ignored.
