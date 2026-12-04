# Remove Background Watchman Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove the "后台值守（开机自启）" feature, its settings toggle, CLI `resident watch`, and LaunchAgent installer, while adding silent, idempotent cleanup of legacy macOS LaunchAgents on startup and in `install.sh`.

**Architecture:** Converge `yi-agent-supervisors::watchman` into a cleanup-only module for `ai.yi-agent.resident-daemon-watchman` and `ai.yi-agent.board-watchman`; invoke it non-blockingly from the three production startup entrypoints of `yi-agent-app-server` (never from test seams); remove watchman preference storage, RPC fields, CLI `resident watch`, and desktop UI toggle; update `desktop/packaging/install.sh` to clean up legacy LaunchAgents instead of restarting them. Preserve `yi-agent-store::resident`, `resident/list`, `spawn_resident_watch_loop`, `yi-agent-supervisors::watch`, and `yi-agent-supervisors::daemon`.

**Tech Stack:** Rust (`yi-agent-supervisors`, `yi-agent-app-server`, `yi-agent`), TypeScript/React (`desktop/src`), Bash (`desktop/packaging/install.sh`, `yi-agent-rs/scripts/dev-env.sh`).

## Global Constraints

- Design spec: `docs/superpowers/specs/2026-12-04-remove-background-watchman-design.md`.
- Never touch `main` directly; all edits happen in a worktree on a dedicated branch.
- Do NOT delete `yi-agent-store::resident`, `resident/list` RPC, `spawn_resident_watch_loop`, `yi-agent-supervisors::watch`, `yi-agent-supervisors::daemon`, or `migrate_legacy_resident_requests_on_startup`.
- Test seams (`serve_stdio`, `serve_scoped`, `serve_ws_body`, `Harness`) must NEVER invoke real `launchctl` or touch real `~/Library/LaunchAgents`.
- Do not add `Co-Authored-By` lines in commit messages; use conventional commits.
- Before final completion, run `cargo fmt --all` and `just ci` in `yi-agent-rs/`, `npm test && npm run build` in `desktop/`, `bash desktop/scripts/test_install_sh.sh`, and `bash yi-agent-rs/scripts/test_dev_env.sh`.

---

### Task 1: Converge `yi-agent-supervisors::watchman` into a Legacy LaunchAgent Cleanup Module

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/watchman.rs`

**Interfaces:**
- Produces in `yi_agent_supervisors::watchman`:
  - `pub const LABEL: &str = "ai.yi-agent.resident-daemon-watchman";`
  - `pub const LEGACY_LABEL: &str = "ai.yi-agent.board-watchman";`
  - `pub fn plist_path(home: &Path) -> PathBuf`
  - `pub fn legacy_plist_path(home: &Path) -> PathBuf`
  - `pub fn cleanup_legacy_launch_agents(home: &Path) -> Result<bool, String>`
  - `pub fn cleanup_legacy_launch_agents_with(home: &Path, launchctl: &mut dyn FnMut(&[String]) -> Result<(), String>) -> Result<bool, String>`

- [ ] **Step 1: Replace `watchman.rs` with cleanup-only implementation and unit tests**

Update `yi-agent-rs/crates/yi-agent-supervisors/src/watchman.rs`:
- Keep `LABEL`, `LEGACY_LABEL`, `plist_path`, `legacy_plist_path` (make `legacy_plist_path` `pub`), `uid_domain`, `run_bounded`, and `LAUNCHCTL_POLL`.
- Delete `plist_contents`, `write_plist`, `is_installed`, `is_installed_for`, `default_launchctl`, `install_until`, `install_until_with`, `install`, `install_with`, `is_already_loaded`, `uninstall`, `uninstall_with`.
- Implement:

```rust
const CLEANUP_BUDGET: Duration = Duration::from_secs(5);

pub fn cleanup_legacy_launch_agents(home: &Path) -> Result<bool, String> {
    let deadline = Deadline::after(CLEANUP_BUDGET);
    let launchctl = PathBuf::from("launchctl");
    cleanup_legacy_launch_agents_with(home, &mut |args| {
        if deadline.is_expired() {
            return Err(format!(
                "launchctl {} skipped: cleanup budget expired",
                args.join(" ")
            ));
        }
        run_bounded(&launchctl, args, &deadline)
    })
}

pub fn cleanup_legacy_launch_agents_with(
    home: &Path,
    launchctl: &mut dyn FnMut(&[String]) -> Result<(), String>,
) -> Result<bool, String> {
    let entries = [
        (LABEL, plist_path(home)),
        (LEGACY_LABEL, legacy_plist_path(home)),
    ];
    if entries.iter().all(|(_, path)| !path.exists()) {
        return Ok(false);
    }

    let mut cleaned = false;
    let mut first_err: Option<String> = None;

    for (label, path) in entries {
        if !path.exists() {
            continue;
        }
        cleaned = true;
        let _ = launchctl(&["bootout".into(), format!("{}/{label}", uid_domain())]);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                if first_err.is_none() {
                    first_err = Some(format!("could not remove {}: {error}", path.display()));
                }
            }
        }
    }

    match first_err {
        Some(error) => Err(error),
        None => Ok(cleaned),
    }
}
```

- Replace the old tests in `watchman.rs` with unit tests covering:
  1. `cleanup_is_a_noop_when_no_plists_exist`: neither plist exists -> `Ok(false)` and `launchctl` closure is called 0 times.
  2. `cleanup_removes_current_and_legacy_plists`: both plists exist -> `bootout` called for both `LABEL` and `LEGACY_LABEL`, both files removed, returns `Ok(true)`.
  3. `cleanup_removes_only_present_plist`: only `LEGACY_LABEL` plist exists -> `bootout` called only for `LEGACY_LABEL`, file removed, returns `Ok(true)`.
  4. `cleanup_still_removes_plist_when_bootout_fails`: `launchctl` returns `Err("not loaded")` -> plist is still removed and returns `Ok(true)`.
  5. Keep `run_bounded` deadline tests (renamed for cleanup) if `run_bounded` is retained.

- [ ] **Step 2: Run crate tests to verify**

Run: `cd yi-agent-rs && cargo test -p yi-agent-supervisors watchman`
Expected: PASS (all watchman cleanup tests green).

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-supervisors/src/watchman.rs
git commit -m "refactor(supervisors): replace watchman installer with legacy LaunchAgent cleanup"
```

---

### Task 2: Remove Watchman Settings, RPC, and Attachments from `yi-agent-app-server`, and Wire Startup Cleanup

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchman.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/runtime_binding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/migration.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/legacy_compat.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs` (comment cleanup only)
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/watchman_install_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/path_semantics_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/legacy_migration_tests.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/mod.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/process.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/thread_index.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/transport.rs`

**Interfaces:**
- Consumes: `yi_agent_supervisors::watchman::cleanup_legacy_launch_agents(&Path) -> Result<bool, String>`
- Produces:
  - `crate::server::cleanup_legacy_watchman_on_startup()` called in `run_with_binding`, `serve_stdio_with_relay_and_binding`, and `serve_ws_with_binding`.
  - `ui/settings/read` omits `resident_daemon_watchman_enabled`.
  - `ui/settings/write` ignores `resident_daemon_watchman_enabled` and `board_watchman_enabled` and returns `{ "ok": true }`.

- [ ] **Step 1: Remove watchman preference API from `settings_store.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`:
- Delete `WATCHMAN_KEY`, `LEGACY_WATCHMAN_KEY`, `load_watchman_enabled`, `save_watchman_enabled`, and `mod watchman_tests`.
- In remaining tests that used `WATCHMAN_KEY` to verify "unrelated keys are preserved" (lines ~564, ~798, ~1149), replace `{WATCHMAN_KEY}` with a literal unknown key like `"unrelated_key"` (or `"legacy_flag"`), and remove assertions calling `save_watchman_enabled`/`load_watchman_enabled`.

- [ ] **Step 2: Remove watchman fields from `rpc/ui.rs`, `rpc/mod.rs`, `server.rs`, `server/watchman.rs`, `server/transport/*`, `ws.rs`**

1. In `rpc/ui.rs`:
   - In `ui/settings/read`: remove `let watchman_enabled = ...` and remove `WATCHMAN_KEY` from the returned JSON object.
   - In `ui/settings/write`: remove the entire `if let Some(enabled) = req.params.get(WATCHMAN_KEY)...` block. Because `ui/settings/write` returns `ok_response(id, json!({ "ok": true }))` at the end when no known key errored, legacy clients sending `resident_daemon_watchman_enabled` or `board_watchman_enabled` will automatically get `{ "ok": true }` with no side effects.
2. In `rpc/mod.rs`: remove `watchman_home`, `watchman_install`, `watchman_uninstall` from `AppState`.
3. In `server.rs`:
   - Remove `WatchmanInstall`, `WatchmanUninstall` type aliases.
   - Remove `watchman_install`, `watchman_uninstall`, `watchman_home` from `RuntimeAttachments`.
   - Remove re-exports `ensure_watchman_installed_in`, `production_watchman_install`, `production_watchman_uninstall`, `watchman_home_from`.
   - Remove `#[cfg(test)] mod watchman_install_tests;` and delete `server/watchman_install_tests.rs`.
   - Re-export `cleanup_legacy_watchman_on_startup` from `migration`.
4. In `server/watchman.rs`:
   - Remove `watchman_home_from`, `production_watchman_install`, `production_watchman_uninstall`, `ensure_watchman_installed_in`.
   - Keep `should_evict`, `project_has_plugin_manifest`, `skills_home_from`, `agent_trace_row`.
5. In `server/runtime_binding.rs`: remove `home_dir()` if unused after removing `watchman_home` (check callers with `rg "home_dir"` first).
6. In `server/transport/mod.rs`, `server/transport/scoped.rs`, `ws.rs`: remove `watchman_install`, `watchman_uninstall`, `watchman_home` wiring.
7. In `legacy_compat.rs`: update the doc table to reflect that legacy watchman plists are now cleaned up on startup and `LEGACY_WATCHMAN_KEY` is removed.

- [ ] **Step 3: Add `cleanup_legacy_watchman_on_startup()` in `server/migration.rs` and call it from the three production entrypoints**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/migration.rs`:

```rust
/// 生产启动期的一次性静默清理：移除历史遗留的 macOS 后台值守 LaunchAgent。
///
/// 仅在 macOS 生效；解析真实 `$HOME`（不跟随 `YI_AGENT_HOME`，因为
/// `~/Library/LaunchAgents` 固定位于真实 `$HOME` 下），并放到阻塞线程池非阻塞执行。
/// 两个 plist 均不存在时零 `launchctl` 开销；失败只记 warn，绝不阻断启动。
pub(crate) fn cleanup_legacy_watchman_on_startup() {
    #[cfg(target_os = "macos")]
    {
        let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
            return;
        };
        if home.as_os_str().is_empty() {
            return;
        }
        tokio::task::spawn_blocking(move || {
            match yi_agent_supervisors::watchman::cleanup_legacy_launch_agents(&home) {
                Ok(true) => tracing::info!(
                    home = %home.display(),
                    "cleaned up legacy background watchman LaunchAgent"
                ),
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    %error,
                    home = %home.display(),
                    "failed to clean up legacy background watchman LaunchAgent"
                ),
            }
        });
    }
}
```

Call `cleanup_legacy_watchman_on_startup();` right next to `migrate_legacy_resident_requests_on_startup(&resident_dir);` in:
- `server/transport/scoped.rs::run_with_binding`
- `server/transport/scoped.rs::serve_stdio_with_relay_and_binding`
- `ws.rs::serve_ws_with_binding`

- [ ] **Step 4: Update `yi-agent-app-server` tests**

1. Remove watchman closure parameters and fields from `Harness` in `server/tests/mod.rs` and its callers in `server/tests/thread_index.rs`, `server/tests/transport.rs`, `server/tests/process.rs`.
2. In `server/tests/model_settings.rs`:
   - In `ui_settings_read_and_write_round_trip`, replace the `WATCHMAN_KEY == true` assertion with asserting that `v["result"].get("resident_daemon_watchman_enabled").is_none()` and `v["result"].get("board_watchman_enabled").is_none()`.
   - Add a test `ui_settings_write_ignores_legacy_watchman_keys` that sends `ui/settings/write` with `{"resident_daemon_watchman_enabled": false}` and `{"board_watchman_enabled": true}` and asserts both return `{"ok": true}` without error.
3. In `server/path_semantics_tests.rs`: remove `watchman_home_is_the_real_home_not_the_instance_home` (or remove the file if it becomes empty).
4. In `server/legacy_migration_tests.rs`: add a structural test asserting `cleanup_legacy_watchman_on_startup()` is called in all three production entrypoints (`run_with_binding`, `serve_stdio_with_relay_and_binding`, `serve_ws_with_binding`) and NOT in test seams (`serve_stdio`, `serve_ws_body`), following the existing pattern for `spawn_resident_watch_loop`.

- [ ] **Step 5: Run `yi-agent-app-server` tests**

Run: `cd yi-agent-rs && cargo test --all-features -p yi-agent-app-server`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor(app-server): remove watchman settings and clean up legacy LaunchAgents on startup"
```

---

### Task 3: Remove `yi-agent resident watch` CLI Subcommand and `YI_AGENT_DISABLE_WATCHMAN`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/config.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs`
- Modify: `yi-agent-rs/crates/yi-agent/tests/common/mod.rs`
- Modify: `yi-agent-rs/scripts/dev-env.sh`
- Modify: `yi-agent-rs/scripts/test_dev_env.sh`

**Interfaces:**
- Removes `Command::Resident`, `ResidentAction`, `run_resident_watch`.
- Removes `YI_AGENT_DISABLE_WATCHMAN` export from `dev-env.sh`.

- [ ] **Step 1: Remove `Resident` subcommand from `config.rs` and `main.rs`**

1. In `yi-agent-rs/crates/yi-agent/src/config.rs`:
   - Remove `Command::Resident` variant and `pub enum ResidentAction`.
2. In `yi-agent-rs/crates/yi-agent/src/main.rs`:
   - Remove `ResidentAction` import, `Some(Command::Resident { .. })` match arm, and `fn run_resident_watch`.
   - Update CLI parsing tests (around lines 4156 and 7313-7348): remove `resident_watch_parses_with_a_default_interval` and `["yi-agent", "resident", "watch"]` from test vectors; add a test asserting `Cli::try_parse_from(["yi-agent", "resident", "watch"]).is_err()`.
3. In `yi-agent-rs/crates/yi-agent/tests/common/mod.rs`:
   - Remove `.env("YI_AGENT_DISABLE_WATCHMAN", "1")` and update the surrounding comment.
4. In `yi-agent-rs/scripts/dev-env.sh`:
   - Remove `export YI_AGENT_DISABLE_WATCHMAN=1`.
5. In `yi-agent-rs/scripts/test_dev_env.sh`:
   - Update test `# 2. run 导出了正确的环境` to check only `YI_AGENT_HOME` and `YI_AGENT_RUNTIME_DIR`.

- [ ] **Step 2: Run tests**

Run:
```bash
cd yi-agent-rs && cargo test --all-features -p yi-agent --lib && bash scripts/test_dev_env.sh
```
Expected: PASS.

- [ ] **Step 3: Commit**

```bash
git add yi-agent-rs/crates/yi-agent yi-agent-rs/scripts/dev-env.sh yi-agent-rs/scripts/test_dev_env.sh
git commit -m "refactor(cli): remove resident watch subcommand and YI_AGENT_DISABLE_WATCHMAN"
```

---

### Task 4: Remove Background Watchman Toggle and State from Desktop Frontend

**Files:**
- Delete: `desktop/src/lib/watchman.ts`
- Modify: `desktop/src/lib/dynamicIsland.ts` (update doc comment that mentions `watchman.ts` / `后台值守`)
- Modify: `desktop/src/components/SettingsGeneralTab.tsx`
- Modify: `desktop/src/components/SettingsGeneralTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- `SettingsGeneralTab` props: only `theme`, `onThemeChange`, `fontScale?`, `onFontScaleChange?`.
- `SettingsDialog` props: no `watchmanEnabled`, `onToggleWatchman`, `watchmanWarning`.

- [ ] **Step 1: Delete `desktop/src/lib/watchman.ts` and remove watchman props/UI**

1. Delete `desktop/src/lib/watchman.ts`.
2. In `desktop/src/lib/dynamicIsland.ts`: clean up comment references to `watchman.ts` and `后台值守`.
3. In `desktop/src/components/SettingsGeneralTab.tsx`:
   - Remove `watchmanEnabled`, `onToggleWatchman`, `watchmanWarning` props, `showWatchman`, and the `{showWatchman && (...)}` JSX block.
   - Update top doc comment to say `「通用」页：主题与字体大小。`.
4. In `desktop/src/components/SettingsDialog.tsx`:
   - Remove `watchmanEnabled`, `onToggleWatchman`, `watchmanWarning` from props destructuring, prop types, and `<SettingsGeneralTab />` invocation.
5. In `desktop/src/hooks/useHandshakeRecovery.ts`:
   - Remove `watchmanFromSettings` import.
   - Remove `watchmanTouchedRef`, `setWatchmanEnabled` from params.
   - Remove `resident_daemon_watchman_enabled` and `board_watchman_enabled` from `settings` type and the `if (!watchmanTouchedRef.current)` block.
6. In `desktop/src/App.tsx`:
   - Remove `writeWatchman` import, `watchmanEnabled`/`watchmanWarning`/`watchmanTouchedRef`, `onToggleWatchman`, `createHandshakeRecovery` watchman args, and `SettingsDialog` watchman props.
   - Update `hostCall` comment (now used by `onToggleDynamicIsland`).

- [ ] **Step 2: Update frontend tests**

1. In `desktop/src/components/SettingsGeneralTab.test.tsx`: remove the 4 watchman tests (`shows the watchman toggle...`, `reports the requested watchman value`, `hides the section entirely...`, `surfaces the host's warning verbatim`), and add a test asserting `screen.queryByText(/后台值守/)` is `null`.
2. In `desktop/src/components/SettingsDialog.test.tsx`: remove `shows the watchman toggle on the desktop` and `hides the watchman toggle on the phone, which cannot reach the host`.
3. In `desktop/src/hooks/useHandshakeRecovery.test.ts`: remove `watchmanTouchedRef` and `setWatchmanEnabled` from harness setup.
4. In `desktop/src/App.test.tsx`: remove `resident_daemon_watchman_enabled` from default mock settings and remove the 4 watchman tests around lines 2842-2950.

- [ ] **Step 3: Run frontend tests and production build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: all tests PASS and Vite build succeeds with zero TypeScript errors.

- [ ] **Step 4: Commit**

```bash
git add desktop/src
git commit -m "refactor(desktop): remove background watchman toggle from general settings"
```

---

### Task 5: Update `install.sh` to Clean Up Legacy LaunchAgents and Update Kanban Docs

**Files:**
- Modify: `desktop/packaging/install.sh`
- Modify: `desktop/scripts/test_install_sh.sh`
- Modify: `yi-agent-rs/kanban/README.md`
- Modify: `yi-agent-rs/kanban/INSTALL.md`

**Interfaces:**
- `desktop/packaging/install.sh` defines `cleanup_legacy_watchman()` replacing `restart_own_watchman()`.

- [ ] **Step 1: Replace `restart_own_watchman` with `cleanup_legacy_watchman` in `install.sh`**

In `desktop/packaging/install.sh`:
- Replace `restart_own_watchman "$dest" || true` (around line 186) with `cleanup_legacy_watchman || true`.
- Replace `restart_own_watchman()` implementation (lines 439-464) with:

```bash
# 清理历史遗留的后台值守 LaunchAgent（新版本已移除该功能）。
cleanup_legacy_watchman() {
  local dir label plist
  dir="$(launch_agents_dir)"
  [ -d "$dir" ] || return 0
  for label in ai.yi-agent.resident-daemon-watchman ai.yi-agent.board-watchman; do
    plist="$dir/$label.plist"
    [ -f "$plist" ] || continue
    launchctl_run bootout "gui/$(id -u)/$label" >/dev/null 2>&1 || true
    rm -f "$plist"
    echo "已清理历史后台值守登录项：$label"
  done
}
```

- [ ] **Step 2: Update `desktop/scripts/test_install_sh.sh`**

Add tests for `cleanup_legacy_watchman`:
- When `ai.yi-agent.resident-daemon-watchman.plist` and `ai.yi-agent.board-watchman.plist` exist in `$LA`, `cleanup_legacy_watchman` calls `bootout` for both (never `bootstrap`) and deletes both plist files, while leaving unrelated plists untouched.
- When neither exists, `cleanup_legacy_watchman` does not call `launchctl` and exits 0.

- [ ] **Step 3: Update `yi-agent-rs/kanban/README.md` and `yi-agent-rs/kanban/INSTALL.md`**

Remove the outdated「后台值守（开机自启，仅 macOS）」sections and troubleshooting row referencing `ai.yi-agent.resident-daemon-watchman` / `yi-agent resident watch` / `YI_AGENT_DISABLE_WATCHMAN`, noting briefly that project daemons are woken on demand when opening the app or board.

- [ ] **Step 4: Run script tests and full repository verification**

Run:
```bash
bash desktop/scripts/test_install_sh.sh
cd yi-agent-rs && cargo fmt --all && just ci
```
Expected: `test_install_sh.sh` PASS, `just ci` all 24 gates PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/packaging/install.sh desktop/scripts/test_install_sh.sh yi-agent-rs/kanban/README.md yi-agent-rs/kanban/INSTALL.md
git commit -m "chore(packaging): clean up legacy watchman LaunchAgents in install.sh and update docs"
```
