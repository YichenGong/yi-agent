# Dynamic Island Public Release & Features Tab Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Graduate Dynamic Island from a dev-only feature flag to a built-in public feature under a new "特色功能" settings tab (default off, hidden item on mobile while keeping the tab visible).

**Architecture:** Remove `dynamic_island` from `yi-agent-flags` and persist `dynamic_island_enabled` (default `false`) in `preferences.json` via `settings_store` and `ui/settings/read|write`. The Tauri desktop shell reads `preferences.json` at startup via `bridge.rs` to pre-create the window when enabled, and the frontend adds a `SettingsFeaturesTab` placed right after "通用" that persists toggles via `ui/settings/write` and calls `island_set_enabled` for immediate effect.

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, Tauri `desktop/src-tauri`), TypeScript + React + Vitest (`desktop/src`).

## Global Constraints

- All work happens in worktree `.worktrees/dynamic-island-public` on branch `feat/dynamic-island-public`.
- `dynamic_island_enabled` defaults to `false` everywhere (app-server, desktop shell, frontend).
- Settings tab order: `general` (通用) -> `features` (特色功能) -> `runtime` (运行参数) -> `remote` (远程访问) -> `models` (模型) -> `skills` (技能) -> `mcp` (MCP) -> `websearch` (网页搜索) -> `tags` (标签) -> `flags` (实验功能, dev-only).
- Mobile (`isMobile === true`) shows the `特色功能` tab in the settings category list, but inside the panel hides the Dynamic Island toggle and shows a short empty-state message.
- Before committing Rust changes, run `cargo fmt --all` in `yi-agent-rs/`; before finishing, run `just ci` in `yi-agent-rs/` and `npm test` + `npm run build` in `desktop/`.
- Sync `docs/project-management/desktop.md` and `docs/project-management/yi-agent-flags.md` in the same branch.

---

### Task 1: Graduate `dynamic_island` out of `yi-agent-flags`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Produces: `DYNAMIC_ISLAND_FLAG` removed from `yi_agent_flags::registry`; `find("dynamic_island")` returns `None`.

- [ ] **Step 1: Replace registration test with negative assertion in `registry.rs`**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, replace `the_dynamic_island_flag_is_registered` with:

```rust
    #[test]
    fn dynamic_island_is_not_a_flag() {
        assert!(
            find("dynamic_island").is_none(),
            "dynamic_island has graduated to preferences.json (settings -> 特色功能); \
             re-registering it as a flag would show a dead toggle in 实验功能"
        );
    }
```

- [ ] **Step 2: Run test to verify it fails while the flag is still registered**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags --lib dynamic_island_is_not_a_flag`
Expected: FAIL because `find("dynamic_island")` is `Some(...)`.

- [ ] **Step 3: Remove `DYNAMIC_ISLAND_FLAG` constant and `REGISTRY` entry**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, delete:
- `pub const DYNAMIC_ISLAND_FLAG: &str = "dynamic_island";` and its doc comment
- The `FlagDef` entry for `DYNAMIC_ISLAND_FLAG` in `REGISTRY`

- [ ] **Step 4: Run `yi-agent-flags` tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate dynamic_island out of experimental flags"
```

---

### Task 2: Persist `dynamic_island_enabled` in `settings_store` and expose via `ui/settings/read|write`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` (unit tests)
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` (RPC tests)

**Interfaces:**
- Produces in `yi_agent_app_server::settings_store`:
  - `pub const DYNAMIC_ISLAND_KEY: &str = "dynamic_island_enabled";`
  - `pub fn load_dynamic_island_enabled(workdir: &Path) -> bool`
  - `pub fn save_dynamic_island_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`
- Produces in RPC:
  - `ui/settings/read` includes `"dynamic_island_enabled": bool`
  - `ui/settings/write` accepts `{ "dynamic_island_enabled": bool }` and persists it

- [ ] **Step 1: Add failing unit tests in `settings_store.rs`**

Add tests to `settings_store::tests`:
```rust
    #[test]
    fn dynamic_island_defaults_to_off_and_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(!load_dynamic_island_enabled(dir.path()), "default is off");
        save_dynamic_island_enabled(dir.path(), true).unwrap();
        assert!(load_dynamic_island_enabled(dir.path()));
        // Coexists with theme and watchman without clobbering.
        save(dir.path(), Theme::Light).unwrap();
        save_watchman_enabled(dir.path(), false).unwrap();
        assert!(load_dynamic_island_enabled(dir.path()));
        assert_eq!(load(dir.path()), Theme::Light);
        assert!(!load_watchman_enabled(dir.path()));
        save_dynamic_island_enabled(dir.path(), false).unwrap();
        assert!(!load_dynamic_island_enabled(dir.path()));
    }

    #[test]
    fn dynamic_island_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "not json",
            "{}",
            r#"{"dynamic_island_enabled":"yes"}"#,
            r#"{"dynamic_island_enabled":null}"#,
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert!(!load_dynamic_island_enabled(dir.path()), "body: {body}");
        }
    }
```

- [ ] **Step 2: Implement `DYNAMIC_ISLAND_KEY`, `load_dynamic_island_enabled`, `save_dynamic_island_enabled` in `settings_store.rs`**

```rust
/// 灵动岛开关的偏好键。写入 `<workdir>/.yi-agent/preferences.json`，
/// 桌面壳（`desktop/src-tauri/src/bridge.rs`）启动时也直接读这个键。
pub const DYNAMIC_ISLAND_KEY: &str = "dynamic_island_enabled";

/// 灵动岛开关。缺省 `false`，坏文件 / 缺键 / 非布尔一律回退 `false`。
pub fn load_dynamic_island_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value.get(DYNAMIC_ISLAND_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写灵动岛开关：读-改-写、保留无关键、原子替换。
pub fn save_dynamic_island_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(workdir, DYNAMIC_ISLAND_KEY, serde_json::Value::Bool(enabled))
}
```

- [ ] **Step 3: Wire `DYNAMIC_ISLAND_KEY` into `rpc/ui.rs`**

In `"ui/settings/read"`:
```rust
let dynamic_island_enabled = crate::settings_store::load_dynamic_island_enabled(workdir);
```
and add `crate::settings_store::DYNAMIC_ISLAND_KEY: dynamic_island_enabled,` to the response `json!({ ... })`.

In `"ui/settings/write"` (before `requested_theme` or right beside `relay_url`):
```rust
            if let Some(enabled) = req
                .params
                .get(crate::settings_store::DYNAMIC_ISLAND_KEY)
                .and_then(|v| v.as_bool())
            {
                let workdir = state.theme_handle.workdir();
                if let Err(error) =
                    crate::settings_store::save_dynamic_island_enabled(workdir, enabled)
                {
                    write_response(
                        state.hub,
                        state.client,
                        err_response(id, RpcError::internal(error.to_string())),
                    )
                    .await?;
                    return Ok(Flow::Continue);
                }
            }
```

- [ ] **Step 4: Add RPC integration test in `model_settings.rs`**

Verify `ui/settings/read` returns `"dynamic_island_enabled": false` by default, `ui/settings/write` with `{"dynamic_island_enabled": true}` returns `{"ok": true}`, and subsequent `ui/settings/read` returns `"dynamic_island_enabled": true`.

- [ ] **Step 5: Run tests and commit**

Run: `cd yi-agent-rs && cargo fmt --all && cargo test -p yi-agent-app-server settings_store && cargo test -p yi-agent-app-server ui_settings`
Expected: PASS.

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs
git commit -m "feat(app-server): persist dynamic_island_enabled in preferences and ui/settings RPC"
```

---

### Task 3: Update Tauri desktop shell to read `dynamic_island_enabled` from `preferences.json`

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs`
- Modify: `desktop/src-tauri/src/lib.rs`

**Interfaces:**
- Consumes: `preferences.json` key `"dynamic_island_enabled"`
- Produces: `bridge::load_dynamic_island_enabled() -> bool`

- [ ] **Step 1: Add `DYNAMIC_ISLAND_KEY` and `load_dynamic_island_enabled` (+ unit tests) to `desktop/src-tauri/src/bridge.rs`**

```rust
const DYNAMIC_ISLAND_KEY: &str = "dynamic_island_enabled";

pub fn load_dynamic_island_enabled() -> bool {
    let Some(home) = instance_home() else {
        return false;
    };
    load_dynamic_island_enabled_in(&home)
}

fn load_dynamic_island_enabled_in(instance_home: &Path) -> bool {
    let Some(text) = std::fs::read_to_string(preferences_path(instance_home)).ok() else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    value
        .get(DYNAMIC_ISLAND_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}
```
Add unit tests in `bridge.rs` verifying missing file -> `false`, `true` -> `true`, `false` -> `false`, invalid JSON / non-bool -> `false`.

- [ ] **Step 2: Update `desktop/src-tauri/src/lib.rs`**

In `setup`, replace:
```rust
if yi_agent_flags::is_enabled(yi_agent_flags::registry::DYNAMIC_ISLAND_FLAG) {
```
with:
```rust
if bridge::load_dynamic_island_enabled() {
```

- [ ] **Step 3: Run Tauri Rust tests and commit**

Run: `cargo test --manifest-path desktop/src-tauri/Cargo.toml --lib`
Expected: PASS.

```bash
git add desktop/src-tauri/src/bridge.rs desktop/src-tauri/src/lib.rs
git commit -m "feat(desktop-shell): read dynamic_island_enabled from preferences on startup"
```

---

### Task 4: Frontend preference helper, "特色功能" tab, handshake & App wiring

**Files:**
- Create: `desktop/src/lib/dynamicIsland.ts`
- Create: `desktop/src/lib/dynamicIsland.test.ts`
- Create: `desktop/src/components/SettingsFeaturesTab.tsx`
- Create: `desktop/src/components/SettingsFeaturesTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `ui/settings/read` (`dynamic_island_enabled`), `ui/settings/write` (`{ dynamic_island_enabled: boolean }`), Tauri command `island_set_enabled`
- Produces:
  - `desktop/src/lib/dynamicIsland.ts`: `DYNAMIC_ISLAND_KEY`, `parseDynamicIsland`, `dynamicIslandFromSettings`, `writeDynamicIsland`
  - `desktop/src/components/SettingsFeaturesTab.tsx`: `SettingsFeaturesTab`
  - `SettingsDialog` props: `dynamicIslandEnabled?: boolean`, `onToggleDynamicIsland?: (next: boolean) => void`

- [ ] **Step 1: Create `desktop/src/lib/dynamicIsland.ts` and `desktop/src/lib/dynamicIsland.test.ts`**

Implement `DYNAMIC_ISLAND_KEY = "dynamic_island_enabled"`, `parseDynamicIsland(raw: unknown): boolean` (returns `raw === true`), `dynamicIslandFromSettings(settings: Record<string, unknown> | null | undefined): boolean`, and `writeDynamicIsland(call, enabled)`. Add unit tests covering defaults, valid booleans, non-booleans, and RPC write payload.

- [ ] **Step 2: Create `desktop/src/components/SettingsFeaturesTab.tsx` and `desktop/src/components/SettingsFeaturesTab.test.tsx`**

Implement `SettingsFeaturesTab`:
- Props: `isMobile?: boolean`, `dynamicIslandEnabled?: boolean`, `onToggleDynamicIsland?: (next: boolean) => void`.
- When `isMobile` is true: render empty state ("当前没有适用于手机端的特色功能。"), do NOT render Dynamic Island toggle.
- When desktop (`!isMobile`) and `dynamicIslandEnabled !== undefined && onToggleDynamicIsland !== undefined`: render Dynamic Island checkbox (`aria-label="灵动岛开关"`, label "灵动岛") with description ("开启后在屏幕顶部显示常驻浮窗，实时展示进行中、待确认与已完成的任务。默认关闭。").
- Write unit tests for desktop render/toggle and mobile empty state (asserting no Dynamic Island checkbox).

- [ ] **Step 3: Add `features` ("特色功能") tab to `SettingsDialog.tsx` and update `SettingsDialog.test.tsx`**

- Insert `{ id: "features", label: "特色功能" }` right after `{ id: "general", label: "通用" }` in `TABS`.
- Do NOT filter `features` out in `visibleTabs` (visible on both desktop and mobile, in both dev and release builds).
- Render `<SettingsFeaturesTab isMobile={isMobile} dynamicIslandEnabled={dynamicIslandEnabled} onToggleDynamicIsland={onToggleDynamicIsland} />` when `active === "features"`.
- Update `SettingsDialog.test.tsx` tab/category list assertions and add assertions that "特色功能" appears after "通用" in release builds and hides Dynamic Island on mobile.

- [ ] **Step 4: Update `useHandshakeRecovery.ts`, `App.tsx`, and their tests**

- `useHandshakeRecovery.ts`:
  - Add `islandTouchedRef: React.MutableRefObject<boolean>` to `HandshakeRecoveryDeps`.
  - Remove `dynamic_island` reading from `flags/list` and remove the `flags/list`-driven `island_set_enabled` call.
  - Extend `ui/settings/read` response type with `dynamic_island_enabled?: unknown`.
  - When `!islandTouchedRef.current`, parse via `dynamicIslandFromSettings`, call `setIslandEnabled(enabled)`, and if `enabled && !isRemoteClient()`, invoke `island_set_enabled({ enabled: true })`.
- `App.tsx`:
  - Add `islandTouchedRef = useRef(false)`.
  - Remove `dynamic_island` refresh & `island_set_enabled` side effect from `flagsCall`.
  - Add `onToggleDynamicIsland`: sets `islandTouchedRef.current = true`, awaits `writeDynamicIsland(hostCall, next)`, updates `setIslandEnabled(next)`, invokes `island_set_enabled({ enabled: next })` (swallowing non-Tauri error), and calls `setCurrentError` on write failure.
  - Guard the `island_report` effect with `if (isMobile || islandEnabled !== true)`.
  - Pass `dynamicIslandEnabled={isMobile ? undefined : islandEnabled === true}` and `onToggleDynamicIsland={isMobile ? undefined : onToggleDynamicIsland}` to `SettingsDialog`.
- Update `useHandshakeRecovery.test.ts` and `App.test.tsx` ("App 灵动岛接线" suite) to test via `ui/settings/read|write` and the "特色功能" tab instead of `flags/list` / `flags/set`.

- [ ] **Step 5: Run frontend tests and build, then commit**

Run: `cd desktop && npm test && npm run build`
Expected: PASS with 0 failures and clean production build.

```bash
git add desktop/src/
git commit -m "feat(desktop): add Features settings tab with Dynamic Island toggle"
```

---

### Task 5: Update project-management docs and run full verification

**Files:**
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/yi-agent-flags.md`

- [ ] **Step 1: Update `docs/project-management/desktop.md` and `docs/project-management/yi-agent-flags.md`**

Reflect that Dynamic Island graduated from `yi-agent-flags` into the public release under Settings -> 特色功能 (`preferences.json` key `dynamic_island_enabled`, default off).

- [ ] **Step 2: Run full CI verification**

Run:
- `cd yi-agent-rs && cargo fmt --all && just ci`
- `cargo test --manifest-path desktop/src-tauri/Cargo.toml`
- `cd desktop && npm test && npm run build`

Expected: All checks pass.

- [ ] **Step 3: Commit docs update**

```bash
git add docs/project-management/desktop.md docs/project-management/yi-agent-flags.md
git commit -m "docs: record dynamic island graduation to public Features tab"
```
