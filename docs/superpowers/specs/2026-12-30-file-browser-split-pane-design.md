# 侧边栏文件浏览器左右分栏设计规格

- **日期**：2026-12-30
- **范围**：`desktop/` 右侧会话详情栏（`ThreadDetailPanel`、`useWorkspaceTabs`、`FileExplorerPane`、`FileTabView`）
- **目标**：查看工作区文件时，在右侧详情栏内部提供「左文件内容 + 右常驻可折叠目录树」的左右分栏布局，并支持单击预览 / 双击或编辑固定多文件标签，消除在「文件」标签与文件标签之间反复切换的割裂感。

---

## 1. 背景与问题

当前桌面端右侧详情栏（`ThreadDetailPanel`）采用多标签工作区：
1. 用户从 `+` 启动器打开「文件」标签（`kind: "files"`）后看到目录树（`FileExplorerPane`）。
2. 点击目录树中的任意文件会调用 `openFileTab(path)`，在顶部标签栏追加一个新的 `kind: "file"` 标签并切走，目录树随即隐藏。
3. 浏览多个文件时，用户必须不断切回「文件」标签再点下一个文件，同时顶部标签栏会快速堆满临时查看的文件标签。

---

## 2. 标签状态模型与交互规则（`useWorkspaceTabs`）

### 2.1 数据结构扩展

在 `desktop/src/hooks/useWorkspaceTabs.ts` 中，为 `file` 类型标签新增可选字段 `preview?: boolean`：

```ts
export type WorkspaceTab =
  | { id: string; kind: "new_tab" }
  | { id: string; kind: SingletonTabKind }
  | {
      id: string;
      kind: "file";
      path: string;
      title: string;
      dirty?: boolean;
      preview?: boolean;
    };
```

- `preview: true`：临时预览标签，同一会话最多存在 1 个；顶部标签标题使用斜体（`italic`）和 `data-tab-preview="true"` 标识。
- `preview: false | undefined`：常驻固定标签，不会被单击其他文件替换。

### 2.2 状态转移规则

1. **`openFileTab(state, path, options?: { preview?: boolean })`**（默认 `preview: false`）：
   - **已打开同路径**：若标签栏已存在 `kind === "file" && tab.path === path` 的标签：
     - 激活该标签；
     - 若本次请求 `preview === false` 且已有标签 `preview === true`，将其升级固定（`preview: false`）；
     - 若已有标签已固定，单击预览请求（`preview: true`）不会把它降级为预览。
   - **未打开，且当前激活标签是 `files`**：
     - 原地把该 `files` 标签替换为新的 `file` 标签（分配新 `id`，`preview: Boolean(options?.preview)`）并激活，顶部不留冗余的空「文件」标签。
   - **未打开，请求 `preview === true`，且标签栏存在可复用的预览标签**（`kind === "file" && tab.preview === true && !tab.dirty`）：
     - 在该预览标签原来的数组位置原地替换为新 `file` 标签（分配**新 `id`**，确保 React 干净卸载旧 `FileTabPane` 并挂载新实例，避免缩放/滚动/错误横幅残余；保持 `preview: true`）并激活。
   - **其他情况**：在标签栏末尾追加新 `file` 标签（`preview: Boolean(options?.preview)`）并激活。

2. **`pinFileTab(state, tabId)`**：
   - 将指定 `file` 标签的 `preview` 置为 `false`；非文件标签、未知标签或已固定时原样返回（引用不变）。
   - 触发场景：用户在顶部标签栏**双击**预览标签。

3. **`setFileTabDirty(state, tabId, dirty)`**：
   - 当 `dirty === true` 时，若该标签 `preview === true`，同步将 `preview` 置为 `false`（自动固定）。
   - 保证预览槽位永远不会滞留未保存草稿，单击其他文件不会覆盖正在编辑的内容。

4. **`openSingletonTab(state, "files")`**（从 `+` 启动器点击「文件」）：
   - 若当前会话中已存在至少一个 `kind === "file"` 标签：
     - 优先激活当前已激活的 `file` 标签，否则激活标签栏中最后一个 `file` 标签；
     - 若当前激活的是 `new_tab` 启动器，顺手移除该冗余 `new_tab`；
     - `ThreadDetailPanel` 侧响应此次动作时同步将右侧目录树设为展开态（`setTreeOpen(true)`）。
   - 若当前会话尚无任何 `file` 标签：按既有逻辑打开/激活 `files` 单例标签。

5. **`remapFileTabPathsInState(state, fromPath, toPath)`**：
   - 路径与标题更新时原样保留 `id`、`dirty` 与 `preview`。

---

## 3. 布局结构与组件设计

### 3.1 `ThreadDetailPanel`：共享单实例目录树与左右分栏宿主

只要当前会话存在 `files` 标签或至少一个 `file` 标签（`hasFileWorkspace = filesTabOpen || fileTabs.length > 0`），就挂载唯一一个 `FileExplorerPane` 实例（`key={`files-${threadId}`}`）。

当激活标签属于文件工作区（`activeKind === "files" || activeKind === "file"`）时展示该宿主，切到 `subagents` / `processes` / `inference` / `preview` / `side_chat` / `new_tab` 时加 `hidden` 保活（展开目录、过滤词、隐藏文件开关、目录缓存、滚动位置全部保留）。

分栏展示规则：
- **`activeKind === "files"`**（尚未打开文件）：
  - `FileExplorerPane` 直接占满右栏全宽（`compact={false}`），不显示空左区；点开第一个文件后标签原地转为 `file` 并进入分栏。
- **`activeKind === "file"` 且为桌面宽屏模式**（`!isMobile && effectiveWidth >= 480`）：
  - 主体为 `flex-row`：
    - **左侧内容区**（`min-w-0 flex-1 flex flex-col`）：挂载所有 `fileTabs` 的 `FileTabPane`（当前激活的显示，其余 `hidden` 保活）。
    - **右侧目录树**（当 `treeOpen === true` 时显示）：
      - 左侧紧贴一条可拖拽垂直分隔条（`role="separator"`、`aria-orientation="vertical"`），拖拽调整目录树宽度；
      - `FileExplorerPane` 渲染在固定宽度容器内（`compact={true}`、`activeFilePath={activeFileTab.path}`），宽度持久化于 `desktop/src/lib/fileTreeWidth.ts`（默认 `220px`，范围 `160px ~ 360px`），渲染时再钳制到 `Math.min(treeWidth, Math.max(160, effectiveWidth - 240))`，确保左侧文件内容区至少保留 `240px`。
      - 当 `treeOpen === false` 时，隐藏分隔条与目录树容器（保持 `FileExplorerPane` 挂载并加 `hidden`，不丢失展开状态），左侧文件内容区占满全宽。
- **`activeKind === "file"` 且为窄屏 / 手机端模式**（`isMobile || effectiveWidth < 480`）：
  - 不硬挤左右双栏；左侧文件内容区始终占满全宽。
  - 当 `treeOpen === true` 时，右侧目录树以绝对定位抽屉层（`absolute inset-y-0 right-0 z-20`，宽 `min(260px, 85%)`，带左边框与阴影）配合可点击关闭的半透明遮罩覆盖在内容区之上。
  - 在窄屏/手机端抽屉模式下，点击文件打开后自动收起抽屉（`setTreeOpen(false)`）；桌面宽屏分栏模式下点击文件保持目录树展开。

### 3.2 面板宽度自适应

在 `ThreadDetailPanel` 中，复用现有实时预览台（`DEMO_PREVIEW_WIDTH = 640`）的临时展示加宽模式：
- 定义 `SPLIT_FILE_PANEL_WIDTH = 640`。
- 当 `!isMobile && activeKind === "file" && treeOpen && !splitManualWidth` 时，面板展示宽度自动取：
  `viewportSafeWidth(Math.max(width, SPLIT_FILE_PANEL_WIDTH), viewportWidth)`
- 该临时加宽**不写入 `savePanelWidth`**；切回非文件标签或收起目录树时自动恢复为用户自己的 `width`。
- 如果用户在分栏状态下主动拖拽面板左缘手柄，则置 `splitManualWidth = true` 并按拖拽宽度生效与持久化；待离开分栏态后重置 `splitManualWidth = false`。

### 3.3 目录树宽度持久化模块（`desktop/src/lib/fileTreeWidth.ts`）

复用 `desktop/src/lib/persistedWidth.ts` 的 `createPersistedWidth`：
- `DEFAULT_FILE_TREE_WIDTH = 220`
- `MIN_FILE_TREE_WIDTH = 160`
- `MAX_FILE_TREE_WIDTH = 360`
- `FILE_TREE_WIDTH_STORAGE_KEY = "yi-agent.fileTreeWidth"`
- 导出 `clampFileTreeWidth`、`loadFileTreeWidth`、`saveFileTreeWidth`。

### 3.4 `FileTabView` 工具栏集成

`FileTabViewProps` 新增两个可选回调/状态（不破坏单独使用 `FileTabView` 的场景与既有测试）：
- `fileTreeOpen?: boolean`
- `onToggleFileTree?: () => void`

当 `onToggleFileTree` 传入时，在 `FileToolbar` 最右侧渲染一个紧凑图标按钮（目录侧栏图标）：
- `aria-pressed={Boolean(fileTreeOpen)}`
- `aria-label` / `title` 使用 i18n（展开/收起文件目录）
- 展开时采用强调色/按下态样式（与现有 `PRESSED_BUTTON` 或 `bg-accent-soft text-accent-fg` 风格一致）。

### 3.5 `FileExplorerPane` 扩展

`FileExplorerPaneProps` 新增可选属性：
- `activeFilePath?: string | null`：当前查看文件的相对路径。对应文件行添加 `data-fs-active="true"`、`aria-current="true"` 与高亮样式（`bg-accent-soft text-accent-fg font-medium`）。
- `onPinFile?: (path: string) => void`：文件行双击（`onDoubleClick`）时触发，经过与单击相同的 `suppressClickPathRef` 拖拽点击抑制判断；若未传则双击不额外报错。
- `compact?: boolean`：分栏右置模式（`true`）时隐藏顶栏中占去 40% 宽度的根目录名 `<span>`，仅保留「筛选输入框 + 隐藏文件 `.*` + 刷新 `⟳`」，最大化筛选框与目录项空间。

拖放路由门控：
- 传给 `FileExplorerPane` 的 `active` prop 严格计算为：
  `activeKind === "files" || (activeKind === "file" && treeOpen)`
  确保目录树折叠或切到其他标签时，不会错误截获窗口级外部文件拖入事件。

---

## 4. i18n 新增键

在 `desktop/src/lib/i18n/types.ts`、`messages/zh/shell.ts`、`messages/en/shell.ts` 新增：
- `app.files.toggleTree.show`：`"显示文件目录"` / `"Show file tree"`
- `app.files.toggleTree.hide`：`"隐藏文件目录"` / `"Hide file tree"`
- `app.files.resizeTreeAria`：`"调整文件目录宽度"` / `"Resize file tree"`

---

## 5. 边界场景与错误处理

1. **双击协同与零延迟**：浏览器双击先触发 `click`（打开预览）再触发 `dblclick`（同路径原地升级为 `preview: false`），无需防抖延迟，也不会二次读盘。
2. **拖拽防误触**：内部拖拽松手后，`suppressClickPathRef` 同时抑制该条目紧随其后的 `click` 与 `dblclick`。
3. **未保存草稿保护**：编辑任意文本文件导致 `dirty === true` 时立即自动固定，避免被单击其他文件覆盖；关闭 dirty 文件标签继续沿用既有内联确认条（保存并关闭 / 放弃修改 / 取消）。
4. **目录树移动文件**：`onEntryMoved` 继续调用 `workspaceTabs.remapFileTabPaths(threadId, fromPath, toPath)`，同步更新所有已打开文件标签（含预览标签）的路径、标题与目录树高亮行。
5. **换会话隔离**：保持 `key={`files-${threadId}`}`，换会话时目录树重建；顶部标签按既有 `Map<threadId, ThreadWorkspaceState>` 隔离。
6. **默认目录树开关**：桌面端首次进入默认 `treeOpen = true`；手机端（`isMobile`）默认 `treeOpen = false`，避免一打开文件就被抽屉挡住内容。

---

## 6. 测试与验收计划

1. **纯逻辑单测（`desktop/src/hooks/useWorkspaceTabs.test.ts`）**：
   - 单击预览打开、预览槽位复用（保留位置并换新 `id`）、双击固定、编辑（`setFileTabDirty(..., true)`）自动固定、已固定标签不被单击降级、`files` 原地替换为 `file`、`openSingletonTab("files")` 在已有文件标签时聚焦文件标签、`remapFileTabPathsInState` 保留 `preview`。
2. **宽度持久化单测（`desktop/src/lib/fileTreeWidth.test.ts`）**：
   - 覆盖默认值、上下限钳制、非法值回退与读写持久化。
3. **组件集成单测**：
   - `FileExplorerPane.test.tsx`：`activeFilePath` 高亮、`onDoubleClick` 触发 `onPinFile`（且尊重拖拽抑制）、`compact` 隐藏根目录标题。
   - `FileTabView.test.tsx`：目录树切换按钮渲染与点击回调、`aria-pressed` 状态。
   - `ThreadDetailPanel.test.tsx`：点文件原地转化并进入左右分栏、目录树保活与高亮联动、单击预览斜体与双击标签固定、目录树收起/展开与 `active` 拖放门控、桌面端自动加宽与还原、窄屏/手机端抽屉覆盖与选完自动收起。
4. **前端质量门禁**：
   - 在 `desktop/` 下执行 `npm test`、`npm run typecheck`、`npm run build`。
   - 用 `ui-screenshot` 验证亮/暗主题与宽/窄视口下的分栏排版与文字截断。
