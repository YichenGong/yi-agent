# 桌面端推理速度面板、工具调用卡片、目录缩写与输入区视觉改造设计说明

- 日期：2026-12-19
- 范围：`desktop` 前端（`InferencePanel.tsx`、`ToolCallCard.tsx`、`StatusBar.tsx`、`MessageInput.tsx`、`ModeChip.tsx`、`ModelPicker.tsx`、`index.css` 及新增路径缩写工具）
- 参考图：`/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/test/yi-agent-ref/preview/20261219-195112.jpg`

## 1. 背景与目标

基于参考图中的视觉语言，对桌面端四块高频界面做一次统一且克制的视觉升级：

1. **Inference Speed 面板（`InferencePanel`）**：重构指标层级、折线面积波形与代码/Token 瀑布流，使其信息层次更清晰、更接近专业性能遥测面板。
2. **主会话工具调用卡片（`ToolCallCard`）**：从偏重的嵌套边框 + 彩色状态胶囊，收紧为参考图中的轻量单行头栏与清爽状态指示。
3. **当前会话目录缩写（`StatusBar` `cwd`）**：在状态栏中将长工作目录路径做 `~` 替换与中段省略，避免窄屏或长路径被直接尾截断而丢失末端项目名。
4. **输入区阴影与下拉设计（`MessageInput`、`ModeChip`、`ModelPicker`）**：提升输入卡片的浮起阴影层次，统一底部工具栏下拉触发器与弹出菜单的轻量胶囊/卡片视觉。

### 明确的非目标（Out of Scope）

- **不改 Light / Dark 主题切换入口**：参考图右上角的 `Light | Dark` 分段切换按钮**不引入**；主题切换仍保留在设置页（`SettingsDialog`）现有流程中。
- **Code / Token waterfall 不加复制按钮**：参考图瀑布流标题右侧的复制图标按钮**不实现**。
- **不虚构无后端数据源的控件**：参考图中模型名旁的 `BOX` 徽章、输入区工具栏中的 `Hybrid` 推理路由下拉，目前仓库无对应后端协议与状态源，本 spec **不新增**这两个控件；仅保留现有真实数据与控件（模型名、Demo mode、ModeChip、ModelPicker、Effort 下拉）。
- **不改 `ThreadDetailPanel` 的 Tab 门控与演示宽度逻辑**：`inference_telemetry` 实验开关门控、演示态临时加宽（520px 且不持久化）、`EMPTY_INFERENCE_SNAPSHOT` 空态策略保持不变。
- **不改后端遥测协议与计算口径**：`ThreadTelemetrySnapshot` 字段、速率缩放、千分位/小数口径、`~est` 标记含义保持不变。
- **不改 `SlashPopup` 的交互模型**：斜杠命令浮层仅在视觉 token（圆角、柔和阴影、边框）上与下拉菜单保持协调，不改变其键盘导航与非 listbox 结构。

---

## 2. 模块一：Inference Speed 面板改造（`InferencePanel.tsx`）

### 2.1 整体结构与视觉层级

沿用 `ThreadTelemetrySnapshot` 作为唯一数据源，将面板自上而下组织为 5 个清晰区块，区块间通过细分割线（`border-line`）和留白建立层级：

1. **顶部模型栏**
   - 左侧：轻量芯片图标（纯 inline SVG，`aria-hidden="true"`）+ 模型名（`data-testid="inference-model"`，字体加粗至 `font-semibold text-xs text-fg`，长名 `truncate`）。不渲染 `BOX` 徽章。
   - 右侧：Demo mode 切换按钮（保持 `aria-pressed={demoMode}` 及既有 i18n 文案 `inference.demoMode` / `inference.exitDemoMode`），增加轻量显示器图标（inline SVG，`aria-hidden="true"`），圆角 `rounded-md`、浅边框 `border-line-strong`、悬停 `hover:bg-raised/60`。

2. **核心读数区（Prefill / Decode 两列 + 元信息行）**
   - 保持 `grid-cols-2` 两列结构（满足既有结构断言），两列之间以细竖线 `border-l border-line` 分隔（日常态与演示态共用同一结构，演示态继续放大字号）。
   - 左列：标签 `Prefill`（`text-[11px] text-fg-subtle`）+ 大号等宽读数 `RateReadout`（`data-testid="inference-prefill-tokps"`，`font-semibold tabular-nums`；日常态 `text-2xl`、演示态 `text-3xl`，单位 `tok/s` 为 `text-xs text-fg-subtle`）。数字 >= 1000 时在视觉展示上加千分位分隔（如 `28,086`），同时 `aria-label` 保持无逗号原始数值格式（如 `"3200 tok/s"`），确保读屏与既有单测断言完全兼容。
   - 右列：日常态标签 `Decode`（`data-testid="inference-tokps"`）、演示态标签 `inference.peakTokPerSec`（`data-testid="inference-peak"`），采用与左列完全对齐的大号等宽读数，**数字颜色采用主推理青绿色 `text-inference-accent`**，呼应参考图 `Decode 153 tok/s` 与下方青绿波形的视觉联动。
   - **元信息行（`MetaRow`，`data-testid="inference-meta"`）**：将 `TTFT`、`Output tokens`（`data-testid="inference-output-tokens"` + 可选 `data-testid="inference-estimated"`）、`Pure inference`（`data-testid="inference-decode-ms"`）收敛为核心读数下方的一行紧凑三元组（`flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1 border-b border-line pb-2.5`），每项采用「淡色标签 + 加粗等宽数值」样式（如 `TTFT 1.1s`、`Output tokens 254`、`Pure inference 19s`）。无有效值时按项隐藏，全空时不渲染，**绝不出现 `--`**。

3. **吞吐波形图（`ThroughputWave`）**
   - 升级当前裸折线为**带 Y 轴参考刻度与面积渐变填充的折线图**（纯 `<svg data-testid="inference-wave">` 实现，不引入外部图表库）：
     - 保留高度约定：日常态 84px（较原 64px 略高以容纳 3 条水平参考线与 Y 轴刻度），演示态维持 `DEMO_CHART_HEIGHT = 120`（与既有测试断言一致）。
     - **Y 轴刻度与水平虚线/细线**：根据当前 `samples` 的 `[min, max]` 计算 3 档可读整数刻度（低 / 中 / 高，如 `140` / `160` / `180`；当采样为空或全相同时退化为 `[0, peak/2, peak]` 或单基线，绝不产生 `NaN`），刻度标签渲染在图内左侧（`font-mono text-[9px] fill-fg-faint`），对应 3 条极淡水平网格线（`stroke="var(--line)"`）。
     - **面积渐变填充**：在 `<polyline>` 下方闭合 `<polygon>` / `<path>`，折线使用 `text-inference-accent`（青绿色），面积渐变 `<linearGradient>`（用 `useId()` 生成唯一 id，避免多实例冲突）从 `var(--inference-wave-top)` 渐变至透明。
     - **末点 / 结算点标记**：保留结算圆点（`settled`），当前最新采样点渲染实心圆点（`r={2.5}`，`fill-inference-accent`）增强实时感。

4. **三段占比条（`ProportionBar`）**
   - 使用参考图三色方案：`prefill`（`bg-inference-prefill` 蓝紫）、`decode`（`bg-inference-accent` 青绿）、`tool`（`bg-inference-tool` 暖琥珀），保持 `seg-prefill` / `seg-decode` / `seg-tool` 锚点，条高微调为 `h-2`、段间留 `gap-0.5` 微缝，图例在下方横向均布（`flex flex-wrap items-center justify-between gap-2`），毫秒值保持无逗号整数（如 `4100ms`），与既有 `seg-*` 测试断言一致。总时长为 0 时仍等分渲染，不产生 `NaN%`。

5. **Code / Token waterfall（`WaterfallStream`）**
   - **标题行**：左侧为 `</>` 图标 + `inference.waterfall` 标题（中文「代码 / Token 瀑布」，英文 `Code / Token waterfall`）；右侧**仅渲染**活跃态 `Live` 指示（当 `snapshot.phase !== "idle"` 时显示绿色呼吸圆点 + `Live` 文本；空闲时隐藏）。**不渲染任何复制按钮**。
   - **代码流视图（`data-testid="inference-waterfall"`）**：
     - 浅底/深底均使用 `rounded-lg border border-line bg-panel/50` 承托，保持 `useStickToBottom` 贴底跟随逻辑不变。
     - **行号列**：每行左侧渲染右对齐、不可选中的等宽行号（`select-none w-7 shrink-0 text-right text-[10px] text-fg-faint tabular-nums`），从 1 开始按 `waterfall` 顺序编号（或使用 `line.id` 顺序映射，确保单调递增）。
     - **通道语义保留**：每行继续携带 `data-channel={line.channel}`；`reasoning` / `text` / `decode` 通过左侧细色条（`border-l-2`）或行底微弱语义区分，不丢失三通道识别度。
     - **末行活跃高亮**：当 `snapshot.phase !== "idle"` 且存在内容时，最后一行附带柔和的强调底色与左侧强调边（`bg-inference-active-row border-l-2 border-l-inference-accent`），模拟参考图底部正在生成的聚焦行效果。
     - **轻量语法高亮**：复用仓库已有依赖 `highlight.js`（已在 `desktop/package.json` 且配有 `github-dark.css` 与 `highlight-light.css`），仅对 `decode` 通道的代码行做轻量按行/增量高亮（使用 `hljs.highlightAuto` 的受限语言子集或轻量纯词法着色函数，避免每个 token delta 对整段做昂贵的 O(N^2) 全量重排；`reasoning` 与 `text` 通道保持普通文本色）。单行结果按 `(line.id, line.text)` 记忆化，确保流式高频追加不卡顿且符合浅色/深色主题的 WCAG 对比度。

---

## 3. 模块二：主会话 ToolCallCard 改造（`ToolCallCard.tsx`）

### 3.1 折叠态（头行）视觉改造

对照参考图中主会话里的 `bash` / `write` / `edit` / `view_image` 工具行，将 `ToolCallCard` 的外框与头行收紧为更轻、更易扫读的扁平卡片：

- **容器**：从 `my-2 rounded-md border border-line bg-panel/60` 调整为 `my-1.5 rounded-lg border border-line/80 bg-panel/45 transition-colors hover:border-line-strong/80`（深浅主题均通过语义 token 自适应，不使用字面色阶）。
- **头行按钮（仍为唯一折叠触发 `<button>`，保持 `aria-expanded` / `aria-controls`）**：
  - 内边距收紧为 `px-2.5 py-1.5`，行高单行紧凑（`flex w-full items-center gap-2 text-left text-xs`）。
  - **展开箭头**：改为轻量 SVG chevron（`>` 折叠，旋转 90° 展开，`text-fg-faint transition-transform`），替代硬编码 `▸` / `▾` 字符。
  - **工具类型图标**：在工具名前增加 14×14 的轻量线框 SVG 图标（`aria-hidden="true"`, `text-fg-subtle shrink-0`），按工具名归类映射：
    - 终端类（`bash`、`process_start`、`process_*`）：终端 `>_` 图标
    - 文件写/改类（`write`、`edit`）：文档编辑图标
    - 文件读/搜类（`read`、`grep`、`glob`）：文档/检索图标
    - 图片类（`view_image`）：图片框图标
    - 其它/默认（MCP、web、subagent 等）：通用工具图标
  - **工具名**：`font-mono font-medium text-fg shrink-0`（保持 `item.name || t("tool.unknownName")`）。
  - **参数摘要**：`min-w-0 flex-1 truncate font-mono text-fg-muted`，`title={summary}` 保留完整摘要供悬停与读屏查看。
  - **右侧状态指示（去胶囊化）**：去掉当前厚重的 `rounded-full border bg-*-500/15` 彩色边框胶囊，改为参考图风格的**无边框轻量图标 + 状态文案**（`ml-auto inline-flex shrink-0 items-center gap-1 text-xs font-medium`）：
    - `completed`：对勾图标 + `Completed`（颜色走 `text-inference-accent`，与参考图柔和青绿一致且双主题满足 >= 4.5:1 对比度）
    - `running`：轻量旋转圆环 + `Running`（颜色走 `text-trace-warning`）
    - `failed`：叉号/告警图标 + `Failed`（颜色走 `text-trace-danger`）
    - 状态容器统一携带 `data-status={item.status}`，文案通过 i18n（英文 `Completed` / `Running` / `Failed`，中文沿用既有状态译文）渲染。

### 3.2 展开态与性能契约

- 展开区域（Input JSON、图片 `ToolImage`、Result、截断按需加载 `onLoadFullItem` 及失败重试）功能与结构保持不变，仅细调内边距与边框圆角以匹配新卡片风格。
- **严守 `ChatView.tsx` 中的 `ToolCallRow = memo(ToolCallCard)` 稳定性**：不引入新的不稳定 props，图标映射为模块级纯函数。

---

## 4. 模块三：当前 Session 目录路径缩写（`StatusBar.tsx` + 新增纯工具函数）

### 4.1 缩写规则（新建 `desktop/src/lib/shortenPath.ts`）

参考图中状态栏显示 `~/Documents/…/scratch-proj`，工具行中长路径也呈现为中段省略形式。将路径缩写抽象为纯函数 `shortenPath(rawPath: string, options?: { maxLength?: number }): string`：

1. **Home 目录归一化**：
   - 匹配 macOS `/Users/<user>/...`、Linux `/home/<user>/...`（以及 Windows `C:\Users\<user>\...`），将前两段替换为 `~`（例如 `/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj` -> `~/Documents/TechnicalStuff/projects/personalProjects/scratch-proj`）。
   - 仅当路径恰好等于 `/Users/<user>` 时返回 `~`。
2. **短路径原样保留**：
   - 若归一化后的路径段数 <= 3，或总字符长度 <= `maxLength`（默认 `36`），直接返回归一化后的路径（例如 `/w` 仍返回 `/w`，`~/proj` 仍返回 `~/proj`）。
3. **长路径中段省略（保留首段与末段）**：
   - 当归一化后长度超过 `maxLength` 且路径段数 >= 4 时：
     - 若以 `~/` 开头：保留 `~` + 第一级目录 + `…` + 末级目录（如 `~/Documents/…/scratch-proj`）。
     - 若为其他绝对路径（如 `/var/lib/docker/volumes/app-data`）：保留 `/<第一段>/…/<末段>`（如 `/var/…/app-data`）。
   - 绝不丢弃末级目录名（它是用户识别当前项目的关键标识）。

### 4.2 应用位置

- **状态栏（`StatusBar.tsx`）**：
  - 将当前 `{cwd && <span className="truncate font-mono">{cwd}</span>}` 改为：
    - 展示文本：`shortenPath(cwd)`
    - 悬停完整路径：`title={cwd}`
    - 保留 `truncate font-mono`（极端窄屏下仍可安全截断，且不破坏 `[data-mobile="true"] .app-statusbar` 单行布局约束）。
- **工具调用摘要中的路径**：
  - 对 `PATH_TOOLS`（`read`/`write`/`edit`/`view_image`/`Skill`）中的超长绝对路径，复用 `shortenPath` 做展示缩写，同时在 `ToolCallCard` 的 `title` 上保留未缩写的原始摘要，确保不丢失完整路径信息。
  - 短相对路径（如 `src/App.tsx`）长度与段数均不触发缩写，原样显示，不破坏现有单测。

---

## 5. 模块四：输入框阴影与下拉选项设计（`MessageInput.tsx`、`ModeChip.tsx`、`ModelPicker.tsx`）

### 5.1 输入卡片阴影与表面层次（`MessageInput.tsx`）

参考图中的输入区呈现为“干净的白卡/浮起卡片 + 柔和扩散阴影”，与主画布形成轻微悬浮感，同时不显厚重：

- 在 `desktop/src/index.css` 中定义深/浅主题自适应的语义阴影变量（避免在组件内写死字面色阶，并兼容双主题）：
  - 浅色主题（`[data-theme="light"]`）：
    - `--composer-shadow`: `0 2px 10px -2px rgb(15 23 42 / 0.06), 0 1px 3px rgb(15 23 42 / 0.04)`
    - `--composer-shadow-focus`: `0 4px 16px -2px rgb(15 23 42 / 0.10), 0 1px 4px rgb(15 23 42 / 0.05)`
    - `--popover-shadow`: `0 10px 28px -6px rgb(15 23 42 / 0.12), 0 2px 8px -2px rgb(15 23 42 / 0.06)`
  - 深色主题（`:root`）：
    - `--composer-shadow`: `0 4px 14px -2px rgb(0 0 0 / 0.35), 0 1px 3px rgb(0 0 0 / 0.25)`
    - `--composer-shadow-focus`: `0 6px 20px -2px rgb(0 0 0 / 0.45), 0 1px 4px rgb(0 0 0 / 0.30)`
    - `--popover-shadow`: `0 12px 32px -6px rgb(0 0 0 / 0.55), 0 2px 10px -2px rgb(0 0 0 / 0.35)`
- 输入卡片（`data-testid="composer-card"`）挂接自定义阴影类 `composer-card-surface`，在聚焦态（`:focus-within`）平滑过渡至 `--composer-shadow-focus`。`home` 变体使用略强的 `--composer-shadow-home`（在 `index.css` 通过 `[data-composer-variant="home"] .composer-card-surface` 覆盖），`chat` 变体使用默认 `--composer-shadow`。
- **测试契约**：保留 `rounded-2xl`、`border-line-strong`、`bg-surface`、`focus-within:border-fg-subtle`、以及 `dropActive` 的 `ring-2 ring-blue-500`；同步更新 `MessageInput.test.tsx` 中原本断言 `shadow-sm`（`home`）与 `shadow-xs`（`chat`）的两条旧断言为断言 `composer-card-surface`，并确保 `composer-alignment` 浏览器回归测试通过。

### 5.2 输入框工具栏与下拉触发器设计（`ModeChip.tsx`、`ModelPicker.tsx`、`MessageInput.tsx`）

参考图中的工具栏控件整体走「轻量无边框/弱边框文字触发器 + 尾部小下箭头 `▾`/`chevron-down` + 语义微底色胶囊」路线：

1. **附件按钮（`MessageInput.tsx`）**：
   - 保持 `aria-label={t("input.attach")}`、`title={t("input.attach")}` 及工具栏首按钮位置不变（守住既有测试）。
   - 视觉改为参考图里的轻量回形针图标按钮（`h-7 w-7 rounded-lg text-fg-subtle hover:bg-raised/70 hover:text-fg`），去掉文字边框的拥挤感。
2. **权限模式下拉触发器（`ModeChip.tsx`）**：
   - `Normal` 态：轻量透明/微底色圆角按钮（`rounded-lg px-2 py-1 text-xs font-medium text-fg-muted hover:bg-raised/70 hover:text-fg`），右侧带极细向下 chevron（`aria-hidden="true"`）。
   - `YOLO` 态：参考图中的**柔和警示胶囊**（而非当前刺眼的纯红实心块 `bg-red-600 text-white`）——采用盾牌/警示微图标 + `YOLO` + 下箭头，柔和琥珀/暖色微底与细边框（使用语义 token 或深浅双主题均满足 >=4.5:1 对比度的配色），悬停略微加深。确认弹窗逻辑保持完全不变。
3. **模型与 Effort 下拉触发器（`ModelPicker.tsx`）**：
   - 模型触发器与 Effort 触发器从当前 `rounded-full border border-line-strong` 改为参考图中的**轻量无边框文本触发器**（`inline-flex items-center gap-1 rounded-lg px-2 py-1 text-xs font-medium text-fg-muted hover:bg-raised/70 hover:text-fg`），尾部统一附带 12px 向下 chevron SVG；两者之间可用极细竖分隔线或柔和间距区分，保留 `max-w-[16rem] max-md:max-w-[8rem] truncate` 防止手机端溢出。
4. **下拉菜单浮层（`ModeChip.tsx`、`ModelPicker.tsx` 弹出 `role="menu"`）**：
   - 统一浮层卡片样式：
     - 外框：`rounded-xl border border-line bg-surface p-1` + `shadow-[var(--popover-shadow)]`（深色主题下 `bg-panel` 或 `bg-raised` 保持与主画布可区分，浅色主题下为洁净浮起白卡）。
     - 选项行（`role="menuitemradio"`）：`rounded-lg px-2.5 py-1.5 text-xs text-fg hover:bg-raised/80 transition-colors`；修复当前菜单项在 `bg-raised` 浮层上又写 `hover:bg-raised` 导致悬停无反馈的问题。
     - 选中指示：清晰的对勾图标与微弱高亮底色（`aria-checked="true"` 时 `bg-accent-soft font-medium`）。
5. **Stop 按钮视觉微调（`MessageInput.tsx`）**：
   - 运行中 `Stop` 按钮参考图中柔和红底圆角胶囊风格（浅色主题柔和浅红底 + 深红方块图标与文字；深色主题半透明红底 + 亮红文字），比当前高饱和实心红块更协调；桌面与手机端行为不变。
   - Send 按钮保持圆形向上箭头图标按钮及 `max-md:ml-auto` 契约，禁发态视觉更克制柔和。

---

## 6. 配色系统与可访问性约束

参照参考图（青绿色为推理主色、蓝紫/琥珀做三段占比区分、暖琥珀柔胶囊做 YOLO、柔和粉红胶囊做 Stop、极浅冷灰白卡片承托工具调用与代码瀑布），在 `desktop/src/index.css` 中新增以下深/浅双主题语义 token，所有组件仅引用语义变量，**严禁引入 `neutral-*` 等字面色阶**（`desktop/src/lib/themeTokens.test.ts` 门禁）：

| 语义 Token | 深色主题（`:root`） | 浅色主题（`[data-theme="light"]`） | 用途 |
|---|---|---|---|
| `--inference-accent` | `#2dd4bf` | `#0f766e` | Decode 速率波形线、Decode 占比段、波形末点、瀑布流末行强调边、`Completed` 状态（teal-700 压浅底 >= 5.1:1） |
| `--inference-prefill` | `#818cf8` | `#4f46e5` | Prefill 占比段与图例点（靛蓝/蓝紫） |
| `--inference-tool` | `#fbbf24` | `#d97706` | Tool 占比段与图例点（暖琥珀） |
| `--inference-wave-top` | `rgb(45 212 191 / 0.22)` | `rgb(15 118 110 / 0.18)` | 波形面积渐变顶部填充 |
| `--inference-active-row` | `rgb(45 212 191 / 0.14)` | `rgb(15 118 110 / 0.10)` | Code / Token waterfall 末行活跃聚焦底色 |
| `--yolo-bg` / `--yolo-border` / `--yolo-fg` | `rgb(245 158 11 / 0.16)` / `rgb(245 158 11 / 0.38)` / `#fcd34d` | `#fef3c7` / `#f5d08a` / `#92400e` | 输入区 `YOLO` 柔和警示胶囊（浅色底+深琥珀字 >= 6.8:1） |
| `--stop-bg` / `--stop-border` / `--stop-fg` | `rgb(239 68 68 / 0.18)` / `rgb(239 68 68 / 0.38)` / `#fca5a5` | `#fee2e2` / `#fecaca` / `#b91c1c` | 输入区 `Stop` 柔和红底胶囊（浅色底+深红字 >= 5.4:1） |
| `--composer-shadow` / `--composer-shadow-home` / `--composer-shadow-focus` / `--popover-shadow` | 深色柔和投影（见 §5.1） | 浅色柔和扩散投影（见 §5.1） | 输入卡片与下拉弹出菜单浮起阴影 |

- 所有新增颜色变量需同步在 `@theme inline` 暴露为 Tailwind 语义工具类（如 `text-inference-accent`、`bg-inference-prefill`、`bg-yolo-bg`、`text-stop-fg` 等）。
- 所有新增或调整后的前景/背景组合必须通过 `desktop/src/themeContrast.test.ts` 的 WCAG AA（正文 >= 4.5:1，非文本 UI >= 3:1）门禁。
- 保留所有关键无障碍属性（`aria-expanded`、`aria-controls`、`aria-pressed`、`aria-label`、`role="menu"`、`role="menuitemradio"`、`aria-checked`）。

---

## 7. 影响文件清单

- 新增：`desktop/src/lib/shortenPath.ts`、`desktop/src/lib/shortenPath.test.ts`
- 修改：
  - `desktop/src/index.css`（新增 `--composer-shadow` / `--composer-shadow-focus` / `--popover-shadow` 语义阴影变量与工具类）
  - `desktop/src/components/InferencePanel.tsx` 及 `InferencePanel.test.tsx`
  - `desktop/src/components/ToolCallCard.tsx` 及 `ToolCallCard.test.tsx`
  - `desktop/src/components/StatusBar.tsx` 及 `StatusBar.test.tsx`
  - `desktop/src/components/MessageInput.tsx` 及 `MessageInput.test.tsx`
  - `desktop/src/components/ModeChip.tsx` 及 `ModeChip.test.tsx`
  - `desktop/src/components/ModelPicker.tsx` 及 `ModelPicker.test.tsx`
  - `desktop/src/lib/i18n/messages/{zh,en}/shell.ts`（如需补充 `Live` 或工具状态标签文案）

---

## 8. 验证标准

1. **单元测试**：
   - `cd desktop && npm test` 全量通过，重点覆盖 `shortenPath.test.ts`、`InferencePanel.test.tsx`、`ToolCallCard.test.tsx`、`StatusBar.test.tsx`、`MessageInput.test.tsx`、`ModeChip.test.tsx`、`ModelPicker.test.tsx`、`themeContrast.test.ts`、`themeTokens.test.ts`。
   - 明确断言：`InferencePanel` 不渲染复制按钮、不渲染 Light/Dark 切换；`StatusBar` 对长路径缩写且 `title` 保留完整路径、短路径如 `/w` 原样显示；`ToolCallCard` 保持单按钮展开与状态语义；下拉菜单在深/浅主题下悬停态可区分。
2. **构建与浏览器回归**：
   - `cd desktop && npm run build` 零错误。
   - `cd desktop && npm run test:browser:composer-alignment` 通过，确保输入区几何对齐无回归。
3. **视觉截图核验（`ui-screenshot`）**：
   - 使用 `cd desktop && npm run shot` 分别在 `--theme light` 与 `--theme dark` 下抓取 `inference-panel`、`session-view`、`composer-alignment` 截图，核对波形刻度与渐变、瀑布行号与无复制按钮、ToolCallCard 紧凑单行、输入卡阴影与下拉按钮的真实渲染效果。
