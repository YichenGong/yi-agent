# 侧栏文件系统右键删除与拖拽附件至主会话设计规格

- 日期：2026-12-30
- 涉及模块：`yi-agent-app-server`（`thread/fs/delete`、`attachments`）、`desktop`（`FileExplorerPane`、`ThreadDetailPanel`、`MainLayout`、`App`、`useWorkspaceTabs`、`AttachmentChips`、`ChatView`、`attachmentLimits`、i18n）

---

## 1. 背景与目标

右栏文件浏览器（`FileExplorerPane`）目前支持浏览、过滤、预览/编辑文件、树内拖拽移动以及从系统文件管理器拖入导入，但缺少两项高频操作：

1. **右键删除**：用户在侧栏文件树中无法直接删除不再需要的文件或目录。
2. **拖拽到主会话作为附件**：用户希望直接把侧栏文件树里的文件或目录拖进主会话区域，让它以附件 chip 的形式出现在底部输入框的待发附件栏中，随消息一起发送给 agent。

本规格定义这两项能力的端到端契约、交互细节、安全边界与测试要求。

---

## 2. 全局约束

- **不引入新第三方依赖**：删除走标准库 `std::fs::remove_file` / `std::fs::remove_dir_all`，不引入 `trash` 等系统回收站 crate，确保本地与远端 SSH 环境行为一致。
- **严禁在 `FileExplorerPane` 上使用 HTML5 `draggable`**：WKWebView/Tauri 会截获原生 `NSDragging`，侧栏文件树拖拽必须沿用现有 Pointer Events（`pointerdown` → `window` `pointermove` / `pointerup` / `pointercancel` / `Escape`）链路。
- **协议类型单一真相**：新增 Rust 协议结构体必须标注 `#[derive(TS)]` 与 `#[ts(export, export_to = "../../../../desktop/src/lib/generated/")]`，并保持 `thread_methods_baseline.txt`、`protocol_responses.rs` 与生成类型同步。
- **所有界面文案走中英文双语 i18n**：`desktop/src/lib/i18n/messages/zh/shell.ts` 与 `desktop/src/lib/i18n/messages/en/shell.ts` 同步维护，不在组件中硬编码面向用户的文案。
- **不破坏既有外部拖入与附件契约**：`store_attachment` 对普通文件的复制落盘语义（`.yi-agent/attachments/<thread_id>/<hash>-<name>`）与既有单测保持不变；窗口级系统文件拖入（`DragDropProvider`）保持不变。

---

## 3. 功能一：侧栏文件系统右键删除

### 3.1 后端 RPC：`thread/fs/delete`

- **方法名**：`thread/fs/delete`
- **请求参数**：
  ```json
  {
    "threadId": "thread-1",
    "path": "src/old.ts"
  }
  ```
  - `threadId`：必填字符串，经 `thread_cwd` 解析沙箱根目录。
  - `path`：必填非空相对路径（不允许为空串或指向工作区根目录）。
- **响应类型**（`ThreadFsDeleteResult`，camelCase 序列化，导出 TS 类型）：
  ```rust
  #[derive(Debug, Clone, Serialize, TS)]
  #[serde(rename_all = "camelCase")]
  #[ts(export, export_to = "../../../../desktop/src/lib/generated/")]
  pub struct ThreadFsDeleteResult {
      pub deleted: bool,
      pub path: String,
      pub is_dir: bool,
  }
  ```
- **沙箱与删除语义**：
  1. 复用 `resolve_confined_leaf(root, &rel)` 校验路径：拒绝 NUL、绝对路径、Windows 前缀、`..`、根目录本身、以及父目录经符号链接逃逸到 `canonical_root` 之外的路径；**不解引用末段路径**。
  2. 读取 `std::fs::symlink_metadata(&leaf_abs)`：
     - 目标不存在时返回 `FsRpcError::invalid(...)`（沿用 `resolve_confined_leaf` 现有错误口径）。
     - 若为符号链接（`meta.file_type().is_symlink()`，无论指向文件、目录还是断链）或普通文件：调用 `std::fs::remove_file(&leaf_abs)`，返回 `is_dir: false`（绝不跟随符号链接删除外部目标）。
     - 若为真实目录（`meta.is_dir()`）：调用 `std::fs::remove_dir_all(&leaf_abs)`，返回 `is_dir: true`。
  3. 同步将 `thread/fs/delete` 加入 `fs::owns`、`fs::parse_op`、`fs::execute_op`、`thread_methods_baseline.txt` 以及 `protocol_responses.rs`。

### 3.2 前端封装与缓存辅助

- `desktop/src/lib/threadFs.ts` 新增 `deleteThreadFsEntry(call, threadId, path): Promise<ThreadFsDeleteResult>`。
- `desktop/src/lib/fileTreeDnd.ts` 新增纯函数：
  - `pruneExpandedDirs(expanded: ReadonlySet<string>, deletedPath: string, isDir: boolean): Set<string>`：当 `isDir` 为真时移除 `deletedPath` 及其所有 `${deletedPath}/` 子目录键；否则原样返回。
  - `pruneEntriesCache(entries: Record<string, ThreadFsEntry[]>, deletedPath: string, isDir: boolean): Record<string, ThreadFsEntry[]>`：从父目录列表立即剔除 `item.path === deletedPath` 的项；当 `isDir` 为真时同时删除 `dir === deletedPath` 或 `dir.startsWith(`${deletedPath}/`)` 的缓存键。

### 3.3 前端交互（`FileExplorerPane` + `ThreadDetailPanel` + `useWorkspaceTabs`）

- **右键菜单**：
  - 文件树中每一行（文件或目录）监听 `onContextMenu`：调用 `event.preventDefault()`、`event.stopPropagation()`，记录 `{ entry, x: event.clientX, y: event.clientY }` 打开上下文菜单。
  - 使用 `Popover` 渲染 `role="menu"`（`fixed` 定位，做视口边界钳制防止溢出屏幕右下角），包含「删除」（`role="menuitem"`，危险态红色文字）。
  - 点击外部、按 `Escape`、切会话（`threadId` 变化）、刷新或开始拖拽时自动关闭菜单。
- **删除确认弹窗**：
  - 点击菜单「删除」后关闭菜单并打开 `Modal` 确认弹窗（显示目标相对路径 `entry.path`）：
    - 文件：提示将永久删除该文件且无法撤销。
    - 目录：明确提示将永久递归删除该目录及其全部内容且无法撤销。
  - 底部按钮：「取消」与危险态「删除」；请求在途时通过 ref 防止重复提交并禁用确认按钮。
  - 切会话（`threadId` / `includeHidden` 重置）时自动清空待删状态并关闭弹窗，避免跨会话误删。
- **删除完成后的状态同步**：
  - 若在途期间 `generationRef.current` 已变化（已切会话或整树重置），丢弃回调结果。
  - 立即用 `pruneExpandedDirs` 和 `pruneEntriesCache` 更新本地树状态，并对 `parentDir(result.path)` 发起 `loadDir(parent, generation, true)` 与服务端对齐。
  - 触发可选回调 `onEntryDeleted?: (path: string, isDir: boolean) => void`。
  - 删除失败时通过现有 `actionError` 横幅显示可读错误并支持关闭。
- **关闭已打开的文件标签**：
  - `desktop/src/hooks/useWorkspaceTabs.ts` 新增纯函数 `closeFileTabsByPathInState(state, deletedPath, isDir)` 及 hook 方法 `closeFileTabsByPath(threadId, deletedPath, isDir)`：
    - 移除所有 `tab.kind === "file"` 且 `tab.path === deletedPath`（或当 `isDir` 为真时 `tab.path.startsWith(`${deletedPath}/`)`）的标签，包含脏标签（磁盘文件已删除，强制关闭，不再弹出未保存提示）。
    - 若当前激活标签被关闭，按既有 `closeTab` 规则优先激活右邻、其次左邻；全部关闭时退回 `createInitialWorkspaceState()`。
  - `ThreadDetailPanel` 将 `onEntryDeleted` 接到 `workspaceTabs.closeFileTabsByPath(threadId, path, isDir)`。

---

## 4. 功能二：拖拽文件 / 目录到主会话作为附件

### 4.1 后端目录路径附件支持（`yi-agent-app-server/src/attachments.rs`）

- 扩展 `store_attachment(cwd, thread_id, src, max_bytes)`：
  - 当 `meta.is_file()`：保持既有行为不变（检查 `max_bytes`，读取字节，复制到 `.yi-agent/attachments/<thread_id>/<hash>-<safe_name>`，返回 `Attachment`）。
  - 当 `meta.is_dir()`：**不复制目录内容**，而是返回路径引用形式的 `Attachment`：
    - `name`：目录末段名（`src.file_name()`，空则退回完整路径字符串）。
    - `path`：若 `canonical(src)` 位于 `canonical(cwd)` 内，则取相对 `canonical(cwd)` 且以 `/` 分隔的相对路径（若恰为根目录则用 `"."`）；否则使用 `src` 的规范路径字符串。
    - `mime`：`Some("inode/directory".to_string())`。
    - `size`：`0`。
  - 其他非常规文件/非目录类型：继续返回 `Err(AttachmentError::NotAFile(...))`。
- 更新 `prompt_with_attachments(text, attachments)`：
  - 对 `a.mime.as_deref() == Some("inode/directory")` 的条目，格式化为：
    `- <manifest_name(&a.name)> (directory) -> <a.path>\n`
  - 对其余常规文件条目，保持现有格式 `- <manifest_name(&a.name)> (<mime>, <size> bytes) -> <a.path>\n` 不变。
  - 若清单同时包含文件与目录（或仅目录），标题行统一清晰表述为 `Attached files and directories (use read_document or file tools as appropriate):`（或当不含目录时保持现有 `Attached files (read them with read_document):` 以保持既有快照测试零破坏）。

### 4.2 前端待发附件模型与展示

- **`desktop/src/lib/attachmentLimits.ts`**：
  - `PendingAttachment["kind"]` 扩展为 `"document" | "image" | "directory"`。
  - 新增纯辅助函数 `pendingAttachmentFromFsEntry(rootPath: string, entry: ThreadFsEntry): { attachment: PendingAttachment } | { error: string }`：
    - 拼接绝对路径：`joinWorkspacePath(rootPath, entry.path)`（规范处理尾部 `/` 与 Windows `\`，在 `rootPath` 与 `entry.path` 间补单分隔符）。
    - 若 `entry.isDir` 为真：返回 `{ attachment: { path: absPath, name: entry.path, size: 0, kind: "directory" } }`（在 chip 中直接展示相对路径如 `src/components`，清晰表达目录路径）。
    - 若为图片扩展名（命中 `IMAGE_EXTENSIONS`）：若 `entry.size !== null && entry.size > MAX_IMAGE_BYTES` 返回 `{ error: t("common.attach.tooLargeImage") }`；否则返回 `{ attachment: { path: absPath, name: entry.name, size: entry.size ?? 0, kind: "image" } }`。
    - 其余任意常规文件（含 `.rs` / `.ts` / `.tsx` / `.json` / `.py` / `.md` / `.pdf` / 无扩展名文件等）：若 `entry.size !== null && entry.size > MAX_ATTACHMENT_BYTES` 返回 `{ error: t("common.attach.tooLargeFile") }`；否则返回 `{ attachment: { path: absPath, name: entry.name, size: entry.size ?? 0, kind: "document" } }`。
- **`desktop/src/components/AttachmentChips.tsx`**：
  - 当 `a.kind === "directory"` 时，徽标显示 `DIR`（使用已有语义底色 token 如 `bg-attach-badge-doc` 或 `bg-attach-badge-text`），标题显示 `a.name || fileNameOf(a.path)`，`title={a.path}`，`size === 0` 时不渲染体积，保留右上角移除按钮。
  - `useComposerActions.ts` 中 `images = files.filter((f) => f.kind === "image")`、`documents = files.filter((f) => f.kind !== "image")` 天然将 `"document"` 和 `"directory"` 均映射为 `{ type: "attachment", path: f.path }` 发送给 `turn/start`。
- **`desktop/src/components/ChatView.tsx`**：
  - 用户消息气泡渲染 `item.attachments` 时，若 `a.mime === "inode/directory"`，展示 `${a.path}/`（或当 `a.path` 已带尾部 `/` 时不重复添加）并在 `title` 中保留完整路径，使发送后的气泡直观区分目录路径与普通文件。

### 4.3 侧栏文件树 → 主会话跨区拖拽联动

- **主会话落点区域**：
  - 在 `MainLayout.tsx` 中给主会话列（包含聊天记录区与底部输入区的容器，即非看板、非旁支的主会话工作区容器）绑定 `mainSessionDropRef`（或由 `App` 持有并透传）。
  - 启用条件：当前处于主会话视图（`conversation.kind === "main"`，非旁支 `side`），且存在活跃会话或草稿态（`Boolean(sess.currentId || draftActive)`）。
- **拖拽状态与回调接线**：
  - `FileExplorerPane` 新增可选 props：
    - `mainDropTargetRef?: RefObject<HTMLElement | null>`（或 `hitTestMainSession?: (x: number, y: number) => boolean`）：用于判断当前指针坐标是否落在主会话区。
    - `onMainSessionDragOverChange?: (active: boolean) => void`：指针进入/离开主会话落点区时通知上层，用于点亮输入框/主会话的拖放高亮态（`dragDrop.active || fileTreeDragOverMain`）。
    - `onDropToMainSession?: (entry: ThreadFsEntry, rootPath: string) => void`：在主会话落点区松手时触发。
  - `FileExplorerPane` 的 Pointer Events 逻辑更新：
    - `pointermove` 越过 4px 阈值后：
      1. 先检查指针是否在文件树容器内（`hitTestTreeAt`）：若在树内，走原有树内搬动判定，且确保 `mainDropHover = false`。
      2. 若指针不在树内，检测是否命中 `mainDropTargetRef.current`（通过 `getBoundingClientRect()` 矩形命中检测）：若命中，清除树内 `dropTarget` 与 `hoveredCollapsedDir`，置 `mainDropHover = true`，通知 `onMainSessionDragOverChange?.(true)`。
      3. 若既不在树内也不在主会话区内，清除两者高亮。
    - `pointerup` 时：
      - 若此前 `mainDropHover` 为真且 `rootPath !== null`：调用 `onDropToMainSession?.(entry, rootPath)`，不再调用 `runMove`，并照常 `suppressNextClick(entry.path)` 与清理拖拽态。
      - 若在树内有效落点：保持原有 `runMove` 逻辑不变。
    - `pointercancel` / `Escape` / 卸载 / 换会话时：确保通知 `onMainSessionDragOverChange?.(false)`，不遗留卡死的高亮边框。
  - 拖拽浮标（ghost）：当 `mainDropHover` 为真时，在文件名后/旁展示「添加为附件」简短提示或高亮边框（`border-accent-border bg-accent-soft text-accent-fg`），给用户明确视觉反馈。
- **`App.tsx` 接线**：
  - 收到 `onDropToMainSession(entry, rootPath)` 后，调用 `pendingAttachmentFromFsEntry(rootPath, entry)`：
    - 成功 → 调用 `addPendingAttachments([result.attachment])`（自动去重并呈现在输入框 `AttachmentChips` 中）。
    - 超限错误 → 写入当前会话错误提示（`store.setSessionError` 或草稿错误 `setDraftError`）。
  - 将 `dropActive` 合并为 `conversation.kind === "main" && (dragDrop.active || fileTreeDragOverMain)`，让输入框卡片在拖入时同步呈现高亮反馈。

---

## 5. 测试与验收标准

1. **后端 Rust 单测**（`just test-crate yi-agent-app-server` 全绿）：
   - `thread/fs/delete`：删除普通文件、递归删除非空目录、删除指向外部文件的符号链接时仅删链接不删外部目标、拒绝空路径/根目录、拒绝 `..` 路径穿越、拒绝经父目录符号链接逃逸、目标不存在返回错误、RPC 端到端调用通过。
   - `attachments`：`store_attachment` 对工作区内目录返回相对路径 + `mime: Some("inode/directory")` + `size: 0` 且不在 `.yi-agent/attachments/` 下复制目录；`prompt_with_attachments` 正确注入目录路径条目且不破坏既有文件清单格式。
2. **前端单测**（`cd desktop && npm test` 全绿）：
   - `fileTreeDnd.test.ts`：`pruneExpandedDirs` 与 `pruneEntriesCache` 覆盖文件与目录（含嵌套子目录）。
   - `useWorkspaceTabs.test.ts`：`closeFileTabsByPathInState` 覆盖单文件、目录前缀、脏标签强制关闭、激活标签切换与全部关闭退回 `new_tab`。
   - `attachmentLimits.test.ts`：`pendingAttachmentFromFsEntry` 覆盖图片、代码文件、无扩展名文件、目录、超大小限制报错与路径拼接。
   - `AttachmentChips.test.tsx`：目录附件渲染 `DIR` 徽标、不显示 `0 B`、支持点击移除。
   - `FileExplorerPane.test.tsx`：右键打开菜单、点击删除弹确认框（文件 vs 目录不同文案）、确认调用 `thread/fs/delete` 并触发 `onEntryDeleted` 与刷新父目录、失败显示错误横幅；Pointer Events 拖拽文件/目录到主会话容器时高亮并触发 `onDropToMainSession`，不触发 `thread/fs/move`，按 `Escape` 取消并清除高亮。
3. **CI 门禁**：在 worktree 内 `cargo fmt --all`、`just ci-fast` 与合并前 `just ci` 全绿，且 `desktop` TypeScript 类型检查与测试全绿。
