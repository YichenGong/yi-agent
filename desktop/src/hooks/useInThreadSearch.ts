/**
 * `App.tsx` 的「会话内搜索（Cmd+F）」关注点。
 *
 * 从 `App` 原样搬出：搜索栏开关、输入防抖、`useTranscriptSearch` 接线、rAF 滚动
 * 定位、`Cmd/Ctrl+F` 与 `Escape` 快捷键编排。搬迁是**逐字**的——防抖窗口、
 * rAF 选当前命中、切换会话即关闭与门控 ref 任何一处改动都会让长会话搜索的
 * 时序回归，故逻辑体一个字符不改。
 *
 * 依赖经 `deps` 整体注入：`currentId` / `settingsOpen` 是 App 的渲染期快照，
 * `current` 是当前会话视图快照（用于 `items`、`structuralVersion` 与审批门控）。
 * 模块级导入（`useTranscriptSearch` / `SEARCH_DEBOUNCE_MS` / `useEscapeKey` /
 * `createHeightBook` / `DEFAULT_LIMITS` / `TranscriptWindowApi`）直接在此文件导入。
 */
import { useCallback, useEffect, useRef, useState } from "react";

import { createHeightBook } from "../lib/heightBook";
import { DEFAULT_LIMITS } from "../lib/transcriptWindow";
import type { ThreadView } from "../lib/threadStore";
import { useEscapeKey } from "../ui/useEscapeKey";
import { SEARCH_DEBOUNCE_MS, useTranscriptSearch } from "./useTranscriptSearch";
import type { TranscriptWindowApi } from "./useTranscriptWindow";

export interface UseInThreadSearchDeps {
  /** 当前会话 id（渲染期快照）；`null` = 无选中会话。 */
  currentId: string | null;
  /** 设置面板是否打开（打开时 Cmd+F 让位给面板）。 */
  settingsOpen: boolean;
  /** 当前会话视图渲染期快照（不是 ref），用于命中计数与审批门控。 */
  current: ThreadView | null;
}

export function useInThreadSearch({
  currentId,
  settingsOpen,
  current,
}: UseInThreadSearchDeps) {
  /**
   * 会话内搜索（Cmd+F）的三份状态。
   *
   * `searchInput` 是输入框原文，`searchQuery` 是**防抖后**真正喂给 `ChatView` 的
   * 值——每次敲字都会让可见消息重解析 markdown，不防抖长会话会卡。
   */
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchInput, setSearchInput] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  /**
   * 转录**真正的滚动容器**句柄，由 `ChatView` 的 `scrollerRef` 回填。
   *
   * 不能用 App 自己那层 `relative` 容器：它不滚动，`scrollTop` 恒为 0，
   * `initialActiveIndex` 的"视口"会退化成"内容最顶端"，每次打开都跳第一个命中。
   */
  const transcriptRef = useRef<HTMLDivElement>(null);
  const captureTranscriptRef = useRef<(() => void) | null>(null);

  /**
   * 搜索的估算高度簿记。**独立于** `ChatView` 里那本：搜索只需要「未挂载区间
   * 大致在哪」，不需要与渲染的容差收敛同步，分开可避免两处互相干扰。
   */
  const [searchBook] = useState(() => createHeightBook());
  /** `ChatView` 回填的窗口 API：搜索跳转要在事件处理器里命令式开窗。 */
  const transcriptWindowRef = useRef<TranscriptWindowApi | null>(null);

  const search = useTranscriptSearch({
    containerRef: transcriptRef,
    open: searchOpen,
    query: searchQuery,
    // 计数必须覆盖全量历史：窗口化后 DOM 里只有一页。
    items: current?.session.items ?? [],
    structuralVersion: current?.session.structuralVersion ?? 0,
    book: searchBook,
    // 命中多半不在挂载区，必须请求开窗；`ChatView` 那边负责等待挂载后对位。
    onJump: (index) => {
      transcriptWindowRef.current?.requestFocus({
        index,
        before: DEFAULT_LIMITS.buffer,
        after: 3 * DEFAULT_LIMITS.buffer,
      });
    },
  });

  // 输入防抖：只有停手 120ms 才让 ChatView 重新解析 markdown。
  useEffect(() => {
    if (!searchOpen) return;
    const id = setTimeout(
      () => setSearchQuery(searchInput),
      SEARCH_DEBOUNCE_MS,
    );
    return () => clearTimeout(id);
  }, [searchInput, searchOpen]);

  // mark 落地后按视口选当前命中。用 rAF 等一帧，确保 rehype 的输出已在 DOM。
  useEffect(() => {
    if (!searchOpen || searchQuery.trim() === "") return;
    const id = requestAnimationFrame(() => search.reselect());
    return () => cancelAnimationFrame(id);
  }, [searchOpen, searchQuery, search.reselect]);

  const closeSearch = useCallback(() => {
    setSearchOpen(false);
    setSearchInput("");
    setSearchQuery("");
  }, []);

  // 切换会话即关闭：旧 DOM 的命中序号没有意义。
  useEffect(() => {
    closeSearch();
  }, [currentId, closeSearch]);

  /**
   * Cmd/Ctrl+F 的进入条件，收敛进 ref。
   *
   * 监听器只装一次；直接闭包读 state 会读到**首次渲染**时的值（那时会话还
   * 没选上），于是进了会话 Cmd+F 仍然没反应。
   */
  const canSearchRef = useRef(false);
  canSearchRef.current =
    currentId !== null &&
    !settingsOpen &&
    current?.approval == null;

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.key.toLowerCase() !== "f") return;
      if (!canSearchRef.current) return;
      // 拦掉 webview 自带的查找：我们要的是会话内查找条，不是整页查找。
      e.preventDefault();
      setSearchOpen(true);
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  // Esc 关闭并清空。
  useEscapeKey(searchOpen, closeSearch);

  return {
    searchOpen,
    setSearchOpen,
    searchInput,
    setSearchInput,
    searchQuery,
    transcriptRef,
    captureTranscriptRef,
    searchBook,
    transcriptWindowRef,
    search,
    closeSearch,
  };
}
