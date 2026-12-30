# `/persistent` 命令在草稿态、旁支分栏、远端冷会话与 TUI 门控下的行为修复设计

## 1. 背景与问题陈述

在开启 `persistent_mode` 实验开关后，用户在多条高频路径下输入 `/persistent` 会出现「无法发送 / 无反应 / 误报错误」的问题。经全链路代码排查，确认存在以下 4 个具体缺陷：

1. **Desktop 草稿态下 `/persistent`（以及其它 slash 命令）静默失败（最常见）**
   - 点击「新建会话」或进入空会话首页后，客户端处于草稿态（`draftThread !== null`、`store.currentId === null`），尚未向服务端发起 `thread/start`。
   - `desktop/src/hooks/useComposerActions.ts` 的 `onSlashCommand` 在入口处直接判断 `if (!id || !c) return false;`。
   - 用户输入 `/persistent` 回车后，`onSlashCommand` 返回 `false`，既不清空输入框，也不展示任何提示或反馈，观感上表现为「敲 `/persistent` 完全发不出去」。草稿态下的其它 slash 命令也存在同样的静默失败。
2. **Desktop 桌面端打开右侧旁支分栏（`/side`）时，主输入框误拦 `/persistent`**
   - `desktop/src/hooks/useComposerActions.ts` 中 `case "persistent"` 的旁支检查为 `if (sideSessionRef.current.active !== null)`。
   - 桌面端旁支面板（`SideChatPanel`）与主会话分栏并排，拥有独立的 `MessageInput`，其内部输入的 `/persistent` 已由 `desktop/src/lib/sideCommands.ts` 拦截，不会进入主输入框的 `onSlashCommand`。
   - 仅有移动端（`isMobile === true`）的整页旁支视图共享主 `onSlashCommand`。当前判断未限定 `isMobile`，导致桌面端只要右侧开着旁支面板，在主输入框敲 `/persistent` 就会被误报「旁问里不能执行 /persistent」。
3. **Desktop 远端冷会话下执行 `/persistent` 失败**
   - 远端（手机 / 中继）打开一条冷态历史会话（`runtimeState === "cold"`）时，服务端尚未将该会话加载进内存活跃表。
   - `case "persistent"` 直接发起 `thread/setPersistentMode` RPC，未像 `case "clear"` 那样先调用 `ensureRuntimeActiveRef.current(id)` 做轻量激活，导致服务端返回 `-32011 unknown_thread`。
4. **TUI 在 `persistent_mode` 实验开关关闭时敲 `/persistent` 回车误报「未知命令」**
   - 真实 TUI 主循环每次按键后会调用 `sync_command_popup` 更新 `CommandPopup`。当 `persistent_mode` 开关关闭时，`CommandPopup::with_scope_and_flag(scope, false)` 不包含 `persistent`，逐字输入 `/persistent` 后过滤结果为空（`p.selected()` 为 `None`），但弹窗句柄仍为 `Some(p)`。
   - 按 `KeyCode::Enter` 时，`yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs` 命中 `if let Some(p) = popup.as_ref()` 且 `selected` 为 `None`，直接落入 `else` 分支输出 `未知命令: /persistent`，跳过了 `slash_exec.rs` 中已实现的「persistent_mode 实验开关未启用」门控提示。

## 2. 目标与非目标

### 目标
- **目标 1（方案 A：草稿态原生支持 `/persistent`）**：
  - 草稿态下支持 `/persistent`（无参切换、`on`、`off`，大小写与空白容错）。
  - 草稿态开启持久模式后，清空命令输入框，并在底部状态栏展示 `∞ Persistent` 徽章。
  - 首条消息提交（`submitDraftThread`）在 `thread/start`（`newThread`）返回 `newId` 后、`turn/start`（`sendInner`）之前，自动调用 `thread/setPersistentMode({ threadId: newId, enabled: true })` 并同步本地 `store` 状态。
  - 草稿态下 `/persistent` 遇到实验开关关闭或非法参数时，通过 `setDraftError` 展示可见提示；草稿态下输入其它 slash 命令时，也通过 `setDraftError` 明确提示「请先发送一条消息创建会话后再使用 `/{name}`」，不再静默无反应。
  - 遵循原 persistent 模式设计边界：草稿态的 `persistentMode` **仅对当前草稿会话生效**，不写入 `newThreadDefaults`，新进入草稿态时始终初始化为 `false`。
- **目标 2（旁支分栏隔离）**：
  - `useComposerActions.ts` 的 `case "persistent"` 仅在 `isMobile && sideSessionRef.current.active !== null` 时拦截；桌面端右侧旁支面板开启时，主输入框的 `/persistent` 正常作用于主会话。
- **目标 3（远端冷会话激活）**：
  - `useComposerActions.ts` 的 `case "persistent"` 在发 RPC 前检查 `if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id)))`，激活失败时给出明确提示并取消，不再向冷会话裸发 `thread/setPersistentMode`。
- **目标 4（TUI 弹窗空候选回退解析）**：
  - `input_routing.rs` 在 `popup` 为 `Some(p)` 且 `p.selected()` 为 `None` 时，先对 `input.buffer` 按前导 `/` 解析命令名与参数，若 `SlashCommand::from_name` 命中已知命令（如 `SlashCommand::Persistent`），则关闭弹窗、清空输入并转交 `self.execute_slash_command(cmd, args_str, frame)`；仅在真正未知命令时才输出 `未知命令: {text}`。

### 非目标
- 不改变 `thread/start` 的 RPC 协议签名（不新增 `persistentMode` 入参，复用现有 `thread/setPersistentMode`）。
- 不将 `persistentMode` 纳入新会话全局默认记忆（`newThreadDefaults`）。
- 不放开旁支会话或子 Agent 的持久模式。

## 3. 详细设计

### 3.1 Desktop 草稿态 `/persistent` 与其它 slash 提示

1. **数据结构（`desktop/src/lib/draftThread.ts`）**：
   - `DraftThread` 新增可选布尔字段 `persistentMode?: boolean`。
   - `desktop/src/hooks/useDraftThreadLifecycle.ts` 的 `enterDraftThread` 构造新 `DraftThread` 时显式初始化 `persistentMode: false`。
   - `persistNewThreadDefaults` 不持久化 `persistentMode`。

2. **草稿态命令分发（`desktop/src/hooks/useComposerActions.ts` -> `onSlashCommand`）**：
   - 当 `!id` 时：
     - 若 `!draftThread`，维持 `return false`。
     - 若 `name === "persistent"`：
       - 若 `persistentModeFlagEnabled !== true`：`setDraftError(tr("app.persistentFlagOff")); return false;`。
       - 解析 `rawArg = (args ?? "").trim().toLowerCase()`：
         - `""` -> `want = !(draftThread.persistentMode === true)`
         - `"on"` -> `want = true`
         - `"off"` -> `want = false`
         - 其它 -> `setDraftError(tr("app.persistentInvalidArg")); return false;`
       - 合法时：`setDraftError(null); updateDraft?.((d) => ({ ...d, persistentMode: want })); return true;`。
       - 返回 `true` 后，`MessageInput.tsx` 的 `runSlash` 自动调用 `clearSubmittedDraft(text)` 清空输入框。
     - 若 `name !== "persistent"`：
       - `setDraftError(tr("app.draftSlashNeedsMessage", { name })); return false;`。

3. **首条消息建线后同步持久模式（`desktop/src/hooks/useComposerActions.ts` -> `submitDraftThread`）**：
   - 在 `clearDraft?.()` 之前捕获 `const wantPersistent = draftThread.persistentMode === true && persistentModeFlagEnabled === true;`。
   - `newThread(...)` 返回非空 `newId` 并 `clearDraft?.()` 之后、`sendInner(...)` 之前：
     - 若 `wantPersistent` 为 `true`：
       ```ts
       try {
         const r = await c.request<{ enabled?: boolean }>("thread/setPersistentMode", {
           threadId: newId,
           enabled: true,
         });
         const enabled = typeof r?.enabled === "boolean" ? r.enabled : true;
         store.mutateThread(newId, (v) => {
           v.persistentMode = enabled;
           if (!enabled) v.sleeping = null;
         });
       } catch (e) {
         store.mutateSession(newId, (s) => {
           s.notice(tr("app.persistentFailed", { error: formatError(e) }));
         });
       }
       ```
     - 若 `thread/setPersistentMode` 失败，记录 `notice` 提示但不阻断首条消息 `sendInner` 发送，避免丢失用户输入。

4. **草稿态状态栏徽章（`desktop/src/components/MainLayout.tsx`）**：
   - `StatusBar` 的 `persistentBadge` 计算调整为：
     - `sideViewActive` 为真时仍为 `null`；
     - `draftActive` 为真时：若 `draftThread?.persistentMode` 为真则返回 `{ mode: "persistent" }`，否则为 `null`；
     - 非草稿态保持既有逻辑（`sleeping` 优先于 `persistentMode`）。

5. **i18n 文案（`desktop/src/lib/i18n/messages/{zh,en}/shell.ts`）**：
   - 新增两个 key（中英文严格对齐）：
     - `app.persistentNotReady`:
       - zh: `"运行环境尚未就绪，切换持久模式已取消"`
       - en: `"Runtime not ready; persistent mode toggle cancelled"`
     - `app.draftSlashNeedsMessage`:
       - zh: `"请先发送一条消息创建会话后再使用 /{name}"`
       - en: `"Send a message to start the session before using /{name}"`

### 3.2 Desktop 旁支分栏隔离与远端冷会话激活

在 `desktop/src/hooks/useComposerActions.ts` 的 `case "persistent"` 中：
- 旁支判断改为 `if (isMobile && sideSessionRef.current.active !== null)`。
- 在参数校验通过后、调用 `c.request("thread/setPersistentMode", ...)` 前增加远端冷激活门控：
  ```ts
  if (isRemoteClient() && !(await ensureRuntimeActiveRef.current(id))) {
    accepted = false;
    session.notice(tr("app.persistentNotReady"));
    break;
  }
  ```

### 3.3 TUI 补全弹窗空候选时的已知命令回退解析

在 `yi-agent-rs/crates/yi-agent/src/tui/app/input_routing.rs` 的 `KeyCode::Enter`（`popup` 处于 `Some(p)` 分支）中：
- 当 `selected` 为 `None` 时：
  - 解析 `input.buffer`：去掉前导 `/`，按空白拆出首词 `cmd_name` 与剩余参数 `args_str`。
  - 若 `SlashCommand::from_name(cmd_name)` 返回 `Some(cmd)`：
    - `*popup = None;`
    - `input.clear();`
    - `return self.execute_slash_command(cmd, args_str, frame);`
  - 否则保持原有逻辑：取走输入、关闭弹窗并推入 `HistoryCell::Separator { label: Some(format!("未知命令: {}", text)) }`。

## 4. 验证策略

- **Desktop 单元测试**：
  - `desktop/src/hooks/useComposerActions.test.tsx` 覆盖：
    1. 草稿态 `/persistent` 无参切换、`on`、`off`、清错，以及首条消息提交时在 `turn/start` 之前调用 `thread/setPersistentMode(newId, true)` 并写入 `store`。
    2. 草稿态 `/persistent` 在实验开关关闭 / 参数非法时通过 `setDraftError` 提示。
    3. 草稿态其它 slash 命令（如 `/usage`）通过 `setDraftError` 提示 `app.draftSlashNeedsMessage`。
    4. 移动端整页旁支（`isMobile: true`）拒绝 `/persistent`，桌面端右侧旁支分栏（`isMobile: false`）放行主输入框 `/persistent`。
    5. 远端冷会话（`isRemoteClient() === true` + `runtimeState === "cold"`）先调用 `ensureRuntimeActiveRef.current(id)`，返回 `false` 时提示 `app.persistentNotReady` 且不发 RPC，返回 `true` 时正常下发 RPC。
  - `desktop` 全量校验：`cd desktop && npx tsc --noEmit && npx vitest run`（含 i18n key 对齐测试）。
- **TUI 单元测试**：
  - `yi-agent-rs/crates/yi-agent/src/tui/app/tests.rs` 新增按键级回归测试：在 `persistent_flag_gate` 返回 `false` 时，逐字输入 `/persistent` 并在每次按键后调用 `sync_command_popup`（与真实主循环一致，验证 `app.popups.popup.is_some()` 且候选为空），随后按 `KeyCode::Enter`，断言清空输入、关闭弹窗，且历史输出包含实验开关提示而不含 `未知命令`；同时验证真正未知命令 `/nonexistentcmd` 经同样路径仍输出 `未知命令: /nonexistentcmd`。
- **仓库 CI 门禁**：
  - `cd yi-agent-rs && cargo fmt --all && just ci-fast`（合并前后按 `CLAUDE.md` 跑 `just ci`）。
