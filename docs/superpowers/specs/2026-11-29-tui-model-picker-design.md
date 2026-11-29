# TUI `/model` 方向键交互选择器设计

日期：2026-11-29

## 1. 背景与目标

当前 TUI 中，`/model set-default` 和 `/model set-subagent` 已经使用模态弹窗 `ModelPicker`（支持 `Up`/`Down`/`j`/`k`、`Enter`、`Esc`），但裸敲 `/model` 只是在历史区输出一段纯文本清单并提示手动输入 `/model <name>`。模型名较长时手动输入不便。

本次改动目标：
- 裸敲 `/model` 直接打开方向键交互选择器，作为查看模型与切换/管理模型的统一入口面板。
- 交互全程只用上下方向键（兼容 `j`/`k`）+ `Enter` 确认 + `Esc` 取消，不引入额外快捷键记忆负担。
- 完整保留所有命令行带参用法（`/model <name>`、`/model default`、`/model add`、`/model set-default`、`/model set-subagent`）。

## 2. 交互与界面设计

### 2.1 入口与刷新
- 裸敲 `/model`（无参数或仅空白）触发 `KeyOutcome::OpenModelPicker(ModelPickerKind::Session)`，不再向历史区输出纯文本清单。
- 既有 `run_loop` 在按下 `Enter` 且输入首词为 `/model` 时已执行 `model_state.reload_for_session(...)`，打开选择器前自然读取磁盘上最新的 `~/.yi-agent/models.json`。
- 旁支会话（`side_session`）继续拒绝 `/model`，行为不变。

### 2.2 统一面板结构（`ModelPickerKind::Session`）

弹窗标题：`选择模型`

底部提示行：`↑↓ 选择 · Enter 确认 · Esc 取消`

当清单非空时，条目按以下顺序排列：

1. **模型条目区**：按 `catalog.models` 原顺序列出每一条模型。每行展示显示名、精简标识与正交状态标记：
   ```
     claude-sonnet  (anthropic · claude-sonnet-4-6)  [当前] [默认]
     deepseek-chat  (openai · deepseek-chat)  [子 agent]
   ```
   三个标记沿用现有正交判定（可同时命中多个）：
   - `当前`：`current_model_ref` 命中该条目；若 `current_model_ref` 为 `None`，则回落到 `catalog.default_model` 对应的条目。
   - `默认`：`catalog.default_model` 命中该条目。
   - `子 agent`：`catalog.subagent_model` 命中该条目。
2. **恢复默认项**：`（跟随全局默认）`（始终位于模型列表下方，保持列表结构稳定，选中等价于 `/model default`）。
3. **视觉分隔行**（不可选中，不占用 `selected` 索引，渲染为浅色 `── 操作 ──`）：
4. **动作区**：
   - `+ 新增模型`（打开 `ModelWizard`，等价 `/model add`）
   - `设置默认模型...`（切换为 `ModelPickerKind::Default` 子选择器）
   - `设置子 agent 模型...`（切换为 `ModelPickerKind::Subagent` 子选择器）

当清单为空时：
- 不显示模型条目、`（跟随全局默认）`、`设置默认模型...`、`设置子 agent 模型...` 和分隔行。
- 仅显示 `+ 新增模型`，按 `Enter` 直接进入 `ModelWizard`。

### 2.3 光标初始位置与滚动
- 清单非空时，光标预选当前生效模型（先匹配 `current_model_ref`，为 `None` 时匹配 `catalog.default_model`，均未命中时回落第 0 项）。打开后直接按 `Enter` 为幂等操作，不会误切模型。
- 清单为空时，光标落在唯一项 `+ 新增模型`（索引 0）。
- 上下移动夹在 `[0, items.len() - 1]` 边界内，不回绕。
- 渲染时保留可见窗口滚动：将 `items` 映射为渲染行（包含不可选的分隔行）后，计算选中行在渲染行中的位置，确保选中行始终处于可视区域内。

### 2.4 确认与取消行为

在 `Session` 面板内按 `Enter`：
- **模型条目**：通过 `channels.control.try_send(DriverControl::SetModel(Some(name)))` 下发切换。入队成功时更新 `session_ui.current_model_ref = Some(name)`；若通道满或已关闭，不更新 `current_model_ref`，并在历史区写入错误提示分隔条（`模型切换未下发（driver 未就绪），请重试`）。随后关闭选择器。
- **「跟随全局默认」**：通过 `channels.control.try_send(DriverControl::SetModel(None))` 下发清除会话覆盖。入队成功时更新 `session_ui.current_model_ref = None`；失败处理同上。随后关闭选择器。
- **`+ 新增模型`**：关闭选择器，打开 `popup_stack.model_wizard = Some(ModelWizard::new(catalog))` 并清空 `popup_stack.model_probe = None`。
- **`设置默认模型...` / `设置子 agent 模型...`**：原地将 `popup_stack.model_picker` 替换为对应的 `Default` 或 `Subagent` 子选择器，且标记 `return_to_session = true`。

在 `Default` / `Subagent` 子选择器内：
- 按 `Enter`：沿用现有逻辑写盘 `set_default_model` / `set_subagent_model`，成功时调用 `model_state.reload()` 并在历史区输出确认行，关闭弹窗。
- 按 `Esc`：若 `return_to_session == true`，重读 `model_state.catalog()` 并回到 `Session` 面板（而非直接退出，方便误点退回）；若 `return_to_session == false`（由 `/model set-default` 或 `/model set-subagent` 直接进入），直接关闭弹窗。

在 `Session` 面板内按 `Esc`：直接关闭弹窗。

选择器打开期间，沿用现有模态约定：吞掉所有按键（仅响应 `Up`/`Down`/`j`/`k`/`Enter`/`Esc`）与粘贴事件，不泄漏到输入框。

## 3. 代码结构与改动范围

改动收敛在 `yi-agent-rs/crates/yi-agent/src/tui/` 下两个文件：

### 3.1 `yi-agent-rs/crates/yi-agent/src/tui/app.rs`

1. **类型升级**：
   - `ModelPickerKind` 新增 `Session` 变体（`Session` / `Default` / `Subagent`）。
   - 新增 `ModelPickerAction` 枚举：`AddModel`、`OpenSetDefault`、`OpenSetSubagent`。
   - 新增 `PickerItem` 枚举：
     - `Model { name: String, provider: String, model: String, is_default: bool, is_subagent: bool, is_current: bool }`
     - `FollowGlobal`
     - `Action(ModelPickerAction)`
   - `ModelPicker` 结构调整为：
     - `kind: ModelPickerKind`
     - `items: Vec<PickerItem>`
     - `selected: usize`
     - `return_to_session: bool`
   - 替换原有的 `entries: Vec<String>` 与哨兵字符串 `FOLLOW_GLOBAL_LABEL` 比较逻辑；`Default` 与 `Subagent` 同步使用 `PickerItem`，统一表示层。
   - 新增 `ModelPicker::new_session(catalog, current_model_ref)` 与 `ModelPicker::new_subpicker(kind, catalog, return_to_session)`（保留 `ModelPicker::new(kind, catalog)` 或直接用于 `Default`/`Subagent`）。

2. **命令分发**：
   - `execute_slash_command` 中 `SlashCommand::Model` 分支：当 `args.as_deref().map(str::trim).filter(|a| !a.is_empty())` 为 `None` 时，返回 `KeyOutcome::OpenModelPicker(ModelPickerKind::Session)`。
   - `KeyOutcome::OpenModelPicker(kind)` 在 `run_loop` 中按 `kind` 构造 `ModelPicker`（`Session` 传入 `session_ui.current_model_ref.as_deref()`，`Default`/`Subagent` 传 `return_to_session = false`）。
   - `handle_model_command` 仍保留用于带参切换（`<name>`、`default`、未知模型名校验），以及 `render_model_list` 若不再被生产路径调用则清理或仅在需要处移除，避免死代码告警。

3. **模态按键处理**：
   - `InterceptContext` 增加 `session_ui: &mut SessionUi`。
   - `handle_key_intercepts` 中的 `popup_stack.model_picker` 分支根据 `picker.kind` 与选中的 `PickerItem` 执行上述分派逻辑。
   - 复用统一的 `dispatch_session_model_switch` 辅助函数（`try_send` + 成功更新 `session_ui.current_model_ref` + 失败写历史提示）。

4. **弹窗渲染**：
   - `render_model_picker` 根据 `picker.kind` 设置标题（`Session` → `选择模型`，`Default` → `选择默认模型`，`Subagent` → `选择子 agent 模型`）。
   - 弹窗宽度适当放宽（如 `area.width.saturating_sub(4).clamp(44, 76).min(area.width)`），以容纳 `name  (provider · model)  [当前] [默认]`；过长行由 ratatui `Paragraph` 自动裁切不换行或按宽度截断，避免一行折成多行破坏滚动高度计算。
   - 将 `items` 展开为显示行列表（在最后一个非 `Action` 项与第一个 `Action` 项之间插入不可选分隔行 `── 操作 ──`），并记录选中项对应的显示行下标，再基于显示行下标计算滚动窗口 `start..start+visible`。

### 3.2 `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`

- 更新 `SlashCommand::Model` 的简短描述为 `"选择或管理模型"`（或 `"打开模型选择器 / 切换模型"`），保持与新行为一致。

## 4. 错误处理与边界情况

- **空清单**：只展示 `+ 新增模型`，不会触发空的 `SetModel` 或空写盘。
- **通道满 / driver 退出**：使用 `try_send` 避免阻塞按键循环；失败时不修改 `session_ui.current_model_ref`，并在历史区输出明确提示。
- **终端窄屏 / 矮屏**：宽度与高度均 `.min(area.width)` / `.min(area.height)` 兜底；条目按单行渲染（截断超宽文本），保证可视行数计算精确、滚动不偏移。
- **超长模型列表**：支持上下滚动，且插入分隔行后滚动索引基于实际渲染行计算，选中项始终可见。
- **粘贴事件**：`popup_stack.model_picker.is_some()` 继续吞掉 `Event::Paste`，防止密钥或文本落入聊天草稿。

## 5. 测试计划

在 `yi-agent-rs/crates/yi-agent/src/tui/app.rs` 的测试模块中覆盖：

1. **入口切换**：裸 `/model` 触发 `KeyOutcome::OpenModelPicker(ModelPickerKind::Session)`；带参 `/model <name>`、`/model default`、`/model add`、`/model set-default`、`/model set-subagent` 行为不变。
2. **初始预选**：
   - 有 `current_model_ref` 时预选该模型。
   - 无 `current_model_ref` 时预选 `catalog.default_model`。
   - 清单为空时仅包含 `+ 新增模型` 且预选索引 0。
3. **会话模型切换**：
   - 选模型条目按 `Enter` 下发 `DriverControl::SetModel(Some(name))`，同步更新 `session_ui.current_model_ref` 并关闭弹窗。
   - 选「跟随全局默认」下发 `DriverControl::SetModel(None)`，清空 `session_ui.current_model_ref` 并关闭弹窗。
   - control channel 满/关闭时，不更新 `session_ui.current_model_ref` 且在历史区写入错误提示。
4. **动作流转**：
   - 选 `+ 新增模型` 关闭选择器并打开 `model_wizard`。
   - 选 `设置默认模型...` / `设置子 agent 模型...` 切入对应子选择器；按 `Esc` 返回 `Session` 面板；按 `Enter` 写盘、reload 并关闭。
   - 直接通过 `/model set-default` 打开的子选择器按 `Esc` 直接关闭，不返回 `Session`。
5. **渲染与滚动**：
   - 验证 `当前` / `默认` / `子 agent` 正交标记与 `── 操作 ──` 分隔行渲染正确。
   - 验证超过可视高度的列表向下移动至动作项时，选中行始终在渲染缓冲中可见。
