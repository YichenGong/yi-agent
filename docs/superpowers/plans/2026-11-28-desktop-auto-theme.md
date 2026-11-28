# Desktop 自动（跟随系统）主题 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为桌面端主题设置增加「跟随系统」（`auto`）档位并设为默认选项，使主窗口、首帧防闪脚本、灵动岛浮窗与 `set_theme` 工具全链路支持自动跟随系统深浅色切换。

**Architecture:** 偏好层采用三态 `Theme = "auto" | "dark" | "light"`（默认 `"auto"`），渲染层保持二态 `data-theme="dark" | "light"`；当偏好为 `"auto"` 时前端通过 `window.matchMedia("(prefers-color-scheme: light)")` 实时解析并监听系统变化；Tauri 窗口移除硬编码深色锁死以使 WKWebView 真实感知系统外观。

**Tech Stack:** Rust (`yi-agent-app-server`, Tauri 2), TypeScript / React 19 / Vitest (`desktop/src`), CSS (`desktop/src/index.css`)

## Global Constraints

- 偏好枚举固定三态：`auto` / `dark` / `light`，默认 `auto`。
- `preferences.json` 缺文件、不可读、损坏或缺 `theme` 键时均默认回退 `auto`；老用户已写入的 `dark` / `light` 必须原样保留。
- DOM 属性 `document.documentElement.dataset.theme` 只写 `"dark"` 或 `"light"`，不改现有 CSS token 结构，不破坏 `themeContrast.test.ts` 与 `themeTokens.test.ts`。
- 设置页主题分段按钮顺序与文案固定为：`跟随系统`（`auto`）/ `深色`（`dark`）/ `浅色`（`light`）。
- 不新增任何 Rust crate 或 npm 依赖。
- 提交前在 `yi-agent-rs/` 运行 `cargo fmt --all` 与 `just ci`，在 `desktop/` 运行 `npm test` 与 `npm run build`。

---

### Task 1: 后端 `Theme` 扩展三态、默认 `Auto` 与 RPC / `set_theme` 工具更新

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs`

**Interfaces:**
- Produces:
  - `settings_store::Theme::{Auto, Dark, Light}` with `#[default] Auto`
  - `Theme::as_str(self) -> &'static str` returning `"auto" | "dark" | "light"`
  - `Theme::parse(s: &str) -> Theme` defaulting unknown values to `Theme::Auto`
  - `ui/settings/read` returning `"theme": "auto" | "dark" | "light"` (default `"auto"`)
  - `ui/settings/write` accepting `"theme": "auto" | "dark" | "light"` and rejecting unknown values with `expected 'auto', 'dark' or 'light'`
  - `SetThemeTool` schema `enum: ["auto", "dark", "light"]`

- [ ] **Step 1: 更新并补充 `settings_store.rs` 中的单元测试（先红）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs` 的测试模块中，把默认期望从 `Theme::Dark` 改为 `Theme::Auto`，并补充 `Theme::Auto` 往返和大小写解析用例：

```rust
    #[test]
    fn missing_file_defaults_to_auto() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(load(dir.path()), Theme::Auto);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = tempfile::TempDir::new().unwrap();
        for theme in [Theme::Light, Theme::Dark, Theme::Auto] {
            save(dir.path(), theme).unwrap();
            assert_eq!(load(dir.path()), theme);
        }
    }

    #[test]
    fn malformed_and_unknown_values_fall_back_to_auto() {
        for body in ["not json", "{\"theme\":\"bogus\"}", "[]", "{\"theme\":5}"] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::create_dir_all(dir.path().join(".yi-agent")).unwrap();
            std::fs::write(preferences_path(dir.path()), body).unwrap();
            assert_eq!(load(dir.path()), Theme::Auto, "body: {body}");
        }
    }

    #[test]
    fn parsing_is_case_insensitive() {
        assert_eq!(Theme::parse("LIGHT"), Theme::Light);
        assert_eq!(Theme::parse("dark"), Theme::Dark);
        assert_eq!(Theme::parse("AUTO"), Theme::Auto);
        assert_eq!(Theme::parse("  light "), Theme::Light);
        assert_eq!(Theme::parse("  dark "), Theme::Dark);
        assert_eq!(Theme::parse(""), Theme::Auto);
        assert_eq!(Theme::parse("sepia"), Theme::Auto);
    }
```

同时把 `a_missing_file_is_not_logged`、`an_unreadable_file_is_logged_and_falls_back_to_dark`、`a_corrupt_file_is_logged_and_falls_back_to_dark` 中的 `Theme::Dark` 断言改为 `Theme::Auto`（可同步把后两个测试名里的 `dark` 改为 `auto`）。

- [ ] **Step 2: 更新 `theme_tool.rs` 与 `model_settings.rs` 中的单元测试（先红）**

在 `yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs` 测试中：
- `set_theme_writes_preferences_and_broadcasts`：初始 `handle.current()` 断言为 `Theme::Auto`，并追加调用 `{"theme": "auto"}` 后验证落盘与广播收到 `Theme::Auto`。
- `tool_advertises_its_name_and_schema`：断言 `schema["properties"]["theme"]["enum"]` 为 `serde_json::json!(["auto", "dark", "light"])`。

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs` 中：
- 把 `assert_eq!(v["result"]["theme"], "dark", "default before any write");` 改为 `"auto"`，并追加一次写 `{"theme":"auto"}` 再读回断言 `"auto"`。

- [ ] **Step 3: 运行 Rust 单测确认测试按预期失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib settings_store theme_tool`
Expected: FAIL（`Theme::Auto` 未定义或断言失败）。

- [ ] **Step 4: 实现 `settings_store.rs`、`theme_tool.rs`、`rpc/ui.rs` 的三态支持**

1. `yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`：

```rust
/// 桌面端主题。默认跟随系统（`auto`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Auto,
    Dark,
    Light,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Theme::Auto => "auto",
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }

    /// 大小写与空白不敏感；未知值一律回退 `Auto`。
    pub fn parse(s: &str) -> Theme {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => Theme::Auto,
        }
    }
}
```

将 `load(workdir)` 内所有 `Theme::Dark` 回退点替换为 `Theme::Auto`。

2. `yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs`：
- `description()` 更新为：
  `"Switch the desktop app's color theme. Use when the user asks to change between auto (follow system), dark, and light mode (e.g. \"switch to light mode\" or \"follow system theme\"). This changes only the app's appearance, not any project files."`
- `schema()` 中 `"enum": ["auto", "dark", "light"]`。
- `call()` 中匹配 `"auto" => Theme::Auto`，报错文案为 `"unsupported theme '{other}': expected 'auto', 'dark' or 'light'"`。

3. `yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`：
- `ui/settings/write` 中 `requested.trim().to_ascii_lowercase().as_str()` 增加 `"auto" => Some(crate::settings_store::Theme::Auto)`，报错文案为 `"unsupported theme '{other}': expected 'auto', 'dark' or 'light'"`。

- [ ] **Step 5: 运行 `yi-agent-app-server` 测试验证通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib settings_store theme_tool model_settings`
Expected: PASS。如有其他单测断言了旧默认值 `"dark"`，一并定位并核对更新。

- [ ] **Step 6: 格式化并提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/model_settings.rs
git commit -m "feat(app-server): add auto theme option and set it as default"
```

---

### Task 2: 前端核心模块 `theme.ts` 与首帧防闪 `index.html`

**Files:**
- Modify: `desktop/src/lib/theme.ts`
- Modify: `desktop/src/lib/theme.test.ts`
- Modify: `desktop/index.html`
- Modify: `desktop/src/lib/antiFlash.test.ts`

**Interfaces:**
- Produces:
  - `export type Theme = "auto" | "dark" | "light";`
  - `export type ResolvedTheme = "dark" | "light";`
  - `export const SYSTEM_LIGHT_QUERY = "(prefers-color-scheme: light)";`
  - `export function parseTheme(value: unknown): Theme;`
  - `export function resolveTheme(theme: Theme): ResolvedTheme;`
  - `export function readCachedTheme(): Theme | null;`
  - `export function applyTheme(theme: Theme): void;`
  - `export function watchSystemTheme(onChange: (resolved: ResolvedTheme) => void): () => void;`

- [ ] **Step 1: 编写 `theme.test.ts` 与 `antiFlash.test.ts` 失败测试**

在 `desktop/src/lib/theme.test.ts` 中覆盖：
- `parseTheme`：`"light"` → `"light"`，`"dark"` → `"dark"`，`"auto"` → `"auto"`，`" LIGHT "` → `"light"`，`" DARK "` → `"dark"`，未知值/非字符串/`undefined` → `"auto"`。
- `resolveTheme`：
  - `"light"` / `"dark"` 忽略 `matchMedia`，直接返回自身；
  - `"auto"` 在模拟 `matchMedia("(prefers-color-scheme: light)")` 返回 `{ matches: true }` 时得 `"light"`，`{ matches: false }` 或无 `matchMedia` 时得 `"dark"`。
- `applyTheme`：
  - `applyTheme("auto")` 在系统浅色下设 `dataset.theme = "light"` 且 `localStorage.getItem("app.theme") === "auto"`；系统深色下设 `dataset.theme = "dark"` 且缓存仍为 `"auto"`。
- `watchSystemTheme`：模拟 `MediaQueryList` 触发 `change` 事件时回调新 `ResolvedTheme`，调用返回的清理函数后不再触发。

在 `desktop/src/lib/antiFlash.test.ts` 中覆盖系统浅色（`matches: true`）与系统深色（`matches: false`）两套矩阵，验证 `index.html` 内联脚本在 `["light", " LIGHT ", "dark", " DARK ", "auto", " AUTO ", "sepia", "", null]` 上与 `resolveTheme(parseTheme(stored))` 完全一致。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/theme.test.ts src/lib/antiFlash.test.ts`
Expected: FAIL。

- [ ] **Step 3: 实现 `desktop/src/lib/theme.ts` 与 `desktop/index.html`**

`desktop/src/lib/theme.ts`：

```ts
/** 桌面端主题偏好。`preferences.json` 是权威，localStorage 只做首屏缓存。 */
export type Theme = "auto" | "dark" | "light";

/** 最终落到 DOM (`data-theme`) 的二态色板。 */
export type ResolvedTheme = "dark" | "light";

export const THEME_STORAGE_KEY = "app.theme";
export const SYSTEM_LIGHT_QUERY = "(prefers-color-scheme: light)";

/** 仅认 "light" / "dark" / "auto"；未知或损坏值一律回退 "auto"。 */
export function parseTheme(value: unknown): Theme {
  if (typeof value !== "string") return "auto";
  const normalized = value.trim().toLowerCase();
  if (normalized === "light") return "light";
  if (normalized === "dark") return "dark";
  return "auto";
}

/** 把三态偏好解析为最终色板；`auto` 跟随系统外观，无 `matchMedia` 时兜底深色。 */
export function resolveTheme(theme: Theme): ResolvedTheme {
  if (theme === "light" || theme === "dark") return theme;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia(SYSTEM_LIGHT_QUERY).matches ? "light" : "dark";
  }
  return "dark";
}

/** 首屏缓存读取；localStorage 在受限环境会抛，吞掉视为未缓存。 */
export function readCachedTheme(): Theme | null {
  try {
    const raw = localStorage.getItem(THEME_STORAGE_KEY);
    return raw === null ? null : parseTheme(raw);
  } catch {
    return null;
  }
}

/** 应用主题：把解析后的色板写到 <html> 的 data-theme，并把原始偏好回写首屏缓存。 */
export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = resolveTheme(theme);
  try {
    localStorage.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    /* 缓存写失败不影响渲染 */
  }
}

/** 监听操作系统深浅色变化，返回取消订阅函数。 */
export function watchSystemTheme(
  onChange: (resolved: ResolvedTheme) => void,
): () => void {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return () => {};
  }
  const mql = window.matchMedia(SYSTEM_LIGHT_QUERY);
  const handler = (event: MediaQueryListEvent) => {
    onChange(event.matches ? "light" : "dark");
  };
  if (typeof mql.addEventListener === "function") {
    mql.addEventListener("change", handler);
    return () => mql.removeEventListener("change", handler);
  }
  mql.addListener(handler);
  return () => mql.removeListener(handler);
}
```

更新 `desktop/index.html` `<head>` 内联脚本：

```html
    <script>
      // 首帧前应用缓存主题，避免闪烁。缓存缺失/损坏/auto 时跟随系统外观。
      try {
        var t = localStorage.getItem("app.theme");
        var norm = typeof t === "string" ? t.trim().toLowerCase() : "";
        var isLight =
          norm === "light" ||
          (norm !== "dark" &&
            typeof window.matchMedia === "function" &&
            window.matchMedia("(prefers-color-scheme: light)").matches);
        if (isLight) {
          document.documentElement.dataset.theme = "light";
        }
      } catch (e) {}
    </script>
```

- [ ] **Step 4: 运行测试验证通过**

Run: `cd desktop && npx vitest run src/lib/theme.test.ts src/lib/antiFlash.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/theme.ts desktop/src/lib/theme.test.ts desktop/index.html desktop/src/lib/antiFlash.test.ts
git commit -m "feat(desktop): resolve and watch system color scheme for auto theme"
```

---

### Task 3: 状态 Hook、设置页 UI 与灵动岛外观同步

**Files:**
- Modify: `desktop/src/hooks/useSettingsState.ts`
- Modify: `desktop/src/hooks/useSettingsState.test.tsx`
- Modify: `desktop/src/components/SettingsGeneralTab.tsx`
- Modify: `desktop/src/components/SettingsGeneralTab.test.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`
- Modify: `desktop/src/lib/island/appearance.ts`
- Modify: `desktop/src/lib/island/appearance.test.ts`
- Modify: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `Theme`, `parseTheme`, `resolveTheme`, `readCachedTheme`, `applyTheme`, `watchSystemTheme`, `THEME_STORAGE_KEY` from `desktop/src/lib/theme.ts`
- Produces:
  - `useSettingsState`: 默认 `theme` 为 `"auto"`，`theme === "auto"` 时自动订阅 `watchSystemTheme`
  - `SettingsGeneralTab`: 渲染顺序为 `跟随系统` / `深色` / `浅色` 三个按钮
  - `island/appearance.ts`: 同步支持 `"auto"` 偏好解析与系统外观变化监听

- [ ] **Step 1: 为 `useSettingsState`、`SettingsGeneralTab`、`SettingsDialog`、`island/appearance` 写失败测试**

1. `desktop/src/hooks/useSettingsState.test.tsx` 新增 `describe("useSettingsState theme", ...)`:
   - 无缓存时默认 `theme === "auto"`；
   - `theme === "auto"` 时，模拟系统外观从深变浅，`document.documentElement.dataset.theme` 实时从 `"dark"` 变为 `"light"`；
   - 调用 `changeTheme("dark")` 后，再次触发系统外观变化，`dataset.theme` 保持 `"dark"` 不再跟随系统。
2. `desktop/src/components/SettingsGeneralTab.test.tsx`：
   - 断言三个按钮按顺序存在：`["跟随系统", "深色", "浅色"]`；
   - 点击「跟随系统」触发 `onThemeChange("auto")`。
3. `desktop/src/components/SettingsDialog.test.tsx`：
   - 在 `shows the 通用 tab with ...` 用例中断言存在「跟随系统」「深色」「浅色」三个按钮，且选中态 `aria-pressed` 正确。
4. `desktop/src/lib/island/appearance.test.ts`：
   - `applyCachedAppearance()` 在缓存为 `"auto"` 或缺失、且系统为浅色时将 `data-theme` 设为 `"light"`；系统为深色时设为 `"dark"`；
   - `watchAppearance()` 在偏好为 `"auto"` 时，系统外观变化（触发 `matchMedia` `change`）会立即更新 `data-theme`；调用 `stop()` 后取消订阅；
   - `reconcileAppearance()` 在缓存为 `"auto"` 时跟随当前系统外观对齐。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useSettingsState.test.tsx src/components/SettingsGeneralTab.test.tsx src/components/SettingsDialog.test.tsx src/lib/island/appearance.test.ts`
Expected: FAIL。

- [ ] **Step 3: 实现 `useSettingsState.ts`、`SettingsGeneralTab.tsx`、`island/appearance.ts`**

1. `desktop/src/hooks/useSettingsState.ts`：
   - 导入 `watchSystemTheme`；
   - `theme` 与 `confirmedThemeRef` 默认值从 `"dark"` 改为 `"auto"`；
   - `useEffect([theme])` 改为：
     ```ts
     useEffect(() => {
       applyTheme(theme);
       if (theme !== "auto") return;
       return watchSystemTheme(() => applyTheme("auto"));
     }, [theme]);
     ```

2. `desktop/src/components/SettingsGeneralTab.tsx`：
   ```ts
   const CHOICES: Array<{ value: Theme; label: string }> = [
     { value: "auto", label: "跟随系统" },
     { value: "dark", label: "深色" },
     { value: "light", label: "浅色" },
   ];
   ```
   提示文案改为：
   `也可以直接对话让 Yi-Agent 切换主题，例如「帮我切成浅色」或「主题跟随系统」。`

3. `desktop/src/lib/island/appearance.ts`：
   - 导入 `parseTheme, resolveTheme, THEME_STORAGE_KEY, watchSystemTheme` from `"../theme"`；
   - `applyCachedAppearance()`：读取 `localStorage.getItem(THEME_STORAGE_KEY)` 后用 `resolveTheme(parseTheme(raw))` 写入 `document.documentElement.dataset.theme`；
   - `applyThemeValue(raw)`：`document.documentElement.dataset.theme = resolveTheme(parseTheme(raw));`；
   - `reconcileAppearance()`：用 `resolveTheme(parseTheme(raw))` 计算 `wantedTheme`；
   - `watchAppearance()`：同时订阅 `storage` 事件和 `watchSystemTheme(() => reconcileAppearance())`，清理函数两者一并解绑。

- [ ] **Step 4: 检查并更新 `desktop/src/App.test.tsx` 中相关测试**

如 `App.test.tsx` 中有测试依赖默认主题，核对并补充一条「切换到跟随系统发出 `{ theme: "auto" }`」的用例。

- [ ] **Step 5: 运行全部前端测试验证通过**

Run: `cd desktop && npm test`
Expected: PASS（全绿）。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/hooks/useSettingsState.ts \
        desktop/src/hooks/useSettingsState.test.tsx \
        desktop/src/components/SettingsGeneralTab.tsx \
        desktop/src/components/SettingsGeneralTab.test.tsx \
        desktop/src/components/SettingsDialog.test.tsx \
        desktop/src/lib/island/appearance.ts \
        desktop/src/lib/island/appearance.test.ts \
        desktop/src/App.test.tsx
git commit -m "feat(desktop): add follow-system theme UI, default auto state, and island sync"
```

---

### Task 4: 解除 Tauri 窗口深色锁死、补 CSS `color-scheme` 与全量验收

**Files:**
- Modify: `desktop/src-tauri/tauri.conf.json`
- Modify: `desktop/src/index.css`
- Modify: `desktop/src-tauri/src/window.rs`（添加单测断言 `tauri.conf.json` 主窗口未锁死 `theme`）

**Interfaces:**
- Produces:
  - `desktop/src-tauri/tauri.conf.json` 主窗口不再固定 `"theme": "Dark"` 与 `"backgroundColor": "#171717"`
  - `desktop/src/index.css` 在 `:root` 声明 `color-scheme: dark;`，在 `[data-theme="light"]` 声明 `color-scheme: light;`

- [ ] **Step 1: 在 `desktop/src-tauri/src/window.rs` 补充配置守卫测试（先红）**

在 `desktop/src-tauri/src/window.rs` 的 `#[cfg(test)] mod tests` 中新增测试，断言 `tauri.conf.json` 主窗口不写死 `"theme"`（否则 macOS 上 WKWebView 的 `prefers-color-scheme` 会被锁死）：

```rust
    #[test]
    fn main_window_does_not_lock_theme_so_prefers_color_scheme_follows_os() {
        let raw = include_str!("../tauri.conf.json");
        let config: serde_json::Value = serde_json::from_str(raw).expect("valid tauri.conf.json");
        let win = &config["app"]["windows"][0];
        assert!(
            win.get("theme").is_none(),
            "locking window.theme breaks prefers-color-scheme auto theme"
        );
        assert!(
            win.get("backgroundColor").is_none(),
            "hardcoding a dark backgroundColor flashes black under light OS appearance"
        );
    }
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop/src-tauri && cargo test main_window_does_not_lock_theme_so_prefers_color_scheme_follows_os`
Expected: FAIL。

- [ ] **Step 3: 修改 `desktop/src-tauri/tauri.conf.json` 与 `desktop/src/index.css`**

1. `desktop/src-tauri/tauri.conf.json`：删除主窗口对象中的 `"backgroundColor": "#171717"` 和 `"theme": "Dark"`（注意去掉 `"hiddenTitle": true` 末尾多余逗号）。
2. `desktop/src/index.css`：
   - `:root` 块内添加 `color-scheme: dark;`
   - `[data-theme="light"]` 块内添加 `color-scheme: light;`

- [ ] **Step 4: 运行所有验收命令**

```bash
cd desktop/src-tauri && cargo test main_window_does_not_lock_theme_so_prefers_color_scheme_follows_os
cd desktop && npm test && npm run build
cd yi-agent-rs && cargo fmt --all && just ci
```

Expected: 全部 exit 0，无失败、无告警回归。

- [ ] **Step 5: 提交**

```bash
git add desktop/src-tauri/tauri.conf.json desktop/src-tauri/src/window.rs desktop/src/index.css
git commit -m "feat(desktop): allow Tauri window to inherit system theme and set CSS color-scheme"
```
