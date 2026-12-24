# 拖拽文件自动转为附件与附件卡片 UI 改版设计

日期：2026-12-24

## 1. 背景与目标

当前桌面端存在两处体验与视觉断层：

1. **拖拽与附件割裂**：用户将本地文档（如 PDF、DOCX）或图片（如 PNG、JPG）拖入输入框时，`App.tsx` 的 `dropPathsIntoDraft` 会把文件路径以纯文本形式插进 `textarea` 光标处，而不会进入待发附件列表（`pending[threadId]`）。用户若想让模型按文档/图片协议读取，仍需点击回形针重新在文件对话框里寻找文件。
2. **附件芯片视觉偏平**：现有 `AttachmentChips.tsx` 渲染为细长小胶囊（`rounded border border-line bg-raised px-2 py-0.5`），没有文件类型视觉锚点，关闭按钮只是文字末尾的纯字符 `×`，缺少层次感与辨识度。

本次改造目标：

- **智能分流拖拽路径**：白名单内的文档与图片拖入输入框后直接进入当前会话的待发附件列表，渲染为上方附件卡片；文件夹及非白名单文件（如 `.rs`、`.ts`、`.json` 等代码文件）保留原有行为，以路径形式插入输入框光标处。
- **附件卡片 UI 统一改版**：点击左下角回形针添加附件与拖拽添加附件共用新版圆角矩形卡片，参考目标设计提供文件类型语义配色徽标、右上角悬浮有层次的圆形 `×` 关闭按钮，以及与输入区之间的柔和分隔线。
- **保持既有边界**：左下角回形针触发按钮形态、后端附件与图片协议、发送时序与按会话隔离策略均保持不变。

## 2. 需求与非目标

### 2.1 需求

- **R1 智能分流**：新增纯函数 `classifyDroppedPaths(paths)`，依据 `IMAGE_EXTENSIONS` 与 `ATTACHMENT_EXTENSIONS`（扩展名大小写不敏感）将拖入路径拆分为 `attachments` 与 `textPaths`；支持一次拖入混合多文件与目录。
- **R2 待发附件去重入列**：桌面端点击选择与拖拽入列共用 `enqueuePendingAttachments(threadId, items)`，对同一会话内已存在相同 `path` 的待发项自动去重，保持先入顺序。
- **R3 仅附件拖入不扰动草稿**：若一次拖入全部被分流为附件（`textPaths.length === 0`），不修改草稿文本、不移动光标。
- **R4 圆角矩形附件卡片**：`AttachmentChips` 改为独立顶栏区域（有附件时带底部分隔线，无附件时返回 `null`），每张卡片为带圆角、微底色、细边框与柔和阴影的圆角矩形，留足间距防止右上角悬浮关闭按钮被裁切或重叠。
- **R5 文件类型语义徽标与双主题配色**：
  - 文档类左侧显示等高圆角矩形徽标（如 `PDF`、`DOCX`、`CSV`、`HTML`、`TXT`/`MD`/`RTF`），按类型使用独立语义色，在 `:root`（深色）与 `[data-theme="light"]`（浅色）中成对声明 6 位小写 hex token，满足 `themeContrast.test.ts` 门禁。
  - 图片类左侧显示等高圆角缩略图（`AttachmentThumb` 调整为 `h-6 w-6 rounded-md`），待发占位态下呈现柔和圆角占位块并保留原有 `data-testid="attachment-thumb"` 与 `title` 契约。
- **R6 有层次的右上角 `×` 关闭按钮**：定位在卡片右上角外缘的圆形徽章按钮，拥有独立于卡片的前景底色、边框与微阴影，hover / focus-visible 时层次进一步增强；保留 `aria-label={t("input.removeAttachment", { name: label })}`。

### 2.2 非目标

- 不修改左下角回形针按钮的图标、尺寸与样式契约（`MessageInput.test.tsx` L653-664）。
- 不修改后端 `attachments.rs`、`read_document` 或图片/文档白名单。
- 不改动已发送用户气泡内的附件样式（`ChatView.tsx`）。
- 不新增本地图片预览的原生 Tauri fs 通路（沿用 `AttachmentThumb` 既有 `pending` 中性占位逻辑）。

## 3. 架构与数据流设计

### 3.1 纯函数分流：`desktop/src/lib/attachmentLimits.ts`

新增导出函数：

```ts
export interface ClassifiedDrop {
  attachments: PendingAttachment[];
  textPaths: string[];
}

export function classifyDroppedPaths(paths: readonly string[]): ClassifiedDrop
```

分类规则：
1. 对每条路径取 `extensionOf(path)`（内部取最后一段的 `.ext` 并转小写）。
2. 若命中 `IMAGE_EXTENSIONS`，构建 `{ path, name: fileNameOf(path), size: 0, kind: "image" }` 推入 `attachments`。
3. 否则若命中 `ATTACHMENT_EXTENSIONS`，构建 `{ path, name: fileNameOf(path), size: 0, kind: "document" }` 推入 `attachments`。
4. 否则（目录、无扩展名、非白名单代码文件等）原样推入 `textPaths`。

同时对单次拖入内重复的同 `path` 附件去重，确保输出干净。

### 3.2 统一入列：`desktop/src/hooks/useComposerActions.ts`

在 `useComposerActions` 中抽离并导出 `enqueuePendingAttachments(id: string, items: PendingAttachment[])`（或对外暴露 `addPendingAttachments(items: PendingAttachment[])`）：
- 按 `existing.some((e) => e.path === item.path)` 过滤已存在于当前会话 `pending[id]` 的路径，追加剩余项。
- `pickIntoSession` 改调该函数入列，消除两处各自拼接数组导致的重复路径与 `key` 冲突风险。

### 3.3 拖拽回调：`desktop/src/App.tsx`

将 `dropPathsIntoDraft` 升级为 `handleDroppedPaths(paths: string[])`：
1. 若 `store.currentId` 为空，直接返回。
2. 调用 `const { attachments, textPaths } = classifyDroppedPaths(paths)`。
3. 若 `attachments.length > 0`，调用 `addPendingAttachments(attachments)`。
4. 若 `textPaths.length > 0`，沿用 `insertDroppedPaths(store.view(id).draft, composerCaret.current, textPaths)` 写回草稿并触发 `caretSeek`。
5. `useDragDropPaths` 的窗口级订阅、平台 DPI 坐标换算与卡片 `dropActive` 高亮逻辑保持不变。

## 4. UI 与视觉设计

### 4.1 布局结构（`desktop/src/components/AttachmentChips.tsx`）

```text
+-------------------------------------------------------------------+
|  +---------------------------+  (×)                               |
|  | [PDF] 10_ES_2021_Codi...  |                                    |
|  +---------------------------+                                    |
|-------------------------------------------------------------------| <- border-b border-line
|  Ask anything...                                                  |
|                                                                   |
|  [paperclip]                         [Mode] [Model] [Send]        |
+-------------------------------------------------------------------+
```

- 容器：`data-testid="attachment-chips"`，类名为 `flex flex-wrap gap-2.5 border-b border-line px-3.5 pb-2.5 pt-3`。
- 卡片：`relative inline-flex items-center gap-2 rounded-xl border border-line bg-panel/70 px-2.5 py-1.5 text-xs text-fg shadow-xs`（浅色下为极柔和冷灰圆角矩形，深色下为略高于 `surface` 的冷炭灰，不抢正文焦点）。
- 文件名：`<span className="max-w-[11rem] truncate font-medium text-fg" title={a.path}>{label}</span>`。
- 文件大小：仅当 `a.size > 0` 时渲染 `<span className="shrink-0 text-[11px] text-fg-subtle">{formatSize(a.size)}</span>`（保持 `size: 0` 不显示 `0 B` 的契约）。

### 4.2 文件类型徽标与双主题 Token（`desktop/src/index.css`）

在 `:root`（深色）与 `[data-theme="light"]`（浅色）中成对新增 6 位小写 hex 语义 token，并通过 `@theme inline` 暴露为 Tailwind 颜色工具类：

| 类型 | 扩展名 | 徽标文案 | 浅色 hex | 深色 hex | 文字色 |
|---|---|---|---|---|---|
| PDF | `pdf` | `PDF` | `#d94848` | `#c94141` | `#ffffff` |
| Word | `docx` | `DOCX` | `#2f6feb` | `#3b82f6` | `#ffffff` |
| 表格 | `csv` | `CSV` | `#1f883d` | `#2ea043` | `#ffffff` |
| 网页 | `html`, `htm` | `HTML` | `#c26a19` | `#d97706` | `#ffffff` |
| 文本/其他 | `txt`, `md`, `rtf`, fallback | 大写扩展名或 `FILE` | `#5a6473` | `#64748b` | `#ffffff` |

Token 命名：
- `--attach-badge-pdf`
- `--attach-badge-doc`
- `--attach-badge-sheet`
- `--attach-badge-web`
- `--attach-badge-text`

所有 token 均满足：
- 在 `:root` 与 `[data-theme="light"]` 中均以 6 位小写 hex 声明；
- 不触碰 `themeContrast.test.ts` 中已锁定的 `--accent-soft` / `--line-strong` 等门禁值；
- 徽标前景 `#ffffff` 在各徽标底色上保持高对比清晰可读（可补充对应测试验证）。

### 4.3 图片缩略图（`desktop/src/components/AttachmentThumb.tsx`）

- 尺寸从 `h-10 w-10` 统一调整为 `h-6 w-6 rounded-md`（与文档徽标等高，保证混排卡片高度一致）。
- `pending` 读取失败占位与加载中占位保留 `data-testid="attachment-thumb"` 与 `title={t("app.attachmentPendingPreview")}`，内部以柔和线条图片 SVG 图标替代纯空白方块，提升辨识度。
- 非 `pending` 读取失败仍保留 `data-testid="attachment-thumb-error"` 与既有失败语义。

### 4.4 右上角有层次的 `×` 关闭按钮

- 位置：`absolute -right-1.5 -top-1.5`
- 形态：`flex h-5 w-5 items-center justify-center rounded-full border border-line-strong bg-surface text-fg-subtle shadow-sm transition-colors hover:border-fg-subtle hover:bg-raised hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle`
- 图标：10×10 细线条 SVG 叉号（`strokeWidth={1.75}`、`aria-hidden="true"`）。
- 可访问性：保留 `type="button"` 与 `aria-label={t("input.removeAttachment", { name: label })}`。

## 5. 测试与验收计划

1. **纯函数单测**（`desktop/src/lib/attachmentLimits.test.ts`）：
   - 覆盖文档、图片、大小写扩展名、混合拖入（文档 + 图片 + 目录 + `.ts` 代码文件）、重复路径去重、空输入。
2. **组件单测**（`desktop/src/components/AttachmentChips.test.tsx`）：
   - 保留全部既有测试契约（`attachment-chips`、`size: 0` 省略、`name` 回退、`title`、`移除 <name>`、`attachment-thumb`、`attachment-thumb-error`）；
   - 新增断言：各扩展名渲染对应类型徽标（如 `PDF`、`DOCX`、`CSV`、`HTML`、`TXT`）、关闭按钮独立圆形徽章形态。
3. **集成单测**（`desktop/src/App.test.tsx`）：
   - 拖入 PDF / PNG 进入 `composer-card` → 出现附件卡片且不污染草稿文本，点击 Send 按图片 → 文档 → 文本顺序发送；
   - 拖入混合路径（PDF + 目录）→ PDF 成附件卡片，目录路径插入光标处；
   - 重复拖入同一 PDF → 去重只显示一张卡片；
   - 既有拖入目录/无扩展名路径用例全部保持通过。
4. **对比度与视觉验收**：
   - 运行 `themeContrast.test.ts` 验证双主题门禁；
   - 使用 `ui-screenshot` skill 在浅色/深色主题下截图验证卡片圆角、分隔线、徽标配色与右上角 `×` 按钮层次感（无裁切、无重叠）。
