import {
  createContext,
  memo,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useSyncExternalStore,
  type ComponentPropsWithoutRef,
} from "react";
import type { PluggableList } from "unified";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import remarkMath from "remark-math";
import rehypeKatex from "rehype-katex";
import rehypeHighlight from "rehype-highlight";
import { openUrl } from "@tauri-apps/plugin-opener";
import { isRemoteClient, openExternalLink } from "../lib/platform";
import "highlight.js/styles/github-dark.css";
import "../lib/highlight-light.css";
import "katex/dist/katex.min.css";
import { rehypeSearchMark } from "../lib/rehypeSearchMark";
import { preprocessMath } from "../lib/preprocessMath";
import {
  useOptionalWorkspaceFileOpener,
  type WorkspaceFileOpener,
} from "../contexts/WorkspaceFileOpenerContext";
import {
  markdownUrlTransform,
  parseInlineCodeFileRef,
  parseMarkdownFileHref,
  type ParsedWorkspaceFileRef,
} from "../lib/workspaceFileLink";
import { workspaceFileStatKey } from "../lib/workspaceFileStat";

// remark-math 只在 `singleDollarTextMath` 开启时才把单 `$...$` 当行内公式；
// 货币误判已由 `preprocessMath` 先行转义兜底。
const REMARK_PLUGINS: PluggableList = [remarkGfm, [remarkMath, { singleDollarTextMath: true }]];

/**
 * 当前 Markdown 文档所在目录（相对 workspace 根），由 `MarkdownText` 的
 * `baseDir` 注入。经 Context 而不是 props 传到 `a`/`code` 组件：`components`
 * 对象因此保持模块级稳定，流式重渲染时 react-markdown 不会重建子树。
 */
const BaseDirContext = createContext("");

/**
 * 标记「当前 code 位于 pre（围栏代码块）内」。react-markdown 的 `pre` 组件
 * 提供，`code` 组件读取：仅靠 `language-*` 类名挡不住无语言围栏代码。
 */
const InPreContext = createContext(false);

/**
 * 标记「当前 code 位于链接文本内」。链接本身已渲染成可点击元素时，内部的行内
 * 代码不能再嵌套第二个 `role="link"`：嵌套交互元素不符合可访问性语义，且内外
 * 两层处理器会各触发一次 `openFile`（双开）。所有 `MarkdownLink` 分支都提供
 * `true`（含惰性 span 与 http(s) `<a>`）。
 */
const InLinkContext = createContext(false);

interface MarkdownLinkProps extends ComponentPropsWithoutRef<"a"> {
  node?: unknown;
}

interface MarkdownCodeProps extends ComponentPropsWithoutRef<"code"> {
  node?: unknown;
}

/**
 * 订阅并校验一个已解析的工作区文件引用：只有 statStore 报告 `kind === "file"`
 * 时才返回条目（其中可能带 `resolvedPath`）。
 *
 * 无论有没有 opener / 解析是否成功 / 是否命中，hook 都无条件调用，保证组件在
 * 状态之间切换时 hook 顺序稳定；无订阅时用空订阅与稳定的 `null` 快照。
 */
function useVerifiedFileEntry(
  opener: WorkspaceFileOpener | null,
  parsed: ParsedWorkspaceFileRef | null,
) {
  const statStore = opener?.statStore ?? null;
  const threadId = opener?.threadId ?? null;
  const preferredWorktree = opener?.preferredWorktree ?? null;
  const relPath = opener && parsed ? parsed.relPath : null;
  const statKey =
    statStore && threadId !== null && relPath !== null
      ? workspaceFileStatKey(threadId, relPath, preferredWorktree)
      : null;

  const subscribe = useCallback(
    (listener: () => void) => {
      if (!statStore || statKey === null) return () => {};
      return statStore.subscribe(statKey, listener);
    },
    [statStore, statKey],
  );
  const entry = useSyncExternalStore(subscribe, () => {
    if (!statStore || threadId === null || relPath === null) return null;
    return statStore.getSnapshot(threadId, relPath, preferredWorktree);
  });

  useEffect(() => {
    if (!statStore || threadId === null || relPath === null) return;
    statStore.ensureChecked(threadId, relPath, preferredWorktree);
    // `entry` 必须在依赖里：`invalidateMissing` 清掉 `missing` 缓存并通知后，
    // 快照从条目变成 `null`，只有重新触发本 effect 才会再次探测，把新出现的
    // 文件升级成可点击链接。真实 store 的 `ensureChecked` 对新鲜缓存/在途请求
    // 幂等，条目到达后再触发一次不会造成循环。
  }, [statStore, threadId, relPath, preferredWorktree, entry]);

  return entry?.kind === "file" ? entry : null;
}

/**
 * Markdown 链接：
 * - http(s) → 系统浏览器打开（桌面走 Tauri opener；远程(iOS)构建没有该插件，
 *   退回 webview 的 window.open。非 Tauri 环境(vitest / 浏览器开发)下会 reject，
 *   吞掉即可）。
 * - 其他 → 若处于工作区上下文且 statStore 确认文件存在，渲染成可点击的
 *   `role="link"`（开在右侧栏，`resolvedPath` 可指向 worktree 内的真实位置）；
 *   否则渲染为惰性文本，避免 webview 被导航走或整页重载。
 */
function MarkdownLink({ href, children, node: _node }: MarkdownLinkProps) {
  const opener = useOptionalWorkspaceFileOpener();
  const baseDir = useContext(BaseDirContext);
  const isHttp = !!href && /^https?:/i.test(href);
  // 解析失败/无 opener 时 parsed 为 null；hook 仍无条件调用。
  const parsed =
    !isHttp && href && opener
      ? parseMarkdownFileHref(href, { workspaceRoot: opener.workspaceRoot, baseDir })
      : null;
  const entry = useVerifiedFileEntry(opener, parsed);
  // 链接文本内的行内代码不再二次链接化（见 InLinkContext）。
  const linkChildren = (
    <InLinkContext.Provider value={true}>{children}</InLinkContext.Provider>
  );

  if (isHttp) {
    return (
      <a
        href={href}
        onClick={(e) => {
          e.preventDefault();
          void openExternalLink(href, { remote: isRemoteClient(), native: openUrl }).catch(
            () => {},
          );
        }}
        rel="noreferrer"
      >
        {linkChildren}
      </a>
    );
  }

  if (opener && parsed && entry) {
    const resolvedPath = entry.resolvedPath ?? parsed.relPath;
    const open = () => opener.openFile(resolvedPath, { line: parsed.line });
    return (
      <span
        role="link"
        tabIndex={0}
        title={resolvedPath}
        className="cursor-pointer text-accent-fg hover:underline"
        onClick={(e) => {
          e.preventDefault();
          open();
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            open();
          }
        }}
      >
        {linkChildren}
      </span>
    );
  }

  // 非 http(s)（相对路径、被 urlTransform 清空的危险协议等）渲染为惰性文本。
  return <span>{linkChildren}</span>;
}

/**
 * 行内代码 / 围栏代码块：
 * - 围栏代码（`pre > code` 或 `language-*` 类名）永不链接化，原样透传 class
 *   （保留 highlight.js 的 `hljs` 等）。
 * - 行内代码仅在 children 是单个纯文本且 statStore 确认文件存在时可点击
 *   （click / Enter / Space 开在右侧栏）；`missing` / `dir` 保持普通 `<code>`。
 */
function MarkdownCode({ children, className, node: _node, ...props }: MarkdownCodeProps) {
  const opener = useOptionalWorkspaceFileOpener();
  const baseDir = useContext(BaseDirContext);
  const inPre = useContext(InPreContext);
  const inLink = useContext(InLinkContext);
  const isFenced = inPre || !!className?.includes("language-");
  const inlineText =
    !isFenced && !inLink && typeof children === "string" ? children : null;
  const parsed =
    inlineText !== null && opener
      ? parseInlineCodeFileRef(inlineText, { workspaceRoot: opener.workspaceRoot, baseDir })
      : null;
  const entry = useVerifiedFileEntry(opener, parsed);

  if (!opener || !parsed || !entry) {
    return (
      <code {...props} className={className}>
        {children}
      </code>
    );
  }

  const resolvedPath = entry.resolvedPath ?? parsed.relPath;
  const open = () => opener.openFile(resolvedPath, { line: parsed.line });
  const linkClassName = [className, "cursor-pointer text-accent-fg hover:underline"]
    .filter(Boolean)
    .join(" ");
  return (
    <code
      {...props}
      className={linkClassName}
      role="link"
      tabIndex={0}
      title={resolvedPath}
      onClick={(e) => {
        e.preventDefault();
        open();
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          open();
        }
      }}
    >
      {children}
    </code>
  );
}

/** 让 `MarkdownCode` 通过 Context 感知自己位于围栏代码块内（不依赖 `language-*`）。 */
function PreBlock({
  children,
  node: _node,
  ...props
}: ComponentPropsWithoutRef<"pre"> & { node?: unknown }) {
  return (
    <InPreContext.Provider value={true}>
      <pre {...props}>{children}</pre>
    </InPreContext.Provider>
  );
}

/**
 * agentMessage 的 markdown 渲染。按 `text` 记忆:流式时只有正在增长的那条消息
 * 重解析,历史消息命中 memo 不重渲染。
 *
 * 不启用 rehype-raw —— react-markdown 默认丢弃原始 HTML,天然防 XSS。
 *
 * 三个宽度收口点（手机窄屏上 agent 常输出长表格/长命令行）：
 * - `TableBlock`：把 `table` 包进 `overflow-x-auto` 的盒子，让表格**在自己的框内**
 *   横向滚动。原先没有这层，表格（实测 615px，视口仅 390pt）会把 markdown 容器
 *   一路撑宽到整个会话列，`ChatView` 因此可横向拖动、左移后右侧全是空白。
 * - `prose-img:max-w-full`：typography 基准里 `img` 只有上下外边距（无 `max-width`），
 *   宽图会顶破气泡；`overflow-x-hidden` 一旦生效，超出的部分将**永久不可达**。
 * - `break-words`：长 URL、无空格哈希这类不可断词的 inline 内容就地折行。
 *
 * `pre` 不必再加 `overflow-x-auto`：typography 基准已给 `pre { overflow-x: auto }`，
 * 代码块本来就是自己的滚动容器。
 */
const TableBlock = ({
  children,
  node: _node,
  ...props
}: ComponentPropsWithoutRef<"table"> & { node?: unknown }) => (
  // `node` 是 react-markdown 注入的 AST 节点，不能落到 DOM 上（会渲染成
  // `node="[object Object]"`）；解构剔除后其余属性照常透传。
  // 外层只负责收口滚动；`table` 自身的样式（含 prose 的 `width`）不受影响。
  <div className="overflow-x-auto">
    <table {...props}>{children}</table>
  </div>
);

/**
 * 模块级常量：react-markdown 在 `components` 引用变化时会重建渲染管线/
 * 卸载重组子树；流式期间每次 delta 都换新对象会让整条消息的节点全部重来。
 */
const MARKDOWN_COMPONENTS: Components = {
  a: MarkdownLink,
  code: MarkdownCode,
  pre: PreBlock,
  table: TableBlock,
};

export const MarkdownText = memo(
  function MarkdownText({
    text,
    query = "",
    baseDir = "",
  }: {
    text: string;
    query?: string;
    baseDir?: string;
  }) {
    // 插件数组按 query 记忆：rehype 插件是有状态的闭包，每次渲染都换新对象会让
    // react-markdown 认为管线变了而整体重建。
    //
    // 类型必须写成 `PluggableList`（来自 unified）。三点实测：`as const` 会因
    // readonly 元组不可赋值给可变元组而失败；`react-markdown` **不导出**
    // `Pluggable`；`unified` 的 `PluggableList` 才是对的。
    //
    // 顺序要紧：`rehypeKatex` 先把数学节点变成 `.katex` 子树；`rehypeHighlight`
    // 随后切代码块；`rehypeSearchMark` 最后在文本节点里找命中（它已跳过 KaTeX 子树，
    // 不会把 `<mark>` 注入公式）。
    //
    // `rehype-katex@7` 的 `Options` 类型省略了 `throwOnError`，但运行时原样透传给
    // KaTeX；这里用最小 cast 声明「非法 LaTeX 不抛异常」。
    const rehypePlugins = useMemo(
      (): PluggableList => [
        [
          rehypeKatex,
          { throwOnError: false, strict: "ignore" } as unknown as Parameters<typeof rehypeKatex>[0],
        ],
        rehypeHighlight,
        [rehypeSearchMark, { query }],
      ],
      [query],
    );
    const normalizedText = useMemo(() => preprocessMath(text), [text]);
    return (
      <div className="prose prose-invert max-w-none break-words prose-img:max-w-full prose-pre:bg-panel">
        <BaseDirContext.Provider value={baseDir}>
          <ReactMarkdown
            remarkPlugins={REMARK_PLUGINS}
            rehypePlugins={rehypePlugins}
            urlTransform={markdownUrlTransform}
            components={MARKDOWN_COMPONENTS}
          >
            {normalizedText}
          </ReactMarkdown>
        </BaseDirContext.Provider>
      </div>
    );
  },
  (prev, next) =>
    prev.text === next.text && prev.query === next.query && prev.baseDir === next.baseDir,
);

/**
 * 一条 agent 消息气泡（静态包装 + markdown）。整体 memo：
 * `ChatView` 在流式期间每个 delta 都会重渲染，若只有内层 `MarkdownText` 被 memo，
 * 外层包装 div 仍会被重建并参与 diff——定稿的历史消息因此被反复「重新渲染」，
 * 白占主线程、饿死侧栏 spinner 的动画帧。按 `text` 判定即可：文本变了才需要重解析。
 */
export const AgentMessage = memo(
  function AgentMessage({ text, query = "" }: { text: string; query?: string }) {
    return (
      <div className="my-1 w-full">
        <MarkdownText text={text} query={query} />
      </div>
    );
  },
  (prev, next) => prev.text === next.text && prev.query === next.query,
);
