# Inference Telemetry Graduation to Features Tab Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Graduate `inference_telemetry` out of `yi-agent-flags` ("实验功能") into a standard host preference (`inference_telemetry_enabled`) persisted in `preferences.json`, exposed in Settings → "特色功能" (`SettingsFeaturesTab`) with full zh-CN / en localization across both dev and release builds.

**Architecture:** Remove `INFERENCE_TELEMETRY_FLAG` from `yi-agent-flags`, add `inference_telemetry_enabled` persistence to `yi-agent-app-server`'s `settings_store` + `ui/settings/read|write` RPC + a process-wide `AtomicBool` runtime gate consumed by `Translator::new`. On the frontend, move handshake loading from `flags/list` to `ui/settings/read`, wire `SettingsFeaturesTab` to toggle via `ui/settings/write` with cleanup on disable, and add paired Chinese/English i18n keys.

**Tech Stack:** Rust (`yi-agent-flags`, `yi-agent-app-server`, `tokio`, `serde_json`), TypeScript / React / Vitest (`desktop/src`), `i18n` typed message tables.

## Global Constraints

- `inference_telemetry_enabled` defaults to `false` everywhere (app-server `settings_store`, runtime gate, frontend handshake and UI — fail-closed).
- `yi-agent-flags` must no longer contain `inference_telemetry` (locked by reverse test `inference_telemetry_is_not_a_flag`).
- `ui/settings/write` must reject non-boolean `inference_telemetry_enabled` with `-32602` (`RpcError::invalid_params`) before writing to disk.
- `SettingsFeaturesTab` renders the inference telemetry toggle on desktop (both macOS and Windows) and hides it on mobile (`isMobile === true`, showing the mobile empty state).
- Both `zh-CN` and `en` message tables must define all three `settings.features.inferenceTelemetry*` keys and pass `i18nCoverage.test.ts` + `i18n.test.tsx`.
- Never commit directly on `main`; work inside a git worktree and run `cargo fmt --all`, `just ci`, and frontend checks before finishing.

---

### Task 1: Graduate `inference_telemetry` out of `yi-agent-flags`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`

**Interfaces:**
- Consumes: none
- Produces: `INFERENCE_TELEMETRY_FLAG` removed from `yi_agent_flags::registry`; `find("inference_telemetry")` returns `None`.

- [ ] **Step 1: Replace the positive registration test with a reverse guard**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, replace `the_inference_telemetry_flag_is_registered` with:

```rust
    #[test]
    fn inference_telemetry_is_not_a_flag() {
        assert!(
            find("inference_telemetry").is_none(),
            "inference_telemetry has graduated to preferences.json (settings -> 特色功能); \
             re-registering it as a flag would show a dead toggle in 实验功能"
        );
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags --lib inference_telemetry_is_not_a_flag`
Expected: FAIL because `find("inference_telemetry")` is still `Some(...)`.

- [ ] **Step 3: Remove `INFERENCE_TELEMETRY_FLAG` and its `REGISTRY` entry**

In `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`, remove:
- `pub const INFERENCE_TELEMETRY_FLAG: &str = "inference_telemetry";` and its doc comment
- The `FlagDef { name: INFERENCE_TELEMETRY_FLAG, ... }` entry in `REGISTRY`

- [ ] **Step 4: Run `yi-agent-flags` tests to verify pass**

Run: `cd yi-agent-rs && cargo test -p yi-agent-flags`
Expected: PASS (all unit tests green).

- [ ] **Step 5: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): graduate inference_telemetry out of experimental flags"
```

---

### Task 2: Persist `inference_telemetry_enabled` and wire runtime gate in `yi-agent-app-server`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/single_project.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/ws.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/` (where `ui/settings/read` & `ui/settings/write` are tested)

**Interfaces:**
- Consumes: `settings_store::set_object_value`, `settings_store::preferences_path`
- Produces:
  - `settings_store::INFERENCE_TELEMETRY_KEY: &str = "inference_telemetry_enabled"`
  - `settings_store::load_inference_telemetry_enabled(workdir: &Path) -> bool`
  - `settings_store::save_inference_telemetry_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()>`
  - `translate::set_inference_telemetry_enabled(enabled: bool)`
  - `translate::is_inference_telemetry_enabled() -> bool`
  - `ui/settings/read` returns `"inference_telemetry_enabled": bool`
  - `ui/settings/write` accepts `{ "inference_telemetry_enabled": bool }`, rejects non-boolean with `-32602`, persists, and updates the runtime gate

- [ ] **Step 1: Write failing unit tests in `settings_store.rs`**

In `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` (`mod tests`), add:

```rust
    #[test]
    fn inference_telemetry_defaults_to_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            !load_inference_telemetry_enabled(dir.path()),
            "default is off"
        );
        save_inference_telemetry_enabled(dir.path(), true).unwrap();
        assert!(load_inference_telemetry_enabled(dir.path()));
        // Saving another key preserves inference_telemetry_enabled.
        save(dir.path(), Theme::Dark).unwrap();
        assert!(load_inference_telemetry_enabled(dir.path()));
        assert_eq!(load(dir.path()), Theme::Dark);
        save_inference_telemetry_enabled(dir.path(), false).unwrap();
        assert!(!load_inference_telemetry_enabled(dir.path()));
    }

    #[test]
    fn inference_telemetry_falls_back_to_off_on_broken_or_non_bool() {
        for body in [
            "{ not json",
            r#"{"inference_telemetry_enabled":"true"}"#,
            r#"{"inference_telemetry_enabled":1}"#,
            r#"{"inference_telemetry_enabled":null}"#,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = preferences_path(dir.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, body).unwrap();
            assert!(!load_inference_telemetry_enabled(dir.path()), "body: {body}");
        }
    }
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib inference_telemetry_defaults_to_off_and_round_trips`
Expected: FAIL (compile error: functions not defined yet, and `INFERENCE_TELEMETRY_FLAG` was removed in Task 1).

- [ ] **Step 3: Implement `settings_store` helpers**

In `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` right next to `DYNAMIC_ISLAND_KEY`:

```rust
/// `preferences.json` 里推理速度可视化开关的键名（「特色功能」页）。
pub const INFERENCE_TELEMETRY_KEY: &str = "inference_telemetry_enabled";

/// 读推理速度可视化开关。缺文件 / 损坏 / 缺键 / 非布尔值一律回退 `false`（fail-closed）。
pub fn load_inference_telemetry_enabled(workdir: &Path) -> bool {
    let path = preferences_path(workdir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.get(INFERENCE_TELEMETRY_KEY).and_then(|v| v.as_bool()))
        .unwrap_or(false)
}

/// 写推理速度可视化开关：读-改-写，保留其它顶层键，原子替换。
pub fn save_inference_telemetry_enabled(workdir: &Path, enabled: bool) -> std::io::Result<()> {
    set_object_value(
        workdir,
        INFERENCE_TELEMETRY_KEY,
        serde_json::Value::Bool(enabled),
    )
}
```

- [ ] **Step 4: Replace `yi_agent_flags` gate in `translate.rs` with process-wide `AtomicBool`**

In `yi-agent-rs/crates/yi-agent-app-server/src/translate.rs`:

1. Add a shared atomic gate:

```rust
use std::sync::atomic::{AtomicBool, Ordering};

static INFERENCE_TELEMETRY_ENABLED: AtomicBool = AtomicBool::new(false);

/// 更新进程级推理速度遥测运行期闸门（启动载入与 `ui/settings/write` 写入后调用）。
pub fn set_inference_telemetry_enabled(enabled: bool) {
    INFERENCE_TELEMETRY_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 读取进程级推理速度遥测运行期闸门（默认 `false`）。
pub fn is_inference_telemetry_enabled() -> bool {
    INFERENCE_TELEMETRY_ENABLED.load(Ordering::Relaxed)
}
```

2. Update `Translator::new` so `inference_telemetry_gate` uses `Arc::new(is_inference_telemetry_enabled)` instead of `yi_agent_flags::is_enabled(yi_agent_flags::registry::INFERENCE_TELEMETRY_FLAG)`.

- [ ] **Step 5: Initialize the runtime gate at server startup and expose `ui/settings/read|write`**

1. In `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/scoped.rs`, `single_project.rs`, and `ws.rs`, right after constructing `ThemeHandle::new(cfg.workdir.clone())`, initialize the gate from disk:

```rust
crate::translate::set_inference_telemetry_enabled(
    crate::settings_store::load_inference_telemetry_enabled(&cfg.workdir),
);
```

2. In `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`:
   - In `"ui/settings/read"`:
     ```rust
     let inference_telemetry_enabled =
         crate::settings_store::load_inference_telemetry_enabled(workdir);
     ```
     and include `crate::settings_store::INFERENCE_TELEMETRY_KEY: inference_telemetry_enabled,` in the returned `json!({ ... })`.
   - In `"ui/settings/write"`:
     - During the validation phase (before any disk writes):
       ```rust
       let requested_inference_telemetry = if let Some(value) = req
           .params
           .get(crate::settings_store::INFERENCE_TELEMETRY_KEY)
       {
           match value.as_bool() {
               Some(enabled) => Some(enabled),
               None => {
                   state
                       .err(
                           id,
                           RpcError::invalid_params(format!(
                               "{} must be a boolean",
                               crate::settings_store::INFERENCE_TELEMETRY_KEY
                           )),
                       )
                       .await?;
                   return Ok(Flow::Continue);
               }
           }
       } else {
           None
       };
       ```
     - During the persist phase (after validation succeeds):
       ```rust
       if let Some(enabled) = requested_inference_telemetry {
           let workdir = state.theme_handle.workdir();
           if let Err(error) =
               crate::settings_store::save_inference_telemetry_enabled(workdir, enabled)
           {
               state.err(id, RpcError::internal(error.to_string())).await?;
               return Ok(Flow::Continue);
           }
           crate::translate::set_inference_telemetry_enabled(enabled);
       }
       ```

- [ ] **Step 6: Add RPC integration test for `ui/settings/read` & `ui/settings/write` with `inference_telemetry_enabled`**

In `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/` (alongside existing `dynamic_island_enabled` `ui/settings` tests), add tests verifying:
1. `ui/settings/read` returns `"inference_telemetry_enabled": false` by default.
2. `ui/settings/write` with `{"inference_telemetry_enabled": true}` returns `{"ok": true}`, updates `translate::is_inference_telemetry_enabled()` to `true`, and subsequent `ui/settings/read` returns `"inference_telemetry_enabled": true`.
3. `ui/settings/write` with `{"inference_telemetry_enabled": "yes"}` returns RPC error `-32602` (`invalid_params`) and does not mutate disk or runtime state.

- [ ] **Step 7: Run `yi-agent-app-server` tests**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib inference_telemetry`
Run: `cd yi-agent-rs && just test-crate yi-agent-app-server`
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add yi-agent-rs/crates/yi-agent-app-server/
git commit -m "feat(app-server): persist inference_telemetry_enabled in preferences and ui/settings RPC"
```

---

### Task 3: Add preference helpers & paired zh/en i18n keys on the frontend

**Files:**
- Modify: `desktop/src/lib/inferenceTelemetry.ts`
- Modify: `desktop/src/lib/inferenceTelemetry.test.ts`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts`

**Interfaces:**
- Consumes: `RPC.uiSettingsWrite` from `desktop/src/lib/routes.ts`, `HostSettingsCall` from `desktop/src/lib/dynamicIsland.ts`
- Produces:
  - `INFERENCE_TELEMETRY_KEY = "inference_telemetry_enabled"`
  - `parseInferenceTelemetry(raw: unknown): boolean`
  - `inferenceTelemetryFromSettings(settings: Record<string, unknown> | null | undefined): boolean`
  - `writeInferenceTelemetry(call: HostSettingsCall, enabled: boolean): Promise<void>`
  - i18n keys: `settings.features.inferenceTelemetry`, `settings.features.inferenceTelemetryToggle`, `settings.features.inferenceTelemetryHint`

- [ ] **Step 1: Write failing unit tests in `desktop/src/lib/inferenceTelemetry.test.ts`**

Add tests for `parseInferenceTelemetry`, `inferenceTelemetryFromSettings`, and `writeInferenceTelemetry`:

```ts
import {
  INFERENCE_TELEMETRY_KEY,
  inferenceTelemetryFromSettings,
  parseInferenceTelemetry,
  writeInferenceTelemetry,
} from "./inferenceTelemetry";

describe("inference telemetry preference helpers", () => {
  it("parses only strict boolean true as enabled", () => {
    expect(parseInferenceTelemetry(true)).toBe(true);
    expect(parseInferenceTelemetry(false)).toBe(false);
    expect(parseInferenceTelemetry("true")).toBe(false);
    expect(parseInferenceTelemetry(1)).toBe(false);
    expect(parseInferenceTelemetry(null)).toBe(false);
    expect(parseInferenceTelemetry(undefined)).toBe(false);
  });

  it("extracts inference_telemetry_enabled from ui/settings/read payload", () => {
    expect(inferenceTelemetryFromSettings(undefined)).toBe(false);
    expect(inferenceTelemetryFromSettings(null)).toBe(false);
    expect(inferenceTelemetryFromSettings({})).toBe(false);
    expect(inferenceTelemetryFromSettings({ [INFERENCE_TELEMETRY_KEY]: true })).toBe(true);
    expect(inferenceTelemetryFromSettings({ [INFERENCE_TELEMETRY_KEY]: false })).toBe(false);
    expect(inferenceTelemetryFromSettings({ [INFERENCE_TELEMETRY_KEY]: "true" })).toBe(false);
  });

  it("writes inference_telemetry_enabled via ui/settings/write", async () => {
    const call = vi.fn().mockResolvedValue({ ok: true });
    await writeInferenceTelemetry(call, true);
    expect(call).toHaveBeenCalledWith("ui/settings/write", {
      inference_telemetry_enabled: true,
    });
  });
});
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts`
Expected: FAIL (exports not defined yet).

- [ ] **Step 3: Implement helpers in `desktop/src/lib/inferenceTelemetry.ts`**

Replace `INFERENCE_TELEMETRY_FLAG` at the top of `desktop/src/lib/inferenceTelemetry.ts` with:

```ts
import { RPC } from "./routes";
import type { HostSettingsCall } from "./dynamicIsland";

/**
 * 「推理速度可视化」开关——宿主级偏好，落在 `<workdir>/.yi-agent/preferences.json`。
 *
 * 已从 `yi-agent-flags` 毕业进入「特色功能」页，键名与 Rust 侧
 * `settings_store::INFERENCE_TELEMETRY_KEY` 逐字一致。
 */
export const INFERENCE_TELEMETRY_KEY = "inference_telemetry_enabled";

/** 只有严格布尔 `true` 才算开，其余一律按关处理（fail-closed）。 */
export function parseInferenceTelemetry(raw: unknown): boolean {
  return raw === true;
}

/** 从 `ui/settings/read` 应答中读取推理速度可视化开关。 */
export function inferenceTelemetryFromSettings(
  settings: Record<string, unknown> | null | undefined,
): boolean {
  if (!settings) return false;
  return parseInferenceTelemetry(settings[INFERENCE_TELEMETRY_KEY]);
}

/** 通过 `ui/settings/write` 持久化推理速度可视化开关。 */
export async function writeInferenceTelemetry(
  call: HostSettingsCall,
  enabled: boolean,
): Promise<void> {
  await call(RPC.uiSettingsWrite, { [INFERENCE_TELEMETRY_KEY]: enabled });
}
```

- [ ] **Step 4: Add paired zh-CN and en i18n keys**

In `desktop/src/lib/i18n/messages/zh/settings.ts` under `// ─── 特色功能`:

```ts
  "settings.features.inferenceTelemetry": "推理速度可视化",
  "settings.features.inferenceTelemetryToggle": "推理速度可视化开关",
  "settings.features.inferenceTelemetryHint":
    "开启后实时采集 TTFT 与解码速率，在状态栏与右侧详情栏显示 tok/s 遥测仪与演示模式。默认关闭。",
```

In `desktop/src/lib/i18n/messages/en/settings.ts` under `// ─── Features`:

```ts
  "settings.features.inferenceTelemetry": "Inference speed telemetry",
  "settings.features.inferenceTelemetryToggle": "Inference speed telemetry toggle",
  "settings.features.inferenceTelemetryHint":
    "Collects real-time TTFT and decode speed, showing a tok/s gauge and demo mode in the status bar and right detail panel. Off by default.",
```

- [ ] **Step 5: Run preference & i18n tests**

Run: `cd desktop && npx vitest run src/lib/inferenceTelemetry.test.ts src/lib/i18n/i18n.test.tsx src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/inferenceTelemetry.ts desktop/src/lib/inferenceTelemetry.test.ts desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts
git commit -m "feat(desktop): add inference_telemetry_enabled helpers and zh/en settings copy"
```

---

### Task 4: Render inference telemetry toggle in `SettingsFeaturesTab` and wire through `SettingsDialog`

**Files:**
- Modify: `desktop/src/components/SettingsFeaturesTab.tsx`
- Modify: `desktop/src/components/SettingsFeaturesTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`

**Interfaces:**
- Consumes: `settings.features.inferenceTelemetry*` i18n keys
- Produces:
  - `SettingsFeaturesTab` props: `inferenceTelemetryEnabled?: boolean`, `onToggleInferenceTelemetry?: (next: boolean) => void`
  - `SettingsDialog` props: `inferenceTelemetryEnabled?: boolean`, `onToggleInferenceTelemetry?: (next: boolean) => void`

- [ ] **Step 1: Write failing tests in `desktop/src/components/SettingsFeaturesTab.test.tsx`**

Add tests covering:
1. Desktop (zh-CN default): renders `推理速度可视化开关`, reflects checked state, invokes `onToggleInferenceTelemetry(true)` on click, and displays title + hint.
2. Desktop (English locale wrapped in `<I18nProvider locale="en">`): renders `Inference speed telemetry toggle`, `Inference speed telemetry`, and the English hint.
3. Windows desktop: hides Dynamic Island toggle, still renders `推理速度可视化开关`.
4. Mobile (`isMobile={true}`): hides both Dynamic Island and Inference telemetry toggles, renders empty state (test both zh-CN and en).
5. Host omits `inferenceTelemetryEnabled` / `onToggleInferenceTelemetry`: does not render the inference telemetry checkbox.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cd desktop && npx vitest run src/components/SettingsFeaturesTab.test.tsx`
Expected: FAIL because `SettingsFeaturesTab` does not accept or render the inference telemetry toggle yet.

- [ ] **Step 3: Update `SettingsFeaturesTab.tsx` and `SettingsDialog.tsx`**

In `desktop/src/components/SettingsFeaturesTab.tsx`:
- Add `inferenceTelemetryEnabled?: boolean` and `onToggleInferenceTelemetry?: (next: boolean) => void` to props.
- Compute:
  ```tsx
  const showIsland =
    !isWindows() &&
    dynamicIslandEnabled !== undefined &&
    onToggleDynamicIsland !== undefined;
  const showInference =
    inferenceTelemetryEnabled !== undefined &&
    onToggleInferenceTelemetry !== undefined;
  ```
- Render `<section className="flex flex-col gap-5 p-5">` containing the `showIsland` block and:
  ```tsx
  {showInference && (
    <div>
      <label className="flex items-center gap-3 text-sm">
        <input
          type="checkbox"
          aria-label={t("settings.features.inferenceTelemetryToggle")}
          checked={inferenceTelemetryEnabled}
          onChange={(event) => onToggleInferenceTelemetry(event.target.checked)}
        />
        <span>{t("settings.features.inferenceTelemetry")}</span>
      </label>
      <p className="mt-1 text-xs text-fg-subtle">
        {t("settings.features.inferenceTelemetryHint")}
      </p>
    </div>
  )}
  ```

In `desktop/src/components/SettingsDialog.tsx`:
- Add `inferenceTelemetryEnabled?: boolean` and `onToggleInferenceTelemetry?: (next: boolean) => void` to `SettingsDialog` props and forward them to `<SettingsFeaturesTab />`.

In `desktop/src/components/SettingsDialog.test.tsx`:
- Add a test verifying that switching to the "特色功能" tab renders the inference telemetry toggle and forwards changes to `onToggleInferenceTelemetry`.

- [ ] **Step 4: Run component tests**

Run: `cd desktop && npx vitest run src/components/SettingsFeaturesTab.test.tsx src/components/SettingsDialog.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SettingsFeaturesTab.tsx desktop/src/components/SettingsFeaturesTab.test.tsx desktop/src/components/SettingsDialog.tsx desktop/src/components/SettingsDialog.test.tsx
git commit -m "feat(desktop): show inference telemetry toggle in SettingsFeaturesTab with i18n"
```

---

### Task 5: Wire handshake recovery, `App.tsx`, and `MainLayout.tsx` to `ui/settings/*`

**Files:**
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `inferenceTelemetryFromSettings`, `writeInferenceTelemetry` from `desktop/src/lib/inferenceTelemetry.ts`; `SettingsDialog` props from Task 4
- Produces: End-to-end handshake + settings toggle flow driven by `ui/settings/read` & `ui/settings/write` (works in both dev and release builds)

- [ ] **Step 1: Update `useHandshakeRecovery.test.ts` for `ui/settings/read` migration**

In `desktop/src/hooks/useHandshakeRecovery.test.ts`:
- Update the inference telemetry tests to verify:
  1. `ui/settings/read` with `{ inference_telemetry_enabled: true }` sets `inferenceTelemetryEnabled` to `true`; missing key, non-boolean (`"true"`, `1`), or read failure leaves it `false` (fail-closed).
  2. `flags/list` containing `{ name: "inference_telemetry", enabled: true }` is ignored (no longer consumed from flags).
  3. When `inferenceTelemetryTouchedRef.current === true`, a late `ui/settings/read` response does not overwrite the user's toggle.

- [ ] **Step 2: Run `useHandshakeRecovery.test.ts` to verify failure**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts`
Expected: FAIL because `useHandshakeRecovery.ts` still reads `INFERENCE_TELEMETRY_FLAG` from `flags/list`.

- [ ] **Step 3: Update `useHandshakeRecovery.ts`**

In `desktop/src/hooks/useHandshakeRecovery.ts`:
- Import `inferenceTelemetryFromSettings` instead of `INFERENCE_TELEMETRY_FLAG`.
- Add `inferenceTelemetryTouchedRef: MutableRefObject<boolean>` to params (mirroring `islandTouchedRef`).
- Remove `setInferenceTelemetryEnabled(...)` from the `flags/list` try/catch block.
- In `ui/settings/read`, add `inference_telemetry_enabled?: unknown` to the `settings` type, and after reading `dynamic_island_enabled`:
  ```ts
  if (!inferenceTelemetryTouchedRef.current) {
    setInferenceTelemetryEnabled(inferenceTelemetryFromSettings(settings));
  }
  ```

- [ ] **Step 4: Update `App.tsx` and `MainLayout.tsx`**

In `desktop/src/App.tsx`:
- Replace `INFERENCE_TELEMETRY_FLAG` import with `writeInferenceTelemetry`.
- Add `const inferenceTelemetryTouchedRef = useRef(false);` and pass it to `useHandshakeRecovery`.
- Remove the `INFERENCE_TELEMETRY_FLAG` read & cleanup block from `flagsCall`.
- Add `onToggleInferenceTelemetry`:
  ```ts
  const onToggleInferenceTelemetry = useCallback(
    (next: boolean) => {
      inferenceTelemetryTouchedRef.current = true;
      void writeInferenceTelemetry(hostCall, next)
        .then(() => {
          setInferenceTelemetryEnabled(next);
          if (!next) {
            telemetryStoreRef.current?.clearAll();
            setInferenceDemoMode(false);
            if (detailTabRef.current === "inference") {
              changeDetailTabRef.current("subagents");
            }
          }
        })
        .catch(() => {
          // 落盘失败保持原状态，避免出现「看着开着、其实没存下来」的开关。
        });
    },
    [hostCall],
  );
  ```
- Pass `onToggleInferenceTelemetry` into `MainLayout` (alongside `onToggleDynamicIsland`).

In `desktop/src/components/MainLayout.tsx`:
- Accept `onToggleInferenceTelemetry: (next: boolean) => void` in props and forward to `<SettingsDialog />`:
  ```tsx
  inferenceTelemetryEnabled={isMobile ? undefined : inferenceTelemetryEnabled}
  onToggleInferenceTelemetry={isMobile ? undefined : onToggleInferenceTelemetry}
  ```

- [ ] **Step 5: Update `App.test.tsx` mock host and end-to-end tests**

In `desktop/src/App.test.tsx`:
- Move the mock state for inference telemetry from `flags/list` + `flags/set` to `ui/settings/read` (`inference_telemetry_enabled`) + `ui/settings/write` (mirroring `islandEnabledPreference` / `dynamic_island_enabled`).
- Update the inference telemetry test helper (`openInferenceToggle` or equivalent) to click the `"特色功能"` tab and find checkbox `{ name: "推理速度可视化开关" }`.
- Assert that toggling writes `ui/settings/write` with `{ inference_telemetry_enabled: true/false }`, clears telemetry & switches back to `"subagents"` tab on disable, and works in `release` build (`buildKind = "release"`, `flags/list` returns `-32601`).

- [ ] **Step 6: Run frontend test suite and typecheck**

Run: `cd desktop && npx vitest run src/hooks/useHandshakeRecovery.test.ts src/App.test.tsx -t "推理"`
Run: `cd desktop && npx tsc --noEmit && npx vitest run && npm run build`
Expected: PASS (0 type errors, all Vitest suites green, build succeeds).

- [ ] **Step 7: Commit**

```bash
git add desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts desktop/src/App.tsx desktop/src/components/MainLayout.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): wire inference telemetry toggle via ui/settings preferences"
```

---

### Task 6: Update project management docs and run full CI verification

**Files:**
- Modify: `docs/project-management/yi-agent-flags.md`
- Modify: `docs/project-management/yi-agent-app-server.md`
- Modify: `docs/project-management/desktop.md`

**Interfaces:**
- Consumes: Verification outputs from Tasks 1–5
- Produces: Updated module status docs and green `just ci`

- [ ] **Step 1: Update project management docs**

Update:
- `docs/project-management/yi-agent-flags.md`: record `inference_telemetry` graduation with verifiable criterion (`cargo test -p yi-agent-flags --lib inference_telemetry_is_not_a_flag`).
- `docs/project-management/yi-agent-app-server.md`: note `inference_telemetry_enabled` in `settings_store` + `ui/settings/read|write` + runtime `AtomicBool` gate in `translate.rs`.
- `docs/project-management/desktop.md`: note inference telemetry graduated from "实验功能" to "特色功能" with zh-CN/en i18n and release-build availability.

- [ ] **Step 2: Format and run full CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Run: `cd desktop && npx tsc --noEmit && npx vitest run && npm run build`
Expected: All checks green.

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/yi-agent-flags.md docs/project-management/yi-agent-app-server.md docs/project-management/desktop.md
git commit -m "docs: record inference_telemetry graduation to Settings Features tab"
```
