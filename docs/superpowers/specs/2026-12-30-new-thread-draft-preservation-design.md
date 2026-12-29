# 新建会话草稿跨会话切换保留设计

**日期：** 2026-12-30
**状态：** 已实现（单测与集成测试通过：`desktop/src/lib/draftThread.test.ts` 6 项、`desktop/src/hooks/useDraftThreadLifecycle.test.tsx` 30 项、`desktop/src/App.test.tsx` 草稿态 12 项；`npx tsc --noEmit` 0 error；`npx vitest run` 284 文件 / 4672 passed）
**范围：** `desktop`（`desktop/src/lib/draftThread.ts`、`desktop/src/hooks/useDraftThreadLifecycle.ts`、`desktop/src/hooks/useThreadSelection.ts`、`desktop/src/App.tsx` 及对应单测与集成测试）

---

## 1. 背景与问题

当前桌面端点击侧栏「+ 新建会话」（或 `Cmd/Ctrl + N`）后进入客户端内存中的新建会话草稿态（`DraftThread`）。用户在该页面输入几句话（或添加行内链接、拖入待发附件、附带待发引用）后，若临时切到其他已有会话查阅信息（或打开项目看板查看任务），再点击「+ 新建会话」返回时，之前输入的所有内容均已丢失。

根因在两处耦合逻辑：

1. **离开视图即销毁草稿**：`useThreadSelection.selectThread`（`desktop/src/hooks/useThreadSelection.ts:875`）与 `useDraftThreadLifecycle.setKanbanProjectSafe`（`desktop/src/hooks/useDraftThreadLifecycle.ts:244`）调用了 `clearDraftState()`，无条件将 `draftThread` 置为 `null`，并清空 `pending[DRAFT_ATTACHMENT_KEY]` 与 `pendingQuotes[DRAFT_ATTACHMENT_KEY]`。
2. **进入草稿页总是重置**：`useDraftThreadLifecycle.enterDraftThread`（`desktop/src/hooks/useDraftThreadLifecycle.ts:135-173`）每次都构造空文本、空链接的新 `DraftThread`，并清空 `__draft__` 下的待发附件与待发引用。

已有会话在 `ThreadStore` 中已经实现了「切走保留未发草稿、切回原样恢复、发送成功后清空」的体验；新建会话草稿态应当具备一致的交互语义。

---

## 2. 目标与非目标

### 目标

- **同槽位内切走保留、点回恢复**：在新建会话草稿页输入了未发送内容（非空白文本、行内链接、待发附件或待发引用任一非空）后，切换到任意已有会话（无论连切多少条）或打开项目看板，再点击侧栏「+ 新建会话」或按 `Cmd/Ctrl + N` 返回时，原样恢复草稿正文、行内链接、待发附件、待发引用，以及当时选定的 `cwd`、`mode`、`modelRef`、`reasoningEffort`。
- **已在草稿页时不误清**：当前已在新建会话草稿页时，再次点击「+ 新建会话」或按 `Cmd/Ctrl + N`（未显式指定工作区），保留当前草稿内容与附件/引用，不误清。
- **空草稿不抢占默认值**：若用户在新建会话页未输入任何有效内容（文本全空或仅空白，且无链接/附件/引用）就切走，不暂存空草稿；下次进入仍按既有优先级重新解析当前会话 `cwd` 与槽位记忆默认值。
- **保留全部既有清理边界**：
  - 首条消息发送成功（`thread/start` 成功后 `clearDraftState`）彻底清空活动草稿、暂存草稿与 `__draft__` 附件/引用。
  - 切换环境槽位（本机 ↔ 远端 SSH，`useSlotSwitching`）彻底清空活动草稿、暂存草稿与 `__draft__` 附件/引用，避免本机文件路径与远端 `uploadId` 跨槽位泄漏。
  - 从侧栏工作区右键「New thread here」或「+ 添加工作区」（`enterDraftThread(preferredCwd)` 传入非空 `preferredCwd`）显式在指定工作区开新会话时，清空旧草稿与旧附件/引用并以目标工作区初始化空白草稿（保持既有 `App.test.tsx:14024` 契约，避免工作区 A 的附件误带给工作区 B）。
- **已删除工作区优雅降级**：恢复暂存草稿时，若原 `stashed.cwd` 在离开期间已被移出或标记为不存在（`exists === false`），复用 `resolveDraftCwd` 回落到当前有效工作区，但仍保留正文、链接、附件、引用及 `mode`/`modelRef`/`reasoningEffort`。

### 非目标

- **不做 `localStorage` 持久化**：与已有会话在 `ThreadStore` 中的未发送草稿口径一致，新建会话草稿仅存客户端内存，重启应用后不跨进程恢复（避免在 `localStorage` 明文残留用户输入与本机路径）。
- **不在侧栏新增草稿行或角标**：不改动侧栏布局、CSS 或 i18n 文案，仅通过既有「+ 新建会话」入口与 `Cmd/Ctrl + N` 恢复草稿。
- **不改 Rust 后端与 RPC 协议**。

---

## 3. 详细设计

### 3.1 纯判定函数：`hasDraftContent`（`desktop/src/lib/draftThread.ts`）

在 `desktop/src/lib/draftThread.ts` 新增纯函数 `hasDraftContent`，统一定义「草稿是否有值得保留的未发送内容」：

```ts
import type { PendingAttachment } from "./attachmentLimits";
import type { DraftInlineLink } from "./inlineLinks";
import type { PendingQuote } from "./textQuoteAnchor";
import type { ThreadMode } from "./threadPermissionMode";

export function hasDraftContent(
  draft: DraftThread | null,
  attachments: readonly PendingAttachment[] = [],
  quotes: readonly PendingQuote[] = [],
): boolean {
  if (draft !== null && (draft.text.trim().length > 0 || draft.links.length > 0)) {
    return true;
  }
  return attachments.length > 0 || quotes.length > 0;
}
```

判定规则：
- `draft.text.trim().length > 0` → `true`（仅空格/换行不算有效内容，与发送闸门一致）。
- `draft.links.length > 0` → `true`。
- `attachments.length > 0` 或 `quotes.length > 0` → `true`（纯附件或纯引用也可发送，属于有效草稿）。
- 其余情况 → `false`。

### 3.2 分离「离开草稿视图」与「彻底清空草稿」（`desktop/src/hooks/useDraftThreadLifecycle.ts`）

在 `useDraftThreadLifecycle` 内部新增 `stashedDraftRef = useRef<DraftThread | null>(null)`，并在 `UseDraftThreadLifecycleDeps` 中增加两个可选只读输入（默认空数组，保持现有测试夹具向后兼容）：

```ts
  /** 当前草稿待发附件（`pending[DRAFT_ATTACHMENT_KEY]`），用于判断离开时是否暂存草稿。 */
  draftAttachments?: readonly PendingAttachment[];
  /** 当前草稿待发引用（`pendingQuotes[DRAFT_ATTACHMENT_KEY]`），用于判断离开时是否暂存草稿。 */
  draftQuotes?: readonly PendingQuote[];
```

Hook 的三个生命周期动作语义如下：

1. **`clearDraftState()`（彻底销毁）**：
   - 将 `stashedDraftRef.current = null`、`draftThreadRef.current = null`。
   - 调用 `setDraftThread(null)`、`setDraftError(null)`。
   - 清空 `pending[DRAFT_ATTACHMENT_KEY]` 与 `pendingQuotes[DRAFT_ATTACHMENT_KEY]`（若键不存在则原样返回 `prev`，保持引用稳定）。
   - 调用方：`useComposerActions`（首条消息 `thread/start` 成功后）、`useSlotSwitching`（切换环境槽位时）、以及空草稿离开时的内部回退。

2. **`leaveDraftThread()`（离开视图、非空暂存）**：
   - 读取 `const active = draftThreadRef.current;`。
   - **若 `active === null`，直接 `return`**。这一点至关重要：用户从草稿页切到会话 A（此时暂存成功、`draftThreadRef.current` 变为 `null`）后，再从会话 A 切到会话 B 或打开看板，仍会触发 `leaveDraftThread()`；若不早退就会误把已暂存的草稿清掉。
   - 若 `hasDraftContent(active, draftAttachments, draftQuotes)` 为 `true`：
     - `stashedDraftRef.current = active;`
     - `draftThreadRef.current = null;`
     - `setDraftThread(null);`
     - `setDraftError(null);`
     - **不动** `pending[DRAFT_ATTACHMENT_KEY]` 与 `pendingQuotes[DRAFT_ATTACHMENT_KEY]`。
   - 若 `hasDraftContent(...)` 为 `false`：
     - 调用 `clearDraftState()`（不暂存空草稿，并确保无残留错误/附件/引用）。
   - 调用方：`useThreadSelection.selectThread`（经 `onLeaveDraft`）与 `setKanbanProjectSafe(cwd)`（`cwd !== null` 时）。

3. **`enterDraftThread(preferredCwd?: string | null)`（进入/恢复草稿页）**：
   - 公共导航收尾抽取为内部辅助函数 `focusDraftNavigation()`：
     ```ts
     const focusDraftNavigation = (): void => {
       setDraftError(null);
       store.clearSelection();
       sess.setCurrentId(null);
       sideSessionRef.current.closeSide("new-draft");
       sess.setPanelOpen(false);
       trace.controller.close();
       setKanbanProject(null);
     };
     ```
   - 分三条清晰路径：
     - **路径 A：显式指定工作区（`preferredCwd != null`）**（工作区右键「New thread here」/「+ 添加工作区」）：
       - 清空 `stashedDraftRef.current = null`、清空 `pending[DRAFT_ATTACHMENT_KEY]` 与 `pendingQuotes[DRAFT_ATTACHMENT_KEY]`。
       - 按既有规则解析 `cwd` 与 `readNewThreadDefaults(activeSlotRef.current)`，新建空白 `DraftThread` 写入 `draftThreadRef` 与 `setDraftThread`，执行 `focusDraftNavigation()`。
     - **路径 B：通用入口（`preferredCwd == null`）且当前已在草稿态（`draftThreadRef.current !== null`）**：
       - 保留当前 `draftThreadRef.current` 及 `__draft__` 附件/引用不做覆盖，仅执行 `focusDraftNavigation()`。
     - **路径 C：通用入口（`preferredCwd == null`）且存在暂存草稿（`stashedDraftRef.current !== null`）**：
       - 取出 `const stashed = stashedDraftRef.current; stashedDraftRef.current = null;`。
       - 用 `resolveDraftCwd({ preferredCwd: stashed.cwd ?? undefined, currentThreadCwd, rememberedCwd: defaults.cwd ?? undefined, workspaces: sess.workspaces })` 校验并得到恢复后的 `cwd`（原目录仍存在或尚未在列表中则原样保留；若已标记 `exists === false` 或原为 `null` 则按既有回退链降级）。
       - 构造 `const restored: DraftThread = { ...stashed, cwd };`，写入 `draftThreadRef.current = restored` 与 `setDraftThread(restored)`。
       - **不清空** `pending[DRAFT_ATTACHMENT_KEY]` 与 `pendingQuotes[DRAFT_ATTACHMENT_KEY]`。
       - 执行 `focusDraftNavigation()`。
     - **路径 D：通用入口（`preferredCwd == null`）且无活动草稿、无暂存草稿**：
       - 与原有行为完全一致：按 `resolveDraftCwd` 与 `readNewThreadDefaults` 创建新空白 `DraftThread`，清空 `__draft__` 附件与引用，执行 `focusDraftNavigation()`。

### 3.3 调用点接线（`useThreadSelection.ts` 与 `App.tsx`）

1. **`desktop/src/hooks/useThreadSelection.ts`**：
   - 将 `ThreadSelectionDeps` 中的 `onClearDraft?: () => void` 重命名为 `onLeaveDraft?: () => void`（明确语义是「离开草稿视图」，区别于 `useSlotSwitching` 的 `onClearDraft`）。
   - `selectThread` 入口调用 `onLeaveDraft?.()`。
2. **`desktop/src/App.tsx`**：
   - 向 `useDraftThreadLifecycle` 传入：
     - `draftAttachments: pending[DRAFT_ATTACHMENT_KEY]`
     - `draftQuotes: pendingQuotes[DRAFT_ATTACHMENT_KEY]`
   - 解构出 `leaveDraftThread`，作为 `onLeaveDraft: leaveDraftThread` 传给 `useThreadSelection`。
   - `useSlotSwitching` 保持 `onClearDraft: clearDraftState`。
   - `useComposerActions` 保持 `clearDraft: clearDraftState`。

---

## 4. 状态迁移矩阵

| 当前状态 | 用户操作 | 结果 |
|---|---|---|
| 活动草稿（有文本/链接/附件/引用） | 点击已有会话 A | `leaveDraftThread`：暂存 `DraftThread`；`draftThread = null`；保留 `__draft__` 附件/引用 |
| 非草稿态（有暂存草稿） | 从会话 A 切到会话 B 或打开看板 | `leaveDraftThread` 见 `draftThreadRef.current === null` 直接早退；暂存草稿与附件/引用保持不变 |
| 非草稿态（有暂存草稿） | 点击「+ 新建会话」或 `Cmd/Ctrl + N` | `enterDraftThread()` 恢复暂存草稿（校验 `cwd`）并保留附件/引用 |
| 活动草稿（任意内容） | 再次点击「+ 新建会话」或 `Cmd/Ctrl + N` | `enterDraftThread()` 保留活动草稿与附件/引用，不误清 |
| 活动草稿（空内容） | 点击已有会话或打开看板 | `leaveDraftThread` 走 `clearDraftState`，不暂存空草稿；下次进入重新解析默认值与 `cwd` |
| 活动草稿或有暂存草稿 | 工作区右键「New thread here」/ 添加工作区 | `enterDraftThread(preferredCwd)` 清空暂存与旧附件/引用，以指定 `preferredCwd` 初始化新空白草稿 |
| 活动草稿 | 发送首条消息成功（`thread/start` 成功） | `clearDraftState()` 清空活动草稿、暂存草稿与 `__draft__` 附件/引用；下次新建从空白开始 |
| 活动草稿 | 发送首条消息失败（`thread/start` 失败） | 原有回滚保住活动草稿；若随后切去别的会话查资料，`leaveDraftThread` 照常暂存，切回仍可继续发 |
| 活动草稿或有暂存草稿 | 切换环境槽位（local ↔ remote） | `useSlotSwitching` 调 `clearDraftState()` 彻底清空，不跨槽位泄漏 |

---

## 5. 验证计划

1. **`desktop/src/lib/draftThread.test.ts`**（新增）：
   - 覆盖 `hasDraftContent`：`null`、空文本、纯空白文本、非空文本、仅链接、仅附件、仅引用。
2. **`desktop/src/hooks/useDraftThreadLifecycle.test.tsx`**：
   - 新增 `leaveDraftThread` 用例：非空文本/仅附件/仅引用时暂存且保留附件与引用；空草稿时清空且不暂存；`draftThread === null` 时连续调用不覆盖已暂存草稿。
   - 新增 `enterDraftThread` 恢复用例：暂存后无参重入恢复文本/链接/配置/附件/引用；原 `cwd` 已被标为 `exists === false` 时优雅回退 `cwd` 但保留文本与配置；已在草稿态再次无参调用不误清；传入显式 `preferredCwd` 时清暂存与旧附件/引用并开新空白草稿。
   - 更新 `setKanbanProjectSafe` 用例：非空草稿打开看板时暂存而非清空，空草稿打开看板时清空。
   - 验证 `clearDraftState` 同时清空已暂存草稿，保证发送成功与切槽位后下次新建为空白。
3. **`desktop/src/App.test.tsx`**（`describe("App 新建会话草稿态", ...)`）：
   - 端到端验证：点「+ 新建会话」输入多句话并拖入附件 → 切到已有会话查阅 → 打开项目看板 → 再点「+ 新建会话」（以及 `Cmd+N`）返回 → 文本与附件完整恢复；发出首条消息后再点「+ 新建会话」→ 恢复为空白输入框。
   - 确认既有 `re-entering draft (workspace right-click New thread here) clears previous draft attachments` 保持通过。
4. **命令门禁**：
   - `cd desktop && npx vitest run src/lib/draftThread.test.ts src/hooks/useDraftThreadLifecycle.test.tsx src/App.test.tsx`
   - `cd desktop && npx tsc --noEmit`
   - `cd desktop && npm test`
