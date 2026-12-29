# 侧边栏「文件」面板拖拽移动与外部拖入设计

**日期**：2026-12-29  
**范围**：桌面端右侧工作区「文件」tab（`FileExplorerPane`）支持 VS Code 风格的文件/文件夹拖拽交互，涵盖树内拖拽移动与系统外部（Finder / Explorer）拖入复制，含后端 RPC、前端交互、冲突确认与已打开文件标签路径联动。

---

## 1. 背景与约束

1. **Tauri 原生拖放拦截 HTML5 DnD**：`desktop/src-tauri/tauri.conf.json` 默认启用 `dragDropEnabled = true`。在 macOS WKWebView 下，Tauri 的原生拖放处理器会消费掉所有拖放事件，导致 HTML5 `draggable` 的 `dragover`/`drop` 永不派发（`ThreadSidebar.tsx:627-632` 已验证此现象）。因此：
   - **文件树内部拖拽**必须走 **Pointer 事件**（`onPointerDown` 调用 `e.preventDefault()` 阻止 WebKit 启动原生 NSDragging，`pointermove` 超阈值进入拖拽态，`window` 级 `pointerup`/`pointercancel` 提交或取消）。
   - **外部系统文件拖入**必须走 Tauri 窗口级 `getCurrentWebview().onDragDropEvent`（`desktop/src/lib/dragDropSubscribe.ts`）。
2. **窗口级单订阅约束**：`App.tsx` 当前通过 `useDragDropPaths` 持有一份指向输入框 `composerCardRef` 的窗口级拖放订阅。新增文件树外部落点时，应抽出一层窗口级多目标分发机制，保持全局**唯一一次** `onDragDropEvent` 订阅，并复用已验证的坐标换算逻辑（macOS/Linux 为逻辑 CSS 像素、不除 `devicePixelRatio`；Windows 为物理像素、需除以 `devicePixelRatio`）。
3. **沙箱与权限边界**：现有 `thread/fs/{list,readText,writeText,readBinary}` 均以 `thread_cwd(threadId)` 为根，所有相对路径经 `resolve_confined_path` 防止路径逃逸与符号链接越界。外部导入接受宿主机绝对路径，必须额外要求 `Scope::Admin`（同 `fs/listDir`），避免远端 `Observe`/`Control` 客户端借此读取宿主机任意文件。
4. **远端客户端行为**：当 `isRemoteClient()` 为真时，外部 Finder 拖入不可用（跳过 Tauri 拖放注册），但树内 Pointer 拖拽移动照常可用。

---

## 2. 功能行为规格（对齐 VS Code）

### 2.1 拖拽来源与操作语义

| 来源 | 操作语义 | 支持对象 |
|---|---|---|
| 文件树内部拖拽 | **移动（Move）** | 单个文件或文件夹 |
| 系统外部（Finder / 资源管理器）拖入 | **复制（Copy，保留原文件）** | 单个或多个外部文件/文件夹 |

### 2.2 目标目录判定与视觉反馈

无论树内拖动还是外部拖入，落点到目标目录 `targetDir` 的映射规则一致：

- **悬停在文件夹行**（`entry.isDir === true`）：`targetDir = entry.path`；高亮该文件夹行（`data-fs-drop-target="true"`，样式 `bg-raised/60 ring-1 ring-inset ring-fg-subtle`）。
- **悬停在文件行**（`entry.isDir === false`）：`targetDir = parentDir(entry.path)`（若文件位于根目录则为 `""`）；若 `targetDir !== ""` 则高亮对应父文件夹行，否则高亮整个文件树容器外框（`data-fs-drop-root="true"`）。
- **悬停在文件树空白区域**：`targetDir = ""`（工作区根目录）；高亮文件树滚动区外框（`data-fs-drop-root="true"`）。
- **无效落点过滤（树内移动）**：
  - `targetDir === parentDir(sourcePath)`（拖到当前所在目录，原地无变化）→ 视为无效落点，不高亮、松手无操作。
  - `sourceIsDir && (targetDir === sourcePath || targetDir.startsWith(sourcePath + "/"))`（把文件夹拖进自身或其子目录）→ 视为无效落点，不高亮、松手无操作。

### 2.3 折叠文件夹自动展开

- 拖拽过程中（树内或外部），指针持续悬停在**已折叠的文件夹行**上满 **600ms**，自动展开该文件夹并按需懒加载其子项。
- 移出该行、悬停到另一行、取消拖拽或松手落盘时，立即清理定时器。
- 若该文件夹正是树内拖拽的源文件夹本身，不触发自动展开。

### 2.4 树内 Pointer 拖拽交互细节

- 触发条件：`onPointerDown` 仅响应主按键（`e.button === 0`）且未按下修饰键（`!e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey`）；调用 `e.preventDefault()` 抑制原生 NSDragging。
- 启动阈值：指针相对落点移动距离 `hypot(dx, dy) >= 4`（px）才进入拖拽态，低于阈值松手按原有点击语义执行（打开文件 / 折叠展开目录）。
- 拖拽中视觉：
  - 被拖动的源行降低透明度（`opacity-40`）。
  - 跟随指针显示轻量浮标（`pointer-events-none fixed z-50`）：文件/文件夹图标 + 文件名。
  - 拖拽启动时给容器设置 `select-none`，避免选中文本；按 `Escape` 或触发 `pointercancel` 立即取消并还原状态。
- 落点命中：在 `pointermove` 时用 `document.elementsFromPoint(e.clientX, e.clientY)` 查找最近带 `[data-fs-path]` 的行按钮，或判断指针落在文件树滚动容器（`data-fs-tree-surface`）内，以此计算 `targetDir`（确保即使存在拖拽浮标也能精确命中底层行）。

### 2.5 确认策略与同名冲突处理

- **常规移动/复制**：不弹确认框，松手立即执行。
- **同名冲突**：
  - 首次调用后端均传 `overwrite: false`。
  - 若目标路径已存在同名文件或文件夹，后端**不做任何磁盘写入**，返回结构化错误 `code: "already_exists"`（单条带 `targetPath`，批量带 `conflicts: string[]`）。
  - 前端捕获 `already_exists` 后弹出复用 `desktop/src/ui/Modal.tsx` 的确认框，列出将被覆盖的相对路径（超过 5 项时展示前 5 项并标注剩余数量），提供「取消」与「覆盖」按钮。
  - 点击「覆盖」后以 `overwrite: true` 重新提交同一操作；点击「取消」或按 `Escape` 直接放弃，不改磁盘。
- **其他错误**（权限不足、超限、源已不存在等）：在 `FileExplorerPane` 工具栏下方显示可手动关闭的内联错误横幅，不清空当前文件树与展开态。

### 2.6 状态同步（文件树刷新 + 已打开标签联动）

- **文件树局部刷新**：
  - 移动/导入成功后，自动把 `targetDir`（若非根）加入 `expandedDirs`，并刷新受影响目录（树内移动刷新 `sourceParentDir` 与 `targetDir`；外部导入刷新 `targetDir`）。
  - 若移动的是文件夹，把 `expandedDirs` 和 `entriesByDir` 中以 `fromPath` 或 `fromPath + "/"` 为前缀的键重映射到 `toPath` 对应前缀，再刷新源父目录与目标目录，避免已展开子树丢失。
- **已打开文件标签路径同步**：
  - `useWorkspaceTabs` 新增 `remapFileTabPaths(threadId, fromPath, toPath)`：
    - 精确匹配 `tab.path === fromPath` → 更新 `tab.path = toPath`、`tab.title = basename(toPath)`。
    - 目录前缀匹配 `tab.path.startsWith(fromPath + "/")` → 将前缀替换为 `toPath + "/"`。
  - `FileTabView` 对未保存编辑的保护：当 `tab.id` 不变而 `path` 因移动更新时，若当前视图处于 `dirty === true`（存在未保存草稿），**保留**内存中的 `draft`、编辑模式与 `content`/`modifiedMs` 状态，仅将后续保存目标切换为新 `path`，避免丢失用户正在编辑的内容；若 `!dirty` 则正常重载或无缝指向新路径。

---

## 3. 后端 RPC 协议设计（`yi-agent-app-server`）

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/fs.rs` 新增两个方法，并在 `protocol_responses.rs` 导出对应结构体（通过 `ts-rs` 生成到 `desktop/src/lib/generated/`），同时更新 `rpc/thread_methods_baseline.txt`。

### 3.1 `thread/fs/move`

- **请求参数**：
  ```json
  {
    "threadId": "string",
    "sourcePath": "string",
    "targetDir": "string",
    "overwrite": false
  }
  ```
  `overwrite` 可选，默认 `false`；`targetDir` 为 `""` 表示工作区根目录。
- **响应类型 `ThreadFsMoveResult`**：
  ```ts
  export type ThreadFsMoveResult = {
    fromPath: string;
    toPath: string;
    moved: boolean;
  };
  ```
- **核心逻辑与边界**：
  1. `sourcePath` 经 `resolve_confined_path(root, sourcePath, false)` 解析（拒绝根、越界与不存在）；`targetDir` 经 `resolve_confined_path(root, targetDir, true)` 解析并要求为目录。
  2. 取 `source` 的文件名 `file_name`，拼出 `dest_abs = canonical_target_dir.join(file_name)` 及 `to_path`（相对 `/` 路径）。
  3. 若 `from_path == to_path`（已在目标目录下），直接返回 `{ fromPath, toPath, moved: false }`。
  4. 若 `source` 为目录且 `canonical_target_dir == canonical_source || canonical_target_dir.starts_with(&canonical_source)`，返回 `invalid_params("cannot move a folder into itself or a subfolder")`。
  5. 用 `fs::symlink_metadata(&dest_abs)` 检查目标是否存在（涵盖断链符号链接）：
     - 存在且 `!overwrite` → 返回 `-32602`，`data: { code: "already_exists", targetPath: to_path, isDir: meta.is_dir() }`。
     - 存在且 `overwrite` → 校验 `dest_abs` 严格位于 `canonical_root` 内部且不是 `canonical_root` 本身，也不是 `canonical_source` 的祖先；若目标是真实目录（`!meta.file_type().is_symlink() && meta.is_dir()`）则 `fs::remove_dir_all(&dest_abs)`，否则 `fs::remove_file(&dest_abs)`。
  6. 执行 `fs::rename(&source_abs, &dest_abs)`，返回 `{ fromPath, toPath, moved: true }`。

### 3.2 `thread/fs/importExternal`

- **权限门禁**：在 `handle()` 中对 `thread/fs/importExternal` 调用 `state.require_scope(&id, Scope::Admin)`（与 `rpc/fs.rs` 的 `fs/listDir` 完全一致）。
- **请求参数**：
  ```json
  {
    "threadId": "string",
    "sourcePaths": ["/abs/path/a.txt", "/abs/path/folder"],
    "targetDir": "string",
    "overwrite": false
  }
  ```
  `sourcePaths` 为非空字符串数组；`overwrite` 可选，默认 `false`。
- **响应类型 `ThreadFsImportResult`**：
  ```ts
  export type ThreadFsImportResult = {
    importedPaths: string[];
    skippedPaths: string[];
  };
  ```
- **安全上限常量**：
  - `MAX_IMPORT_ENTRIES: usize = 10_000`
  - `MAX_IMPORT_BYTES: u64 = 512 * 1024 * 1024`（512 MiB）
- **两阶段执行（原子冲突预检 + 递归复制）**：
  1. `targetDir` 经 `resolve_confined_path(root, targetDir, true)` 解析并要求为目录。
  2. **阶段一（只读校验与冲突扫描，不写磁盘）**：
     - 对每条 `sourcePaths`：须为绝对路径、存在（`fs::symlink_metadata`）；若是符号链接则 `canonicalize` 解析真实目标，仅允许常规文件或目录（拒绝 socket/FIFO/device）。
     - 提取合法 `file_name`（拒绝 `/`、`\`、`..`、空名）；拼出 `dest_abs = canonical_target_dir.join(file_name)` 与相对路径 `to_path`。
     - 若源目录规范路径是 `canonical_target_dir` 的自身或祖先（`canonical_target_dir == canonical_src || canonical_target_dir.starts_with(&canonical_src)`），拒绝并报错。
     - 若 `dest_abs` 已存在且 `fs::canonicalize(&dest_abs)` 与 `canonical_src` 相同（用户从 Finder 拖回了目标文件夹里的同一个文件），记为 `skip`（避免先删后拷导致自毁）。
     - 否则若 `fs::symlink_metadata(&dest_abs).is_ok()`，把 `to_path` 收入 `conflicts` 列表。
     - 同时统计批次内是否存在重名源（例如同时拖入 `/a/foo.txt` 和 `/b/foo.txt`），若有则直接拒绝参数，避免静默互相覆盖。
     - 递归统计待复制项数与总字节数（目录递归期间**跳过目录内的符号链接**，避免环路与越界读取），超 `MAX_IMPORT_ENTRIES` 或 `MAX_IMPORT_BYTES` 时拒绝。
     - 若 `!conflicts.is_empty() && !overwrite`：直接返回 `-32602`，`data: { code: "already_exists", conflicts }`。
  3. **阶段二（执行写入）**：
     - 若 `overwrite` 为真且目标存在（且非 `skip`），校验 `dest_abs` 严格位于 `canonical_root` 内后移除旧目标。
     - 常规文件执行 `fs::copy`；目录递归创建并复制常规文件（跳过子符号链接），收集 `importedPaths` 与 `skippedPaths` 返回。

### 3.3 结构化错误扩展

在 `FsRpcError` 与前端 `desktop/src/lib/threadFs.ts` 扩展：
- 新增 `ThreadFsErrorCode`: `"already_exists"`。
- `ThreadFsError` 新增可选字段：`targetPath?: string`、`conflicts?: string[]`、`isDir?: boolean`。

---

## 4. 前端模块拆分与接口

为保持单文件职责清晰，不把所有逻辑塞进 `FileExplorerPane.tsx`：

1. **`desktop/src/lib/dragDropRouter.ts`**（新建）+ **`desktop/src/contexts/DragDropContext.tsx`**（新建）
   - 提供 `createDragDropRouter()`（纯逻辑，可独立单测）与 `DragDropProvider` / `useDragDropTarget`。
   - `App.tsx` 仍只调用**一次** `subscribeDragDrop`，把事件喂给 `DragDropRouter`；`composerCardRef` 与 `FileExplorerPane` 各自通过 `useDragDropTarget({ id, elementRef, enabled, onHover, onLeave, onDrop })` 注册。
   - 坐标转换复用 `toCssDropPosition(position, ratio)`（从 `useDragDropPaths.ts` 导出同一平台判断规则，保证 macOS/Linux 与 Windows 行为完全一致）。
   - `useDragDropPaths` 可保留作为兼容封装或内部委托给同一坐标函数，不破坏现有单测。
2. **`desktop/src/lib/fileTreeDnd.ts`**（新建，纯函数）
   - `parentDir(path: string): string`
   - `isValidMoveTarget(sourcePath: string, sourceIsDir: boolean, targetDir: string): boolean`
   - `resolveDropTargetDir(hitPath: string | null, hitIsDir: boolean): string`
   - `remapExpandedDirs(expanded: Set<string>, fromPath: string, toPath: string): Set<string>`
   - `remapEntriesCache(entries: Record<string, ThreadFsEntry[]>, fromPath: string, toPath: string): Record<string, ThreadFsEntry[]>`
3. **`desktop/src/lib/threadFs.ts`**（修改）
   - 新增 `moveThreadFsEntry(call, threadId, sourcePath, targetDir, overwrite?)` → `thread/fs/move`。
   - 新增 `importExternalFiles(call, threadId, sourcePaths, targetDir, overwrite?)` → `thread/fs/importExternal`。
   - `ThreadFsError` 解析 `already_exists` 的 `targetPath` / `conflicts` / `isDir`。
4. **`desktop/src/hooks/useWorkspaceTabs.ts`**（修改）
   - 新增纯函数 `remapFileTabPathsInState(state, fromPath, toPath)` 与 hook 方法 `remapFileTabPaths(threadId, fromPath, toPath)`。
5. **`desktop/src/components/files/FileTabView.tsx`**（修改）
   - 用 ref 追踪上一次 `threadId` 与当前 `dirty` 状态：当同线程下 `path` 改变且 `dirty === true` 时，保留现有 `draft`、编辑器模式与 `content`/`modifiedMs`（不重置、不重读覆盖用户输入），仅更新后续保存使用的 `path`；否则按原有逻辑重载。
6. **`desktop/src/components/files/FileExplorerPane.tsx`**（修改）+ **`desktop/src/components/ThreadDetailPanel.tsx`**（修改）
   - `FileExplorerPaneProps` 新增可选回调 `onEntryMoved?: (fromPath: string, toPath: string) => void`。
   - `ThreadDetailPanel` 传入 `(from, to) => workspaceTabs.remapFileTabPaths(threadId, from, to)`。
   - `FileExplorerPane` 集成 Pointer 拖拽、外部 `useDragDropTarget`、600ms 悬停自动展开、冲突确认 `Modal`、内联错误提示条与局部目录刷新。
7. **国际化（`desktop/src/lib/i18n/`）**：
   - 在 `messages/en/shell.ts`、`messages/zh/shell.ts` 及类型定义补充 `app.files.overwrite.*` 与 `app.files.dnd.*` 键。

---

## 5. 测试与验收清单

- **Rust 后端**：
  - `thread/fs/move`：文件移动、目录移动、移到根目录、原地 no-op、移入自身/子目录拒绝、越界/符号链接逃逸拒绝、冲突返回 `already_exists`、`overwrite: true` 覆盖文件与覆盖目录。
  - `thread/fs/importExternal`：单文件/多文件/目录递归复制、`Scope::Observe`/`Control` 被拒绝而 `Scope::Admin` 放行、冲突预检不产生部分写入、`overwrite: true` 覆盖、同路径自拖跳过、祖先目录复制拒绝、条目数与字节数上限拒绝。
  - `owns_coverage` 与 `thread_methods_baseline.txt` 一致；`just bindings-check` 零漂移。
- **前端 Vitest**：
  - `fileTreeDnd.test.ts`：目标目录解析、非法移动过滤、展开态与缓存重映射。
  - `dragDropRouter.test.ts`：多目标互斥命中、离开清理、Drop 路由、Windows/macOS 坐标换算。
  - `useWorkspaceTabs.test.ts`：单文件与目录移动后的 tab `path`/`title` 重映射。
  - `FileTabView.test.tsx`：移动已打开文件时 `dirty` 草稿不丢失、`!dirty` 正常切换路径。
  - `FileExplorerPane.test.tsx`：Pointer 拖拽移动（阈值、文件行落父目录、文件夹行落该目录、空白处落根目录、非法落点忽略、Escape 取消）、600ms 折叠目录自动展开、冲突弹窗「取消」与「覆盖」重试、外部拖入触发 `importExternal`、错误横幅展示与关闭。
- **CI 门禁**：后端 `just ci-fast` / `just ci` 全绿，前端 `npm test` 与 `npm run typecheck` 全绿。
