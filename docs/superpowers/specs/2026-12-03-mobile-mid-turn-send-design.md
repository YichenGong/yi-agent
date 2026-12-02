# iOS / 移动端运行中单按钮自适应切换（Stop ↔ Send）设计

## 背景

当前 iOS（通过 Tauri WKWebView 复用 `desktop/src/`，以 `isMobile` 区分平台）在主会话 turn 运行中虽然允许在输入框编辑草稿，但策略层 `sideInputPolicy` 强制返回 `{ action: "stop" }`，且 `MessageInput` 不渲染 Send 按钮。用户必须先点 Stop 打断当前 turn，再重新发送新消息。

实际上，后端 `turn/interject`、relay 透传与移动端的 `Control` 权限、`App.tsx` 的 `send()`（含 `-32012`/`-32013` 方法竞态自愈）均已完整支持运行中纯文本插话，无需改动后端协议。

## 目标与范围

- **目标**：在移动端主会话运行中，当用户输入有效内容时，主动作按钮由 **Stop** 切换为 **Send**，点击后通过现有 `turn/interject` 将消息并入当前 turn；当输入为空时才显示 **Stop**。
- **范围**：仅修改前端策略 `desktop/src/lib/sideCommands.ts`、输入组件 `desktop/src/components/MessageInput.tsx` 及对应单元测试。
- **不改**：
  - 后端协议与 Rust 代码（沿用 `turn/interject` 与 `turn/interrupt`）；
  - 桌面端交互（运行中仍保持 Stop + Send 并排）；
  - 旁支会话（`/btw`）交互（旁支协议不支持插话，运行中仍保持仅 Stop）；
  - 移动端键盘行为（软键盘 Enter 仍只换行，不发送）。

## 设计方案

### 1. 策略层：`desktop/src/lib/sideCommands.ts`

修改 `sideInputPolicy` 中的移动端运行中分支：

```ts
if (input.platform === "mobile" && input.running) {
  // 手机主视图运行中：无有效输入时显示 Stop；有文字或附件时允许走主会话发送（turn/interject）。
  if (input.text.trim() === "" && input.attachmentCount === 0) {
    return { action: "stop" };
  }
}
return { action: "sendMain" };
```

规则总结：
- 旁支命令（`/btw ...`、`/back`、`/close`）仍最先由 `validateSideCommand` 判定，命中时返回 `executeSideCommand` 或 `blocked`。
- 旁支视图（`input.view === "side"`）运行中仍返回 `stop`。
- 移动端主视图运行中：
  - `text.trim() === ""` 且 `attachmentCount === 0`（含纯空格）→ `{ action: "stop" }`；
  - 有非空文本或待发附件 → `{ action: "sendMain" }`。

### 2. 组件层：`desktop/src/components/MessageInput.tsx`

#### 主动作按钮渲染

桌面端（`!isMobile`）保持原样：
- 主会话运行中：Stop 与 Send 并排；
- 旁支运行中：只显示 Stop。

移动端（`isMobile`）始终只渲染**一颗**主动作按钮，按优先级决定：
1. `isSideView && turnActive` → 红色 **Stop**（调用 `onInterrupt`，`disabled={stopDisabled}`）；
2. `hasSideCommand`（`policy.action === "executeSideCommand"`）→ 蓝色 **执行命令**（调用 `handleSendClick`，`disabled={disabled || compacting}`）；
3. `turnActive && policy.action === "stop"` → 红色 **Stop**（调用 `onInterrupt`，`disabled={stopDisabled}`）；
4. 其他情况 → 蓝色 **Send**（调用 `handleSendClick`，`disabled={sendDisabled}`）。

这同时统一了原先手机运行中输入 `/btw` 时 Stop 与「执行命令」并排显示两颗按钮的细节，保证手机工具栏右侧始终只有一颗主动作按钮。

#### Slash 补全弹窗

`textarea` 的 `onChange` 中：
- 原：`setPopupOpen((!turnActive || !isMobile) && /^\/[^\s/]*$/.test(next.trim()))`
- 改：`setPopupOpen((!turnActive || !isSideView) && /^\/[^\s/]*$/.test(next.trim()))`

手机主会话运行中已允许输入发送与 slash 命令，同步放开补全弹窗（仅旁支运行中保持关闭）。

### 3. 边界与错误处理

- **发送成功回落**：点击 Send 发出 `turn/interject` 成功后，草稿被清空（`text === ""`），`policy.action` 立即回到 `"stop"`，按钮自动变回红色 **Stop**。
- **在途态（`sending`）**：`sending` 为真时 Send 按钮置灰防重复提交，回包清空草稿后恢复 Stop。
- **纯空格输入**：`text.trim() === ""` 视为无输入，保持显示 Stop，避免误敲空格隐藏 Stop。
- **运行中附带附件**：`attachmentCount > 0` 时显示 Send，点击后由 `App.tsx` 既有守卫拦截并提示“当前任务进行中，附件需等待结束或先停止后发送”，保留草稿与附件，与桌面端一致。
- **策略拦截（`policy.action === "blocked"`）**：例如无效 `/btw` 语法或命令带附件，显示置灰的 Send 并在输入框上方展示琥珀色 `blockedReason`；删空输入后恢复 Stop。
- **只读（Observe）设备**：受外层 `disabled` 约束，行为不变。

## 测试计划

1. `desktop/src/lib/sideCommands.test.ts`：
   - 手机主视图运行中：空文本 / 纯空格 → `stop`；普通文本 → `sendMain`；普通 slash 命令（如 `/help`）→ `sendMain`；待发附件 → `sendMain`；精确 `/btw` → `executeSideCommand`；旁支视图运行中 → 仍 `stop`。
2. `desktop/src/components/MessageInput.test.tsx`：
   - 手机主会话运行中空输入 → 仅渲染 Stop，不渲染 Send；
   - 手机主会话运行中输入非空文本 → Stop 隐藏、渲染 Send，点击触发 `onSend`，Enter 仍只换行；
   - 手机主会话运行中输入纯空格 → 仍渲染 Stop；
   - 手机主会话运行中清空文本 → Send 变回 Stop；
   - 手机主会话运行中输入 `/btw ...` → 仅渲染「执行命令」，不同时渲染 Stop；
   - 手机旁支运行中输入文本 → 仅渲染 Stop。
3. 验证命令：在 worktree 的 `desktop/` 下运行 `npx vitest run src/lib/sideCommands.test.ts src/components/MessageInput.test.tsx` 及 `npm run build`（或 typecheck）。
