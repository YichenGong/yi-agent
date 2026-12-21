# Live Stage (`live_preview` → `live_stage_enabled`) Graduation to Features Tab Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Graduate `live_preview` out of `yi-agent-flags` ("实验功能") into a standard host preference (`live_stage_enabled`) persisted in `preferences.json`, renamed to **实时演播台** (**Live Stage**), and exposed in Settings → "特色功能" (`SettingsFeaturesTab`) with full zh-CN / en localization across both dev and release builds.

**Architecture:** Remove `LIVE_PREVIEW_FLAG` from `yi-agent-flags`, add `live_stage_enabled` persistence to `yi-agent-app-server`'s `settings_store` + `ui/settings/read|write` RPC + a process-wide `AtomicBool` runtime gate in `preview_gate.rs`, and move the disable-time workspace LIVE restoration (`ensure_live_head`) from `rpc/flags.rs` to `rpc/ui.rs`. On the frontend, move handshake loading from `flags/list` to `ui/settings/read`, wire `SettingsFeaturesTab` to toggle via `ui/settings/write` with cleanup on disable, and update paired Chinese/English i18n keys for Settings and the right detail panel tab ("实时演播台" / "Live Stage").

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `tokio`, `serde_json`), TypeScript / React / Vitest (`desktop/src`), `i18n` typed message tables.

## Global Constraints

- `live_stage_enabled` defaults to `false` everywhere (app-server `settings_store`, `preview_gate`, frontend handshake and UI — fail-closed).
- `yi-agent-flags` must no longer contain `live_preview` (locked by reverse test `live_preview_is_not_a_flag`).
- `ui/settings/write` must reject non-boolean `live_stage_enabled` with `-32602` (`RpcError::invalid_params`) before writing to disk.
- Disabling `live_stage_enabled` via `ui/settings/write` must restore cached preview stores back to LIVE (`ensure_live_head()`); per-store failures log `tracing::warn!` and never fail the RPC.
- `SettingsFeaturesTab` renders the Live Stage toggle on desktop (both macOS and Windows) below Inference speed telemetry and hides it on mobile (`isMobile === true`, showing the mobile empty state).
- Both `zh-CN` and `en` message tables must define `settings.features.liveStage`, `settings.features.liveStageToggle`, `settings.features.liveStageHint`, update `app.detail.tab.preview` ("实时演播台" / "Live Stage") and `app.preview.frameTitle` ("实时演播台画面" / "Live Stage frame"), and pass `i18nCoverage.test.ts` + `i18n.test.tsx`.
- Keep internal RPC names (`preview/*`) and component/module names (`LivePreviewPanel`, `preview_gate`) unchanged.
- Never commit directly on `main`; work inside a git worktree and run `cargo fmt --all`, `just ci`, and frontend checks before finishing.

---

### Task 1: Graduate `live_preview` out of `yi-agent-flags`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Consumes: none
- Produces: `LIVE_PREVIEW_FLAG` removed from `yi_agent_flags::registry`; `find("live_preview")` returns `None`.

- [ ] **Step 1: Replace the positive registration test with a reverse guard**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, replace `the_live_preview_flag_is_registered` with:

```rust
    #[test]
    fn live_preview_is_not_a_flag() {
        assert!(
            find("live_preview").is_none(),
            "live_preview has graduated to preferences.json as live_stage_enabled (settings -> 特色功能); \
             re-registering it as a flag would show a dead toggle in 实验功能"
        );
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags --lib live_preview_is_not_a_flag`
Expected: FAIL because `find("live_preview")` is still `Some(...)`.

- [ ] **Step 3: Remove `LIVE_PREVIEW_FLAG` and its `REGISTRY` entry**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, remove:
- `pub const LIVE_PREVIEW_FLAG: &str = "live_preview";` and its doc comment
- The `FlagDef { name: LIVE_PREVIEW_FLAG, ... }` entry in `REGISTRY`

- [ ] **Step 4: Run `yi-agent-flags` tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS (all unit tests green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate live_preview out of experimental flags"
```

---

### Task 2: Persist `live_stage_enabled`, switch `preview_gate` to runtime `AtomicBool`, and migrate disable cleanup to `rpc/ui.rs`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/preview_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/preview_gate.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Consumes: `settings_store::set_object_value`, `settings_store::preferences_path`
- Produces:
  - `settings_store::LIVE_STAGE_KEY: &str = "live_stage_enabled"`
  - `settings_store::load_live_stage_enabled(workdir: &Path) -> bool`
  - `settings_store::save_live_stage_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`
  - `preview_gate::set_live_preview_enabled(enabled: bool)`
  - `preview_gate::is_process_live_preview_enabled() -> bool`
  - `ui/settings/read` returns `"live_stage_enabled": bool`
  - `ui/settings/write` accepts `{ "live_stage_enabled": bool }`, rejects non-boolean with `-32602`, persists, updates `preview_gate`, and on `false` restores cached preview stores via `ensure_live_head()`.

- [ ] **Step 1: Write failing unit tests in `settings_store.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` (`mod tests`), add:

```rust
    #[test]
    fn live_stage_defaults_to_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!load_live_stage_enabled(dir.path()), "default is off");
        save_live_stage_enabled(dir.path(), true).unwrap();
        assert!(load_live_stage_enabled(dir.path()));
        // Saving another key preserves live_stage_enabled.
        save(dir.path(), Theme::Dark).unwrap();
        assert!(load_live_stage_enabled(dir.path()));
        assert_eq!(load(dir.path()), Theme::Dark);
        save_live_stage_enabled(dir.path(), false).unwrap();
        assert!(!load_live_stage_enabled(dir.path()));
    }

    #[test]
    fn live_stage_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "{ not json",
            r#"{"live_stage_enabled":"true"}"#,
            r#"{"live_stage_enabled":1}"#,
            r#"{"live_stage_enabled":null}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = preferences_path(dir.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            assert!(!load_live_stage_enabled(dir.path()), "body: {body}");
        }
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib live_stage_defaults_to_off_and_round_trips`
Expected: FAIL (compile error: functions not defined yet).

- [ ] **Step 3: Implement `settings_store` helpers**

In `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`, right after `save_inference_telemetry_enabled`:

```rust
/// `preferences.json` 里实时演播台开关的键名（「特色功能」页）。
pub const LIVE_STAGE_KEY: &str = "live_stage_enabled";

/// 读实时演播台开关。缺文件 / 损坏 / 缺键 / 非布尔值一律回退 `false`（fail-closed）。
pub fn load_live_stage_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get(LIVE_STAGE_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写实时演播台开关：读-改-写，保留其它顶层键，原子替换。
pub fn save_live_stage_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(workdir, LIVE_STAGE_KEY, serde_json::Value::Bool(enabled))
}
```

- [ ] **Step 4: Replace `yi_agent_flags` in `preview_gate.rs` with process-wide `AtomicBool`**

In `yi-agent-rs/crates/yi-agent-app-server/src/preview_gate.rs`:
1. Remove `pub const LIVE_PREVIEW_FLAG: &str = "live_preview";` and its references.
2. Add atomic runtime state:

```rust
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

static LIVE_PREVIEW_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级实时演播台运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_live_preview_enabled(enabled: bool) {
    LIVE_PREVIEW_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级实时演播台运行期闸门当前状态。
pub fn is_process_live_preview_enabled() -> bool {
    LIVE_PREVIEW_ENABLED.load(Ordering::Relaxed)
}

pub fn from_process_environment() -> PreviewGate {
    Arc::new(is_process_live_preview_enabled)
}
```

3. Replace `the_flag_name_matches_the_registry` test with a test verifying `from_process_environment()` reflects `set_live_preview_enabled(true)` / `set_live_preview_enabled(false)` (resetting to `false` at the end so parallel tests are unaffected, or checking `set_live_preview_enabled` via `from_process_environment`).

- [ ] **Step 5: Wire startup loading in all server entry points**

In each of the four locations where `set_inference_telemetry_enabled` is initialized from `&cfg.workdir`:
- `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs` (both init sites)
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`

Add right after `set_inference_telemetry_enabled(...)`:

```rust
    crate::preview_gate::set_live_preview_enabled(
        crate::settings_store::load_live_stage_enabled(&cfg.workdir),
    );
```

- [ ] **Step 6: Wire `ui/settings/read`, `ui/settings/write`, and LIVE restoration in `rpc/ui.rs`, and clean up `rpc/flags.rs`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`:
   - In `ui/settings/read`: load `let live_stage_enabled = crate::settings_store::load_live_stage_enabled(workdir);` and include `crate::settings_store::LIVE_STAGE_KEY: live_stage_enabled` in the response `json!({ ... })`.
   - In `ui/settings/write` validation section (alongside `requested_inference_telemetry`):

```rust
            let requested_live_stage = match req.params.get(crate::settings_store::LIVE_STAGE_KEY) {
                None => None,
                Some(v) => match v.as_bool() {
                    Some(enabled) => Some(enabled),
                    None => {
                        state
                            .err(
                                id,
                                RpcError::invalid_params("live_stage_enabled must be a boolean"),
                            )
                            .await?;
                        return Ok(Flow::Continue);
                    }
                },
            };
```

   - In `ui/settings/write` persistence section (right after `requested_inference_telemetry`):

```rust
            if let Some(enabled) = requested_live_stage {
                let workdir = state.theme_handle.workdir();
                if let Err(error) =
                    crate::settings_store::save_live_stage_enabled(workdir, enabled)
                {
                    state.err(id, RpcError::internal(error.to_string())).await?;
                    return Ok(Flow::Continue);
                }
                crate::preview_gate::set_live_preview_enabled(enabled);
                if !enabled {
                    restore_cached_previews_to_live(state.threads).await;
                }
            }
```

   - Move `restore_cached_previews_to_live` and `restore_preview_stores_to_live` from `rpc/flags.rs` into `rpc/ui.rs` (keeping exact per-store `spawn_blocking(|| preview.ensure_live_head())` and `tracing::warn!` behavior).

2. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`:
   - Remove the `if disables_live_preview(&req.params)` block inside `flags/set`.
   - Remove `disables_live_preview`, `restore_cached_previews_to_live`, `restore_preview_stores_to_live`, and the `live_preview` flag-off tests that belonged to `rpc/flags.rs` (moving the `restore_preview_stores_to_live` unit test into `rpc/ui.rs` or `server/tests/model_settings.rs`).

- [ ] **Step 7: Add RPC integration tests for `live_stage_enabled` in `server/tests/model_settings.rs`**

Alongside the `inference_telemetry_enabled` tests in `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`, add tests covering:
1. `ui/settings/read` defaults `live_stage_enabled` to `false`.
2. `ui/settings/write` with `{ "live_stage_enabled": true }` persists to `preferences.json`, updates `preview_gate::is_process_live_preview_enabled()` to `true`, and `ui/settings/read` returns `true`; then writing `false` flips it back to `false`.
3. `ui/settings/write` with `{ "live_stage_enabled": "yes" }` returns `-32602` and leaves disk and runtime gate untouched.
4. `restore_preview_stores_to_live` restores a checked-out historical snapshot back to LIVE when `live_stage_enabled` is turned off.

- [ ] **Step 8: Run `yi-agent-app-server` unit tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib`
Expected: PASS.

- [ ] **Step 9: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): persist live_stage_enabled in preferences and migrate runtime gate"
```

---

### Task 3: Add `live_stage_enabled` helpers and update i18n copy ("实时演播台" / "Live Stage")

**Files:**
- Modify: `desktop/src/lib/preview.ts`
- Modify: `desktop/src/lib/preview.test.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`

**Interfaces:**
- Consumes: `RPC.uiSettingsWrite` from `./rpc`
- Produces:
  - `LIVE_STAGE_KEY = "live_stage_enabled"`
  - `parseLiveStage(raw: unknown): boolean`
  - `liveStageFromSettings(settings: Record<string, unknown> | null | undefined): boolean`
  - `writeLiveStage(call: (method: string, params: Record<string, unknown>) => Promise<unknown>, enabled: boolean): Promise<void>`
  - i18n keys: `settings.features.liveStage`, `settings.features.liveStageToggle`, `settings.features.liveStageHint`, updated `app.detail.tab.preview` and `app.preview.frameTitle`.

- [ ] **Step 1: Write failing tests in `desktop/src/lib/preview.test.ts`**

Replace the `LIVE_PREVIEW_FLAG` describe block in `desktop/src/lib/preview.test.ts` with tests for `LIVE_STAGE_KEY`, `parseLiveStage`, `liveStageFromSettings`, and `writeLiveStage`:

```ts
describe("live stage preference helpers", () => {
  it("exports the preferences.json key name", () => {
    expect(LIVE_STAGE_KEY).toBe("live_stage_enabled");
  });

  it("parses only strict boolean true as enabled", () => {
    expect(parseLiveStage(true)).toBe(true);
    expect(parseLiveStage(false)).toBe(false);
    expect(parseLiveStage("true")).toBe(false);
    expect(parseLiveStage(1)).toBe(false);
    expect(parseLiveStage(null)).toBe(false);
    expect(parseLiveStage(undefined)).toBe(false);
  });

  it("extracts live_stage_enabled from ui/settings/read payload", () => {
    expect(liveStageFromSettings({ live_stage_enabled: true })).toBe(true);
    expect(liveStageFromSettings({ live_stage_enabled: false })).toBe(false);
    expect(liveStageFromSettings({})).toBe(false);
    expect(liveStageFromSettings(null)).toBe(false);
    expect(liveStageFromSettings(undefined)).toBe(false);
  });

  it("writes live_stage_enabled via ui/settings/write", async () => {
    const calls: Array<{ method: string; params: Record<string, unknown> }> = [];
    const call = async (method: string, params: Record<string, unknown>) => {
      calls.push({ method, params });
      return { ok: true };
    };
    await writeLiveStage(call, true);
    await writeLiveStage(call, false);
    expect(calls).toEqual([
      { method: RPC.uiSettingsWrite, params: { live_stage_enabled: true } },
      { method: RPC.uiSettingsWrite, params: { live_stage_enabled: false } },
    ]);
  });
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts`
Expected: FAIL (exports not defined yet).

- [ ] **Step 3: Implement helpers in `desktop/src/lib/preview.ts`**

Remove `export const LIVE_PREVIEW_FLAG = "live_preview";` and add (importing `RPC` from `./rpc`):

```ts
import { RPC } from "./rpc";

/** `preferences.json` 中「实时演播台」开关的键名（设置 → 特色功能）。 */
export const LIVE_STAGE_KEY = "live_stage_enabled";

/** 只认严格布尔 `true`，其余（缺省、字符串、数字、null）一律 fail-closed 为 `false`。 */
export function parseLiveStage(raw: unknown): boolean {
  return raw === true;
}

/** 从 `ui/settings/read` 应答里提取实时演播台开关；缺省或非布尔回退 `false`。 */
export function liveStageFromSettings(
  settings: Record<string, unknown> | null | undefined,
): boolean {
  if (!settings || typeof settings !== "object") return false;
  return parseLiveStage(settings[LIVE_STAGE_KEY]);
}

/** 经 `ui/settings/write` 持久化实时演播台开关。 */
export async function writeLiveStage(
  call: (method: string, params: Record<string, unknown>) => Promise<unknown>,
  enabled: boolean,
): Promise<void> {
  await call(RPC.uiSettingsWrite, { [LIVE_STAGE_KEY]: enabled });
}
```

- [ ] **Step 4: Update zh-CN and en i18n message tables**

1. In `desktop/src/lib/i18n/messages/zh/settings.ts`, under `// ─── 特色功能`:

```ts
  "settings.features.liveStage": "实时演播台",
  "settings.features.liveStageToggle": "实时演播台开关",
  "settings.features.liveStageHint":
    "开启后在右侧详情栏提供本地 dev server 热重载预览、多文件变更节点记录与历史快照倒带回放。默认关闭。",
```

2. In `desktop/src/lib/i18n/messages/en/settings.ts`, under `// ─── Features`:

```ts
  "settings.features.liveStage": "Live Stage",
  "settings.features.liveStageToggle": "Live Stage toggle",
  "settings.features.liveStageHint":
    "Adds a Live Stage tab in the right detail panel with local dev server hot-reload preview, file change step recording, and snapshot time-travel replay. Off by default.",
```

3. In `desktop/src/lib/i18n/messages/zh/shell.ts`:
   - `"app.detail.tab.preview": "实时演播台",`
   - `"app.preview.frameTitle": "实时演播台画面",`

4. In `desktop/src/lib/i18n/messages/en/shell.ts`:
   - `"app.detail.tab.preview": "Live Stage",`
   - `"app.preview.frameTitle": "Live Stage frame",`

- [ ] **Step 5: Run preview & i18n tests**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts src/lib/i18n/i18n.test.tsx src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/preview.ts desktop/src/lib/preview.test.ts desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add live_stage_enabled preference helpers and Live Stage i18n copy"
```

---

### Task 4: Wire `SettingsFeaturesTab`, `SettingsDialog`, `MainLayout`, `useHandshakeRecovery`, and `App`

**Files:**
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx`
- Modify: `desktop/src/components/SettingsFeaturesTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/components/ThreadDetailPanel.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `liveStageFromSettings`, `writeLiveStage` from `../lib/preview`
- Produces:
  - `SettingsFeaturesTab` accepts optional `liveStageEnabled?: boolean` and `onToggleLiveStage?: (next: boolean) => void`
  - `SettingsDialog` and `MainLayout` pass them through (desktop only; omitted on mobile)
  - `useHandshakeRecovery` accepts `liveStageTouchedRef: MutableRefObject<boolean>` and adopts `live_stage_enabled` from `ui/settings/read`
  - `App.tsx` provides `onToggleLiveStage` via `writeLiveStage(hostCall, next)`

- [ ] **Step 1: Add failing tests in `SettingsFeaturesTab.test.tsx` and `SettingsDialog.test.tsx`**

In `desktop/src/components/SettingsFeaturesTab.test.tsx`, add tests covering:
- Desktop (zh-CN): renders checkbox `aria-label="实时演播台开关"`, label `"实时演播台"`, hint text, and fires `onToggleLiveStage(true)` / `onToggleLiveStage(false)`.
- Desktop (en via `I18nProvider`): renders `"Live Stage"` and `aria-label="Live Stage toggle"`.
- Windows desktop: hides Dynamic Island, still renders Live Stage toggle.
- Mobile (`isMobile={true}`): hides Live Stage toggle and renders mobile empty state.
- Missing props (`liveStageEnabled` or `onToggleLiveStage` omitted): does not render Live Stage toggle.

In `desktop/src/components/SettingsDialog.test.tsx`, add a test verifying the "特色功能" tab renders and triggers the Live Stage toggle.

- [ ] **Step 2: Run the failing UI tests**

Run: `cd desktop && npx vitest run src/components/SettingsFeaturesTab.test.tsx src/components/SettingsDialog.test.tsx`
Expected: FAIL.

- [ ] **Step 3: Implement `SettingsFeaturesTab`, `SettingsDialog`, and `MainLayout` wiring**

1. In `desktop/src/components/SettingsFeaturesTab.tsx`:
   - Add `liveStageEnabled?: boolean` and `onToggleLiveStage?: (next: boolean) => void` props.
   - Compute `const showLiveStage = liveStageEnabled !== undefined && onToggleLiveStage !== undefined;`.
   - Render the Live Stage checkbox block right after `{showInference && (...)}`:

```tsx
      {showLiveStage && (
        <div>
          <label className="flex items-center gap-3 text-sm">
            <input
              type="checkbox"
              aria-label={t("settings.features.liveStageToggle")}
              checked={liveStageEnabled}
              onChange={(event) => onToggleLiveStage(event.target.checked)}
            />
            <span>{t("settings.features.liveStage")}</span>
          </label>
          <p className="mt-1 text-xs text-fg-subtle">
            {t("settings.features.liveStageHint")}
          </p>
        </div>
      )}
```

2. In `desktop/src/components/SettingsDialog.tsx`:
   - Add `liveStageEnabled?: boolean` and `onToggleLiveStage?: (next: boolean) => void` props and pass them to `<SettingsFeaturesTab />`.

3. In `desktop/src/components/MainLayout.tsx`:
   - Add `liveStageEnabled?: boolean` and `onToggleLiveStage?: (next: boolean) => void` to `SettingsDialog` passthrough props (omitted when `isMobile` is true, matching `inferenceTelemetryEnabled`).

- [ ] **Step 4: Update `useHandshakeRecovery.ts` and `App.tsx`**

1. In `desktop/src/hooks/useHandshakeRecovery.ts`:
   - Replace `import { LIVE_PREVIEW_FLAG } from "../lib/preview";` with `import { liveStageFromSettings } from "../lib/preview";`.
   - Add `liveStageTouchedRef: MutableRefObject<boolean>;` to params.
   - Remove `setLivePreviewEnabled(read(LIVE_PREVIEW_FLAG))` and `setLivePreviewEnabled(false)` from the `flags/list` branch.
   - In the `ui/settings/read` branch (right next to `inferenceTelemetryTouchedRef`):

```ts
if (!liveStageTouchedRef.current) {
  setLivePreviewEnabled(liveStageFromSettings(res));
}
```

2. In `desktop/src/App.tsx`:
   - Replace `import { LIVE_PREVIEW_FLAG } from "./lib/preview";` with `import { writeLiveStage } from "./lib/preview";`.
   - Add `const liveStageTouchedRef = useRef(false);` alongside `inferenceTelemetryTouchedRef`.
   - Remove `setLivePreviewEnabled(read(LIVE_PREVIEW_FLAG));` from `flagsCall`.
   - Add `onToggleLiveStage`:

```ts
  const onToggleLiveStage = useCallback(
    (next: boolean) => {
      liveStageTouchedRef.current = true;
      void writeLiveStage(hostCall, next)
        .then(() => {
          setLivePreviewEnabled(next);
        })
        .catch(() => {
          // 落盘失败保持原状态，避免出现「看着开着、其实没存下来」的开关。
        });
    },
    [hostCall],
  );
```

   - Pass `liveStageTouchedRef` into `useHandshakeRecovery(...)`.
   - Pass `liveStageEnabled={isMobile ? undefined : livePreviewEnabled}` and `onToggleLiveStage={isMobile ? undefined : onToggleLiveStage}` into `MainLayout`.

- [ ] **Step 5: Update and add tests in `ThreadDetailPanel.test.tsx`, `useHandshakeRecovery.test.ts`, and `App.test.tsx`**

1. In `desktop/src/components/ThreadDetailPanel.test.tsx`: update tab name queries from `"实时预览"` to `"实时演播台"`.
2. In `desktop/src/hooks/useHandshakeRecovery.test.ts`:
   - Pass `liveStageTouchedRef: { current: false }` in harness.
   - Verify `ui/settings/read` with `{ live_stage_enabled: true }` sets `livePreview:true`, missing/invalid values set `livePreview:false`.
   - Verify `flags/list` containing `live_preview: true` is ignored.
   - Verify `liveStageTouchedRef.current = true` prevents a late `ui/settings/read` from overwriting user state.
3. In `desktop/src/App.test.tsx`:
   - Update any existing `live_preview` tests and add end-to-end tests matching the `inference_telemetry_enabled` suite:
     - Toggling "实时演播台开关" in "特色功能" calls `ui/settings/write` with `{ live_stage_enabled: true/false }`, shows/hides the "实时演播台" detail tab, and when turning off restores LIVE (`checkout(null)`) and switches away from `"preview"` tab to `"subagents"`.
     - Works in `release` build where "实验功能" tab and `flags/list` do not exist.

- [ ] **Step 6: Run frontend typecheck, tests, and production build**

Run: `cd desktop && npx tsc --noEmit && npx vitest run && npm run build`
Expected: PASS (0 TS errors, all vitest suites green, build succeeds).

- [ ] **Step 7: Commit**

```bash
git add desktop/src/
git commit -m "feat(desktop): move Live Stage toggle to Features tab and rename UI copy"
```

---

### Task 5: Update project management docs and run full CI verification

**Files:**
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`

**Interfaces:**
- Consumes: completed implementation and test evidence from Tasks 1–4.
- Produces: up-to-date project-management records with verifiable criteria.

- [ ] **Step 1: Update project management docs**

Record the 2026-12-21 graduation of `live_preview` → `live_stage_enabled` ("实时演播台" / "Live Stage") in:
- `docs/project-management/yi-agent-flags.md` (note `live_preview` graduated & locked by `live_preview_is_not_a_flag`)
- `docs/project-management/yi-agent-app-server.md` (note `live_stage_enabled` in `settings_store` / `rpc/ui` / `preview_gate` atomic gate & LIVE restoration)
- `docs/project-management/desktop.md` (note "实时演播台 / Live Stage" graduated from "实验功能" to "特色功能" with verification criteria)

- [ ] **Step 2: Format and run full Rust CI + Desktop verification**

Run:
```bash
cd yi-agent-rs && cargo fmt --all && just ci
cd ../desktop && npx tsc --noEmit && npx vitest run && npm run build
```
Expected: all checks green.

- [ ] **Step 3: Commit docs**

```bash
git add docs/project-management/yi-agent-flags.md docs/project-management/yi-agent-app-server.md docs/project-management/desktop.md
git commit -m "docs: record Live Stage graduation to Features tab"
```
