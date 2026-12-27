# Windows Full Audit Bugfixes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix all 12 High, 15 Medium, and 8 Low Windows bugs identified in the 2026-12-27 full-repo audit across `yi-agent-paths`, `yi-agent-tools`, `yi-agent-mcp`, `yi-agent-power`, `yi-agent-store`, `yi-agent-supervisors`, `yi-agent-app-server`, `yi-agent-kanban-runner`, `yi-agent`, `desktop/`, `yi-agent-cli/`, and `.github/workflows/`.

**Architecture:** Centralize Windows verbatim-prefix stripping (`strip_verbatim_prefix`, `canonicalize_clean`) and `ERROR_LOCK_VIOLATION (33)` retry handling in the leaf crate `yi-agent-paths`, then execute 14 cleanly scoped, independently testable tasks layered from core primitives up through tools, MCP, power, IPC, supervisors, CLI/TUI, Desktop Tauri/frontend, and packaging/CI/Release workflows.

**Tech Stack:** Rust (`edition = "2024"`, `rust-version = "1.89"`), `windows-sys 0.59`, `tokio`, `crossterm 0.28`, Tauri v2 (`desktop/src-tauri`), TypeScript/Vitest (`desktop/src`), Node.js (`yi-agent-cli`, `desktop/scripts`), GitHub Actions (`windows-latest`).

**Spec:** `docs/superpowers/specs/2026-12-27-windows-audit-bugfixes-design.md`

---

## Global Constraints

1. **Branch & Worktree**: Never modify or commit directly on `main`. All changes happen in the task's isolated worktree.
2. **macOS / Linux Zero Regression**: Every Windows fix must be gated via `#[cfg(windows)]` or clean platform parameters (`windows: bool`); no Unix behavior or test may regress.
3. **MSRV & Dependencies**: Keep `yi-agent-rs/Cargo.toml` `rust-version = "1.89"`, `edition = "2024"`. Do not add new external crates; only enable existing `windows-sys = "0.59"` features where needed.
4. **DRY Shared Primitives**: Always use `yi_agent_paths::{strip_verbatim_prefix, strip_verbatim_prefix_str, canonicalize_clean}` instead of ad-hoc `\\?\` stripping; keep `ERROR_LOCK_VIOLATION (33)` retry in both `yi-agent-paths/src/fs_atomic.rs` and `desktop/src-tauri/src/fs_atomic.rs`.
5. **Commit & CI Hygiene**: Conventional commits (`<= 72` chars first line), no `Co-Authored-By: Claude ...`. Run `cargo fmt --all` and targeted tests after each task; run `just ci`, `just desktop-check`, `just npm-link-bin-check`, `node desktop/scripts/test-package-npm-app-windows.mjs`, and `node yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js` before declaring completion.
6. **Project Management Sync**: In the final task, update `docs/project-management/` module docs and `docs/project-management/README.md` (using only `[x]`/`[ ]`/`[-]`, with verifiable evidence).

---

### Task 1: Shared Windows Primitives in `yi-agent-paths` (`strip_verbatim_prefix`, `canonicalize_clean`, `ERROR_LOCK_VIOLATION`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`
- Modify: `yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs`
- Modify: `desktop/src-tauri/src/fs_atomic.rs`

**Interfaces:**
- Consumes: `std::fs`, `std::io`, `std::path::{Path, PathBuf}`
- Produces:
  - `yi_agent_paths::strip_verbatim_prefix_str(s: &str) -> String`
  - `yi_agent_paths::strip_verbatim_prefix(path: &Path) -> PathBuf`
  - `yi_agent_paths::canonicalize_clean(path: &Path) -> std::io::Result<PathBuf>`
  - Updated `is_retryable_rename_error` matching raw OS errors `5 | 32 | 33` in both `yi-agent-paths` and `desktop/src-tauri`.

- [ ] **Step 1: Write failing tests in `yi-agent-paths/src/lib.rs`, `yi-agent-paths/src/fs_atomic.rs`, and `desktop/src-tauri/src/fs_atomic.rs`**

Add unit tests in `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`:
```rust
#[test]
fn strip_verbatim_prefix_handles_drive_unc_and_device_paths() {
    assert_eq!(
        strip_verbatim_prefix_str(r"\\?\C:\Users\alice\repo"),
        r"C:\Users\alice\repo"
    );
    assert_eq!(
        strip_verbatim_prefix_str(r"\\?\UNC\server\share\dir"),
        r"\\server\share\dir"
    );
    assert_eq!(
        strip_verbatim_prefix_str(r"\\?\unc\server\share\dir"),
        r"\\server\share\dir"
    );
    assert_eq!(
        strip_verbatim_prefix_str(r"\\?\Volume{1234}\foo"),
        r"\\?\Volume{1234}\foo"
    );
    assert_eq!(strip_verbatim_prefix_str("/tmp/foo"), "/tmp/foo");
}
```
In both `fs_atomic.rs` test modules, add:
```rust
#[test]
fn lock_violation_33_is_retryable() {
    let err = io::Error::from_raw_os_error(33);
    assert!(is_retryable_rename_error(&err));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-paths`
Expected: FAIL (`strip_verbatim_prefix_str` not found, `33` not retryable).

- [ ] **Step 3: Implement `strip_verbatim_prefix*`, `canonicalize_clean`, and `5 | 32 | 33` retry**

In `yi-agent-rs/crates/yi-agent-paths/src/lib.rs`:
```rust
/// Strip Windows extended-length verbatim prefixes (`\\?\C:\...` -> `C:\...`,
/// `\\?\UNC\server\share` -> `\\server\share`) while preserving device paths
/// such as `\\?\Volume{...}`.
pub fn strip_verbatim_prefix_str(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(r"UNC\") {
            return format!(r"\\{}", &rest[4..]);
        }
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return rest.to_string();
        }
    }
    s.to_string()
}

/// Strip Windows verbatim prefix from a `Path` if present.
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if !raw.starts_with(r"\\?\") {
        return path.to_path_buf();
    }
    PathBuf::from(strip_verbatim_prefix_str(&raw))
}

/// `std::fs::canonicalize` with Windows `\\?\` verbatim prefix stripped so the
/// resulting path is safe for persistence, display, and `cmd.exe`/tool `cwd`.
pub fn canonicalize_clean(path: &Path) -> std::io::Result<PathBuf> {
    let canonical = std::fs::canonicalize(path)?;
    Ok(strip_verbatim_prefix(&canonical))
}
```
Update `matches!(err.raw_os_error(), Some(5 | 32 | 33))` in both `yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs` and `desktop/src-tauri/src/fs_atomic.rs`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-paths && cargo test --manifest-path ../desktop/src-tauri/Cargo.toml fs_atomic`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-paths/src/lib.rs yi-agent-rs/crates/yi-agent-paths/src/fs_atomic.rs desktop/src-tauri/src/fs_atomic.rs
git commit -m "fix(paths): add strip_verbatim_prefix helpers and retry ERROR_LOCK_VIOLATION"
```

---

### Task 2: Fix Windows Path Safety & Traversal in `yi-agent-tools/src/fs/path_util.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/path_util.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::{strip_verbatim_prefix, strip_verbatim_prefix_str}`
- Produces: Hardened `canonicalize_roots_with`, `lexical_normalize_with`, `classify_windows_path`, `resolve_and_check_roots`, `resolve_for_write_roots` (all rejecting `\\?\` `..` escapes, nonexistent drive/UNC root escapes, `D:foo` drive-relative paths, `\Windows\System32` root-relative escapes, and handling `/` relative paths cleanly).

- [ ] **Step 1: Write failing tests in `path_util.rs`**

Add tests in `yi-agent-rs/crates/yi-agent-tools/src/fs/path_util.rs`:
- `lexical_normalize_with_windows_collapses_parent_dir_on_verbatim_and_mixed_slashes`: input `\\?\C:\workspace\..\..\outside\file.txt` and `\\?\C:\workspace\sub/file.txt` -> `C:\outside\file.txt` and `C:\workspace\sub\file.txt`.
- `contained_in_any_rejects_verbatim_parent_traversal`: normalized `\\?\C:\workspace\..\..\outside\file.txt` is NOT contained in `\\?\C:\workspace`.
- `classify_windows_path_detects_drive_relative_and_root_relative`: `D:foo` -> `DriveRelative`, `\Windows\System32` -> `RootRelative`, `C:\foo` / `\\server\share\a` -> `Absolute`, `src/main.rs` -> `Relative`.
- `resolve_and_check_roots_rejects_nonexistent_root_without_parent`: passing a non-existent root path outside `roots` returns `Err(ToolsError::PathEscapesRoot(_))` rather than `Ok(_)`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: FAIL on the new Windows path safety tests.

- [ ] **Step 3: Implement the path safety fixes in `path_util.rs`**

1. In `canonicalize_roots_with`: strip verbatim prefix from `canonical` using `yi_agent_paths::strip_verbatim_prefix(&canonical)` so `primary` never carries `\\?\`.
2. Add `enum WindowsPathKind { Absolute, DriveRelative, RootRelative, Relative }` and `classify_windows_path(path: &str) -> WindowsPathKind`.
3. In `resolve_and_check_roots` and `resolve_for_write_roots`:
   - When `cfg!(windows)`:
     - `DriveRelative` -> return `Err(ToolsError::PathEscapesRoot(PathBuf::from(path)))`.
     - `RootRelative` -> resolve against `primary`'s drive prefix (or treat as candidate `PathBuf::from(path)`) and never bypass containment; if outside roots, return `Err(ToolsError::PathEscapesRoot(...))`.
     - `Relative` -> normalize `/` to `\` before `primary.join(...)`.
4. Implement `lexical_normalize_with(path: &Path, windows: bool) -> PathBuf` that when `windows == true`, strips verbatim prefix and normalizes `/` to `\` before segment-by-segment `.` / `..` resolution (preserving drive prefix `C:\` or UNC `\\server\share`). Have `lexical_normalize(path)` delegate to `lexical_normalize_with(path, cfg!(windows))`.
5. In `resolve_and_check_roots` no-parent fallback (`candidate.parent()` is `None` or empty): when `candidate.canonicalize()` returns `Err`, check `contained_in_any(&lexical_normalize(&candidate), &roots)` and return `Err(ToolsError::PathEscapesRoot(candidate))` if false (and `Err(ToolsError::NotFound(candidate))` if inside root but missing).
6. Strip verbatim prefix on returned canonical `PathBuf` via `yi_agent_paths::strip_verbatim_prefix`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/fs/path_util.rs
git commit -m "fix(tools): harden Windows verbatim, drive-relative, and root-relative path validation"
```

---

### Task 3: Fix `worktree.rs` and `glob.rs` Windows Path Handling (`yi-agent-tools`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/worktree.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/fs/glob.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::strip_verbatim_prefix`
- Produces: Clean non-verbatim `canonicalize_deepest_existing`, forward-slash `.git/info/exclude` entries, case-insensitive Windows prefix stripping in `worktree.rs`, and backslash-aware `is_unbounded_root_recursive_scan` in `glob.rs`.

- [ ] **Step 1: Write failing tests in `worktree.rs` and `glob.rs`**

In `worktree.rs`:
- `repository_relative_ignore_entry_converts_backslashes_to_forward_slashes`: passing `Path::new(r"packages\app\.yi-agent")` produces `Some("/packages/app/.yi-agent/".to_string())`.
- `strip_prefix_case_insensitive_windows`: stripping `C:\Repo` from `c:\repo\packages\app` yields `Some(PathBuf::from("packages/app"))` (or platform relative path).

In `glob.rs`:
- `unbounded_root_recursive_scan_detects_windows_backslashes`: `is_unbounded_root_recursive_scan(Some(r".\"), "**/*") == true` and `is_unbounded_root_recursive_scan(None, r"**\*") == true`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: FAIL.

- [ ] **Step 3: Implement fixes in `worktree.rs` and `glob.rs`**

1. `worktree.rs`:
   - In `canonicalize_deepest_existing`: wrap `canonicalize()` results with `yi_agent_paths::strip_verbatim_prefix`.
   - In `git_exclude_path` resolution (lines 265-278): normalize `/` to `std::path::MAIN_SEPARATOR` on Windows (or construct from components) after stripping verbatim prefix on `repository_root`.
   - Add `strip_prefix_for_platform(path: &Path, root: &Path, windows: bool) -> Option<PathBuf>` used at line 133 so Windows differing casing does not silently skip writing `.git/info/exclude`.
   - In `repository_relative_ignore_entry` (lines 199-208): replace `\` with `/` (`relative.to_string_lossy().replace('\\', "/")`).
2. `glob.rs`:
   - In `is_unbounded_root_recursive_scan` (lines 151-159): normalize `\` to `/` for both `path` and `pattern` before checking `Some(".") | Some("./")` and `"**/*"`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/worktree.rs yi-agent-rs/crates/yi-agent-tools/src/fs/glob.rs
git commit -m "fix(tools): normalize Windows paths in worktree exclude and glob root guard"
```

---

### Task 4: Fix PowerShell PSDrive `cwd` Bricking and `CwdSentinelFilter` Leak (`yi-agent-tools`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/windows.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`

**Interfaces:**
- Consumes: `CWD_SENTINEL_PREFIX`
- Produces: FileSystem-provider-only PowerShell CWD sentinel, `new_cwd.is_dir()` guard in `BashTool`, and inline/chunk-boundary-safe `CwdSentinelFilter`.

- [ ] **Step 1: Write failing tests in `shell/windows.rs` and `shell/bash.rs`**

In `shell/windows.rs`:
- `wrap_command_checks_filesystem_provider`: verify wrapped script checks `(Get-Location).Provider.Name -eq 'FileSystem'` and uses `(Get-Location).ProviderPath`.
- `cwd_sentinel_filter_strips_inline_sentinel_without_trailing_newline`: feeding `b"hi__YI_AGENT_CWD_SENTINEL__:C:\\tmp\\repo\r\n"` outputs `b"hi"` (no sentinel leak).
- `cwd_sentinel_filter_handles_sentinel_split_across_chunks`: feeding `b"hi__YI_AGENT_"` then `b"CWD_SENTINEL__:C:\\repo\r\n"` outputs `b"hi"`.
- `should_persist_cwd_rejects_nonexistent_psdrive_path`: `Env:\` / `HKLM:\` is rejected by `is_valid_filesystem_cwd`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: FAIL.

- [ ] **Step 3: Implement fixes in `shell/windows.rs` and `shell/bash.rs`**

1. In `shell/windows.rs`:
   - Update sentinel footer to:
     `if ((Get-Location).Provider.Name -eq 'FileSystem') { [Console]::Out.WriteLine("{CWD_SENTINEL_PREFIX}" + (Get-Location).ProviderPath) }`
   - Rewrite `CwdSentinelFilter::push` & `finish` so any line containing `CWD_SENTINEL_PREFIX` at index `pos` emits `&line[..pos]` and drops `pos..`, while retaining up to `CWD_SENTINEL_PREFIX.len() - 1` trailing bytes in `self.pending` across partial chunks until newline or `finish()`.
2. In `shell/bash.rs` (around lines 683-689):
   - Guard `self.ctx.set_cwd(new_cwd)` with `if new_cwd.is_dir() { self.ctx.set_cwd(new_cwd); } else { tracing::warn!(path = %new_cwd.display(), "ignoring non-filesystem cwd from shell sentinel"); }`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/shell/windows.rs yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs
git commit -m "fix(tools): guard non-filesystem PSDrive cwd and prevent inline sentinel leak"
```

---

### Task 5: Fix Windows Process Group / Job Object Lifecycle, Async `taskkill`, and `resolve_cwd` (`yi-agent-tools` & `yi-agent-supervisors`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process_group.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/bash.rs`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/process/manager.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/refresh/describe/process_windows.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/win_job.rs` (if helper belongs there)
- Modify: `yi-agent-rs/crates/yi-agent-tools/Cargo.toml` and `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml` (only if `Win32_System_Diagnostics_ToolHelp` is needed for resuming suspended threads)

**Interfaces:**
- Consumes: `yi_agent_paths::strip_verbatim_prefix`, `windows-sys 0.59`
- Produces:
  - `process_group::terminate_process_tree_fallback_async(pid: u32)` (non-blocking Tokio `taskkill` with 5s timeout) and non-blocking fire-and-forget `terminate_process_tree_fallback_detached(pid: u32)` for `Drop`
  - `CREATE_SUSPENDED` + `assign_child` + `resume_process_threads(pid)` helper eliminating the spawn-to-job race in `bash.rs`, `process/manager.rs`, `supervisor.rs`, and `process_windows.rs`
  - `ManagedProcess` retains `WinJobHandle` across natural child exit for `OnExitPolicy::Kill` until explicit `kill()` / `shutdown()`
  - Bounded timeout join on `readers` in `process_windows.rs`
  - Non-verbatim `resolve_cwd` in `process/manager.rs`

- [ ] **Step 1: Write failing tests**

- In `process/manager.rs`: unit test verifying `resolve_cwd` returns a path without `\\?\` prefix (`strip_verbatim_prefix`).
- In `process_group.rs`: unit test verifying `CREATE_SUSPENDED` flag composition (`CREATE_NO_WINDOW | CREATE_SUSPENDED`) and `#[cfg(windows)]` test verifying suspended spawn -> job assign -> resume succeeds cleanly.
- In `process/manager.rs`: `#[cfg(windows)]` test verifying a wrapper script spawning a grandchild with `OnExitPolicy::Kill` keeps the grandchild alive after wrapper exits, and kills it on `shutdown()`/`kill()`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-supervisors`
Expected: FAIL on new tests.

- [ ] **Step 3: Implement Job Object, async `taskkill`, bounded reader join, and `resolve_cwd` fixes**

1. `process_group.rs`:
   - Add `pub async fn terminate_process_tree_fallback_async(pid: u32)` using `tokio::process::Command::new("taskkill")` + `configure_tokio_no_window` + `tokio::time::timeout(Duration::from_secs(5), child.wait())`.
   - Add `pub fn terminate_process_tree_fallback_detached(pid: u32)` spawning `taskkill` without blocking `.status()`.
   - Add `#[cfg(windows)] pub const CREATE_SUSPENDED: u32 = 0x0000_0004;` and `#[cfg(windows)] pub fn resume_process_threads(pid: u32) -> io::Result<()>` using `CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)` + `Thread32First`/`Thread32Next` + `OpenThread(THREAD_SUSPEND_RESUME, 0, tid)` + `ResumeThread` + `CloseHandle` (falling back to terminating child if `assign_child` or `resume_process_threads` fails).
2. `bash.rs` and `process/manager.rs`:
   - On Windows, pass `CREATE_NO_WINDOW | CREATE_SUSPENDED` when spawning, call `job.assign_child(&child)`, then `resume_process_threads(pid)`.
   - Replace blocking `terminate_process_tree_fallback` in `async fn stop_local` and `async fn SpawnedChild::terminate` with `terminate_process_tree_fallback_async(pid).await`, and in `Drop for SpawnCleanupGuard` with `terminate_process_tree_fallback_detached(pid)`.
   - In `process/manager.rs`: move `job: Option<WinJobHandle>` onto `ManagedProcess` (separate from `process.child`) so `process.child = None` on natural direct-child exit does NOT drop the Job handle; drop/terminate `process.job` in `kill()` and `shutdown()`.
   - In `resolve_cwd`: wrap returned path with `yi_agent_paths::strip_verbatim_prefix`.
3. `yi-agent-supervisors/src/supervisor.rs` and `src/refresh/describe/process_windows.rs`:
   - Apply the same `CREATE_SUSPENDED` -> `assign_pid` -> `resume_process_threads` flow.
   - In `process_windows.rs:198-206`: wait for reader threads with a bounded 2s deadline (using a completion `mpsc` channel per reader thread + `recv_timeout`), logging a warning and moving on if an escaped handle holds the pipe open.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-tools && just test-crate yi-agent-supervisors`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/ yi-agent-rs/crates/yi-agent-supervisors/
git commit -m "fix(process): eliminate WinJob spawn race, async taskkill, and keep OnExitPolicy::Kill job alive"
```

---

### Task 6: Harden Windows/PowerShell Shell Blocklist (`yi-agent-tools/src/shell/blocklist.rs`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/shell/blocklist.rs`

**Interfaces:**
- Consumes: Existing `check_blocklist` / `is_blocked` API
- Produces: Clause-scoped delete-rule matching eliminating false positives, and closed bypasses for `Remove-Item`, `rd`, `reg delete`, `icacls`, `taskkill`, and PowerShell `-e`/`-ec`/`-enc`.

- [ ] **Step 1: Write failing tests in `blocklist.rs`**

Add unit tests covering every bypass and false positive:
- Blocked:
  - `Remove-Item -r -fo C:\`
  - `rd /s/q C:\`
  - `Remove-Item -Recurse -Force /`
  - `Remove-Item -Recurse -Force ~`
  - `Remove-Item -Recurse -Force \*`
  - `Remove-Item -Recurse -Force C:\Windows`
  - `rd /s /q %windir%`
  - `taskkill /im lsass.exe /f`
  - `icacls C:\Windows /grant Everyone:(OI)(CI)F`
  - `reg delete "HKLM\Software\Test"`
  - `reg delete HKEY_LOCAL_MACHINE\Software\Test`
  - `powershell -e JABhAD0AMQA=`
  - `powershell -enc "JABhAD0AMQA="`
- Allowed (no false positive):
  - `Get-ChildItem -Recurse C:\; Remove-Item .\tmp.txt`

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(blocklist)'`
Expected: FAIL.

- [ ] **Step 3: Implement clause splitting and updated Windows regexes in `blocklist.rs`**

1. Add `split_shell_clauses(cmd: &str) -> Vec<&str>` splitting on unquoted `;`, `&&`, `||`, `|`, `\n`, `\r`.
2. Evaluate `delete_cmd && recurse && root` per clause instead of across the full command string.
3. Update Windows regexes:
   - `RECURSE_FLAG`: match `-r`, `-re`, `-rec`, `-recu`, `-recur`, `-recurs`, `-recurse` and cmd `/s` including concatenated `/s/q`, `/q/s`.
   - `ROOT_TARGET` / `PROTECTED_ROOT_TARGET`: include `/`, `~`, `\*`, `C:\Windows` (case-insensitive), `%windir%`, `%systemroot%`, `%userprofile%`.
   - `reg delete`: allow optional leading quote and full hive names (`hkey_local_machine`, `hkey_classes_root`, `hkey_current_user`, `hkey_users`).
   - `icacls`: allow inheritance flags `Everyone\s*:\s*(?:\([a-z]+\))*f` / `Everyone\s*:\s*\(f\)`.
   - `taskkill`: check `/f` and `/im <protected>` independently in the same clause regardless of order.
   - PowerShell encoded command: `(?i)(?:^|\s)-(?:e|ec|en|enc|enco|encod|encode|encoded|encodedc|encodedco|encodedcom|encodedcomm|encodedcomma|encodedcomman|encodedcommand)\s+["']?[a-z0-9+/=]{8,}`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-tools -E 'test(blocklist)'`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-tools/src/shell/blocklist.rs
git commit -m "fix(tools): close Windows blocklist bypasses and scope delete rules per clause"
```

---

### Task 7: Fix MCP `.cmd`/`.bat` Quoting Injection and Command Resolution (`yi-agent-mcp`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-mcp/src/manager.rs`

**Interfaces:**
- Consumes: `ServerConfig::env`
- Produces: Safe `wrap_cmd_shim` / `quote_cmd_arg` preventing `cmd.exe` quote-breakout injection, trailing-backslash corruption, and `%VAR%` expansion; complete `resolve_windows_stdio_command` supporting custom `env` `PATH`/`PATHEXT`, quoted `PATH` entries, extensionless explicit paths, and dotted command names.

- [ ] **Step 1: Write failing tests in `yi-agent-mcp/src/manager.rs`**

Add unit tests:
- `quote_cmd_arg_prevents_quote_breakout_and_metachar_injection`: input `foo" & calc.exe & "` cannot leave `& calc.exe &` unescaped outside quotes.
- `quote_cmd_arg_doubles_trailing_backslashes`: input `C:\Program Files\my dir\` ends with `\\"` inside quotes so `CommandLineToArgvW` does not merge the next arg.
- `quote_cmd_arg_neutralizes_percent_expansion`: input `%PATH%` escapes `%` so `cmd.exe` does not expand it.
- `resolve_windows_stdio_command_handles_extensionless_path_with_cmd_sibling`: temp dir with `my-mcp` (POSIX script) and `my-mcp.cmd` resolves `./my-mcp` to `my-mcp.cmd` wrapped in `cmd.exe`.
- `resolve_windows_stdio_command_handles_dotted_name_and_quoted_path_and_env_override`: `foo.bar` resolves `foo.bar.cmd` in quoted `"<dir>"` from `ServerConfig::env` `PATH`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-mcp`
Expected: FAIL.

- [ ] **Step 3: Implement quoting and resolution fixes in `yi-agent-mcp/src/manager.rs`**

1. In `connect`: extract case-insensitive `PATH` and `PATHEXT` overrides from `env` before falling back to `std::env::var_os`.
2. In `resolve_windows_stdio_command`:
   - Strip surrounding `"` from each `PATH` entry after `split(';').map(str::trim)`.
   - For `looks_like_path`: if the path already has a known `PATHEXT` extension (e.g. `.exe`, `.cmd`, `.bat`, `.com`), use it directly (wrapping `.cmd`/`.bat`); otherwise probe `<command><ext>` across `PATHEXT` in order so `./node_modules/.bin/my-mcp` resolves `my-mcp.cmd` instead of the POSIX shim.
   - For bare commands containing `.`: only skip `PATHEXT` probing if the command already ends with a `PATHEXT` extension.
3. In `wrap_cmd_shim` / `quote_cmd_arg`:
   - Reject control characters (`\r`, `\n`, `\0`) safely (return error or strip/sanitize before `cmd.exe`; prefer returning `Err` from `resolve_windows_stdio_command` / `connect` on `\r`/`\n`/`\0`).
   - Escape `CommandLineToArgvW` backslashes before `"` and trailing backslashes (`\`*N before `"` -> `\`*(2N) + `\"`, trailing `\`*N -> `\`*(2N)).
   - Escape `cmd.exe` metacharacters (`& | < > ^ ( ) % ! "`) with `^` in the `cmd.exe /D /S /C` command line (escaping `%` as `^%` outside quotes or via caret-escaped token) so neither `foo" & calc.exe & "` nor `%PATH%` can inject or expand in `cmd.exe`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-mcp`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-mcp/src/manager.rs
git commit -m "fix(mcp): harden Windows cmd.exe quoting and PATHEXT/PATH resolution"
```

---

### Task 8: Fix Windows Monotonic Clock and Virtual NIC Filtering (`yi-agent-power`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-power/Cargo.toml`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/clock.rs`
- Modify: `yi-agent-rs/crates/yi-agent-power/src/probe.rs`

**Interfaces:**
- Consumes: `windows-sys = "0.59"` (`Win32_System_SystemInformation::GetTickCount64`)
- Produces: Sleep-inclusive Windows `platform_monotonic()` and Windows virtual adapter filtering (`FriendlyName` + `Description`) in `probe.rs`.

- [ ] **Step 1: Write failing tests in `probe.rs` (and verify `clock.rs`)**

In `yi-agent-rs/crates/yi-agent-power/src/probe.rs`, add tests:
```rust
#[test]
fn windows_virtual_adapters_are_filtered() {
    for name in [
        "vEthernet (WSL)",
        "vEthernet (Default Switch)",
        "VMware Network Adapter VMnet8",
        "VirtualBox Host-Only Network",
        "Tailscale",
        "ZeroTier One [abc]",
        "Hyper-V Virtual Ethernet Adapter",
    ] {
        assert!(
            is_virtual_interface(name),
            "expected virtual interface to be filtered: {name}"
        );
    }
    assert!(!is_virtual_interface("Ethernet"));
    assert!(!is_virtual_interface("Wi-Fi"));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-power`
Expected: FAIL on `windows_virtual_adapters_are_filtered`.

- [ ] **Step 3: Implement `GetTickCount64` and Windows virtual adapter filtering**

1. In `yi-agent-rs/crates/yi-agent-power/Cargo.toml`: replace `"Win32_System_WindowsProgramming"` with `"Win32_System_SystemInformation"` (or keep both if anything else needs it; verify nothing else in `yi-agent-power` uses `Win32_System_WindowsProgramming`).
2. In `yi-agent-rs/crates/yi-agent-power/src/clock.rs`:
   ```rust
   #[cfg(windows)]
   fn platform_monotonic() -> Option<Duration> {
       // `GetTickCount64` includes system sleep/hibernation time, matching
       // Linux `CLOCK_BOOTTIME` and macOS `CLOCK_MONOTONIC_RAW` so grace
       // periods advance across sleep without false TrustGuard degradation.
       let ms = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
       Some(Duration::from_millis(ms))
   }
   ```
3. In `yi-agent-rs/crates/yi-agent-power/src/probe.rs`:
   - Update `is_virtual_interface(name: &str) -> bool` to match Unix prefixes plus case-insensitive Windows virtual adapter names/descriptions (`vethernet`, `hyper-v virtual`, `vmware network adapter`, `vmware virtual`, `virtualbox host-only`, `tailscale`, `zerotier`, `wintun`, `wireguard`, `npcap loopback`, `km-test loopback`, `pseudo-interface`, `nordlynx`).
   - In the Windows `GetAdaptersAddresses` loop, also extract `adapter_description(adapter)` (`PWSTR` `adapter.Description`) and skip the adapter if either `is_virtual_interface(&friendly)` or `is_virtual_interface(&description)` is true.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-power`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-power/Cargo.toml yi-agent-rs/crates/yi-agent-power/src/clock.rs yi-agent-rs/crates/yi-agent-power/src/probe.rs
git commit -m "fix(power): use sleep-inclusive GetTickCount64 and filter Windows virtual NICs"
```

---

### Task 9: Fix Named Pipe Overlapped I/O, Listener Close Deadlock, Timeouts, and Hash Normalization (`yi-agent-store`)

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/transport.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::strip_verbatim_prefix_str`
- Produces: Fixed `finish_overlapped`, deadlock-free `WindowsListener::close()`, clamped `timeout_millis`, and verbatim-stripped `normalize_path_for_hash`.

- [ ] **Step 1: Write failing tests in `yi-agent-store/src/ipc/transport.rs`**

Add unit tests:
- `normalize_path_for_hash_strips_verbatim_prefix`: `normalize_path_for_hash(Path::new(r"\\?\C:\Users\Alice\app.sock")) == normalize_path_for_hash(Path::new(r"C:\Users\Alice\app.sock"))`.
- `timeout_millis_rounds_sub_ms_up_and_avoids_infinite`:
  - `timeout_millis(Some(Duration::ZERO)) == Some(0)`
  - `timeout_millis(Some(Duration::from_micros(500))) == Some(1)`
  - `timeout_millis(Some(Duration::from_secs(u64::MAX / 2))) == Some(u32::MAX - 1)`
- `#[cfg(windows)]` test for `WindowsListener::close()` unblocking a concurrent `accept_with_timeout(Some(Duration::from_secs(30)))` within 500ms without deadlock.
- `#[cfg(windows)]` test for nonblocking read/write detecting peer disconnect (`BrokenPipe`/EOF) immediately instead of spinning to timeout.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent-store`
Expected: FAIL on `normalize_path_for_hash` and `timeout_millis` tests.

- [ ] **Step 3: Implement all 4 fixes in `transport.rs`**

1. `normalize_path_for_hash` (lines 69-75):
   ```rust
   pub(crate) fn normalize_path_for_hash(path: &Path) -> String {
       yi_agent_paths::strip_verbatim_prefix_str(&path.to_string_lossy())
           .replace('\\', "/")
           .to_ascii_lowercase()
   }
   ```
2. `timeout_millis` (lines 870-878):
   ```rust
   fn timeout_millis(timeout: Option<Duration>) -> Option<u32> {
       timeout.map(|duration| {
           if duration.is_zero() {
               0
           } else {
               let ms = duration.as_millis();
               if ms == 0 {
                   1
               } else {
                   ms.min((u32::MAX - 1) as u128) as u32
               }
           }
       })
   }
   ```
3. `WindowsListener::close()` (lines 1219-1231): set closed flag and call `self.wake()` **before** acquiring `self.pending.lock()` to clear the pool.
4. `finish_overlapped` (lines 801-827, 1444-1535):
   - In `if wait == WAIT_TIMEOUT`: match `cancel_and_drain(handle, overlapped)`:
     - `Ok(transferred) => Ok(transferred)` (preserve `Ok(0)` EOF!).
     - `Err(e) if e.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) => Err(timeout_error())`.
     - `Err(e) => Err(e)` (preserve `ERROR_BROKEN_PIPE` / disconnect!).
   - For nonblocking `WriteFile` returning `ERROR_IO_PENDING` when `millis == 0`: wait `1` ms (`WaitForSingleObject(event, 1)`) before cancelling so immediately completable async IRPs finish instead of starving.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-store`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-store/src/ipc/transport.rs
git commit -m "fix(store): fix Windows named pipe EOF/disconnect, close deadlock, timeout clamping, and verbatim hash"
```

---

### Task 10: Fix `yi-agent` TUI Cleanup, Headless `console_ctrl` Teardown, and Verbatim Path Leaks

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/web/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/kanban_host.rs`

**Interfaces:**
- Consumes: `yi_agent_paths::canonicalize_clean`
- Produces: Clean TUI exit on non-ANSI Windows consoles, headless `CTRL_CLOSE_EVENT` teardown wait, and verbatim-free workspace/kanban paths.

- [ ] **Step 1: Write failing tests**

- In `yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs`: unit test verifying `run_cleanup_steps` skips `DisableFocusChange` when `focus_degraded == true` and skips `DisableBracketedPaste` when `paste_enabled == false`.
- In `yi-agent-rs/crates/yi-agent/src/main.rs` (in `console_ctrl` tests): verify headless close-class event (`index >= event_index(CTRL_CLOSE_EVENT)`) waits for `signal_teardown_done()` within `HANDLER_BUDGET`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just test-crate yi-agent`
Expected: FAIL on the new tests.

- [ ] **Step 3: Implement fixes across `tui/app/mod.rs`, `main.rs`, `web/mod.rs`, `kanban_host.rs`**

1. `tui/app/mod.rs`:
   - Split `execute!(stdout, EnterAlternateScreen)?;` from `EnableBracketedPaste`: on Windows, catch `Err` from `EnableBracketedPaste` with `tracing::info!` and set `paste_enabled = false`.
   - In `run_cleanup_with`: skip `DisableBracketedPaste` when `!paste_enabled` and skip `DisableFocusChange` when `focus_degraded`.
2. `main.rs` (`console_ctrl::routine` lines 2345-2360 & headless exit path):
   - In headless branch, after `NOTIFY.notify_one()`, if `index >= event_index(CTRL_CLOSE_EVENT)`, wait via `wait_for_teardown(HANDLER_BUDGET.saturating_sub(started.elapsed()))`.
   - Call `console_ctrl::signal_teardown_done()` at the end of headless `run` teardown (via a drop guard so every exit path signals it).
3. `web/mod.rs:105` and `kanban_host.rs:92`: replace `std::fs::canonicalize(...)` / `project.canonicalize()` with `yi_agent_paths::canonicalize_clean(...)`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent/src/tui/app/mod.rs yi-agent-rs/crates/yi-agent/src/main.rs yi-agent-rs/crates/yi-agent/src/web/mod.rs yi-agent-rs/crates/yi-agent/src/kanban_host.rs
git commit -m "fix(cli): fix Windows TUI cleanup, headless console_ctrl teardown, and verbatim path leaks"
```

---

### Task 11: Gate Unix-Only Unit Tests in `yi-agent-app-server` and `yi-agent-kanban-runner`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs`
- Modify: `yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs`

**Interfaces:**
- Consumes: Existing test suites
- Produces: Windows-safe test suites with no `/dev/null` or `sh` panics on Windows.

- [ ] **Step 1: Inspect exact test functions**

Verify `git_diff.rs:1656-1688` (`read_untracked_capped_refuses_a_non_regular_file`) and `tick.rs:419-461` (`shell_quoting_survives_a_real_shell_round_trip`, `shell_quoting_does_not_execute_injected_commands`).

- [ ] **Step 2: Gate with `#[cfg(unix)]` and add cross-platform directory rejection test in `git_diff.rs`**

- Add `#[cfg(unix)]` above `read_untracked_capped_refuses_a_non_regular_file` in `git_diff.rs`, and add a cross-platform `read_untracked_capped_refuses_a_directory` test verifying `is_file() == false` is rejected on all OSes.
- Add `#[cfg(unix)]` above both `sh`-invoking tests in `tick.rs`.

- [ ] **Step 3: Run tests to verify pass**

Run: `cd yi-agent-rs && just test-crate yi-agent-app-server && just test-crate yi-agent-kanban-runner`
Expected: PASS.

- [ ] **Step 4: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/git_diff.rs yi-agent-rs/crates/yi-agent-kanban-runner/src/tick.rs
git commit -m "test: gate Unix-only /dev/null and sh tests with cfg(unix)"
```

---

### Task 12: Fix Desktop Mixed-DPI Window Save/Restore and Remote Install Windows Paths (`desktop/src-tauri`)

**Files:**
- Modify: `desktop/src-tauri/src/window.rs`
- Modify: `desktop/src-tauri/src/remote/install.rs`

**Interfaces:**
- Consumes: Tauri `PhysicalPosition` / `PhysicalSize` / `LogicalPosition` / `LogicalSize`
- Produces:
  - Mixed-DPI-safe physical coordinate save/restore on Windows (`SavedWindowState.physical: bool`, backward compatible with existing JSON)
  - Verbatim-safe `normalize_local_path_for` and System32 OpenSSH `scp.exe` preference on Windows

- [ ] **Step 1: Write failing tests in `window.rs` and `remote/install.rs`**

In `desktop/src-tauri/src/window.rs`:
- `mixed_dpi_windows_physical_save_and_restore_preserves_secondary_monitor`: Primary `1920x1080 @ 1.0` (`x: 0..1920`), Secondary `3840x2160 @ 2.0` (`x: 1920..5760`); saving physical window at `(2000, 100)` size `(1600, 1000)` on Windows produces `physical: true` and resolves back onto Secondary monitor at `(2000, 100)` without jumping to Primary.
- `saved_window_state_deserializes_legacy_without_physical_field`: JSON without `physical` defaults `physical = false`.

In `desktop/src-tauri/src/remote/install.rs`:
- `normalize_local_path_for_strips_windows_verbatim_prefix`: `normalize_local_path_for(r"\\?\C:\Users\alice\bin.exe", true) == "C:/Users/alice/bin.exe"` and `normalize_local_path_for(r"\\?\UNC\srv\share\a", true) == "//srv/share/a"`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd yi-agent-rs && just desktop-check`
Expected: FAIL on the new tests.

- [ ] **Step 3: Implement fixes in `window.rs` and `remote/install.rs`**

1. `desktop/src-tauri/src/window.rs`:
   - Add `#[serde(default)] pub physical: bool` to `SavedWindowState`.
   - Add `physical_work_area(position: (i32, i32), size: (u32, u32)) -> WorkArea` (raw physical pixels, no `/ scale`).
   - Add `state_from_geometry_for_platform(windows: bool, minimized, scale, position, size, maximized)` storing physical coords with `physical: true` when `windows == true`, and logical coords with `physical: false` otherwise.
   - In `restore_or_fit_main_window`: when `saved.physical` is true (Windows), build `work_areas` from raw physical `work_area()`, clamp using physical `MIN` scaled by the matched monitor's `scale_factor()`, and call `window.set_position(PhysicalPosition::new(...))` followed by `window.set_size(PhysicalSize::new(...))`.
2. `desktop/src-tauri/src/remote/install.rs`:
   - In `normalize_local_path_for`: strip `\\?\UNC\` -> `\\` and `\\?\<drive>:` -> `<drive>:` before replacing `\` with `/`.
   - Add `resolve_scp_program()` helper: on `#[cfg(windows)]`, check `%SystemRoot%\System32\OpenSSH\scp.exe` (default `C:\Windows\System32\OpenSSH\scp.exe`) first and use it if present, falling back to `"scp"` so MSYS2/Git-for-Windows `scp.exe` does not misparse `C:/...` as remote host `C`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd yi-agent-rs && just desktop-check`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/window.rs desktop/src-tauri/src/remote/install.rs
git commit -m "fix(desktop): use physical coords for Windows multi-DPI window state and harden remote scp paths"
```

---

### Task 13: Fix Frontend `shortenPath.ts` Windows Path Edge Cases (`desktop/src`)

**Files:**
- Modify: `desktop/src/lib/shortenPath.ts`
- Modify: `desktop/src/lib/shortenPath.test.ts` (create if not present; check existing test location first)

**Interfaces:**
- Consumes: `isWindows()` from `desktop/src/lib/platform.ts`
- Produces: Complete Windows path support in `shortenPath` (drive roots, UNC, verbatim `\\?\`, mixed separators, relative backslash paths).

- [ ] **Step 1: Write failing tests for `shortenPath`**

Add test cases:
- `shortenPath("C:\\")` -> `"C:\\"` (not `"C:"`).
- `shortenPath("C:/", { keepNativeSeparators: false })` -> `"C:/"`.
- `shortenPath("\\\\?\\C:\\Users\\alice\\projects\\repo", { maxLength: 24, keepNativeSeparators: true })` strips `\\?\` and shortens `~` / segments cleanly.
- `shortenPath("\\\\server\\share\\a\\b\\c\\file.txt", { maxLength: 24, keepNativeSeparators: true })` preserves `\\server\share` prefix and abbreviates middle segments.
- `shortenPath("C:/Users\\alice\\a\\b\\c\\file.ts", { maxLength: 24, keepNativeSeparators: true })` normalizes mixed separators and abbreviates.
- `shortenPath("src\\components\\deep\\nested\\File.tsx", { maxLength: 24, keepNativeSeparators: true })` abbreviates relative backslash paths.

- [ ] **Step 2: Run frontend tests to verify they fail**

Run: `cd desktop && npm test -- shortenPath`
Expected: FAIL.

- [ ] **Step 3: Implement fixes in `desktop/src/lib/shortenPath.ts`**

1. Strip Windows verbatim prefixes (`\\?\UNC\` -> `\\`, `\\?\<drive>:` -> `<drive>:`) before normalization.
2. Detect Windows paths broadly: drive path (`^[A-Za-z]:[\\/]`), UNC (`^\\\\`), or any path containing `\` when `isWindows()` or `keepNative` is true.
3. Preserve drive root `^[A-Za-z]:/$` when stripping trailing slashes (do not turn `C:/` into `C:`).
4. Preserve UNC prefix `//server/share` during abbreviation so leading `//` is not collapsed into `/`.

- [ ] **Step 4: Run frontend tests to verify pass**

Run: `cd desktop && npm test -- shortenPath`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/shortenPath.ts desktop/src/lib/shortenPath.test.ts
git commit -m "fix(desktop-ui): preserve Windows drive roots and normalize UNC/verbatim/backslash paths in shortenPath"
```

---

### Task 14: Fix CI/Release Workflows, npm CLI `entry.js` & `test-link-bin.js`, Windows Packager, and Project Management Docs

**Files:**
- Modify: `.github/workflows/release.yml`
- Modify: `yi-agent-rs/yi-agent-cli/test-link-bin.js`
- Modify: `yi-agent-rs/yi-agent-cli/entry.js`
- Modify: `desktop/scripts/package-npm-app-windows.mjs`
- Modify: `desktop/scripts/test-package-npm-app-windows.mjs`
- Modify: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js`
- Modify: `yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`
- Modify: `docs/project-management/` (relevant module files + `README.md`)

**Interfaces:**
- Consumes: Existing `package-npm-app-windows.mjs` exports (`quoteCmdArg`, `stageArtifacts`, `runPowerShell`) and `install-desktop.js` (`pickInstaller`)
- Produces:
  - Fixed step order in `release.yml` so signed `embed-web-ui` `yi-agent.exe` is zipped and staged BEFORE `package-npm-app-windows.mjs` runs `sidecar:release`
  - Windows-passing `test-link-bin.js`
  - `SIGINT`-safe `entry.js`
  - UTF-8 PowerShell output encoding, stale-installer cleanup, semver `pickInstaller`, and `%` escaping in `quoteCmdArg`

- [ ] **Step 1: Write failing Node tests**

1. In `desktop/scripts/test-package-npm-app-windows.mjs`:
   - Test `quoteCmdArg` escapes `%` (`quoteCmdArg("C:\\a%TEMP%b\\file")` does not leave bare `%TEMP%`).
   - Test `stageArtifacts` removes stale `yi-agent_0.1.9_x64-setup.exe` when staging `0.1.10`.
   - Test `productVersionScript` (or PowerShell wrapper helper) sets `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8`.
2. In `yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`:
   - Test `pickInstaller(['yi-agent_0.1.9_x64-setup.exe', 'yi-agent_0.1.10_x64-setup.exe'])` returns `'yi-agent_0.1.10_x64-setup.exe'`.

- [ ] **Step 2: Run Node tests to verify they fail**

Run: `node desktop/scripts/test-package-npm-app-windows.mjs && node yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js`
Expected: FAIL.

- [ ] **Step 3: Implement fixes across all packaging/CLI/workflow files**

1. `.github/workflows/release.yml`:
   - Move the `Package Windows CLI zip and stage win32-x64 binary` step so it runs immediately **after** `Sign yi-agent.exe (optional)` and **before** `Build Windows desktop installers (NSIS + MSI)`.
2. `yi-agent-rs/yi-agent-cli/test-link-bin.js:375-395`:
   - In `break-symlink.js` preload, add `Object.defineProperty(process, 'platform', { value: 'linux' });` and set `USERPROFILE: home` alongside `HOME: home` in `env`.
3. `yi-agent-rs/yi-agent-cli/entry.js:40-46`:
   - Install `process.on('SIGINT', () => {});` before spawning `yi-agent` so Node waits for the child to handle `CTRL_C_EVENT` and exit cleanly on Windows.
4. `desktop/scripts/package-npm-app-windows.mjs`:
   - In `runPowerShell(script)`: prepend `[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; $OutputEncoding = [System.Text.Encoding]::UTF8; ` to `script`.
   - In `stageArtifacts`: before copying installers into `npmInstallerDir`, remove existing `*-setup.exe`, `*.msi`, `*.sha256`, `*.sig` files in `npmInstallerDir`.
   - In `quoteCmdArg`: include `%` in the special-character regex and escape `%` as `^%` (or `"%"` caret escape outside quotes so `cmd.exe /c` never expands `%VAR%`).
5. `yi-agent-rs/yi-agent-cli/platforms/win32-x64/install-desktop.js`:
   - Update `pickInstaller` to parse semver `(major, minor, patch)` from `yi-agent_<ver>_...` and compare numerically (falling back to lexicographical sort).
6. Update `docs/project-management/` module files and `docs/project-management/README.md` with `[x]` entries and verifiable evidence.

- [ ] **Step 4: Run full verification suite**

Run:
```bash
node desktop/scripts/test-package-npm-app-windows.mjs
node yi-agent-rs/yi-agent-cli/platforms/win32-x64/test-install-desktop.js
cd yi-agent-rs && cargo fmt --all && just npm-link-bin-check && just desktop-check && just ci
cd ../desktop && npm test
```
Expected: All PASS with zero errors.

- [ ] **Step 5: Commit**

```bash
git add .github/workflows/release.yml yi-agent-rs/yi-agent-cli/ desktop/scripts/ docs/project-management/
git commit -m "fix(release): fix Windows CLI overwrite, CI link-bin test, entry SIGINT, and packager edge cases"
```
