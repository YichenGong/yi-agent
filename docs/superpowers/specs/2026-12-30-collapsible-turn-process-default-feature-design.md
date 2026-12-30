# 折叠执行过程（Collapsible Turn Process）转正为默认功能与摘要分隔符设计

日期：2026-12-30

## 1. 背景与目标

对话流中的「可折叠执行过程」（`TurnProcessFold`）此前作为 dev-only 实验功能登记在 `yi-agent-flags` 注册表中（键名 `collapsible_turn_process`，默认 `false`，`build_kind != "dev"` 硬闸恒关）。目前该能力已完成核心折叠状态机、底部收起按钮与视口保位、长会话空白区修复、内联轻量化 UI 与折叠条上方留白等全部迭代，具备在正式版（`release`）与开发版（`dev`）默认常开的条件。

此外，当前 `TurnProcessFold` 标题栏中耗时文案与工具调用计数之间仅靠 flex `gap-1.5` 留白，例如 `已完成开发工作 · 耗时 2 分 51 秒 32 次工具调用`，视觉上「2 分 51 秒」与「32 次工具调用」粘连，需要补上与其他字段一致的中点分隔符 `·`（即 `已完成开发工作 · 耗时 2 分 51 秒 · 32 次工具调用`）。

本次改造参照 `side_conversation`（2026-12-02）与 `session_messaging`（2026-12-29）的毕业范式，目标如下：

1. **移除全局实验开关**：将 `collapsible_turn_process` 从 `yi-agent-flags` 注册表删除，开发版设置页「实验功能」Tab 自动不再出现该勾选项。
2. **正式版与开发版同等默认常开，不留设置开关**：移除桌面端 `App.tsx`、`handshakeRecovery.ts`、`MainLayout.tsx` 中围绕 `collapsible_turn_process` 的开关状态、`touchedRef`、远端握手附加本地 `flags/list` RPC 与 `flagsCall` 回灌；主对话流 `<ChatView>` 恒定开启 `collapsibleTurnProcess`，不在设置页（通用/特色功能）或 `preferences.json` 新增替代开关。
3. **保留旁支对话平铺边界**：保留 `ChatView` 的 `collapsibleTurnProcess?: boolean` 属性（默认 `false`），`MainLayout.tsx` 仅向主对话流 `<ChatView>` 传入 `collapsibleTurnProcess`，旁支 `SideChatPanel` 保持不传（继续平铺渲染）。
4. **耗时与工具调用计数之间增加 `·` 分隔符**：在 `TurnProcessFold.tsx` 中，当工具调用副标签 `showStepsMeta` 渲染时，在标题文本与 `[data-turn-process-steps]` 之间渲染独立的 `·` 分隔节点，覆盖已完成（有耗时）、进行中（有计时 / 无计时）以及中英文全部形态。
5. **清理残留「实验功能」注释与同步进度文档**：清理前端源码中过时的 experimental/实验开关注释，并同步更新 `docs/project-management/` 文档。

## 2. 前置依赖

本设计依赖当前看板运行中的前置卡片：

- `2026-12-30-turn-process-fold-top-spacing-design-2026-12-30-turn-process-fold-top-spacing`（调整 `TurnProcessFold` 外壳上边距为 `mt-6 mb-1` 并更新 `TurnProcessFold.test.tsx` 与浏览器视觉夹具）。

两者都会修改 `desktop/src/components/TurnProcessFold.tsx` 与 `desktop/src/components/TurnProcessFold.test.tsx`，看板入队时通过 `--depends-on 2026-12-30-turn-process-fold-top-spacing-design-2026-12-30-turn-process-fold-top-spacing` 确保该前置卡片先合入 `main`。

## 3. 非目标

- 不在设置页（「通用」「特色功能」）或 `preferences.json` 中为折叠执行过程新增开关。
- 不删除 `ChatView` 内部的平铺渲染路径（`SideChatPanel` 与既有平铺测试仍使用该路径）。
- 不修改其他实验开关（`lead_agent`、`remote_ssh`、`persistent_mode`、`auto_resume_on_restart`）及 `yi-agent-flags` 的 `build_kind == "dev"` 硬闸机制。
- 不修改 `TurnProcessFold` 的外壳上边距（由前置卡设为 `mt-6 mb-1`）、折叠状态机、底部收起按钮与滚动保位、以及「不输出 `data-item-id` / `data-item-index` / `data-transcript-region`」DOM 契约。

## 4. 详细设计

### 4.1 `yi-agent-flags`：从实验注册表毕业

修改 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`：

- 删除 `pub const COLLAPSIBLE_TURN_PROCESS_FLAG: &str = "collapsible_turn_process";` 及 `REGISTRY` 中对应的 `FlagDef` 条目。
- 在 `tests::graduated_flags_are_not_re_registered` 中新增一条防回归守护：
  ```rust
  (
      "collapsible_turn_process",
      "graduated on 2026-12-30 to a default feature (always on in desktop main chat in release and dev)",
  ),
  ```
- 从 `tests::registered_flags_carry_complete_metadata` 的 `expected` 数组中移除 `("collapsible_turn_process", COLLAPSIBLE_TURN_PROCESS_FLAG)`。
- 兼容行为：后端 `flags/list` 由 `REGISTRY` 动态生成，因此设置页「实验功能」自动不再出现该项；用户 `~/.yi-agent/flags.json` 中残留的 `"collapsible_turn_process"` 键在 `yi-agent-flags` 读时会被自动忽略，不报错也不影响启动。

### 4.2 桌面端移除开关接线，主对话流默认开启

1. **`desktop/src/hooks/handshakeRecovery.ts`**：
   - 从 `HandshakeDeps` 接口与解构参数中删除 `setCollapsibleTurnProcessEnabled` 与 `collapsibleTurnProcessTouchedRef`。
   - 删除 `flagsP` 中对 `collapsible_turn_process` 的读取，以及当活动槽位为远端时额外向 `globalReader` 发 `flags/list` 的 `localIsActive` / `localFlagsP` 逻辑（`flags/list` 只需向当前活动槽位发一次，用于 `lead_agent` 与 `persistent_mode`）。
   - 更新握手注释，注明 `collapsible_turn_process` 已于 2026-12-30 转正为默认功能，不再经 `flags/list` 门控。
2. **`desktop/src/App.tsx`**：
   - 删除 `collapsibleTurnProcessEnabled` state、`collapsibleTurnProcessTouchedRef` ref。
   - 删除 `flagsCall` 写后重读中对 `collapsible_turn_process` 的回灌代码，补一句简短注释说明已转正为默认功能（与 `kanban` / `side_conversation` 同口径）。
   - 删除传给 `handshakeRecovery` 与 `<MainLayout>` 的相关 props。
3. **`desktop/src/components/MainLayout.tsx`**：
   - 从 `MainLayoutProps` 及解构中删除 `collapsibleTurnProcessEnabled`。
   - 主对话流 `<ChatView>` 直接传入 `collapsibleTurnProcess`（即 `true`），更新注释去掉实验 flag 表述；旁支 `SideChatPanel.tsx` 的 `<ChatView>` 保持不传（默认 `false`，保持平铺）。
4. **残留注释收敛**：
   - `desktop/src/components/TurnProcessFold.tsx`：移除顶部注释中的 `（experimental \`collapsible_turn_process\`）`。
   - `desktop/src/components/ChatView.tsx`：更新 `collapsibleTurnProcess` prop 与折叠区段注释，去掉「实验开关」「实验模式」表述，说明主对话流默认启用、旁支保持平铺。
   - `desktop/src/lib/turnProcessGroup.ts`：更新顶部注释，去掉 `（\`collapsible_turn_process\` 实验开关）`。
   - `desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts`：更新分节注释，去掉 `experimental \`collapsible_turn_process\``。

### 4.3 `TurnProcessFold` 耗时与工具调用数之间增加 `·` 分隔符

修改 `desktop/src/components/TurnProcessFold.tsx` 顶部切换按钮区域：

```tsx
        <span className="min-w-0 truncate">{title}</span>
        {showStepsMeta && (
          <>
            <span
              aria-hidden="true"
              data-turn-process-meta-sep=""
              className="shrink-0 text-fg-faint"
            >
              ·
            </span>
            <span
              data-turn-process-steps=""
              className="shrink-0 text-base text-fg-faint transition-colors group-hover:text-fg"
            >
              {stepsMeta}
            </span>
          </>
        )}
```

设计要点：

- 仅当 `showStepsMeta` 为 `true`（即 `toolCallCount > 0` 且标题未降级为纯步数兜底）时渲染 `·`，不会在无工具调用或步数兜底标题后留下孤立分隔符。
- 独立节点带 `aria-hidden="true"` 与 `data-turn-process-meta-sep=""`，既避免屏幕阅读器冗余播报，也保持 `[data-turn-process-steps]` 的 `textContent` 纯净（仍为 `"3 次工具调用"` / `"3 tool calls"`），不破坏既有 DOM 查询语义。
- 与按钮外层 `gap-1.5` 配合，在以下全部形态下视觉一致：
  - 已完成（中文）：`已完成开发工作 · 耗时 2 分 51 秒 · 32 次工具调用`
  - 已完成（英文）：`Work completed · 2m 51s · 32 tool calls`
  - 进行中（有计时）：`正在执行 · 已耗时 5 秒 · 3 次工具调用` / `Working · 5s · 3 tool calls`
  - 进行中（无计时）：`正在执行 · 3 次工具调用` / `Working · 3 tool calls`

### 4.4 测试适配与回归防线

1. **`yi-agent-rs/crates/yi-agent-flags/src/registry.rs`**：
   - `graduated_flags_are_not_re_registered` 包含 `"collapsible_turn_process"`；
   - `registered_flags_carry_complete_metadata` 移除该项。
2. **`desktop/src/hooks/handshakeRecovery.test.ts`**：
   - 移除 `setCollapsibleTurnProcessEnabled` / `collapsibleTurnProcessTouchedRef` 桩与旧的 `collapsible_turn_process` 消费测试；
   - 更新「活动槽位为远端时的 `flags/list`」用例，断言握手仅向活动槽位发 1 次 `flags/list`，不再向本地 `globalReader` 额外发 `flags/list`（即使 `flags` 中带有残留的 `collapsible_turn_process` 键也不消费）。
3. **`desktop/src/components/TurnProcessFold.test.tsx`**：
   - 断言已完成有耗时且 `toolCallCount > 0` 时存在 `[data-turn-process-meta-sep]` 且文本为 `·`；
   - 断言进行中且 `toolCallCount > 0` 时存在 `[data-turn-process-meta-sep]` 且文本为 `·`；
   - 断言 `toolCallCount === 0` 或标题降级为步数兜底时 `[data-turn-process-meta-sep]` 不存在（`null`）。
4. **`desktop/src/App.test.tsx`**：
   - 移除 test harness 中的 `collapsibleFlagEnabled` 与 mock `flags/list` / `flags/set` 中的 `collapsible_turn_process` 条目；
   - 将原 `describe("App collapsible_turn_process 实验开关")` 改写为验证主对话流**默认开启**可折叠执行过程（无需任何 flag，已完成带过程项的回合自动折叠，点击展开可见过程项，且设置页「实验功能」中不再出现 `collapsible_turn_process`）；
   - 运行完整 `App.test.tsx`，若既有其他用例因主对话流默认折叠已完成回合的过程项而需要适配（例如此前在 `collapsibleFlagEnabled: false` 下直接查找已完成回合里的 `thinking`/`toolCall` 节点），逐条核对并按默认折叠语义修正。
5. **项目进度文档**：
   - 同一分支内更新 `docs/project-management/yi-agent-flags.md`、`docs/project-management/desktop.md`、`docs/project-management/README.md`。

## 5. 边界场景矩阵

| 场景 | 预期行为 |
|---|---|
| 正式版（`release`）或开发版（`dev`）打开主对话流 | 无需配置任何实验开关，默认启用可折叠执行过程（进行中展开、完成后自动折叠并展示耗时） |
| 旁支对话（`SideChatPanel`） | 保持平铺渲染，不折叠 |
| 开发版「设置 → 实验功能」 | 不再出现 `collapsible_turn_process` 开关；正式版仍无「实验功能」Tab |
| 既有用户 `~/.yi-agent/flags.json` 残留 `"collapsible_turn_process": true/false` | `yi-agent-flags` 读时自动忽略，不报错、不阻断启动 |
| 连接远端项目进行握手 | 握手仅向当前活动槽位发 1 次 `flags/list`，不再为 `collapsible_turn_process` 额外问本机槽位 |
| 已完成且有耗时 + `toolCallCount > 0` | 展示 `已完成开发工作 · 耗时 X · N 次工具调用`（英文 `Work completed · X · N tool calls`） |
| 进行中 + `toolCallCount > 0` | 展示 `正在执行 · 已耗时 X · N 次工具调用`（无计时源时为 `正在执行 · N 次工具调用`） |
| `toolCallCount === 0` 或旧历史无耗时降级为纯步数标题 | 不渲染 `[data-turn-process-meta-sep]` 和 `[data-turn-process-steps]`，无孤立 `·` |

## 6. 验证策略

- Rust 侧（在 `yi-agent-rs/` 下）：
  - `cargo nextest run --all-features -p yi-agent-flags`
  - `cargo fmt --all` 与 `just ci-fast`
  - 合并前完整 `just ci` 全绿
- 桌面端（在 `desktop/` 下）：
  - `npx tsc --noEmit`
  - `npx vitest run src/components/TurnProcessFold.test.tsx src/components/ChatView.test.tsx src/hooks/handshakeRecovery.test.ts src/App.test.tsx`
  - `npm test` 与 `npm run build`
  - 视觉验收：使用 `ui-screenshot` skill 运行 `cd desktop && npm run shot -- --page turn-process-fold` 检查浅色/深色主题下 `·` 分隔符与上方留白渲染效果（提醒：headless Chrome 截图不能替代 WKWebView 原生验收）
