# macOS 刘海灵动岛（Notch Dynamic Island）设计文档

- 日期：2026-11-29
- 范围：`desktop/src-tauri/`（macOS 原生窗口层级与刘海几何探测）+ `desktop/src/`（纯黑刘海轮廓、两翼收起态、悬停/事件自动展开状态机、窗口 resize 与动画错峰）
- 关联文档：
  - `docs/superpowers/specs/2026-11-24-dynamic-island-design.md`
  - `docs/superpowers/specs/2026-11-25-island-marquee-paging-design.md`
  - `docs/superpowers/specs/2026-11-26-island-awaiting-approval-design.md`

---

## 1. 目标与背景

当前灵动岛是一个固定 `472px` 宽的独立悬浮胶囊，停在屏幕顶部下方 `40px`（`TOP_MARGIN = 40.0`），避开菜单栏并跟随主窗口明暗主题。视觉上更像「顶部悬浮通知条」，而不是贴合 macOS 状态栏与摄像头黑色刘海的灵动岛。

本次改造的目标：
1. **贴顶融于硬件刘海**：在 macOS 上将窗口层级提升到系统菜单栏之上，紧贴屏幕最顶端（`y = 0`），自动读取主显示器物理摄像头刘海尺寸并包住它。
2. **两态形态**：
   - **收起态（Compact）**：默认仅在刘海左右两翼露出紧凑状态（图标 + 计数），中间物理刘海区域保持纯黑无文字；
   - **展开态（Expanded）**：悬停或发生新等审批 / 新完成事件时，向下平滑展开为完整的待确认列表 + 运行中走马灯。
3. **纯黑一体外观**：收起态与展开态始终采用纯黑底（`#000000`）+ 高对比度浅色字，不随主窗口切浅色主题变白；字号缩放（`data-font-scale`）继续跟随主窗口。
4. **无刘海屏无缝降级**：外接显示器或无刘海 Mac 上，紧贴屏幕顶部居中渲染紧凑纯黑药丸/刘海条（中间不留物理刘海空白），悬停与自动展开行为完全一致。
5. **保持既有工程边界**：
   - 空闲（无运行中、无等审批、无未读完成）时完全隐藏；
   - 主窗口仍是唯一数据源，浮窗是哑终端；
   - 窗口尺寸贴合内容，收起后不拦截菜单栏或下方应用点击。

---

## 2. macOS 原生窗口层级与刘海探测

### 2.1 窗口层级与集合行为（`desktop/src-tauri/src/island_macos.rs`）

Tauri 默认的 `always_on_top(true)` 对应 `NSFloatingWindowLevel`（3），会被 macOS 菜单栏（24）压住且无法覆盖顶边菜单栏区域。

在 `#[cfg(target_os = "macos")]` 下，创建灵动岛窗口后通过 `objc2-app-kit` 对 `NSWindow` 施加原生配置：
- `setLevel(NSMainMenuWindowLevel + 3)`（27）：高于菜单栏与物理刘海，不高于系统锁屏/截屏层；
- `setCollectionBehavior(CanJoinAllSpaces | Stationary | IgnoresCycle | FullScreenAuxiliary)`：跨 Space 跟随、全屏应用可见、不出现在 Cmd+Tab / Mission Control；
- 保留 `transparent(true)`、`decorations(false)`、`skip_taskbar(true)`、`focusable(false)`、`accept_first_mouse(true)`、`shadow(false)`、`resizable(false)`。

### 2.2 物理刘海几何（`ScreenNotchInfo`）

从主显示器 `NSScreen` 读取逻辑像素（pt）：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScreenNotchInfo {
    #[serde(rename = "hasNotch")]
    pub has_notch: bool,
    #[serde(rename = "notchWidth")]
    pub notch_width: f64,
    #[serde(rename = "notchHeight")]
    pub notch_height: f64,
    #[serde(rename = "screenWidth")]
    pub screen_width: f64,
}
```

纯几何换算函数 `compute_notch_info(frame_width, safe_top, left_aux_width, right_aux_width) -> ScreenNotchInfo`（独立于 AppKit 对象，供单测直接验证）：
- 当 `safe_top > 0.0` 且 `left_aux_width > 0.0` 且 `right_aux_width > 0.0` 且 `frame_width > left_aux_width + right_aux_width`：
  - `has_notch = true`
  - `notch_width = (frame_width - left_aux_width - right_aux_width).max(0.0)`
  - `notch_height = safe_top`
- 否则（外接屏、无刘海 Mac、非 macOS 平台）：
  - `has_notch = false`
  - `notch_width = 0.0`
  - `notch_height = 0.0`

### 2.3 定位公式与屏幕变化同步

- 定位函数 `position_for_notch(screen_width: f64, window_width: f64) -> (f64, f64)`：
  - `x = ((screen_width - window_width) / 2.0).max(0.0)`
  - `y = 0.0`（有刘海与无刘海均紧贴屏幕绝对顶边）。
- 新增 Tauri command `island_screen_info`（仅允许 `ISLAND_WINDOW` 调用，并在 `build.rs` `APP_COMMANDS`、`capabilities/default.json`、`capabilities/dynamic-island.json` 中登记）。
- 屏幕切换同步：在 `show_model` 和 `island_resize` 中重新读取最新 `ScreenNotchInfo`；若与上次缓存（`IslandScreenSnapshot`）不同，向 `ISLAND_WINDOW` 推送 `island://screen` 事件，保证插拔外接屏或切换主屏后刘海占位自动更新。

---

## 3. 视觉形态与两翼排布

### 3.1 纯黑外观与顶部内凹耳角

- 灵动岛文档始终固定为深色纯黑外观（`island.html` 不再写入 `data-theme="light"`，`appearance.ts` 中 `applyCachedAppearance` / `watchAppearance` / `reconcileAppearance` 只同步 `data-font-scale`，强制 `data-theme="dark"`）。
- 岛体背景 `#000000`，文字与图标高对比度浅色（主文字 `#f5f5f5`、次文字 `#a3a3a3`、等审批强调 `#fbbf24`、失败强调 `#f87171`、成功强调 `#34d399`）。
- 顶部左右外侧各带一枚 `10px × 10px` SVG 内凹圆弧耳角（`NotchEars`，与 `#000000` 岛体无缝衔接），顶部紧贴 `y = 0` 无圆角、无顶边线；底部为大圆角（收起态 `rounded-b-[14px]`，展开态 `rounded-b-[22px]`）。
- 展开态在底部与左右侧带极淡边框（`border-x border-b border-white/10`），保证在暗色壁纸/窗口上方仍可辨识边界。

### 3.2 收起态（Compact）

- **有刘海屏（`screen.hasNotch === true`）**：
  - 高度与 `Math.max(32, Math.round(screen.notchHeight))` 对齐；
  - 三段水平布局：`[ 左翼 (wingWidth) ] [ 中间刘海纯黑占位 (notchWidth) ] [ 右翼 (wingWidth) ]`，总主体宽 `notchWidth + 2 * wingWidth`（左右对称，确保物理摄像头位于正中），外加两侧各 `10px` 耳角宽；
  - `wingWidth` 固定为 `84px`（足够放下图标 + 简短计数/状态，且不挤压菜单栏常规图标）。
  - **两翼内容规则（`buildCompactWings(model)`）**：
    - `awaitingCount = model.awaiting.length`，`finishedCount = model.finished.length + model.finishedOverflow`，`runningCount = model.running.length`，`hasFailed = model.finished.some(f => f.outcome === "failed")`；
    - 同时存在 `running` 与待确认（`awaiting` 或 `finished`）：
      - 左翼：旋转指示器 + `{runningCount}`；
      - 右翼：若有 `awaiting`，显示琥珀色 `⏸ {awaitingCount}`；否则若有失败显示红色 `✗ {finishedCount}`，否则显示绿色 `✓ {finishedCount}`；
    - 仅存在 `running`：左翼显示旋转指示器，右翼显示 `{runningCount} 运行`；
    - 仅存在 `awaiting`（含同时有 `finished` 但无 `running`）：左翼显示琥珀色 `⏸`，右翼显示 `{awaitingCount} 待审`；
    - 仅存在 `finished`：左翼显示失败红 `✗` 或成功绿 `✓`，右翼显示 `{finishedCount} 完成`。
- **无刘海屏（`screen.hasNotch === false`）**：
  - 高度固定 `32px`，主体宽固定 `200px`（外加两侧各 `10px` 耳角，总宽 `220px`）；
  - 中间不留物理刘海空白，左翼与右翼内容紧凑分居左右（`justify-between px-3.5`）。

### 3.3 展开态（Expanded）

- 主体宽度固定 `472px`（外加两侧各 `10px` 耳角，窗口总宽 `492px`，常量 `ISLAND_BODY_WIDTH_PX = 472`、`ISLAND_EAR_WIDTH_PX = 10`、`ISLAND_EXPANDED_WIDTH_PX = 492`）。
- **顶部安全区**：
  - 有刘海屏时，展开内容顶部保留 `Math.max(32, Math.round(screen.notchHeight))` px 的纯黑头部区域（不放可遮挡正文），确保第一条任务永远在物理摄像头正下方；
  - 无刘海屏时，顶部保留 `10px` 紧凑内边距即可。
- **主体内容**：沿用 `FinishedList`（等审批在上 + 未读完成在下，最多 3 条 + 溢出提示）与 `RunningMarquee`（运行中走马灯），无障碍语义（`role="status"` 常驻播报区、`aria-label`、相对时间 `aria-hidden`）全部保持。

---

## 4. 交互状态机与动画/窗口错峰

### 4.1 状态机（`desktop/src/lib/island/stateMachine.ts`）

视觉阶段：`type IslandPhase = "hidden" | "compact" | "expanding" | "expanded" | "collapsing"`。

展开驱动源（并集，任一为真即 `wantExpanded = true`）：
1. `hovered: boolean`：鼠标移入立即置 `true`；鼠标离开后经 **250ms 防抖** 置 `false`（期间重新移入则取消防抖）。
2. `peeking: boolean`：由 `detectPeekTrigger(prevModel, nextModel)` 驱动——
   - 若 `next.awaiting` 中出现 `prev.awaiting` 里没有的新 `threadId`，或 `next.finished` 中出现 `prev.finished` 里没有的新 `threadId`，则触发 peek，持续 **4000ms**；
   - 4000ms 内再次触发则重置计时器；
   - 仅 `running` 列表变化**不**触发 peek。
   - 首次从空模型收到已有的 `awaiting` / `finished` 时同样视为新增，触发 4000ms peek。

点击行为：
- 收起态（`compact`）点击岛体 → 立即置 `hovered = true`（或手动展开标志）进入展开态；
- 展开态点击任意会话条目 → 调用 `island_open_thread(threadId)`，并立即清除 `hovered` 与 `peeking` 触发收起，不遮挡刚激活的主窗口。

空模型短路：
- 任何时刻模型变空，立即清除所有计时器，阶段归为 `hidden`，通知 Rust `island_resize(0, 0)` 隐藏窗口。

### 4.2 窗口 resize 与 CSS 过渡错峰

- **展开路径（`compact → expanding → expanded`）**：
  1. 先计算展开态目标宽高（宽 `492px`，高由隐藏测量或内容真实高度得出，若首帧尚未测出则先扩到内容实测高），立即调用 `island_resize(expandedWidth, expandedHeight)`；
  2. 窗口扩到位后进入 `expanded`，岛体通过 CSS transition（`220ms cubic-bezier(0.22, 1, 0.36, 1)`）从紧凑形态平滑展开至完整列表。
- **收起路径（`expanded → collapsing → compact`）**：
  1. 窗口**暂不缩小**，岛体先切到 `collapsing` 样式，通过 CSS transition（`180ms cubic-bezier(0.4, 0, 0.2, 1)`）平滑收缩回 `compact` 宽高；
  2. 监听岛体 `transitionend`（并配 **260ms 兜底定时器**，防 WebView 跳过过渡事件导致窗口卡在大尺寸），动画完成后进入 `compact` 并立即调用 `island_resize(compactWidth, compactHeight)`，归还菜单栏及下方点击区域。
- **`prefers-reduced-motion: reduce`**：跳过过渡动画，直接同步切态与 `island_resize`。

---

## 5. 模块边界与文件清单

| 模块 | 职责 |
|---|---|
| `desktop/src-tauri/Cargo.toml` | macOS target 显式声明 `objc2`、`objc2-app-kit`、`objc2-foundation`（复用 lockfile 现有版本） |
| `desktop/src-tauri/src/island_macos.rs` | `ScreenNotchInfo`、`compute_notch_info`、macOS `configure_notch_window` 与 `query_primary_notch_info`（非 macOS 提供 stub） |
| `desktop/src-tauri/src/island.rs` | `position_for_notch`、`IslandScreenSnapshot`、`island_screen_info` command、窗口创建时调用 `configure_notch_window`、resize/show 时检测并推送屏幕变化 |
| `desktop/src-tauri/src/lib.rs`、`build.rs`、`capabilities/*.json` | 注册并授权 `island_screen_info` |
| `desktop/src/lib/island/notch.ts` | `ScreenNotchInfo`、`CompactWings`、`buildCompactWings`、收起/展开尺寸计算 |
| `desktop/src/lib/island/stateMachine.ts` | `IslandPhase`、`detectPeekTrigger`、hover 防抖与 peek 计时常数 |
| `desktop/src/lib/island/appearance.ts`、`desktop/island.html` | 固定灵动岛深色纯黑外观，保留 `fontScale` 同步 |
| `desktop/src/components/NotchEars.tsx` | 顶部左右内凹圆弧 SVG 耳角 |
| `desktop/src/components/CompactIsland.tsx` | 有刘海三段式与无刘海紧凑药丸渲染 |
| `desktop/src/components/DynamicIsland.tsx` | 整合收起态 / 展开态切换、刘海安全区留白、过渡动画与事件回调 |
| `desktop/src/island.tsx` | 拉取/监听 `ScreenNotchInfo`、驱动状态机、协调扩窗/缩窗错峰与 `ResizeObserver` |
| `desktop/scripts/browser/island.tsx`、`island-width-check.mjs` | 浏览器截图 fixture 覆盖有刘海/无刘海 × 收起/展开四态 |

---

## 6. 验收标准

1. **Rust 单元测试**：`compute_notch_info` 覆盖有刘海（MBP 14"/16"）、无刘海、非法/零宽高输入；`position_for_notch` 覆盖居中与窄屏夹取；`island_screen_info` 校验仅 `ISLAND_WINDOW` 可调；`app_command_capability` 测试全绿。
2. **前端单元测试**：`notch.test.ts`、`stateMachine.test.ts`、`appearance.test.ts`、`DynamicIsland.test.tsx` 全绿，覆盖两翼排布、peek 触发、hover 防抖、纯黑主题锁定、无障碍播报区常驻。
3. **浏览器截图验收**：通过 `cd desktop && npm run shot -- --page island` 对有刘海收起/展开、无刘海收起/展开截图核验，耳角贴合、纯黑对比度清晰、长标题正确截断。
4. **macOS 原生实机验收**：浮窗层级位于系统菜单栏之上且贴紧 `y = 0` 包住摄像头黑区；收起态仅左右两翼露出且不遮挡菜单栏点击；悬停平滑展开、移开 250ms 后收回并缩窗；新等审批/新完成自动展开 4 秒后收回。
