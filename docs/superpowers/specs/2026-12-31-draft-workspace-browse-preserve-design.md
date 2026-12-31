# 添加工作区时保留草稿输入内容设计（Preserve Draft Content on Workspace Browse）

日期：2026-12-31
状态：已确认

## 1. 背景与根因

首次使用桌面端且尚未选择工作目录时，用户进入新建会话草稿页（`draftThread.cwd === null`）后可以在输入框中直接输入很长的指令。此时输入框上方显示「选择工作区…」，侧栏显示「选择一个目录开始」与「添加工作区」入口。如果用户通过侧栏「添加工作区」按钮或快捷键（`Cmd+O`）选择工作目录，选好目录后刚刚输入的长指令（以及行内链接、待发附件与待发引用）会直接消失。

### 根因定位

当前桌面端草稿态有三条选择工作目录的路径：

1. **直接点击发送 / 按 Enter**（`desktop/src/hooks/useComposerActions.ts:734-739`）：检测到 `draftThread.cwd === null` 时调用 `ensureDraftCwd()` 弹出目录选择器，选中后直接使用该目录执行 `thread/start` 与 `turn/start`，取消则原样保留草稿。此路径**不会**丢失内容。
2. **点击输入框上方 `WorkspaceBubble` →「浏览其他文件夹…」**（`desktop/src/components/WorkspaceBubble.tsx:141-147` → `desktop/src/hooks/useDraftThreadLifecycle.ts:297-302` 的 `browseDraftWorkspace`）：调用 `ensureDraftCwdRef.current()` 拿到路径后执行 `changeDraftWorkspace(picked)`，仅更新 `cwd` 并写入默认值记忆。此路径**不会**丢失内容。
3. **点击侧栏「添加工作区」按钮或按打开工作区快捷键（`Cmd+O`）**（`desktop/src/components/ThreadSidebar.tsx:2176-2182`、`desktop/src/App.tsx:2726` → `onBrowse`）：
   - 本机 Tauri 路径（`desktop/src/hooks/useThreadMutations.ts:406-412`）与远端/浏览器路径（`desktop/src/hooks/useThreadMutations.ts:491-503`，因并非由 `ensureDraftCwd` 打开，`pendingDirPickRef.current` 为 `null`）在选完目录并完成 `workspace/add` 后，均调用 `onEnterDraft(dir)`，即 `enterDraftThread(dir)`。
   - `desktop/src/hooks/useDraftThreadLifecycle.ts:196-245` 中的 `enterDraftThread(preferredCwd)` 把「工作区右键 `New thread here`」和「侧栏 `+ 添加工作区` / 快捷键打开目录」混为同一条 `explicitWorkspace = preferredCwd != null` 分支：直接跳过保留当前草稿与恢复暂存草稿的判断，构造一个 `text: ""`、`links: []`、`persistentMode: false` 的全新空白草稿覆盖 `draftThread`，并调用 `clearDraftBuckets()` 清空 `pending["__draft__"]` 与 `pendingQuotes["__draft__"]`。
   - 此外，`enterDraftThread(dir)` 未调用 `patchNewThreadDefaults(activeSlotRef.current, { cwd: dir })`，与 `changeDraftWorkspace` 的工作区记忆行为也不一致。

## 2. 目标与非目标

### 目标

- 拆分「添加/浏览工作区」与「在指定工作区另起空白新会话」两个语义，使通过侧栏「添加工作区」按钮或快捷键 `Cmd+O`（含本机原生目录选择器与远端/浏览器 `RemoteDirPicker`）选择工作目录时：
  - **活动草稿态（`draftThreadRef.current !== null`）**：无论草稿当前 `cwd` 为 `null` 还是已有其他工作区，均只将新目录绑定到当前草稿并写入当前槽位的工作区默认记忆（`patchNewThreadDefaults`），完整保留 `text`、`links`、`mode`、`modelRef`、`reasoningEffort`、`persistentMode`、待发附件（`pending["__draft__"]`）与待发引用（`pendingQuotes["__draft__"]`），并清除 `draftError`。
  - **非活动草稿态，但存在尚未绑定工作区的暂存草稿（`stashedDraftRef.current !== null && stashedDraftRef.current.cwd === null`）**：恢复该暂存草稿并绑定新目录、写入工作区默认记忆，保留其文本、链接、附件、引用与草稿配置。
  - **其他非草稿态（当前在已有会话、看板或空态，且不存在 `cwd === null` 的暂存草稿）**：记住新目录并进入以该目录为目标的新空白草稿（保持既有行为，不把此前已绑定其他工作区的暂存草稿错误搬到新打开的目录）。
- 严格保持既有不变量不变：
  - 工作区右键「New thread here」（`onNew(workspace)` → `enterDraftThread(workspace)`）仍明确开启该工作区的空白新草稿并清空旧草稿与 `__draft__` 附件/引用。
  - 侧栏「+ 新建会话」/ `Cmd+N`（`onNew()` → `enterDraftThread()`）行为不变。
  - `WorkspaceBubble` 浏览/切换与直接发送补 `cwd` 的行为不变。
  - 目录选择取消或 `workspace/add` 失败时，不改动草稿内容。
- 补齐 hook 单元测试与 `App` 级集成测试，防止回归。

### 非目标

- **不**修改首次启动空态（尚未进入草稿态时）输入框的 `disabled` 条件（`MainLayout.tsx:816`）。
- **不**修改 `MessageInput`、`WorkspaceBubble`、`RemoteDirPicker` 组件 UI 或 i18n 文案。
- **不**修改 Rust 后端或 RPC 协议。

## 3. 详细设计

### 3.1 `useDraftThreadLifecycle` 新增 `adoptBrowsedWorkspace`（`desktop/src/hooks/useDraftThreadLifecycle.ts`）

保持 `enterDraftThread` 签名与全部既有行为不变，新增并导出 `adoptBrowsedWorkspace(cwd: string): void`：

```ts
  /**
   * 侧栏「添加工作区」或快捷键打开目录选定 `cwd` 后的草稿落位：
   * - 当前已在草稿态：就地回填/切换 `cwd` 并记忆，完整保留正文、链接、附件、引用与草稿选项；
   * - 当前不在草稿态，但有未绑定工作区（`cwd === null`）的暂存草稿：恢复该草稿并回填 `cwd`；
   * - 其余场景（已有会话/看板/空态且无无目录暂存草稿）：记忆 `cwd` 并按既有路径进入该目录的空白草稿。
   */
  const adoptBrowsedWorkspace = (cwd: string): void => {
    if (draftThreadRef.current !== null) {
      changeDraftWorkspace(cwd);
      focusDraftNavigation();
      return;
    }
    const stashed = stashedDraftRef.current;
    if (stashed !== null && stashed.cwd === null) {
      stashedDraftRef.current = null;
      patchNewThreadDefaults(activeSlotRef.current, { cwd });
      const restored: DraftThread = { ...stashed, cwd };
      draftThreadRef.current = restored;
      setDraftThread(restored);
      focusDraftNavigation();
      return;
    }
    patchNewThreadDefaults(activeSlotRef.current, { cwd });
    enterDraftThread(cwd);
  };
```

关键边界说明：
- **分支 1（活动草稿态）**：`changeDraftWorkspace(cwd)` 内部先调用 `patchNewThreadDefaults(activeSlotRef.current, { cwd })`，再用 `updateDraft((d) => ({ ...d, cwd: cwd ?? d.cwd }))` 同步更新 `draftThreadRef.current` 与 React state；不触碰 `pending` / `pendingQuotes`；随后 `focusDraftNavigation()` 清除可能存在的 `draftError` 并确保草稿视图聚焦。
- **分支 2（无目录暂存草稿）**：当用户在 `cwd === null` 的草稿中输入内容后短暂切走（例如切去已有会话再点侧栏「添加工作区」），`leaveDraftThread()` 已将该草稿存入 `stashedDraftRef.current` 且保留 `__draft__` 桶。此时选定目录应恢复该草稿并补填 `cwd`，而非丢弃。
- **分支 3（其他非草稿态）**：先 `patchNewThreadDefaults(activeSlotRef.current, { cwd })` 再 `enterDraftThread(cwd)`，使新打开的目录在下次新建会话时也能被记住，同时保留「若存在已绑定旧目录 `/w` 的暂存草稿，打开新目录 `/other` 时不把 `/w` 的草稿串入 `/other`」的语义。
- 同时更新 `enterDraftThread` 顶部注释（`:189-190`），明确 `preferredCwd` 对应「工作区右键 `New thread here`」，不再将「`+ 添加工作区`」归入其中。

### 3.2 `useThreadMutations` 新增 `onWorkspaceBrowsed` 回调（`desktop/src/hooks/useThreadMutations.ts`）

1. 在 `UseThreadMutationsDeps` 中新增可选回调：
   ```ts
   /**
    * 「添加工作区 / 打开目录」选定路径后的落位回调（`App` 的 `adoptBrowsedWorkspace`）。
    *
    * 与 `onEnterDraft`（明确新建空白草稿）分离：若当前处于草稿态（尤其是未选工作区时
    * 已输入长文本/附件），应原地补填 `cwd` 而不清空草稿。未注入时回退到 `onEnterDraft`。
    */
   onWorkspaceBrowsed?: (cwd: string) => void;
   ```
2. 在 `onBrowse`（本机 Tauri 路径，`:406-414`）与 `selectRemoteDir`（远端/浏览器路径，`:494-505`，`pendingDirPickRef.current === null` 分支）中，优先调用 `onWorkspaceBrowsed`：
   ```ts
   if (onWorkspaceBrowsed) {
     onWorkspaceBrowsed(dir);
     return;
   }
   if (onEnterDraft) {
     onEnterDraft(dir);
     return;
   }
   ```
3. `onNew(cwd?)`（`:435-447`）保持原样，继续仅调用 `onEnterDraft(cwd ?? undefined)`，保证右键「New thread here」契约不受影响。

### 3.3 `App.tsx` 接线（`desktop/src/App.tsx`）

1. 从 `useDraftThreadLifecycle(...)` 解构新增的 `adoptBrowsedWorkspace`（`:1597-1610`）。
2. 在 `useThreadMutations({...})`（`:1975-2011`）中传入 `onWorkspaceBrowsed: adoptBrowsedWorkspace`。

## 4. 测试与验证方案

1. **Hook 单元测试（`desktop/src/hooks/useDraftThreadLifecycle.test.tsx`）**：
   - 活动草稿 `cwd === null` 且含长文本、行内链接、待发附件、待发引用、`persistentMode: true` 与 `draftError` 时，调用 `adoptBrowsedWorkspace("/picked")` 后：`cwd` 变为 `"/picked"`，上述全部草稿字段与附件/引用原样保留，`draftError` 被清为 `null`，且当前槽位默认 `cwd` 记住为 `"/picked"`。
   - 活动草稿已有 `cwd: "/old"` 且含正文与附件时，调用 `adoptBrowsedWorkspace("/new")` 后：`cwd` 切换为 `"/new"`，正文与附件保留。
   - 存在 `cwd === null` 的暂存草稿时，调用 `adoptBrowsedWorkspace("/picked")` 恢复该暂存草稿并绑定 `cwd: "/picked"`，附件保留。
   - 存在 `cwd: "/w"` 的暂存草稿时，调用 `adoptBrowsedWorkspace("/other")` 丢弃旧暂存草稿并以 `"/other"` 开空白草稿（不串项目）。
   - 无活动/暂存草稿时，调用 `adoptBrowsedWorkspace("/picked")` 进入 `cwd: "/picked"` 的空白草稿并记住默认 `cwd`。
2. **Hook 单元测试（`desktop/src/hooks/useThreadMutations.test.tsx`）**：
   - `onBrowse` 本机选中目录时，注入 `onWorkspaceBrowsed` 后优先调用 `onWorkspaceBrowsed("/picked")` 且不调用 `onEnterDraft`；未注入时回退 `onEnterDraft("/picked")`。
   - `selectRemoteDir` 在非 `ensureDraftCwd` 等待态下选中远端目录时，优先调用 `onWorkspaceBrowsed("/remote/dir")` 且不调用 `onEnterDraft`。
   - `onNew("/w")` 仍只调用 `onEnterDraft("/w")`，不调用 `onWorkspaceBrowsed`。
3. **应用集成测试（`desktop/src/App.test.tsx`）**：
   - 首次无工作区（`workspaces: []`, `threads: []`）进入草稿后输入长指令并拖入附件，点击侧栏 `[data-sidebar-add-workspace]` 选择目录 `/picked`：验证输入框正文与附件原样保留、工作区气泡更新为 `picked`、且未发 `thread/start`；再点击发送可正常以 `cwd: "/picked"` 建会话并发送该指令。
   - 同样草稿态下按 `Cmd+O` 选择目录 `/picked`：验证正文保留且气泡更新。
   - 既有回归测试 `re-entering draft (workspace right-click New thread here) clears previous draft attachments` 继续通过。
4. **验收命令**：
   - `cd desktop && npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx src/hooks/useThreadMutations.test.tsx src/App.test.tsx`
   - `cd desktop && npx tsc --noEmit`
   - `cd yi-agent-rs && just ci-fast` / 合并前后 `just ci`（按项目规范）。
