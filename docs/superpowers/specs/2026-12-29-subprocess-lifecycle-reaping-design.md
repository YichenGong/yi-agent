# Subprocess Lifecycle & Process-Group Reaping Design

**Date:** 2026-12-29
**Status:** Approved for implementation
**Scope:** `yi-agent-tools`, `yi-agent`, `yi-agent-app-server`, `yi-agent-mcp`, `yi-agent-supervisors`, `desktop/src-tauri`

---

## 1. Problem Statement

Audit of subprocess spawning and teardown across the repository revealed six concrete process-escape paths spanning single tool calls, normal/signal agent exit, and desktop shutdown:

1. **Single `bash` tool call normal exit leaks background descendants and reader tasks** (`yi-agent-tools/src/shell/bash.rs:164-171, 375-403, 535-572`):
   - On normal exit of `sh`, `bash.rs` calls `pgid_guard.disarm()` (and clears `KILL_ON_JOB_CLOSE` on Windows), releasing any spawned background children (`cmd &`, test servers) into unmanaged orphans.
   - `stdout_reader` / `stderr_reader` are detached `tokio::spawn` tasks that are never `.abort()`ed on cancellation or `reader_wait` timeout.
2. **`ProcessManager` lacks `Drop` and is never shut down in production** (`yi-agent-tools/src/process/manager.rs`, `yi-agent/src/main.rs:2842-2862, 4417-4444`, `yi-agent-app-server/src/server/transport/mod.rs:1435-1461`):
   - `ProcessManager` spawns children with `.kill_on_drop(false)` and has no `impl Drop`.
   - Zero production exit paths (Headless, TUI, `app-server`) call `process_manager.shutdown().await`. All `OnExitPolicy::Kill` processes survive agent exit on Unix.
3. **`app-server` has no `SIGINT`/`SIGTERM` handler and skips session teardown on exit** (`yi-agent/src/main.rs:404-463`, `yi-agent-app-server/src/server/transport/mod.rs:1435-1461`):
   - Neither signal exit nor stdin EOF tears down `threads` (in-flight turns, `session.process_manager`, `session.mcp`).
4. **Desktop (Tauri) exits and restarts by sending direct-PID `SIGKILL` to `yi-agent app-server`** (`desktop/src-tauri/src/bridge.rs:1010-1018, 1735-1768`):
   - Sidecar (`yi-agent app-server` / `ssh`) is spawned without a process group or Windows Job Object.
   - `kill_sidecar` calls `CommandChild::kill()` (Unix direct-PID `SIGKILL`) immediately, bypassing `app-server`'s graceful shutdown and orphaning all child processes (running `bash`, managed processes, MCP servers).
5. **MCP stdio and Supervisor plugin children lack process-group isolation** (`yi-agent-mcp/src/manager.rs:826-850, 391, 1250-1258`, `yi-agent-supervisors/src/supervisor.rs:446-512`):
   - MCP stdio children (`npx -> node`, `uvx`, `sh`) run without `process_group(0)` or Windows Job Object; `rmcp` only signals the direct PID; `reload()` never explicitly cancels replaced clients; `probe_tools()` connect timeout relies on a detached drop task.
   - Supervisor plugin children on Unix run without `process_group(0)` and `stop()` only kills the direct PID.
6. **Linux lacks zero-cost `PR_SET_PDEATHSIG` safety net** (`yi-agent-tools/src/process_group.rs`):
   - On Linux, `configure_process_group` only calls `setpgid(0, 0)` and does not set `PR_SET_PDEATHSIG`.

---

## 2. Design Principles & Non-Goals (Anti-Overdesign)

- **Reuse existing primitives**: Use existing `process_group` (`setpgid(0, 0)` + `kill(-pgid, sig)`) and Windows `WinJobHandle` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`).
- **No new daemons or IPC protocols**: Explicitly **do not** introduce a resident watchdog process, pipe-based `pgid` registration protocol, or `PR_SET_CHILD_SUBREAPER`.
- **Acceptable macOS `SIGKILL` boundary**: Once Desktop stops sending immediate `SIGKILL` on normal quit/restart and CLI/TUI/`app-server` handle `SIGINT`/`SIGTERM`, 99% of exits take the graceful path. True `kill -9` / segfault recovery on macOS is intentionally out of scope for this change; Linux gets zero-cost `PR_SET_PDEATHSIG` and Windows gets `KILL_ON_JOB_CLOSE` Job Objects.
- **Preserve explicit detachment semantics**: `OnExitPolicy::Keep` in `ProcessManager` and detached daemons (`yi-agent-supervisors/src/daemon.rs`, `kanban_host.rs`) must continue to survive parent exit unaffected.

---

## 3. Target Design

### 3.1 Single `bash` Tool Call (`yi-agent-tools`)

1. **Always reap the process group when `bash` finishes**:
   - Remove `pgid_guard.disarm()` on the normal `child.wait()` exit path in `yi-agent-tools/src/shell/bash.rs` (and remove `set_kill_on_close(false)` from `ProcessGroupGuard`).
   - Only timeout branches that have already called `stop_local(...)` disarm the guard to avoid double-signalling.
   - Long-lived background processes are exclusively managed by `process_start` (already documented in tool descriptions).
   - Update any existing unit tests in `bash.rs` that explicitly asserted `nohup ... &` survival after `bash` exit to assert whole-group reaping instead.
2. **Abort stdout/stderr reader tasks on exit/cancel/timeout**:
   - Wrap the two `JoinHandle<()>` values in a small local `ReaderAbortGuard` struct implementing `Drop` that calls `.abort()` on both handles.
   - On normal completion, `reader_wait` awaits both handles up to `idle_limit`; when the guard drops (whether via normal return, timeout, or future cancellation), any still-blocked reader task is immediately aborted so pipe FDs and tokio tasks never leak.
3. **Linux `PR_SET_PDEATHSIG` in `configure_process_group`**:
   - In `yi-agent-tools/src/process_group.rs`, capture `let parent_pid = unsafe { libc::getpid() };` before `pre_exec`.
   - Inside `pre_exec` on `#[cfg(target_os = "linux")]`, call `libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL)` and immediately verify `libc::getppid() == parent_pid` (if the parent already died between `fork` and `prctl`, exit immediately via `libc::_exit(128 + libc::SIGKILL)`).
   - Keep `setpgid(0, 0)` intact. Note: `ProcessManager` processes with `OnExitPolicy::Keep` must **not** set `PR_SET_PDEATHSIG`, so provide a parameter `die_with_parent: bool` (or a sibling helper `configure_process_group_with_pdeathsig`) so `bash` and `OnExitPolicy::Kill` opt in while `OnExitPolicy::Keep` opts out.

### 3.2 `ProcessManager` Safety Net & Entrypoint Teardown (`yi-agent-tools`, `yi-agent`)

1. **Synchronous `impl Drop for ProcessManager`**:
   - Iterate `self.processes` (tolerating poisoned mutex via `unwrap_or_else(|e| e.into_inner())`).
   - For every entry with `on_exit == OnExitPolicy::Kill`:
     - On Unix: if `pid` is `Some(pgid)` (and process is not yet terminal, or even if direct child exited while group may remain), call `signal_process_group(pgid, SIGKILL)` and `start_kill()` on any remaining `child`.
     - On Windows: terminate any retained `job` via `job.terminate(1)`.
   - Never signal `OnExitPolicy::Keep` entries.
2. **Headless `yi-agent run` teardown** (`yi-agent/src/main.rs`):
   - Retain the `Arc<ProcessManager>` built during headless bootstrap and call `let _ = rt.block_on(process_manager.shutdown());` alongside `mcp.shutdown()` before `std::process::exit(exit_code)`.
3. **TUI `yi-agent` teardown** (`yi-agent/src/main.rs`):
   - Retain the `Arc<ProcessManager>` and call `let _ = process_manager.shutdown().await;` after `driver.abort(); let _ = driver.await;` and alongside `mcp_for_teardown.shutdown().await`.

### 3.3 `app-server` Signal Handling & Session Teardown (`yi-agent-app-server`, `yi-agent`)

1. **Signal handling**:
   - In `yi-agent-app-server` server transport loops (`stdio` and `ws`), listen for `SIGINT` / `SIGTERM` (Unix: `tokio::signal::unix::signal` for `SIGINT` + `SIGTERM`; Windows: `tokio::signal::ctrl_c()`).
   - When a termination signal arrives, break out of the main event loop cleanly into the existing teardown block instead of terminating the process abruptly.
2. **Session teardown in `server/transport/mod.rs`**:
   - Before `side_bridge.shutdown().await` and `binding.detach()`, drain all entries from `threads`:
     - Cancel every active turn (`agent.cancel()` / abort active turn task handles if held) so in-flight `bash` futures drop and trigger `ProcessGroupGuard::drop`.
     - Collect unique `Arc<ProcessManager>` and `Arc<McpManager>` instances across all threads (deduplicated by `Arc::as_ptr`).
     - Run `process_manager.shutdown().await` and `mcp.shutdown().await` bounded by a short timeout (e.g. 5s total) so a wedged child cannot hang shutdown indefinitely.
3. **Session eviction / deletion / replacement**:
   - When a `ThreadSession` is deleted (`rpc/thread/lifecycle/delete.rs`) or its tooling (`process_manager` / `mcp`) is replaced in `assembly.rs`, trigger async cleanup (or rely on `ProcessManager::drop` when last `Arc` drops, and explicitly schedule `mcp.shutdown()` if the replaced `Arc<McpManager>` has no other owners).

### 3.4 MCP Stdio & Supervisor Process Groups (`yi-agent-mcp`, `yi-agent-supervisors`)

1. **MCP stdio children (`yi-agent-mcp/src/manager.rs`)**:
   - On Unix: configure `cmd.process_group(0)` (and `PR_SET_PDEATHSIG(SIGKILL)` + `getppid` check on Linux) before `TokioChildProcess::new(cmd)`.
   - Record the spawned child's `pid` (pgid on Unix) alongside the client handle in `ServerEntry` (or wrap the transport/child PID via `TokioChildProcess::id()`).
   - On Windows: assign spawned stdio child to a `KILL_ON_JOB_CLOSE` Job Object (reuse or mirror the minimal Job helper) and store the handle alongside the client.
   - When `shutdown()` finishes (or times out), when `reload()` drops replaced/removed `ServerEntry`s, or when `probe_tools()` times out, signal the entire process group (`kill(-pgid, SIGKILL)` on Unix) / terminate the Job Object (on Windows) after the graceful `client.cancel()` attempt.
   - In `reload()`: explicitly collect replaced/removed `ServerEntry` clients before swapping `self.servers`, and shut them down asynchronously (bounded by `REAP_TIMEOUT`) instead of silently dropping the old `HashMap`.
2. **Supervisor plugin children (`yi-agent-supervisors/src/supervisor.rs`)**:
   - On Unix: configure `setpgid(0, 0)` (and `PR_SET_PDEATHSIG(SIGKILL)` + `getppid` check on Linux) in `pre_exec` when spawning plugin commands.
   - In `stop()` (and `Drop` for staged `self.spawned`), on Unix send `SIGTERM` or `SIGKILL` to `-pgid` (`libc::kill(-(pid as i32), libc::SIGKILL)`) in addition to `child.kill()` + `child.wait()`, ensuring grandchildren spawned by plugins are reaped.

### 3.5 Desktop Sidecar Graceful Shutdown & Process Group (`desktop/src-tauri/src/bridge.rs`)

1. **Process-group / Job Object isolation on spawn**:
   - Replace `tauri-plugin-shell`'s `CommandChild` for sidecar slots (`Local` `yi-agent app-server` and `Remote` `ssh`) with a thin internal `SidecarChild` wrapper around `std::process::Command` (or `tokio::process::Command`), preserving identical stdio event streaming (`stdout`/`stderr` line forwarding + `Terminated` event), env injection, and `CREATE_NO_WINDOW` on Windows.
   - On Unix: set `setpgid(0, 0)` in `pre_exec` so the sidecar owns its process group.
   - On Windows: spawn suspended (`CREATE_NO_WINDOW | CREATE_SUSPENDED`), assign to a `KILL_ON_JOB_CLOSE` Job Object, and resume.
2. **Two-phase termination in `kill_sidecar`**:
   - Phase 1 (graceful): Drop the sidecar's `stdin` writer (triggering EOF in `app-server`), and on Unix send `SIGTERM` to the direct sidecar PID (so `app-server` runs its own graceful shutdown of turns, `ProcessManager`, and MCP). Poll `try_wait()` up to a bounded grace period (default **1500ms**, polling every 25ms).
   - Phase 2 (force fallback): If the sidecar has not exited within the grace period, send `SIGKILL` to the entire process group (`kill(-pgid, SIGKILL)`) on Unix, or `TerminateJobObject` on Windows, then `wait()` to reap the zombie.
   - For `kill_all_slots`: terminate all slots concurrently (or drop all stdins + send `SIGTERM` to all slots first, then wait in one shared 1500ms budget before force-killing stragglers) so multi-slot app exit stays under ~1.5s total.

---

## 4. Global Constraints

- **No new external crates** unless already in workspace `Cargo.toml` (`libc` and `windows-sys` are already workspace dependencies).
- **No resident watchdog processes or new IPC protocols**.
- **Preserve `OnExitPolicy::Keep` and detached daemons**: `Keep` processes and `supervisors/daemon.rs` must still survive parent exit.
- **Cross-platform compilation**: Unix (`macos` + `linux`) and Windows (`cfg(windows)`) must compile cleanly with zero warnings under `just ci`.
- **Verification**: Every task must include deterministic automated tests proving child/grandchild reaping (using real short-lived subprocesses like `sh -c 'sleep 30 & ...'` on Unix and equivalent on Windows) without flaky fixed sleeps.
