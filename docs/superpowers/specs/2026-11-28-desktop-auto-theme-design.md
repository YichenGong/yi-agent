# Desktop 自动（跟随系统）主题设计

**日期**：2026-11-28
**状态**：已确认

## 1. 背景与目标

当前桌面端主题仅支持 `dark` 与 `light` 两档，且默认深色：
- 后端 `settings_store::Theme` 只有 `Dark | Light`，默认 `Dark`；
- 前端 `SettingsGeneralTab` 只有「深色」「浅色」两个选项；
- `desktop/src-tauri/tauri.conf.json` 主窗口硬编码 `"theme": "Dark"` 和 `"backgroundColor": "#171717"`，导致 macOS 上 `NSWindow.appearance` 被锁死为深色，WKWebView 内的 `prefers-color-scheme` 永远报告深色，无法感知系统外观变化。

目标：
1. 在设置页「通用 → 主题」增加自动档，文案为**「跟随系统」**，顺序为 **`跟随系统` / `深色` / `浅色`**。
2. 将「跟随系统」（`auto`）设为**用户默认设置**；`preferences.json` 缺文件或缺少 `theme` 键时均默认走 `auto`（已显式选过 `dark` 或 `light` 的老用户保留原选择）。
3. 当主题设为 `auto` 时，主窗口、首帧防闪脚本和灵动岛浮窗实时跟随操作系统深浅色外观切换；手动切回 `dark` / `light` 时不再跟随系统。
4. 对话工具 `set_theme` 同步支持 `"auto"`，保持全链路协议一致。

## 2. 架构决策

采用「**三态偏好 + 运行时解析为二态 DOM 属性 + 解除 Tauri 窗口深色锁死**」：

- **偏好层（三态）**：`Theme = "auto" | "dark" | "light"`，贯穿 `preferences.json`、RPC `ui/settings/read|write`、通知 `ui/settings/updated`、`set_theme` 工具与前端 `localStorage["app.theme"]`。
- **渲染层（二态）**：`document.documentElement.dataset.theme` 只写最终生效的 `ResolvedTheme = "dark" | "light"`。所有 CSS 变量（`desktop/src/index.css`、`desktop/src/lib/highlight-light.css`）及现有对比度测试保持二态结构不变，零 CSS 规则重复。
- **宿主层**：移除 `desktop/src-tauri/tauri.conf.json` 主窗口的 `"theme": "Dark"` 与 `"backgroundColor": "#171717"`，让窗口与 WKWebView 自然继承系统外观，并避免浅色系统下启动瞬间闪黑底。

## 3. 详细设计

### 3.1 后端协议与持久化（`yi-agent-app-server`）

1. **`settings_store::Theme`**（`yi-agent-rs/crates/yi-agent-app-server/src/settings_store.rs`）：
   - 枚举变体：`Auto`（`#[default]`）、`Dark`、`Light`，`#[serde(rename_all = "lowercase")]`。
   - `as_str(self)`：返回 `"auto"` / `"dark"` / `"light"`。
   - `parse(s: &str)`：trim + 小写；`"dark"` → `Theme::Dark`，`"light"` → `Theme::Light`，`"auto"` 或其他任意未知值 → `Theme::Auto`。
   - `load(workdir)`：缺文件 / 不可读 / 非法 JSON / 缺 `theme` 键一律回退 `Theme::Auto`（保留原有日志策略：缺文件静默，读失败与解析失败分别 `tracing::warn!`）。
2. **RPC 读写**（`yi-agent-rs/crates/yi-agent-app-server/src/rpc/ui.rs`）：
   - `ui/settings/read`：返回 `theme` 为 `Theme::as_str()`（默认 `"auto"`）。
   - `ui/settings/write`：接受 `"auto"` / `"dark"` / `"light"`（trim + 小写）；其他值返回 `RpcError::invalid_params("unsupported theme '<other>': expected 'auto', 'dark' or 'light'")`。
   - `ui/settings/updated` 广播通知直接发送 `"auto"` / `"dark"` / `"light"`。
3. **对话工具 `set_theme`**（`yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs`）：
   - `schema()`：`theme.enum` 改为 `["auto", "dark", "light"]`。
   - `description()`：补充跟随系统示例（如 `"follow system theme"`）。
   - `call()`：接受 `"auto"` / `"dark"` / `"light"`，非法值报错 `unsupported theme '<other>': expected 'auto', 'dark' or 'light'`。

### 3.2 前端主题核心模块（`desktop/src/lib/theme.ts`）

- 类型定义：
  - `export type Theme = "auto" | "dark" | "light";`
  - `export type ResolvedTheme = "dark" | "light";`
- `export const SYSTEM_LIGHT_QUERY = "(prefers-color-scheme: light)";`
- `parseTheme(value: unknown): Theme`：
  - 字符串 trim + 小写：`"dark"` → `"dark"`，`"light"` → `"light"`，`"auto"` 或其他任意值 → `"auto"`。
- `resolveTheme(theme: Theme): ResolvedTheme`：
  - `"dark"` → `"dark"`，`"light"` → `"light"`；
  - `"auto"` → 若 `typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia(SYSTEM_LIGHT_QUERY).matches` 返回 `"light"`，否则返回 `"dark"`。
- `applyTheme(theme: Theme): void`：
  - `document.documentElement.dataset.theme = resolveTheme(theme);`
  - 把原始偏好 `theme`（`"auto" | "dark" | "light"`）写入 `localStorage.setItem(THEME_STORAGE_KEY, theme)`（失败吞掉）。
- `watchSystemTheme(onChange: (resolved: ResolvedTheme) => void): () => void`：
  - 若 `typeof window === "undefined" || typeof window.matchMedia !== "function"`，返回空清理函数 `() => {}`。
  - 订阅 `mql = window.matchMedia(SYSTEM_LIGHT_QUERY)` 的 `change` 事件，触发时回调 `onChange(mql.matches ? "light" : "dark")`。
  - 返回 `() => mql.removeEventListener("change", handler)`（若旧环境仅支持 `addListener`/`removeListener` 亦兼容）。

### 3.3 状态管理与响应（`desktop/src/hooks/useSettingsState.ts`）

- 初始值：
  - `useState<Theme>(() => readCachedTheme() ?? "auto")`
  - `confirmedThemeRef = useRef<Theme>(readCachedTheme() ?? "auto")`
- 生效与系统监听：
  ```ts
  useEffect(() => {
    applyTheme(theme);
    if (theme !== "auto") return;
    return watchSystemTheme(() => applyTheme("auto"));
  }, [theme]);
  ```
- `changeTheme`、乐观更新、写失败回退逻辑保持不变。

### 3.4 首帧防闪脚本（`desktop/index.html`）

`<head>` 内联脚本在首帧前同步计算并应用 `data-theme`，与 `parseTheme` + `resolveTheme` 完全等价：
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
行为对齐检查：
- `"light"` → 总是 `light`；
- `"dark"` → 保持默认深色（不设 `data-theme`）；
- `"auto"` / `null` / `""` / 损坏值 → 按 `matchMedia("(prefers-color-scheme: light)").matches` 决定是否设 `light`（无 `matchMedia` 时保持默认深色）。

### 3.5 灵动岛浮窗外观同步（`desktop/src/lib/island/appearance.ts`）

- `applyCachedAppearance()`、`applyThemeValue(raw)`、`reconcileAppearance()` 统一改用 `resolveTheme(parseTheme(raw))` 写入 `document.documentElement.dataset.theme`。
- `watchAppearance()` 除监听 `window` 的 `storage` 事件外，同时注册 `watchSystemTheme(() => reconcileAppearance())`（当本地偏好为 `auto` 或缺失时，系统外观切换立即重算并更新浮窗 `data-theme`；手动锁定 `dark`/`light` 时 `reconcileAppearance()` 读出固定值，无副作用），返回函数同时解绑两者。

### 3.6 设置页 UI 与原生控件配色

- **`desktop/src/components/SettingsGeneralTab.tsx`**：
  - `CHOICES` 改为：
    ```ts
    const CHOICES: Array<{ value: Theme; label: string }> = [
      { value: "auto", label: "跟随系统" },
      { value: "dark", label: "深色" },
      { value: "light", label: "浅色" },
    ];
    ```
  - 提示文案改为：`也可以直接对话让 Yi-Agent 切换主题，例如「帮我切成浅色」或「主题跟随系统」。`
- **`desktop/src/index.css`**：
  - `:root` 增加 `color-scheme: dark;`
  - `[data-theme="light"]` 增加 `color-scheme: light;`
- **`desktop/src-tauri/tauri.conf.json`**：
  - 删除主窗口对象中的 `"backgroundColor": "#171717"` 和 `"theme": "Dark"`。

## 4. 约束与边界

- **向后兼容**：老用户 `preferences.json` 中已有 `"dark"` / `"light"` 保持原值不变；缺 `theme` 键默认升级为 `"auto"`。
- **对比度不退化**：`desktop/src/themeContrast.test.ts` 与 `desktop/src/lib/themeTokens.test.ts` 必须原样通过。
- **不引入新依赖**：纯 Web API（`window.matchMedia`）+ 现有 Tauri 配置，不新增 crate 或 npm 包。
- **无 emoji**：所有文案与注释保持纯文本。

## 5. 验证标准

1. Rust：`cargo test -p yi-agent-app-server` 全绿，覆盖 `settings_store`、`theme_tool`、`ui/settings/read|write` 的三态行为与默认 `auto`。
2. 前端：`cd desktop && npm test` 全绿，覆盖 `theme.ts`、`antiFlash.test.ts`、`useSettingsState.test.tsx`、`SettingsGeneralTab.test.tsx`、`SettingsDialog.test.tsx`、`island/appearance.test.ts`、`App.test.tsx`、`themeContrast.test.ts`。
3. 桌面构建检查：`cd desktop && npm run build` 与 `cd desktop/src-tauri && cargo check --tests` 通过。
4. 全仓 CI 门禁：`cd yi-agent-rs && just ci` 通过。
