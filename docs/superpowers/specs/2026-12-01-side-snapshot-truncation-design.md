# Side 快照保留工具中间态与友好空历史提示设计

**日期**：2026-12-01  
**关联**：`docs/superpowers/specs/2026-11-30-side-conversation-simplification-design.md` §4.5

## 1. 背景与问题

当前 `/side` 在构造旁支快照时存在两个体验问题：

1. **工具执行中途被过度裁剪，甚至误报空历史**  
   `yi_agent_core::side_context::snapshot_for_side` 在 `forkable_messages` 丢弃末尾未配对 `tool_use` 之后，还调用 `trim_to_clean_assistant_tail` 循环弹出所有尾部的 `Role::User`、`Role::Tool` 以及随之失配的 `Role::Assistant(tool_use)`。
   - 当主会话在连续多轮工具调用中途（尚未产出最终文字回复）打开旁支时，前面已经完成的工具调用与结果被一路全部删掉，旁支看不到刚才工具查到的内容。
   - 当主会话第一轮刚发出用户消息、或正在执行第一批工具调用时，循环裁剪后会把快照裁成空数组，最终返回 `ParentNotStarted` 报错，拒绝打开旁支。

2. **空历史错误文案对终端用户不友好**  
   服务端与运行时目前返回 `"父会话还没有可继承的安全历史"` / `"父会话还没有可继承的历史"` 两套内部术语文案，用户无法理解"父会话"和"可继承的安全历史"的含义，也不知道如何继续。

## 2. 目标与非目标

### 目标

- 只要主会话存在至少一条可继承消息（包括首轮刚发出的 `Role::User`、已完成的多轮工具调用及结果、压缩摘要），均允许打开旁支，只截断掉末尾那次**尚未拿到结果的在途工具调用**（`forkable_messages` 既有职责）。
- 保留截断点之前的所有用户消息、助手回复与已完成工具往返（`assistant(tool_use)` + `tool_result`），并在需要时于旁支内部副本末尾补一条极简助手承接消息，确保首条旁支提问（`Role::User`）入栈后满足 Anthropic / OpenAI 的角色交替与工具配对约束。
- 仅在主会话真正没有任何可保留消息（新建未发消息、刚 `/clear`、或历史里只有孤立未配对 `tool_use`）时返回 `SideErrorReason::ParentNotStarted`。
- 统一所有入口的空历史用户可见错误文案为：
  `当前对话还没有内容，请先发送一条消息后再使用旁支`

### 非目标

- 不改变 `SideErrorReason::ParentNotStarted` 的枚举名、RPC 错误码（`-32032`）和 wire reason 字符串（`"parent_not_started"`）。
- 不改变主会话的 `Session` 内容（快照仍只操作旁支独立副本）。
- 不修改 `yi-agent-llm` 的协议转换层（避免波及主会话请求组装）。
- 承接占位消息仅存在于旁支发送给模型的内部 `Session`，不写入 UI 转录（`SideTranscript` / `SideItem`），也不回写主会话。

## 3. 设计方案

### 3.1 快照装配规则（`yi-agent-core::side_context`）

在 `yi-agent-rs/crates/yi-agent-core/src/side_context.rs` 中调整 `snapshot_for_side(session: &Session)`：

1. **取安全前缀**：调用 `forkable_messages(session)`，仅丢弃末尾未配对的 `Role::Assistant(tool_use)`（即正在执行中的那一次工具调用），保留其之前的所有消息（包括已完成的工具往返与末尾 `Role::User` / `Role::Tool`）。
2. **空历史拦截**：若 `messages.is_empty()`，返回 `Err(SideContextError::EmptyHistory)`。
3. **媒体脱敏**：对副本逐条执行 `sanitize_side_blocks(&mut message.content)`（保持既有规则不变：URL 图片替换占位文本、内联 base64 清除 `path`）。
4. **角色交替桥接（替代 `trim_to_clean_assistant_tail`）**：
   - 检查 `messages.last()` 的角色：
     - 若为 `Role::User` 或 `Role::Tool`（在 Anthropic wire 层二者均映射为 `"user"`），在旁支副本末尾追加一条极简 `Role::Assistant` 桥接消息：
       `pub const SIDE_SNAPSHOT_HANDOFF: &str = "已同步主对话截至此刻的上下文，请提出你的旁问。";`
     - 若已为 `Role::Assistant`（且因为经过 `forkable_messages`，末尾不可能携带未配对 `tool_use`），原样保留，不追加桥接消息。
5. **不变量保证**：
   - `snapshot_for_side` 成功返回的 `messages` 必定非空，且最后一条必定是无 `tool_use` 的 `Role::Assistant`。
   - 随后旁支第一问（`Role::User`）追加进来后，经 Anthropic `role_label`（`User | Tool => "user"`, `Assistant => "assistant"`）映射，相邻两条消息永远不会出现连续 `"user"`，也不会出现孤立 `tool_use`。（该保证只覆盖快照尾部与第一问之间：若主会话内部因中途插话已存在 `[Tool, User]` 相邻（wire 层 `[user, user]`），这一既有形态原样继承——主会话今天本身就是这么发给 provider 的，桥接不负责修复它，也不改变它。）
   - 经 OpenAI Chat Completions / Responses 转换同样合法：若快照原本停在 `Role::Tool`（已配对的 `tool_result`），追加纯文本 `Role::Assistant` 结束该工具回合，再接 `Role::User` 旁问完全符合协议要求。
   - 删除不再使用的 `trim_to_clean_assistant_tail` 与 `has_tool_use`（如无其他调用方）。

### 3.2 统一空历史错误文案

在 `yi-agent-runtime` 定义唯一共享常量，避免三处手写漂移：

- 位置：`yi-agent-rs/crates/yi-agent-runtime/src/side_conversation.rs`
- 常量：
  `pub const PARENT_NOT_STARTED_MESSAGE: &str = "当前对话还没有内容，请先发送一条消息后再使用旁支";`

所有返回"空历史导致 `ParentNotStarted`"的位置全部引用该常量：

1. `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/source.rs`：`SideSourcePublisher::snapshot_with` 中 `messages.is_empty()` 分支（替换原 `"父会话还没有可继承的安全历史"`）。
2. `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/runner.rs`：`SideConversationRunner::new` 中 `snapshot.is_empty()` 与 `snapshot_for_side(...).map_err(...)` 两处分支（替换原 `"父会话还没有可继承的历史"`）。
3. `yi-agent-rs/crates/yi-agent-app-server/src/side_conversation/source.rs`：`cold_source_from_loaded` 中 `loaded.messages.is_empty()` 分支（替换原 `"父会话还没有可继承的安全历史"`）。

注：冷读磁盘失败、配置解析失败、provider 构建失败等其他同样使用 `SideErrorReason::ParentNotStarted` 的异常分支保留各自的诊断原因，不套用"当前对话还没有内容"文案，避免掩盖真实故障。

### 3.3 边界场景逐项核对

| 主会话当前状态 | `forkable_messages` 结果 | `snapshot_for_side` 结果 |
|---|---|---|
| 空会话 / 刚 `/clear` | `[]` | `Err(EmptyHistory)` -> `ParentNotStarted` + 新文案 |
| 仅有孤立 `assistant(tool_use)` | `[]` | `Err(EmptyHistory)` -> `ParentNotStarted` + 新文案 |
| `[user("q1")]`（首轮思考中） | `[user("q1")]` | `[user("q1"), assistant(HANDOFF)]` |
| `[user("q1"), assistant(tool_use(t1))]`（首个工具执行中） | `[user("q1")]` | `[user("q1"), assistant(HANDOFF)]` |
| `[user("q1"), assistant(tool_use(t1)), tool_result(t1), assistant(tool_use(t2))]`（连续工具第 2 步执行中） | `[user("q1"), assistant(tool_use(t1)), tool_result(t1)]` | `[user("q1"), assistant(tool_use(t1)), tool_result(t1), assistant(HANDOFF)]` |
| `[user("q1"), assistant(tool_use(t1)), tool_result(t1)]`（刚拿到工具结果，模型思考下一步） | 原样保留 | 原样 + `assistant(HANDOFF)` |
| `[user("q1"), assistant("a1")]`（正常收尾） | 原样保留 | 原样保留（不加 `HANDOFF`） |
| `[user("q1"), assistant("a1"), user("q2")]`（第二轮思考中） | 原样保留 | 原样 + `assistant(HANDOFF)` |
| `[assistant("[对话摘要]...")]`（压缩后） | 原样保留 | 原样保留（不加 `HANDOFF`） |

### 3.4 全局约束

- 不新增任何 crate 依赖，不改动 `rust-version`。
- 保持 `SideErrorReason::ParentNotStarted` 的 wire string `"parent_not_started"` 与 RPC error code `-32032` 不变。
- 不修改主会话 `Session`（只读克隆后在旁支副本上脱敏与桥接）。
- 提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿。
- 同步更新 `docs/project-management/yi-agent-core.md` 与 `docs/project-management/yi-agent-runtime.md`（若条目数变化则同步 `docs/project-management/README.md`）。

## 4. 测试策略

1. **`yi-agent-core` 单元测试**（`side_context.rs`）：
   - 多轮工具调用中途（末尾有在途 `tool_use`）只截掉在途 `tool_use`，保留此前已配对的 `tool_use` + `tool_result`，并追加 `SIDE_SNAPSHOT_HANDOFF`。
   - 首轮仅 `user` 或 `[user, in-flight tool_use]` 放行，保留首条 `user` 并追加 `SIDE_SNAPSHOT_HANDOFF`，且不修改父 `Session`。
   - 末尾为已配对 `tool_result` 或未回答 `user` 时追加 `SIDE_SNAPSHOT_HANDOFF`，末尾已为无 `tool_use` 的 `assistant` 时不追加。
   - 空历史与仅孤立 `assistant(tool_use)` 仍返回 `Err(SideContextError::EmptyHistory)`。
   - 全形状 Anthropic `wire_role` 角色交替断言（含首轮 `user`、首个工具在途、连续工具中途、末尾 `tool_result`、末尾 `user`、正常 `assistant` 结尾）。
2. **`yi-agent-runtime` 单元测试**（`side_conversation/source.rs`、`side_conversation/tests.rs`、`side_conversation/runner.rs`）：
   - 空历史快照报错时，`error.reason == SideErrorReason::ParentNotStarted` 且 `error.message == PARENT_NOT_STARTED_MESSAGE`。
   - 父会话在工具调用中途（首轮在途 / 多轮在途）时，通过 `SideSourcePublisher::snapshot` -> `SideConversationRunner::new` 能正常建立旁支并携带截至上一次工具结果的上下文。
3. **`yi-agent-app-server` 单元测试**（`side_conversation/source/tests.rs`）：
   - 冷读空历史返回 `SideErrorReason::ParentNotStarted` 且 `error.message == PARENT_NOT_STARTED_MESSAGE`。
