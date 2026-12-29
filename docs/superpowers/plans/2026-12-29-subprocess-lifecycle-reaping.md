# Subprocess Lifecycle & Process-Group Reaping Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate subprocess and grandchild leaks across single `bash` calls, `ProcessManager`, `yi-agent` CLI/TUI/`app-server` exits, MCP stdio servers, Supervisor plugins, and Desktop sidecar restarts/exits—using only existing process-group / Windows Job Object primitives and Linux `PR_SET_PDEATHSIG`.

**Architecture:** Fix each subprocess boundary in place without introducing any new resident daemon or IPC protocol: (1) always reap the `bash` process group on normal exit and abort reader tasks on drop; (2) add synchronous `Drop` to `ProcessManager` and wire `process_manager.shutdown()` into Headless, TUI, and `app-server` exits; (3) add `SIGINT`/`SIGTERM` handling and full session teardown to `app-server`; (4) isolate MCP stdio and Supervisor plugin children in process groups / Windows Job Objects; (5) switch Desktop sidecar management from immediate direct-PID `SIGKILL` to process-group/Job isolation with a bounded graceful shutdown (`stdin` EOF + `SIGTERM` -> 1.5s -> group/Job `SIGKILL`).

**Tech Stack:** Rust (`tokio`, `libc`, `windows-sys`, `rmcp`), Tauri (`desktop/src-tauri`), `cargo nextest`, `just ci`.

## Global Constraints

- **No new external dependencies**: Only use crates already present in `yi-agent-rs/Cargo.toml` and `desktop/src-tauri/Cargo.toml` (`libc`, `windows-sys`, `tokio`).
- **No resident watchdog processes or new IPC protocols**: Reuse `setpgid(0, 0)` / `kill(-pgid, sig)`, Linux `PR_SET_PDEATHSIG`, and Windows `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
- **Preserve `OnExitPolicy::Keep` and detached daemons**: `OnExitPolicy::Keep` processes in `ProcessManager` and `yi-agent-supervisors/src/daemon.rs` must continue to outlive parent exit (never set `PR_SET_PDEATHSIG` or `KILL_ON_JOB_CLOSE` on `Keep` processes).
- **CI gates**: Run `cargo fmt --all` and `just ci-fast` in `yi-agent-rs/` before task commits; run `cargo test` in `desktop/src-tauri/` for desktop changes; run `just ci` before finishing.
- **No direct commits on `main`**: Work in a dedicated git worktree.

---

### Task 1: Tighten `process_group.rs` (Linux `PR_SET_PDEATHSIG`) and `bash.rs` (Always Reap + Abort Readers)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process_group.rs:16-33`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs:144-186, 320-410, 515-575`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs:680-690` (pass `die_with_parent: opts.on_exit == OnExitPolicy::Kill`)
- Test: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces: `pub(crate) fn configure_process_group(cmd: &mut Command)` (existing, sets `setpgid(0, 0)` only — safe for `OnExitPolicy::Keep`) and `pub(crate) fn configure_process_group_die_with_parent(cmd: &mut Command)` (sets `setpgid(0, 0)` + on Linux sets `PR_SET_PDEATHSIG(SIGKILL)` with `getppid() == parent_pid` race check).

- [ ] **Step 1: Write failing tests in `bash.rs` verifying background descendants are reaped on normal exit**

Add a Unix unit test in `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs` (inside `#[cfg(test)] mod tests`) that runs `bash` with a command spawning a background grandchild (`sh -c 'sleep 30 >/dev/null 2>&1 & echo $!'`), reads the grandchild PID from stdout, asserts `bash` succeeded, and asserts that after `call_stream` returns the grandchild PID is dead (`libc::kill(pid, 0) == -1` with `ESRCH`, polling briefly up to 500ms for kernel cleanup):

```rust
#[cfg(unix)]
#[tokio::test]
async fn normal_exit_reaps_background_grandchild_in_process_group() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = Arc::new(ToolsContext::new(dir.path().to_path_buf()));
    let tool = BashTool::new(ctx);
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);

    let out = tool
        .call_stream(
            serde_json::json!({
                "command": "sleep 30 </dev/null >/dev/null 2>&1 & echo $!"
            }),
            tx,
        )
        .await
        .unwrap();
    while rx.try_recv().is_ok() {}

    let bg_pid: i32 = out.trim().lines().last().unwrap().trim().parse().unwrap();

    // Poll briefly for SIGKILL delivery to complete.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut alive = true;
    while std::time::Instant::now() < deadline {
        if unsafe { libc::kill(bg_pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            alive = false;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    if alive {
        unsafe { libc::kill(bg_pid, libc::SIGKILL) };
    }
    assert!(!alive, "background grandchild {bg_pid} escaped bash normal exit");
}
```

Check if any existing test in `bash.rs` asserts that `nohup ... &` survives normal exit; note its name so Step 3 updates it to match the new contract.

- [ ] **Step 2: Run the new test and verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(normal_exit_reaps_background_grandchild_in_process_group)'
```
Expected: FAIL (`background grandchild ... escaped bash normal exit`) because `bash.rs:545` currently calls `pgid_guard.disarm()`.

- [ ] **Step 3: Implement `configure_process_group_die_with_parent`, remove normal-exit `disarm()`, and add `ReaderAbortGuard`**

1. In `yi-agent-rs/crates/yi-agent-tools/src/process_group.rs`:
   Add `configure_process_group_die_with_parent(cmd: &mut Command)`:
   ```rust
   #[cfg(unix)]
   pub(crate) fn configure_process_group_die_with_parent(cmd: &mut Command) {
       #[cfg(target_os = "linux")]
       let parent_pid = unsafe { libc::getpid() };
       unsafe {
           cmd.pre_exec(move || {
               if libc::setpgid(0, 0) == -1 {
                   return Err(std::io::Error::last_os_error());
               }
               #[cfg(target_os = "linux")]
               {
                   if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                       return Err(std::io::Error::last_os_error());
                   }
                   if libc::getppid() != parent_pid {
                       libc::_exit(128 + libc::SIGKILL);
                   }
               }
               Ok(())
           });
       }
   }

   #[cfg(not(unix))]
   pub(crate) fn configure_process_group_die_with_parent(_cmd: &mut Command) {}
   ```
2. In `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`:
   - On Unix spawn (around `:326`), use `crate::process_group::configure_process_group_die_with_parent(&mut cmd)` instead of `cmd.process_group(0)`.
   - In `ProcessGroupGuard::disarm(&mut self)`: remove the `job.set_kill_on_close(false)` call (keep only `self.armed = false;` for branches that already called `stop_local`).
   - Remove the normal-exit `pgid_guard.disarm();` at `:545`. Keep `pgid_guard.disarm();` only inside the two timeout branches (`:521`, `:531`) where `stop_local` already reaped the group.
   - Add a local `ReaderAbortGuard` right after spawning `stdout_reader` and `stderr_reader` (using `AbortHandle`s obtained via `stdout_reader.abort_handle()` / `stderr_reader.abort_handle()`):
     ```rust
     struct ReaderAbortGuard(tokio::task::AbortHandle, tokio::task::AbortHandle);
     impl Drop for ReaderAbortGuard {
         fn drop(&mut self) {
             self.0.abort();
             self.1.abort();
         }
     }
     let _reader_guard = ReaderAbortGuard(
         stdout_reader.abort_handle(),
         stderr_reader.abort_handle(),
     );
     ```
     Drop `pgid_guard` **before** `reader_wait` on normal exit (explicit `drop(pgid_guard);`) so any background child holding the stdout/stderr pipe write end is killed immediately and `reader_wait` observes EOF cleanly instead of blocking for `idle_limit`.
   - Update any legacy test in `bash.rs` that asserted `nohup ... &` stays alive after normal exit to assert the new reaping contract (or remove the contradictory assertion with a clear comment referencing `process_start`).
3. In `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (around `:685`):
   - Call `configure_process_group_die_with_parent(&mut cmd)` when `opts.on_exit == OnExitPolicy::Kill`, and `configure_process_group(&mut cmd)` when `opts.on_exit == OnExitPolicy::Keep`.

- [ ] **Step 4: Run `yi-agent-tools` tests and verify all pass**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-tools
```
Expected: All tests in `yi-agent-tools` PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-tools/src/process_group.rs \
        yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs \
        yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs
git commit -m "fix(tools): reap bash process groups on normal exit and add linux pdeathsig"
```

---

### Task 2: Add `Drop` to `ProcessManager` and Wire `shutdown()` in Headless & TUI Exits

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (add `impl Drop for ProcessManager` + unit tests)
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:2840-2863` (Headless `run` exit) and `:4415-4444` (TUI exit)
- Test: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces: `impl Drop for ProcessManager` — synchronously reaps all `OnExitPolicy::Kill` process groups/jobs when the last `Arc<ProcessManager>` is dropped; never touches `OnExitPolicy::Keep` processes.

- [ ] **Step 1: Write failing unit tests for `ProcessManager::drop`**

In `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs` (`#[cfg(test)] mod tests`), add two tests:
1. `drop_reaps_kill_on_exit_process_group_without_explicit_shutdown`: starts a `ProcessManager`, spawns a `sleep 30` (plus a background grandchild) with `OnExitPolicy::Kill`, drops the `Arc<ProcessManager>` **without** calling `.shutdown().await`, and asserts the process (and grandchild) is dead within 500ms.
2. `drop_preserves_keep_on_exit_process`: starts a `ProcessManager`, spawns a short-lived `sleep 5` with `OnExitPolicy::Keep`, drops the `Arc<ProcessManager>`, asserts the PID is still alive, and cleans up the test PID with `SIGKILL` before returning.

```rust
#[cfg(unix)]
#[tokio::test]
async fn drop_reaps_kill_on_exit_process_group_without_explicit_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = ProcessManager::new(dir.path().to_path_buf());
    let started = mgr
        .start(ProcessStartOptions {
            command: "sleep 30".into(),
            cwd: None,
            env: Default::default(),
            name: None,
            on_exit: OnExitPolicy::Kill,
            ready_pattern: None,
            ready_timeout_sec: None,
            prevent_idle_sleep: false,
        })
        .await
        .unwrap();
    let pid = started.snapshot.pid.unwrap() as i32;

    drop(mgr);

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut alive = true;
    while std::time::Instant::now() < deadline {
        if unsafe { libc::kill(pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            alive = false;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    if alive {
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    assert!(!alive, "Kill-policy process {pid} survived ProcessManager::drop");
}
```

- [ ] **Step 2: Run the new test and verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-tools -E 'test(drop_reaps_kill_on_exit_process_group_without_explicit_shutdown)'
```
Expected: FAIL because `ProcessManager` does not implement `Drop` yet.

- [ ] **Step 3: Implement `Drop for ProcessManager` and wire `process_manager.shutdown()` in Headless and TUI**

1. In `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`, implement `Drop`:
   ```rust
   impl Drop for ProcessManager {
       fn drop(&mut self) {
           self.shutting_down.store(true, Ordering::SeqCst);
           let mut processes = self
               .processes
               .lock()
               .unwrap_or_else(|poisoned| poisoned.into_inner());
           for process in processes.values_mut() {
               if process.on_exit != OnExitPolicy::Kill {
                   continue;
               }
               #[cfg(windows)]
               if let Some(job) = process.job.take() {
                   let _ = job.terminate(1);
               }
               #[cfg(unix)]
               {
                   let pgid = process
                       .child
                       .as_ref()
                       .and_then(|c| c.local_pid())
                       .or(process.pid);
                   if let Some(pgid) = pgid {
                       crate::process_group::signal_process_group(
                           pgid,
                           crate::process_group::SIGKILL,
                       );
                   }
               }
               if let Some(mut child) = process.child.take() {
                   child.force_kill_sync();
               }
           }
       }
   }
   ```
   (Add a small `fn force_kill_sync(&mut self)` on `SpawnedChild` calling `start_kill()` on `tokio::process::Child` so it never blocks in `Drop`.)
2. In `yi-agent-rs/crates/yi-agent/src/main.rs`:
   - **Headless `yi-agent run`** (around `:2842-2862`): locate the `Arc<ProcessManager>` created during headless setup (from `bootstrap_runtime_tools` / `ToolSet`), keep a handle `process_manager_for_teardown`, and before `std::process::exit(exit_code)` call:
     ```rust
     let _ = rt.block_on(process_manager_for_teardown.shutdown());
     ```
     (Important: `std::process::exit` skips `Drop`, so the explicit `shutdown()` call is mandatory here.)
   - **TUI mode** (around `:4425-4439`): keep `process_manager_for_teardown` and right after `driver.abort(); let _ = driver.await;` call:
     ```rust
     let _ = process_manager_for_teardown.shutdown().await;
     ```

- [ ] **Step 4: Run tests for `yi-agent-tools` and `yi-agent`**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-tools && cargo nextest run --all-features -p yi-agent -E 'test(headless_signal_reap)'
```
Expected: All tests PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs \
        yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(process): add ProcessManager Drop fallback and shutdown on CLI/TUI exit"
```

---

### Task 3: `app-server` Signal Handling (`SIGINT`/`SIGTERM`) and Session Teardown

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs:1425-1465` (and main `tokio::select!` loop)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs` (if signal termination should break the scoped stdio/ws transport loop cleanly)
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/delete.rs` (trigger `process_manager.shutdown()` + `mcp.shutdown()` when removing a thread)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`

**Interfaces:**
- Consumes: `ProcessManager::shutdown(&self)` (from `yi-agent-tools`), `McpManager::shutdown(&self)` (from `yi-agent-mcp`).
- Produces: `async fn teardown_threads(threads: &mut HashMap<String, ThreadSession>)` in `yi-agent-app-server/src/server/transport/mod.rs` — cancels active turns, shuts down deduplicated `ProcessManager` and `McpManager` instances with a bounded 5s timeout.

- [ ] **Step 1: Write a failing test in `yi-agent-app-server` verifying `app-server` tears down `ProcessManager` on exit**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`, add a Unix test that:
1. Starts a `Harness`, opens a thread, starts a `sleep 30` process via that thread's `ProcessManager` with `OnExitPolicy::Kill`, and records its PID.
2. Shuts down the server via `h.shutdown().await` (simulating stdin EOF / clean transport exit).
3. Asserts the PID is dead within 1s (and kills it in cleanup if still alive).

- [ ] **Step 2: Run the new test and verify it fails**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-app-server -E 'test(app_server_exit_reaps_thread_managed_processes)'
```
Expected: FAIL (or verify whether `Harness::shutdown` drops `threads` before runtime exit; if a second clone of `Arc<ProcessManager>` is still held by an uncancelled turn or tool registry during shutdown, the test exposes the leak). Also add a second test verifying `SIGINT`/`SIGTERM` cleanly exits `yi-agent app-server --listen stdio://` and reaps a child process.

- [ ] **Step 3: Implement `teardown_threads`, wire signal handling, and clean up on thread delete**

1. Add `teardown_threads(threads: &mut HashMap<String, ThreadSession>)` in `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`:
   - Drain `threads` (`let drained: Vec<_> = threads.drain().collect();`).
   - For each session, cancel any active turn (`session.agent.cancel()`).
   - Deduplicate `Arc<ProcessManager>` and `Arc<McpManager>` by pointer address (`Arc::as_ptr(...) as usize`).
   - Under `tokio::time::timeout(Duration::from_secs(5), ...)`, concurrently run `pm.shutdown().await` for all process managers and `mcp.shutdown().await` for all MCP managers.
2. Call `teardown_threads(&mut threads).await` in the exit block of `server/transport/mod.rs` (before `side_bridge.shutdown().await` and `binding.detach()`).
3. Add a signal future helper (`shutdown_signal()`) in `server/transport/mod.rs` (Unix: `tokio::select!` over `SIGINT` and `SIGTERM`; Windows: `tokio::signal::ctrl_c()`), and select on it in the main transport loop so receiving `SIGINT`/`SIGTERM` breaks out of the loop and runs the full teardown sequence (power guard, settings lease, `teardown_threads`, `side_bridge`, `runtimes`).
4. In `rpc/thread/lifecycle/delete.rs`, when a `ThreadSession` is removed from `threads`, cancel any active turn and spawn/await `pm.shutdown()` and `mcp.shutdown()` (if no other thread shares them).

- [ ] **Step 4: Run `yi-agent-app-server` tests**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-app-server
```
Expected: All tests in `yi-agent-app-server` PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/
git commit -m "fix(app-server): handle SIGINT/SIGTERM and tear down session processes on exit"
```

---

### Task 4: Process-Group / Job Isolation for MCP Stdio and Supervisor Plugins

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs:350-400, 650-690, 825-855, 1245-1290`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs:445-545`
- Test: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs` (`#[cfg(test)] mod tests`)
- Test: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces:
  - In `yi-agent-mcp`: stdio child spawns in its own process group (Unix `setpgid(0, 0)` + Linux `PR_SET_PDEATHSIG(SIGKILL)`) or Windows `KILL_ON_JOB_CLOSE` Job Object; `shutdown()`, `reload()` (for replaced/removed servers), and `probe_tools()` timeouts reap the entire process group / Job.
  - In `yi-agent-supervisors`: Unix plugin spawn calls `setpgid(0, 0)` (+ Linux `PR_SET_PDEATHSIG(SIGKILL)`) and `stop()`/`Drop` kills `-pgid`.

- [ ] **Step 1: Write failing tests for MCP grandchild reaping and Supervisor Unix grandchild reaping**

1. In `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs` (`#[cfg(test)] mod tests`), add a Unix test `stdio_shutdown_and_probe_timeout_reap_grandchildren`:
   - Spawn a fake stdio MCP command via `sh -c 'sleep 30 >/dev/null 2>&1 & echo $! > <pidfile>; exec sleep 30'`.
   - Trigger `probe_tools()` with a short timeout (or `shutdown()`).
   - Read the grandchild PID from `<pidfile>` and assert `libc::kill(grandchild_pid, 0)` returns `ESRCH` within 500ms.
2. In `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs` (`#[cfg(test)] mod tests`), add a Unix test `stop_reaps_plugin_grandchildren`:
   - Configure a manifest running `sh -c 'sleep 30 >/dev/null 2>&1 & echo $! > <pidfile>; exec sleep 30'`.
   - Start via supervisor, wait for `<pidfile>`, call `stop_all()`, and assert the grandchild PID is dead (`ESRCH`) within 500ms.

- [ ] **Step 2: Run the two new tests and verify they fail**

Run (from `yi-agent-rs/`):
```bash
cargo nextest run --all-features -p yi-agent-mcp -E 'test(stdio_shutdown_and_probe_timeout_reap_grandchildren)'
cargo nextest run --all-features -p yi-agent-supervisors -E 'test(stop_reaps_plugin_grandchildren)'
```
Expected: Both FAIL because neither crate sets `process_group(0)` or signals `-pgid`.

- [ ] **Step 3: Implement process-group / Job isolation and `reload()` cleanup**

1. In `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`:
   - Add a small internal `StdioProcessGuard` holding `#[cfg(unix)] pgid: Option<u32>` and `#[cfg(windows)] job: Option<WinJob>` (reusing the minimal `CreateJobObjectW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` pattern). Its `reap()` / `Drop` sends `libc::kill(-(pgid as i32), libc::SIGKILL)` on Unix or `TerminateJobObject` on Windows.
   - In `connect()` (`Transport::Stdio`), configure `setpgid(0, 0)` (+ Linux `PR_SET_PDEATHSIG(SIGKILL)` + `getppid` check) on Unix before `TokioChildProcess::new(cmd)`, capture `transport.id()` into `StdioProcessGuard` **before** awaiting `().serve(transport)` so even a handshake timeout in `probe_tools()` drops `StdioProcessGuard` and kills the entire process group immediately.
   - Store `StdioProcessGuard` alongside the `Client` in `ServerEntry` (or in a small `ConnectedClient { client: Arc<Client>, _guard: StdioProcessGuard }` wrapper so the guard drops right after `client.cancel()` finishes or times out).
   - In `reload()`: before replacing `*self.servers.write() = Arc::new(next)`, extract old entries that were removed or changed and shut them down (graceful `cancel()` bounded by `REAP_TIMEOUT`, then drop `StdioProcessGuard` to reap any straggling grandchildren).
2. In `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs`:
   - In `spawn()` (`#[cfg(unix)]`), configure `pre_exec` with `setpgid(0, 0)` (+ Linux `PR_SET_PDEATHSIG(SIGKILL)` + `getppid` check).
   - In `stop()` and `Drop` (for staged `self.spawned`), on `#[cfg(unix)]` call `libc::kill(-(pid as i32), libc::SIGKILL)` before `running.child.kill()` + `running.child.wait()`.

- [ ] **Step 4: Run tests for `yi-agent-mcp` and `yi-agent-supervisors`**

Run (from `yi-agent-rs/`):
```bash
just test-crate yi-agent-mcp && just test-crate yi-agent-supervisors
```
Expected: All tests PASS.

- [ ] **Step 5: Commit**

```bash
cargo fmt --all
git add yi-agent-rs/crates/yi-agent-mcp/src/manager.rs \
        yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs
git commit -m "fix(mcp,supervisors): isolate stdio and plugin children in process groups"
```

---

### Task 5: Desktop Sidecar Process Group / Job Isolation and Graceful Shutdown

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs` (sidecar child handle, `spawn_local_once`, `spawn_remote_once`, `kill_sidecar`, `kill_all_slots`)
- Test: `desktop/src-tauri/src/bridge.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces: Internal `SidecarChild` wrapper in `desktop/src-tauri/src/bridge.rs` with:
  - `spawn_with_process_group(...)` (Unix `setpgid(0, 0)` + Linux `PR_SET_PDEATHSIG(SIGKILL)`; Windows `CREATE_NO_WINDOW | CREATE_SUSPENDED` + `KILL_ON_JOB_CLOSE` Job Object + resume)
  - `write_stdin(&mut self, bytes: &[u8]) -> std::io::Result<()>`
  - `begin_graceful_shutdown(&mut self)` (drops stdin writer + sends Unix `SIGTERM` to direct PID)
  - `try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>>`
  - `force_kill_tree(&mut self)` (Unix `kill(-pgid, SIGKILL)` + `wait()`; Windows `TerminateJobObject` + `wait()`)

- [ ] **Step 1: Write failing unit tests in `desktop/src-tauri/src/bridge.rs`**

Add two Unix unit tests in `desktop/src-tauri/src/bridge.rs`:
1. `sidecar_graceful_shutdown_allows_sigterm_handler_to_run`: spawns `sh -c 'trap "echo clean > <flag>; exit 0" TERM; while :; do sleep 0.1; done'`, runs the two-phase shutdown helper, and asserts `<flag>` contains `clean` (proving `SIGTERM` / stdin EOF was delivered instead of immediate `SIGKILL`).
2. `sidecar_force_fallback_reaps_stubborn_process_group`: spawns `sh -c 'trap "" TERM; sleep 30 >/dev/null 2>&1 & echo $! > <pidfile>; while :; do sleep 0.1; done'`, runs the two-phase shutdown helper with a short test grace window (e.g. 200ms), and asserts both the direct child and the grandchild PID in `<pidfile>` are dead (`ESRCH`).

- [ ] **Step 2: Run the new desktop tests and verify they fail**

Run (from `desktop/src-tauri/`):
```bash
cargo test sidecar_graceful_shutdown_allows_sigterm_handler_to_run
cargo test sidecar_force_fallback_reaps_stubborn_process_group
```
Expected: FAIL (helper not yet implemented).

- [ ] **Step 3: Implement `SidecarChild` and two-phase `kill_sidecar` / `kill_all_slots`**

1. Resolve the sidecar binary path for `Local` (using Tauri's existing sidecar path resolution / `std::env::current_exe()` sibling binary convention already used by `tauri-plugin-shell`) and `ssh` for `Remote`, spawning via `std::process::Command` with piped `stdin`/`stdout`/`stderr`, `setpgid(0, 0)` on Unix (+ `PR_SET_PDEATHSIG(SIGKILL)` on Linux), and suspended + `KILL_ON_JOB_CLOSE` Job Object on Windows.
2. Keep the exact stdout/stderr reader thread + `Terminated` event forwarding behavior expected by the supervisor loop in `bridge.rs`.
3. Update `kill_sidecar`:
   - Phase 1: call `begin_graceful_shutdown()` (closes stdin + sends `SIGTERM` to PID on Unix).
   - Poll `try_wait()` every 25ms up to `SIDECAR_GRACEFUL_SHUTDOWN_TIMEOUT` (1500ms).
   - Phase 2: if still alive, call `force_kill_tree()` (Unix `kill(-pgid, SIGKILL)`, Windows `TerminateJobObject`) and `wait()`.
4. Update `kill_all_slots`:
   - Take all slot children first, call `begin_graceful_shutdown()` on **all** of them, wait up to a single shared 1500ms deadline polling all remaining children, then call `force_kill_tree()` on any stragglers.

- [ ] **Step 4: Run `desktop/src-tauri` tests**

Run (from `desktop/src-tauri/`):
```bash
cargo test
```
Expected: All `desktop/src-tauri` tests PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "fix(desktop): graceful sidecar shutdown with process-group and job reaping"
```

---

### Task 6: Final Verification & CI Gate

**Files:**
- Verify all modified crates and desktop backend.

- [ ] **Step 1: Run full Rust CI gate**

Run (from `yi-agent-rs/`):
```bash
cargo fmt --all -- --check && just ci
```
Expected: `just ci` passes completely green.

- [ ] **Step 2: Run Desktop Rust check & tests**

Run (from `desktop/src-tauri/`):
```bash
cargo clippy --all-targets -- -D warnings && cargo test
```
Expected: Zero warnings and all tests PASS.
