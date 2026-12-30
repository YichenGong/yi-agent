/**
 * 代码 / 文本文件视图：只读态用 `highlight.js` 逐行高亮并带行号，
 * 双击（或父级工具栏的 Edit）切到轻量等宽 `<textarea>` 编辑态。
 *
 * 高亮与 `MarkdownText` 的 `rehype-highlight` 同源（`highlight.js/lib/common`），
 * 围栏代码块与文件视图的配色一致；未注册语言（如 `dockerfile`）、以及超过
 * 200 KiB 的大文件回退为纯文本，保证首屏响应。
 */
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import hljs from "highlight.js/lib/common";
import "highlight.js/styles/github-dark.css";
import "../../lib/highlight-light.css";
import { highlightLanguageForPath } from "../../lib/threadFs";
import { useI18n } from "../../lib/i18n";

export interface CodeFileViewProps {
  path: string;
  /** 已保存到磁盘的内容，用于判定 `dirty`。 */
  content: string;
  /** 当前编辑缓冲（未保存的改动也在这里）。 */
  draft: string;
  onDraftChange: (next: string) => void;
  editing: boolean;
  onEnterEdit: () => void;
  wordWrap: boolean;
  onSave: () => void;
  saving: boolean;
  /**
   * 文档内跳转目标：`line`（1-based）配合单调递增的 `nonce`。
   * `nonce` 变化且处于只读态时滚动到目标行并临时高亮 2 秒。
   */
  jumpLine?: { line: number; nonce: number };
}

/** `Tab` 插入的缩进宽度。 */
const INDENT = "  ";

/** 超过该体积不再做语法高亮（UTF-8 字节），避免大文件卡住渲染。 */
const MAX_HIGHLIGHT_BYTES = 200 * 1024;

/** 行跳转后的临时高亮时长（毫秒）。 */
const JUMP_HIGHLIGHT_MS = 2000;

const utf8Encoder = new TextEncoder();

/** `highlight.js` 输出的代码编辑键位约定，与 `MarkdownFileView` 保持一致。 */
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

/**
 * 把整段高亮 HTML 按 `\n` 拆成每行独立、标签平衡的片段。
 *
 * `hljs.highlight` 的 token（块注释、多行字符串）可能横跨换行：直接按 `\n`
 * 切割会把 `<span>` 劈成两半，后续行丢样式。这里在换行处关闭当前行已打开的
 * `span`，下一行再原样重开，行号才能和每行内容一一对应。
 */
function splitHighlightedHtml(html: string): string[] {
  const lines: string[] = [];
  const openTags: string[] = [];
  let current = "";
  let i = 0;
  while (i < html.length) {
    const ch = html[i];
    if (ch === "<") {
      const end = html.indexOf(">", i);
      if (end === -1) {
        current += html.slice(i);
        break;
      }
      const tag = html.slice(i, end + 1);
      if (tag.startsWith("</")) {
        openTags.pop();
      } else {
        openTags.push(tag);
      }
      current += tag;
      i = end + 1;
      continue;
    }
    if (ch === "\n") {
      current += "</span>".repeat(openTags.length);
      lines.push(current);
      current = openTags.join("");
      i += 1;
      continue;
    }
    current += ch;
    i += 1;
  }
  current += "</span>".repeat(openTags.length);
  lines.push(current);
  return lines;
}

interface HighlightResult {
  highlighted: boolean;
  lines: string[];
}

function computeHighlight(draft: string, language: string | null, editing: boolean): HighlightResult {
  if (editing || language === null || hljs.getLanguage(language) === undefined) {
    return { highlighted: false, lines: draft.split("\n") };
  }
  if (utf8Encoder.encode(draft).length > MAX_HIGHLIGHT_BYTES) {
    return { highlighted: false, lines: draft.split("\n") };
  }
  // `ignoreIllegals` 避免手写/半截代码触发高亮器内部的异常路径。
  const { value } = hljs.highlight(draft, { language, ignoreIllegals: true });
  return { highlighted: true, lines: splitHighlightedHtml(value) };
}

export function CodeFileView({
  path,
  content,
  draft,
  onDraftChange,
  editing,
  onEnterEdit,
  wordWrap,
  onSave,
  saving,
  jumpLine,
}: CodeFileViewProps) {
  const { t } = useI18n();
  const dirty = draft !== content;
  const language = useMemo(() => highlightLanguageForPath(path), [path]);
  const { highlighted, lines } = useMemo(
    () => computeHighlight(draft, language, editing),
    [draft, language, editing],
  );

  const [highlightedLine, setHighlightedLine] = useState<number | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const handledJumpNonceRef = useRef<number | null>(null);
  const highlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const jumpNonce = jumpLine?.nonce;
  const jumpTarget = jumpLine?.line;

  useEffect(() => {
    if (jumpNonce === undefined || jumpTarget === undefined) return;
    if (handledJumpNonceRef.current === jumpNonce) return;
    handledJumpNonceRef.current = jumpNonce;
    if (editing || lines.length === 0) {
      setHighlightedLine(null);
      return;
    }
    const clamped = Math.min(lines.length, Math.max(1, Math.trunc(jumpTarget)));
    setHighlightedLine(clamped);
    const target = scrollRef.current?.querySelector<HTMLElement>(
      `[data-line-num="${clamped}"]`,
    );
    target?.scrollIntoView?.({ block: "center" });
    if (highlightTimerRef.current !== null) clearTimeout(highlightTimerRef.current);
    highlightTimerRef.current = setTimeout(() => {
      highlightTimerRef.current = null;
      setHighlightedLine(null);
    }, JUMP_HIGHLIGHT_MS);
  }, [jumpNonce, jumpTarget, editing, lines.length]);

  useEffect(() => {
    if (!editing) return;
    setHighlightedLine(null);
    if (highlightTimerRef.current !== null) {
      clearTimeout(highlightTimerRef.current);
      highlightTimerRef.current = null;
    }
  }, [editing]);

  useEffect(
    () => () => {
      if (highlightTimerRef.current !== null) {
        clearTimeout(highlightTimerRef.current);
        highlightTimerRef.current = null;
      }
    },
    [],
  );

  const rootProps = {
    "data-file-view": "code",
    "data-language": language ?? "",
    "data-dirty": dirty ? "true" : "false",
    "data-saving": saving ? "true" : "false",
    "aria-busy": saving || undefined,
  } as const;

  if (editing) {
    return (
      <div {...rootProps} data-highlighted="false" className="min-h-0 flex-1 overflow-hidden">
        <textarea
          value={draft}
          onChange={(e) => onDraftChange(e.target.value)}
          onKeyDown={(e) => handleEditorKeyDown(e, onDraftChange, onSave)}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          aria-label={t("app.files.action.edit")}
          className="h-full w-full resize-none bg-transparent px-4 py-3 font-mono text-[12px] leading-5 text-fg outline-none"
        />
      </div>
    );
  }

  const wrapClass = wordWrap ? "whitespace-pre-wrap break-words" : "whitespace-pre";

  return (
    <div
      {...rootProps}
      ref={scrollRef}
      data-highlighted={highlighted ? "true" : "false"}
      onDoubleClick={onEnterEdit}
      className="min-h-0 flex-1 overflow-auto bg-panel/50 py-2"
    >
      <div
        className={`font-mono text-[12px] leading-5 text-fg ${wordWrap ? "w-full" : "w-max min-w-full"}`}
      >
        {lines.map((line, index) => {
          const lineNum = index + 1;
          const jumped = highlightedLine === lineNum;
          return (
          <div
            key={index}
            data-code-line=""
            data-line-num={lineNum}
            data-highlighted-line={jumped ? "true" : undefined}
            className={`flex${jumped ? " bg-accent-soft" : ""}`}
          >
            <span
              data-line-number=""
              aria-hidden="true"
              className="sticky left-0 w-12 shrink-0 select-none bg-panel/80 pr-3 text-right text-fg-faint"
            >
              {index + 1}
            </span>
            {highlighted ? (
              <span
                data-code-content=""
                className={`min-w-0 flex-1 pr-4 ${wrapClass}`}
                // hljs 已对输入做 HTML 实体转义，仅输出受控的 token span。
                dangerouslySetInnerHTML={{ __html: line }}
              />
            ) : (
              <span data-code-content="" className={`min-w-0 flex-1 pr-4 ${wrapClass}`}>
                {line}
              </span>
            )}
          </div>
          );
        })}
      </div>
    </div>
  );
}
