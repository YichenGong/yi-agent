/**
 * 受管后台进程详情：单行面包屑 + 精简头部 + 分段日志阅读器 + 内联终止确认。
 *
 * 与 `SubagentTrace` 共享同一套版式约定（spec §6）：
 *
 * * **面包屑是唯一的返回路径**（`‹ 全部`），外层 `ThreadDetailPanel` 不再画第二条
 *   返回按钮——两个入口指向同一个回调，多一个只会让人不知道点哪个。
 * * **精简头部**只留三样能回答「它还好吗」的东西：状态图标、进程名、一行元信息
 *   （状态词 · pid · 耗时 · 退出码 · 防休眠）。命令、`cwd`、`process_id`、
 *   退出策略都在 `ⓘ` 折叠面板里：它们是一次性事实，占着窄栏的常驻空间没有收益。
 * * **stdout / stderr 分段**而不是上下两栏。260px 宽的侧栏里上下各半栏谁也读不清，
 *   而绝大多数时候用户只关心其中一路；`stderr` 有内容时用红点 + 行数提醒「另一路
 *   有话要说」，不用切过去也知道。
 * * **内联二次确认**替代原来的 `w-80` 遮罩弹窗：弹窗比侧栏还宽，会把 260px 的栏
 *   撑破，而且遮住用户要对照的输出。
 *
 * 输出由调用方增量拉取后传进来（本组件不轮询），这样「只在详情打开时拉」这条约束
 * 由唯一的数据所有者（`App`）负责，组件保持可独立测试。
 */
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ProcessInfo } from "../lib/protocol";
import {
  countLines,
  formatElapsed,
  isActive,
  processDisplayName,
  processPresentation,
  requestsIdleSleepPrevention,
} from "../lib/processes";
import { ProcessStatusIcon } from "./ProcessStatusIcon";
import { useI18n } from "../lib/i18n";

type Stream = "stdout" | "stderr";

/** 距底多少像素以内仍算「贴底」。与 `ChatView` 的追尾阈值保持一致。 */
const FOLLOW_THRESHOLD_PX = 8;

/** 「已复制」标签的复位延迟。 */
const COPIED_RESET_MS = 2000;

/** 一行「键：值」的紧凑元数据；值允许折行（命令与路径可能很长）。 */
function DetailRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <>
      <dt className="shrink-0 text-fg-subtle">{label}</dt>
      <dd className="min-w-0 break-all font-mono text-fg-muted">{children}</dd>
    </>
  );
}

export function ProcessDetail({
  info,
  output,
  onClose,
  onKill,
}: {
  info: ProcessInfo;
  output: { stdout: string; stderr: string; truncated: boolean } | null;
  onClose: () => void;
  onKill: () => Promise<void>;
}) {
  const { t } = useI18n();
  const headingRef = useRef<HTMLHeadingElement | null>(null);
  const scrollerRef = useRef<HTMLDivElement | null>(null);
  /** 同步门闩：state 更新是异步的，双击确认按钮会在同一帧里各进一次。 */
  const submittedRef = useRef(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const [infoOpen, setInfoOpen] = useState(false);
  const [stream, setStream] = useState<Stream>("stdout");
  /** 是否跟随最新输出。默认追尾，用户上滚即暂停。 */
  const [following, setFollowing] = useState(true);
  const [copied, setCopied] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const [killing, setKilling] = useState(false);
  const [killError, setKillError] = useState(false);

  // 终态即「非活跃」：exited / killed / failed_to_start 都不再给 kill 入口。
  const terminal = !isActive(info.status);
  const presentation = processPresentation(info.status, info.exit_code);
  const name = processDisplayName(info);
  const sleeping = requestsIdleSleepPrevention(info);

  const stdout = output?.stdout ?? "";
  const stderr = output?.stderr ?? "";
  const text = stream === "stdout" ? stdout : stderr;
  const stderrLines = countLines(stderr);
  // `output === null`（首帧，还没读到）与「读到了但这一路是空的」是两件事。
  const placeholder =
    output === null
      ? t("process.detail.reading")
      : text.length === 0
        ? t("process.detail.emptyStream", { stream })
        : null;

  // 进入或切换进程时把焦点交给标题：键盘用户需要落在面板里，而不是留在列表按钮上。
  useLayoutEffect(() => {
    headingRef.current?.focus({ preventScroll: true });
  }, [info.process_id]);

  // 折叠面板与终止确认都属于「上一条进程」的状态，换进程即重置。
  useEffect(() => {
    setInfoOpen(false);
    setConfirming(false);
    setKilling(false);
    setKillError(false);
    submittedRef.current = false;
  }, [info.process_id]);

  // 进程从活跃转终态：确认条已无意义，顺手清掉错误提示。
  useEffect(() => {
    if (!terminal) return;
    setConfirming(false);
    setKilling(false);
    setKillError(false);
    submittedRef.current = false;
  }, [terminal]);

  /*
   * 追尾。切流或换进程时无条件回到最新：用户在新的一段日志里要看的必然是末尾，
   * 保留上一段的阅读位置只会让人以为「这路输出是空的」。
   */
  useLayoutEffect(() => {
    setFollowing(true);
    const el = scrollerRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [stream, info.process_id]);

  // 文本增长时若仍在追尾，贴到底部。用户上滚后 `following` 为 false，这里就不再动手。
  useLayoutEffect(() => {
    if (!following) return;
    const el = scrollerRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [text, following]);

  /** 复制标签的定时器在卸载与切流时都要清掉，否则会往已卸载的组件里写 state。 */
  const clearCopyTimer = () => {
    if (copyTimerRef.current !== null) {
      clearTimeout(copyTimerRef.current);
      copyTimerRef.current = null;
    }
  };
  useEffect(() => clearCopyTimer, []);
  useEffect(() => {
    clearCopyTimer();
    setCopied(false);
  }, [stream]);

  // Escape 取消终止确认。窗口级监听（而不只挂在确认区上）是因为焦点可能停在
  // 「确认终止」按钮上，事件会冒泡到 window，两者都能覆盖。
  useEffect(() => {
    if (!confirming) return;
    const onKeyDown = (event: KeyboardEvent) => {
      // 在途请求不可取消：按钮此时也是禁用的，保持一致。
      if (event.key !== "Escape" || killing) return;
      setConfirming(false);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [confirming, killing]);

  const onScroll = () => {
    const el = scrollerRef.current;
    if (!el) return;
    setFollowing(el.scrollHeight - el.scrollTop - el.clientHeight < FOLLOW_THRESHOLD_PX);
  };

  const jumpToLatest = () => {
    const el = scrollerRef.current;
    if (el) el.scrollTop = el.scrollHeight;
    setFollowing(true);
  };

  const copyText = text;
  const onCopy = () => {
    if (copyText.length === 0) return;
    try {
      const written = navigator.clipboard?.writeText(copyText);
      // 没有剪贴板权限时安静失败：日志文本仍可手动选中复制，不值得弹错误。
      if (written !== undefined) void written.catch(() => {});
    } catch {
      // 同上：某些 webview 里 `clipboard` 的 getter 会直接抛。
    }
    setCopied(true);
    clearCopyTimer();
    copyTimerRef.current = setTimeout(() => {
      copyTimerRef.current = null;
      setCopied(false);
    }, COPIED_RESET_MS);
  };

  const confirmKill = () => {
    if (submittedRef.current) return;
    submittedRef.current = true;
    setKilling(true);
    setKillError(false);
    void onKill().then(
      () => {
        setKilling(false);
        setConfirming(false);
      },
      () => {
        // 失败不锁死界面：复位门闩，用户可以再点一次。
        submittedRef.current = false;
        setKilling(false);
        setKillError(true);
      },
    );
  };

  const backgroundReason =
    info.status.state === "failed_to_start" && info.status.reason
      ? info.status.reason
      : null;

  return (
    <section
      aria-label={t("process.detail.aria", { id: info.process_id })}
      className="relative flex min-h-0 flex-1 flex-col border-t border-line bg-surface"
    >
      {/* 单行面包屑：左侧唯一的返回路径，右侧是完整信息开关。 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-line px-3 py-1.5">
        <button
          type="button"
          onClick={onClose}
          aria-label={t("process.detail.backAria")}
          className="min-w-0 truncate rounded px-1 py-0.5 text-xs text-fg-muted hover:bg-panel hover:text-fg"
        >
          <span aria-hidden="true">‹ </span>
          {t("process.detail.backAll")}
        </button>
        <button
          type="button"
          onClick={() => setInfoOpen((open) => !open)}
          aria-expanded={infoOpen}
          aria-label={t("process.detail.showInfo")}
          className="shrink-0 rounded px-1 text-xs text-fg-subtle hover:bg-panel hover:text-fg"
        >
          <span aria-hidden="true">ⓘ</span>
        </button>
      </div>

      {/* 精简头部：图标 + 名称 + 一行元信息。 */}
      <header className="shrink-0 border-b border-line px-3 py-2">
        <div className="flex min-w-0 items-start gap-2">
          <span className="mt-0.5 flex shrink-0">
            <ProcessStatusIcon status={info.status} exitCode={info.exit_code} size="md" />
          </span>
          <div className="flex min-w-0 flex-col">
            <h2
              ref={headingRef}
              tabIndex={-1}
              // 焦点是给屏幕阅读器的落点，不是视觉提示：h2 不可交互，默认焦点环会
              // 在标题上画一个亮框，看着像选中状态出错。
              className="line-clamp-2 min-w-0 break-words text-sm font-medium text-fg focus:outline-none"
            >
              {name}
            </h2>
            <div className="mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-xs text-fg-subtle">
              <span data-process-state-label="" className={presentation.colorClass}>
                {presentation.label}
              </span>
              {info.pid !== null ? (
                <>
                  <span aria-hidden="true">·</span>
                  <span className="tabular-nums">{t("process.pid", { pid: info.pid })}</span>
                </>
              ) : null}
              <span aria-hidden="true">·</span>
              <span className="tabular-nums">{formatElapsed(info.elapsed_sec)}</span>
              {terminal && info.exit_code !== null ? (
                <>
                  <span aria-hidden="true">·</span>
                  <span className="tabular-nums">
                    {t("process.exitCode", { code: info.exit_code })}
                  </span>
                </>
              ) : null}
              {!terminal && sleeping ? (
                <>
                  <span aria-hidden="true">·</span>
                  <span>{t("process.sleepGuard")}</span>
                </>
              ) : null}
            </div>
          </div>
        </div>
      </header>

      {/* 启动失败是唯一「必须不点开就看到」的元数据：原因就是全部价值。 */}
      {backgroundReason !== null ? (
        <div className="shrink-0 break-words border-b border-line bg-diff-del-bg px-3 py-1.5 text-xs text-trace-danger">
          {backgroundReason}
        </div>
      ) : null}

      {infoOpen ? (
        <dl className="grid shrink-0 grid-cols-[auto_1fr] gap-x-2 gap-y-1 border-b border-line px-3 py-2 text-xs">
          <DetailRow label={t("process.detail.field.command")}>{info.command}</DetailRow>
          <DetailRow label={t("process.detail.field.workdir")}>{info.cwd}</DetailRow>
          <DetailRow label={t("process.detail.field.processId")}>
            {info.process_id}
          </DetailRow>
          <DetailRow label={t("process.detail.field.onExit")}>
            {info.on_exit === "kill"
              ? t("process.detail.onExit.kill")
              : t("process.detail.onExit.keep")}
          </DetailRow>
          <DetailRow label={t("process.sleepGuard")}>
            {sleeping ? t("process.detail.sleepOn") : t("process.detail.sleepOff")}
          </DetailRow>
        </dl>
      ) : null}

      {/* 分段 Tab + 复制。行数与红点只属于 stderr：stdout 是常态，不需要提醒。 */}
      <div className="flex shrink-0 items-center justify-between gap-2 border-b border-line px-3 py-1.5">
        <div
          role="tablist"
          aria-label={t("process.detail.streamAria")}
          className="flex min-w-0 items-center gap-1"
        >
          <button
            type="button"
            role="tab"
            aria-selected={stream === "stdout"}
            onClick={() => setStream("stdout")}
            className={`rounded px-1.5 py-0.5 text-xs ${
              stream === "stdout" ? "bg-panel text-fg" : "text-fg-subtle hover:text-fg-muted"
            }`}
          >
            stdout
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={stream === "stderr"}
            onClick={() => setStream("stderr")}
            className={`flex items-center gap-1 rounded px-1.5 py-0.5 text-xs ${
              stream === "stderr" ? "bg-panel text-fg" : "text-fg-subtle hover:text-fg-muted"
            }`}
          >
            <span>stderr</span>
            {stderrLines > 0 ? (
              <>
                <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-trace-danger" />
                <span className="tabular-nums text-fg-subtle">· {stderrLines}</span>
              </>
            ) : null}
          </button>
        </div>
        <button
          type="button"
          onClick={onCopy}
          disabled={copyText.length === 0}
          className="shrink-0 rounded px-1.5 py-0.5 text-xs text-fg-muted hover:bg-panel hover:text-fg disabled:cursor-not-allowed disabled:text-fg-faint"
        >
          {copied ? t("common.copied") : t("common.copy")}
        </button>
      </div>

      <div className="relative flex min-h-0 flex-1 flex-col">
        {output?.truncated ? (
          <div className="shrink-0 border-b border-line bg-panel px-3 py-1 text-xs text-trace-warning">
            {t("process.detail.scrolledOut")}
          </div>
        ) : null}
        {/*
          唯一的纵向滚动容器。两路共用同一个节点（只换 `data-testid` 与内容），切换
          流时滚动位置才不会跨节点漂移 —— 换节点会挂着一个上一段的 `scrollTop`。
        */}
        <div
          ref={scrollerRef}
          data-testid={stream === "stdout" ? "process-stdout" : "process-stderr"}
          onScroll={onScroll}
          className="min-h-0 flex-1 overflow-auto"
        >
          {placeholder !== null ? (
            <p className="flex h-full items-center justify-center px-3 py-2 text-center text-xs text-fg-subtle">
              {placeholder}
            </p>
          ) : (
            <pre className="whitespace-pre-wrap break-words px-3 py-2 font-mono text-xs leading-relaxed text-fg-muted">
              {text}
            </pre>
          )}
        </div>
        {!following && placeholder === null ? (
          <button
            type="button"
            onClick={jumpToLatest}
            aria-label={t("process.detail.jumpToLatestAria")}
            className="absolute bottom-2 right-2 rounded border border-line-strong bg-panel px-2 py-1 text-xs text-fg-muted shadow hover:text-fg"
          >
            <span aria-hidden="true">{t("process.detail.jumpToLatest")}</span>
          </button>
        ) : null}
      </div>

      {/* 终态不再给操作：进程已经结束，终止按钮只剩误导。 */}
      {!terminal ? (
        <div className="shrink-0 border-t border-line px-3 py-2">
          {!confirming ? (
            <div className="flex justify-end">
              <button
                type="button"
                onClick={() => {
                  submittedRef.current = false;
                  setKillError(false);
                  setConfirming(true);
                }}
                className="rounded border border-trace-danger/40 px-2.5 py-1 text-xs text-trace-danger hover:bg-diff-del-bg"
              >
                {t("process.detail.kill")}
              </button>
            </div>
          ) : (
            <div
              role="region"
              aria-label={t("process.detail.confirmAria")}
              className="flex flex-col gap-1.5"
            >
              <p className="truncate text-xs text-fg">
                {t("process.detail.confirm", { name })}
              </p>
              <div className="flex items-center justify-end gap-2">
                <button
                  type="button"
                  onClick={() => setConfirming(false)}
                  disabled={killing}
                  className="rounded px-2 py-1 text-xs text-fg-muted hover:text-fg disabled:cursor-not-allowed disabled:text-fg-faint"
                >
                  {t("common.cancel")}
                </button>
                <button
                  type="button"
                  onClick={confirmKill}
                  disabled={killing}
                  className="rounded bg-trace-danger px-2 py-1 text-xs font-medium text-surface disabled:cursor-not-allowed disabled:opacity-70"
                >
                  {killing ? t("process.detail.killing") : t("process.detail.confirmKill")}
                </button>
              </div>
              {killError ? (
                <p role="alert" className="text-right text-xs text-trace-danger">
                  {t("process.detail.killFailed")}
                </p>
              ) : null}
            </div>
          )}
        </div>
      ) : null}
    </section>
  );
}
