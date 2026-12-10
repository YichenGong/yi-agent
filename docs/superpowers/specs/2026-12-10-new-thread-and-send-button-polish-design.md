# 侧栏新建会话按钮配色与圆形发送按钮改造设计

## 1. 目标与范围

依据参考原图（`20261210-163028.jpg`）对桌面端两处按钮做视觉校准，**不增删任何交互功能**：

1. **侧栏顶部「新建会话 / + New Thread」按钮底色**：由当前偏蓝的 `--accent-soft` 调整为与参考图一致的柔和浅冷灰白底（深色主题同步配同构深冷灰阶），在 `--panel-top` 顶栏上有清晰、克制的卡片层次。
2. **消息输入框发送按钮**：由当前的蓝色矩形文字按钮改为与参考图一致的**圆形向上箭头图标按钮**（`rounded-full`），桌面端与手机端保持统一形态；保留所有既有语义行为（禁用态、压缩中态、中断 Stop 按钮、斜杠命令「执行命令」按钮及可访问名称）。

不在本次范围内：
- 不调整输入框内其他控件（附件按钮、ModeChip、ModelPicker）的样式或布局。
- 不修改 Stop 按钮或旁支「执行命令」按钮的形状与文案。
- 不改动任何后端协议、i18n 键值语义或快捷键逻辑。

## 2. 参考图采样与配色设计

### 2.1 新建会话按钮（`ThreadSidebar.tsx` + `index.css`）

从参考原图直接采样得到的浅色系准确色值：
- 侧栏顶栏背景（`--panel-top`）：`#dfe1e8`（实测 `#dde0e7`，保留现有 `#dfe1e8` 不动）
- 新建会话按钮填充色：`#eff1f3`（明显浅于顶栏 `#dfe1e8`，又比主画布纯白 `#fefefe` 柔和）
- 新建会话按钮边框色：`#d2d3d6`
- 按钮悬停色：`#f6f7f9`（浅色下悬停略微提亮，保持与主画布的轻柔区分）

继续复用已有的语义 token 名称 `--accent-soft`、`--accent-soft-hover`、`--accent-soft-border`（避免扩大改动面或留下孤儿 token），将其色值校准为柔和冷灰白/冷炭灰阶：

| Token | 浅色主题（`[data-theme="light"]`） | 深色主题（`:root` 默认） | 用途 |
|---|---|---|---|
| `--accent-soft` | `#eff1f3` | `#242933` | 新建会话按钮常态底色 |
| `--accent-soft-hover` | `#f6f7f9` | `#2a303b` | 新建会话按钮悬停底色 |
| `--accent-soft-border` | `#d2d3d6` | `#39414f` | 新建会话按钮边框色 |

WCAG 对比度校验（最弱文字 `--fg-faint` 相对所有背景 `>= 4.5:1`）：
- 浅色主题：`--fg-faint` (`#5d636c`) 在 `#eff1f3` 上为 `5.35:1`，在 `#f6f7f9` 上为 `5.65:1`。
- 深色主题：`--fg-faint` (`#8f99a8`) 在 `#242933` 上为 `5.06:1`，在 `#2a303b` 上为 `4.60:1`。
- 两套主题下所有 4 档文字 token 均高于 `4.5:1`，`themeContrast.test.ts` 与 `themeTokens.test.ts` 全绿。

`ThreadSidebar.tsx` 中的按钮继续使用语义类：
```tsx
className="relative w-full overflow-hidden rounded-xl border border-accent-soft-border bg-accent-soft px-3 py-2 text-center text-sm font-medium text-fg transition-colors hover:bg-accent-soft-hover"
```
不新增字面色阶，保留波纹动画、工作区下拉菜单、中英文文案（`+ 新建会话` / `+ New Thread`）及全部 ARIA 属性。

### 2.2 圆形发送按钮（`MessageInput.tsx`）

参考原图右下角发送按钮形态：
- 形状：正圆形图标按钮，`h-8 w-8 shrink-0 rounded-full flex items-center justify-center`（桌面与手机一致，保留手机端 `max-md:ml-auto`）。
- 图标：居中内联 SVG 向上箭头（`aria-hidden="true"`，线性描边 `strokeWidth={2}`，`h-4 w-4`），颜色为白色（`text-white`）。
- 配色与状态：
  - **可发送态**（`!sendDisabled`）：`bg-blue-600 text-white hover:bg-blue-500`
  - **禁用态**（`sendDisabled`，如草稿为空且无附件、或在压缩中）：沿用 `disabled:bg-blue-600/35 disabled:hover:bg-blue-600/35`（在浅色纯白卡片上混合后呈现与参考图 `#bbc9f1`~`#c4d0f1` 接近的柔和淡蓝灰，深色主题下同样柔和可读），白色箭头保持清晰，并加 `disabled:cursor-not-allowed`。
- **可访问性与既有测试兼容（关键约束）**：
  - 按钮改为图标后，必须显式设置 `aria-label` 与 `title`：
    - 常态：`aria-label={t("input.send")}`、`title={t("input.send")}`
    - 压缩中（`compacting === true`）：`aria-label={t("input.compacting")}`、`title={t("input.compacting")}`
  - 当 `compacting === true` 时，圆按钮内改为轻量加载指示（例如静态/旋转环形 SVG 图标，`aria-hidden="true"`），避免圆按钮被 4 个中文字符撑变形，同时 `getByRole("button", { name: "Send" })` 与 `getByRole("button", { name: "压缩中…" })` 继续精确命中，不破坏 `App.test.tsx` 和 `MessageInput.test.tsx` 中所有既有选择器。
- **其余主动作按钮保持原样**：
  - `Stop` 按钮（红底文字按钮）与手机端斜杠命令「执行命令」按钮不在本次改造范围内，保持现有样式与交互不变。

## 3. 测试与验收标准

1. **语义色与对比度门禁**：
   - `desktop/src/lib/themeTokens.test.ts` 通过（无字面 `neutral` 色阶，所有语义 token 完整声明）。
   - `desktop/src/themeContrast.test.ts` 通过（深浅主题下 `--accent-soft` / `--accent-soft-hover` 对全部 4 档前景文字 `>= 4.5:1`）。
2. **组件单测**：
   - `desktop/src/components/ThreadSidebar.test.tsx` 通过。
   - `desktop/src/components/MessageInput.test.tsx` 新增断言：发送按钮具有 `rounded-full`、内含 `svg` 向上箭头、通过 `aria-label` 暴露 `Send` / `压缩中…` 可访问名称、压缩中禁用且不撑破圆形。
3. **全量与构建**：
   - `desktop` 下 `App.test.tsx` 及相关测试全绿，`npm run build`（`tsc && vite build`）通过。
