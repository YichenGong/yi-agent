/**
 * Markdown 文件视图：默认复用 `MarkdownText` 渲染预览，源码模式是轻量
 * 等宽 `<textarea>`（`Tab` 缩进两空格、`Cmd/Ctrl+S` 保存）。
 *
 * 预览始终读 `draft` 而不是已保存的 `content`：父级（`FileTabView`）把
 * 未保存的编辑缓冲传进来，切回预览就能立刻看到改动。
 */
import type { KeyboardEvent } from "react";
import { MarkdownText } from "../MarkdownText";
import { useI18n } from "../../lib/i18n";
import { dirNameOf } from "../../lib/workspaceFileLink";

export type MarkdownFileMode = "preview" | "source";

export interface MarkdownFileViewProps {
  /** 已保存到磁盘的内容，用于判定 `dirty`。 */
  content: string;
  /** 当前编辑缓冲（未保存的改动也在这里）。 */
  draft: string;
  onDraftChange: (next: string) => void;
  mode: MarkdownFileMode;
  onSave: () => void;
  saving: boolean;
  /**
   * 当前打开的文件相对路径（如 `docs/superpowers/specs/design.md`）。
   * 预览模式下据此计算 `baseDir`，让文档里的相对链接按文档所在目录解析。
   */
  path?: string;
}

/** `Tab` 插入的缩进宽度。 */
const INDENT = "  ";

/**
 * 轻量编辑器的键盘约定，Markdown 源码与代码编辑器共用同一套：
 * - `Cmd/Ctrl+S`：阻止浏览器保存网页，改调 `onSave`；
 * - `Tab`：在光标处插入两空格（选中文本时替换），阻止焦点跳出 textarea。
 *
 * 受控 textarea 的值要等父级回传新 `draft` 才更新；这里先同步写 DOM 与
 * 光标，保证父级不立即重渲染时按键也有可见反馈。
 */
function handleEditorKeyDown(
  e: KeyboardEvent<HTMLTextAreaElement>,
  onDraftChange: (next: string) => void,
  onSave: () => void,
): void {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
    e.preventDefault();
    onSave();
    return;
  }
  if (e.key !== "Tab" || e.altKey || e.metaKey || e.ctrlKey) return;
  e.preventDefault();
  const el = e.currentTarget;
  const start = el.selectionStart ?? el.value.length;
  const end = el.selectionEnd ?? start;
  const nextValue = el.value.slice(0, start) + INDENT + el.value.slice(end);
  const caret = start + INDENT.length;
  onDraftChange(nextValue);
  if (el.value !== nextValue) {
    el.value = nextValue;
  }
  el.setSelectionRange(caret, caret);
}

export function MarkdownFileView({
  content,
  draft,
  onDraftChange,
  mode,
  onSave,
  saving,
  path,
}: MarkdownFileViewProps) {
  const { t } = useI18n();
  const dirty = draft !== content;
  const isPreview = mode === "preview";
  const baseDir = path ? dirNameOf(path) : "";

  return (
    <div
      data-file-view="markdown"
      data-mode={mode}
      data-dirty={dirty ? "true" : "false"}
      data-saving={saving ? "true" : "false"}
      aria-busy={saving || undefined}
      className={
        isPreview
          ? "max-w-none min-h-0 flex-1 overflow-auto px-5 py-4"
          : "min-h-0 flex-1 overflow-hidden"
      }
    >
      {isPreview ? (
        <MarkdownText text={draft} baseDir={baseDir} />
      ) : (
        <textarea
          value={draft}
          onChange={(e) => onDraftChange(e.target.value)}
          onKeyDown={(e) => handleEditorKeyDown(e, onDraftChange, onSave)}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          aria-label={t("app.files.mode.source")}
          className="h-full w-full resize-none bg-transparent px-4 py-3 font-mono text-[12px] leading-5 text-fg outline-none"
        />
      )}
    </div>
  );
}
