# 主会话输入框运行中 Stop / Send 单按钮切换与图标改造设计

## 1. 背景与目标

当前桌面端主会话在 `turnActive === true`（模型运行中）时，输入框右下角工具栏同时并排显示两颗按钮：淡红底带 `"Stop"` 文字的胶囊按钮与蓝底圆形发送按钮。当用户未输入内容时，并排出现一颗置灰的发送按钮既占空间又分散注意力；当用户输入插话内容后，两颗按钮并列也增加误触风险。

本次升级聚焦两个改动：

1. **运行中单按钮切换（桌面与手机统一）**：
   - 主会话 `turnActive === true` 期间，输入框右侧主动作区收敛为**单一按钮槽位**（与现有手机端交互对齐）。
   - 无有效输入（文本为空或仅空白字符，且无待发附件）时，显示 **Stop** 按钮。
   - 输入有效内容（非空文本或存在待发附件）时，Stop 按钮切换为 **Send** 按钮；提交成功清稿或手动删空后，自动切回 Stop 按钮。
2. **Stop 按钮形态与配色改造**：
   - 改为与现有圆形发送按钮同尺寸（`32×32`，`h-8 w-8 rounded-full`）的**纯图标圆形按钮**，居中绘制圆角实心方块（去掉可见文字 `"Stop"`，保留 `aria-label` 与 `title`）。
   - **浅色主题**：黑底白方块（`#111318` 底 / `#ffffff` 方块）。
   - **深色主题**：自动反色为白底黑方块（`#f3f5f8` 底 / `#0e1013` 方块），保证在深色输入卡片（`#0e1013`）上清晰醒目。

### 非目标

- 不改变 `turn/interject`、`turn/interrupt`、旁支会话 RPC 协议或快捷键（`Cmd+.` 中断仍全时段可用）。
- 不改变旁支会话（`view: "side"`）运行中不允许插话的策略：旁支运行中始终只显示 Stop 按钮。
- 不改变手机端斜杠命令「执行命令」按钮及桌面端 Enter 发送 / Shift+Enter 换行行为。
- 不改变输入框附件按钮、ModeChip、ModelPicker 的位置与样式。

## 2. 策略层设计（`desktop/src/lib/sideCommands.ts`）

将 `sideInputPolicy` 中主会话运行时的空输入判定由「仅手机端」收口为「桌面与手机统一」：

```ts
if (input.view === "main" && input.running) {
  if (input.text.trim() === "" && input.attachmentCount === 0) {
    return { action: "stop" };
  }
}
```

全状态决策矩阵（主会话 `view === "main"`）：

| `running` | 输入内容 | `attachments` | `policy.action` | 右侧主动作按钮（桌面） | 右侧主动作按钮（手机） |
|---|---|---|---|---|---|
| `false` | 空 / 纯空格 | 0 | `sendMain` | Send（禁用） | Send（禁用） |
| `false` | 非空文本 / 合法命令 | 任意 | `sendMain` / `executeSideCommand` | Send（可用） | Send / 执行命令 |
| `false` | 空 | >= 1 | `sendMain` | Send（可用） | Send（可用） |
| `true` | 空 / 纯空格 | 0 | `stop` | **Stop**（可用） | **Stop**（可用） |
| `true` | 非空普通文本 / 普通斜杠命令 | 任意 | `sendMain` | **Send**（可用） | **Send**（可用） |
| `true` | 合法旁支命令（`/btw ...` 等） | 0 | `executeSideCommand` | **Send**（可用） | **执行命令** |
| `true` | 空 / 纯空格 | >= 1 | `sendMain` | **Send**（可用） | **Send**（可用） |
| `true` | 被策略拦截的命令（如 `/back now`） | 任意 | `blocked` | **Send**（禁用）+ 原因提示 | **Send**（禁用）+ 原因提示 |

关键边界行为：
- **纯空格不切走 Stop**：`text.trim() === ""` 且无附件仍判定为 `stop`，防止误敲空格把停止按钮藏起来。
- **空稿按 Enter**：`handleSendClick` 命中 `policy.action === "stop"` 直接早退，既不发空消息也不意外触发中断。
- **插话发送成功后**：父级清稿（`value` 变 `""`、`attachments` 清空），按钮自动由 Send 切回 Stop。
- **插话发送失败时**：草稿保留，按钮保持 Send 方便用户修改或重试；手动删空草稿后切回 Stop。
- **有输入时仍可中断**：桌面端可通过全局快捷键 `Cmd+.` 中断当前 turn，或在清空输入框后点击 Stop。
- **压缩中（`compacting === true`）**：若在主会话运行态下无输入仍显示 Stop（可打断）；有输入时显示压缩中禁用态 Send 按钮（沿用既有 `sendButton` 逻辑）。

## 3. 视觉与主题 Token 设计（`desktop/src/index.css`）

继续使用语义 token（不写字面 Tailwind `neutral` 色阶，满足 `themeTokens.test.ts` 门禁），并将旧的淡红胶囊 token 更新为高对比单色圆形按钮 token：

| Token | 深色主题（`:root` 默认） | 浅色主题（`[data-theme="light"]`） | 用途 |
|---|---|---|---|
| `--stop-bg` | `#f3f5f8` | `#111318` | Stop 圆形按钮常态填充色 |
| `--stop-hover` | `#dce1e9` | `#262b34` | Stop 圆形按钮悬停填充色 |
| `--stop-fg` | `#0e1013` | `#ffffff` | Stop 按钮内部实心方块颜色 |

在 `@theme` 中暴露：
- `--color-stop-bg: var(--stop-bg);`
- `--color-stop-hover: var(--stop-hover);`
- `--color-stop-fg: var(--stop-fg);`

移除不再使用的 `--stop-border` / `--color-stop-border`（全仓库仅旧 Stop 胶囊使用）。

WCAG 对比度核验：
- 浅色主题：
  - 方块 vs 按钮底色（`#ffffff` on `#111318`）：`18.7:1`（hover `#262b34`：`14.3:1`）
  - 按钮底色 vs 输入卡底色（`#111318` on `--surface #ffffff`）：`18.7:1`
- 深色主题：
  - 方块 vs 按钮底色（`#0e1013` on `#f3f5f8`）：`17.6:1`（hover `#dce1e9`：`14.7:1`）
  - 按钮底色 vs 输入卡底色（`#f3f5f8` on `--surface #0e1013`）：`17.6:1`

## 4. 组件渲染设计（`desktop/src/components/MessageInput.tsx`）

抽出共用的 `stopButton`，桌面端与手机端统一复用，与 `sendButton` 保持完全相同的外框尺寸（`h-8 w-8 shrink-0 rounded-full`），确保 Stop / Send 切换时工具栏宽度零抖动：

```tsx
const stopLabel = t("input.stop");
const stopButton = (
  <button
    type="button"
    onClick={onInterrupt}
    disabled={stopDisabled}
    aria-label={stopLabel}
    title={stopLabel}
    className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-stop-bg text-stop-fg transition-colors hover:bg-stop-hover disabled:cursor-not-allowed disabled:opacity-50 max-md:ml-auto"
  >
    <svg
      viewBox="0 0 16 16"
      aria-hidden="true"
      className="h-3.5 w-3.5 shrink-0"
    >
      <rect x="3" y="3" width="10" height="10" rx="2" fill="currentColor" />
    </svg>
  </button>
);
```

渲染分支收敛为：

```tsx
const showStop = turnActive && (isSideView || policy.action === "stop");
```

- 手机端（`isMobile`）：`showStop ? stopButton : hasSideCommand ? runCommandButton : sendButton`
- 桌面端（`!isMobile`）：`showStop ? stopButton : sendButton`

可访问性与选择器兼容性：
- `aria-label={t("input.stop")}` 与 `title={t("input.stop")}` 保持按钮可访问名为 `"Stop"`，既有 `getByRole("button", { name: /^stop$/i })` 在所有组件测试和 `App.test.tsx` 集成测试中继续精确命中。
- SVG 仅绘制圆角实心方块并标记 `aria-hidden="true"`，按钮无可见文字子节点。

## 5. 测试与验收标准

1. **策略单测（`desktop/src/lib/sideCommands.test.ts`）**：
   - 桌面主会话 `running: true` 且空稿/纯空格、无附件 → `{ action: "stop" }`。
   - 桌面主会话 `running: true` 且非空文本、有附件或旁支命令 → `{ action: "sendMain" }` / `{ action: "executeSideCommand" }`。
   - 手机与旁支既有策略用例全部通过。
2. **主题对比度与语义 Token 门禁（`desktop/src/themeContrast.test.ts`、`desktop/src/lib/themeTokens.test.ts`）**：
   - 深、浅两套主题下 `--stop-fg` 对 `--stop-bg` 与 `--stop-hover` 均满足 `>= 4.5:1`，且 `--stop-bg` 对 `--surface` 满足 `>= 4.5:1`。
   - 无字面 `neutral` 色阶。
3. **组件单测（`desktop/src/components/MessageInput.test.tsx`）**：
   - 桌面主会话 `turnActive: true` 时：
     - 空稿/纯空格仅渲染圆形图标 Stop 按钮（`rounded-full`、`h-8 w-8`、`bg-stop-bg`、`text-stop-fg`、内含 `svg rect`、无可见 `"Stop"` 文本、`aria-label="Stop"`），不渲染 Send 按钮；
     - 输入非空文本或挂载附件时，Stop 隐藏、切换为 Send 按钮；点击 Send 触发 `onSend` 且不触发 `onInterrupt`；
     - 清空文本后 Send 隐藏、自动切回 Stop 按钮；
     - 空稿按 Enter 仍不触发 `onSend` 也不触发 `onInterrupt`。
   - 手机端与旁支会话运行中形态同步断言新圆形 Stop 图标按钮。
4. **集成与构建验证**：
   - `desktop` 下 `npm test`（含 `App.test.tsx`）与 `npm run build` 全绿。
   - 如需肉眼确认深浅主题效果，可用 `ui-screenshot` 抓取 `session-view` 检查 Stop 圆形按钮渲染。
