import { useEffect, useRef, useState } from "react";

import { useI18n } from "../lib/i18n";
import { formatError } from "../lib/errorMessage";
import { Modal } from "../ui/Modal";

/**
 * 远端目录浏览弹窗（spec task 8）。
 *
 * 为什么需要它：远端槽位上的「打开项目」不能调本机文件对话框——那个弹窗列的是
 * **这台机器**的目录，选出来的绝对路径在 SSH 那台机器上根本不存在，用户看到的
 * 是「新建会话失败」。所以远端一律由服务端 `fs/listDir` 列目录，这里只做浏览与
 * 确认；「哪条连接」由宿主注入（`client`），组件不碰全局。
 *
 * 契约（`CONTRACTS.md`）：
 * - 请求 `{ path?: string, includeHidden?: boolean }`，省略/空串/`~` = `$HOME`；
 * - 回应 `{ path, parent, entries: [{ name, path, isDir }] }`，目录在前、服务端已排序。
 *
 * 三条硬规则：
 * 1. **迟到响应一律丢弃**（请求号比对）：用户连点两次目录时，先发的慢响应不能
 *    把后发的结果盖回去。
 * 2. **错误只内联**：列目录/确认失败都画在弹窗里，绝不往外抛——它是附属弹窗，
 *    抛出去会变成一条没人 catch 的 rejection。
 * 3. **未连接时给一句话**，不是崩：远端刚断开时弹窗可能还开着。
 */

/** 只要求 `request` 的接缝，便于测试注入假客户端。 */
export interface RemoteDirClient {
  request<T = unknown>(method: string, params?: unknown): Promise<T>;
}

export interface RemoteDirEntry {
  name: string;
  path: string;
  isDir: boolean;
}

/** `fs/listDir` 的回应形状（契约原文）。 */
export interface RemoteDirListing {
  path: string;
  parent: string | null;
  entries: RemoteDirEntry[];
}

export interface RemoteDirPickerProps {
  open: boolean;
  /** 当前环境名，显示在标题下，避免用户忘了自己正在哪台机器上选目录。 */
  serverLabel: string;
  /** 活动槽位的 RPC 客户端；`null` = 未连接（内联提示，不崩）。 */
  client: RemoteDirClient | null;
  /** 确认选择：宿主负责 `workspace/add` 并刷新列表。失败会内联显示。 */
  onSelect: (path: string) => Promise<void>;
  onClose: () => void;
}

export function RemoteDirPicker({
  open,
  serverLabel,
  client,
  onSelect,
  onClose,
}: RemoteDirPickerProps) {
  const { t } = useI18n();
  const [currentPath, setCurrentPath] = useState<string | null>(null);
  const [pathInput, setPathInput] = useState("");
  const [parent, setParent] = useState<string | null>(null);
  const [entries, setEntries] = useState<RemoteDirEntry[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [includeHidden, setIncludeHidden] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // 确认按钮在途：防连点把同一个目录 `workspace/add` 两次。
  const [confirming, setConfirming] = useState(false);
  // 请求号：只有**最新**那次 `fs/listDir` 有资格落盘（见文件头第 1 条）。
  const reqRef = useRef(0);

  /**
   * 读一个目录。`path` 省略 = `$HOME`（契约允许空请求）。
   *
   * `hidden` 用显式参数而不是读 state：勾选框的回调里刚 `setIncludeHidden`，
   * 同一帧读 state 拿到的还是旧值。
   */
  const load = async (path?: string, hidden: boolean = includeHidden) => {
    if (client === null) return;
    const token = (reqRef.current += 1);
    setLoading(true);
    setError(null);
    try {
      const res = await client.request<RemoteDirListing>("fs/listDir", {
        includeHidden: hidden,
        ...(path !== undefined && path !== "" ? { path } : {}),
      });
      if (token !== reqRef.current) return;
      const resolved =
        typeof res?.path === "string" && res.path !== "" ? res.path : (path ?? "");
      setCurrentPath(resolved);
      setPathInput(resolved);
      setParent(typeof res?.parent === "string" ? res.parent : null);
      setEntries(Array.isArray(res?.entries) ? res.entries : []);
      setSelected(null);
    } catch (e) {
      if (token !== reqRef.current) return;
      setError(formatError(e));
    } finally {
      if (token === reqRef.current) setLoading(false);
    }
  };

  // 每次打开都从干净状态开始重读 `$HOME`：上一次的路径/勾选/错误留在新一轮里
  // 会让人以为「刚打开就已经在某个子目录」。
  useEffect(() => {
    if (!open) return;
    // 让在途请求作废：关掉再打开后，旧响应不得落进新会话。
    reqRef.current += 1;
    setIncludeHidden(false);
    setSelected(null);
    setError(null);
    setConfirming(false);
    setEntries([]);
    setCurrentPath(null);
    setParent(null);
    setPathInput("");
    if (client === null) {
      setLoading(false);
      return;
    }
    void load(undefined, false);
    // `load` 每轮渲染都是新函数，但这里只在「打开 / 换了连接」时重读；
    // 把 `load` 放进依赖会变成每次渲染都重发一次 `fs/listDir`。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, client]);

  const toggleHidden = (next: boolean) => {
    setIncludeHidden(next);
    // 重读**当前**目录（而不是回到 `$HOME`）：用户勾选的是「看到隐藏项」，
    // 不是「回到根目录」。还没读到过路径时按省略处理，即 `$HOME`。
    void load(currentPath ?? undefined, next);
  };

  const jump = () => {
    const next = pathInput.trim();
    // 空串 = `$HOME`（契约），所以允许：清空后回车就是回主目录。
    void load(next === "" ? undefined : next);
  };

  const confirm = async () => {
    if (confirming || currentPath === null) return;
    setConfirming(true);
    setError(null);
    try {
      await onSelect(currentPath);
      onClose();
    } catch (e) {
      // 宿主拒绝（权限、目录不可用）要留在弹窗里：关掉它用户就看不到原因了。
      setError(formatError(e));
    } finally {
      setConfirming(false);
    }
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
      panelClassName="flex max-h-[80vh] w-full max-w-[36rem] flex-col rounded-xl border border-line-strong bg-panel text-fg shadow-xl"
      ariaLabel={t("remote.dialogAria")}
    >
      <header className="flex shrink-0 items-center justify-between gap-2 border-b border-line px-4 py-3">
        <div className="min-w-0">
          <h2 className="text-sm font-semibold text-fg">{t("remote.title")}</h2>
          <p className="truncate text-xs text-fg-subtle">{serverLabel}</p>
        </div>
        <button
          type="button"
          aria-label={t("common.close")}
          onClick={onClose}
          className="shrink-0 rounded px-2 py-0.5 text-base leading-none text-fg-muted hover:bg-raised hover:text-fg"
        >
          ×
        </button>
      </header>

      <div className="flex shrink-0 items-center gap-2 border-b border-line px-4 py-2">
        <button
          type="button"
          onClick={() => {
            if (parent !== null) void load(parent);
          }}
          disabled={parent === null || loading}
          className="shrink-0 rounded-md border border-line px-2.5 py-1 text-xs text-fg-muted hover:text-fg disabled:cursor-default disabled:opacity-50"
        >
          {t("remote.parent")}
        </button>
        <input
          aria-label={t("remote.path")}
          value={pathInput}
          spellCheck={false}
          onChange={(e) => setPathInput(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Enter") return;
            e.preventDefault();
            jump();
          }}
          className="min-w-0 flex-1 rounded border border-line bg-surface px-2 py-1 font-mono text-xs text-fg outline-none focus:border-fg-subtle"
        />
      </div>

      <div className="flex shrink-0 items-center justify-between px-4 py-2 text-xs text-fg-muted">
        <label className="flex items-center gap-1.5">
          <input
            type="checkbox"
            checked={includeHidden}
            onChange={(e) => toggleHidden(e.target.checked)}
          />
          {t("remote.showHidden")}
        </label>
        {loading && <span className="text-fg-subtle">{t("remote.loading")}</span>}
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto px-2 py-1">
        {client === null ? (
          <p className="px-2 py-3 text-xs text-fg-subtle">{t("remote.notConnected")}</p>
        ) : entries.length === 0 && !loading && error === null ? (
          <p className="px-2 py-3 text-xs text-fg-subtle">{t("remote.empty")}</p>
        ) : (
          <ul className="flex flex-col">
            {entries.map((entry) => (
              <li key={entry.path}>
                <button
                  type="button"
                  onClick={() => setSelected(entry.path)}
                  onDoubleClick={() => {
                    if (entry.isDir) void load(entry.path);
                  }}
                  aria-pressed={selected === entry.path}
                  className={
                    selected === entry.path
                      ? "flex w-full items-center gap-2 rounded bg-raised px-2 py-1 text-left text-xs text-fg"
                      : "flex w-full items-center gap-2 rounded px-2 py-1 text-left text-xs text-fg-muted hover:bg-raised"
                  }
                >
                  <span aria-hidden="true" className="w-3 shrink-0 text-fg-subtle">
                    {entry.isDir ? "▸" : "·"}
                  </span>
                  <span className="truncate">{entry.name}</span>
                  <span className="ml-auto shrink-0 text-[10px] text-fg-subtle">
                    {entry.isDir ? t("remote.dir") : t("remote.file")}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        )}
      </div>

      <footer className="flex shrink-0 flex-col gap-2 border-t border-line px-4 py-3">
        {error !== null && (
          <p role="alert" className="break-all text-xs text-red-400">
            {error}
          </p>
        )}
        <div className="flex items-center justify-between gap-2">
          <span className="min-w-0 truncate font-mono text-[11px] text-fg-subtle">
            {currentPath !== null ? currentPath : t("remote.notLoaded")}
          </span>
          <div className="flex shrink-0 items-center gap-2">
            <button
              type="button"
              onClick={onClose}
              className="rounded-md border border-line px-3 py-1.5 text-xs text-fg-muted hover:text-fg"
            >
              {t("common.cancel")}
            </button>
            <button
              type="button"
              onClick={() => void confirm()}
              disabled={currentPath === null || confirming}
              className="rounded-md border border-line-strong bg-raised px-3 py-1.5 text-xs font-medium text-fg hover:bg-panel disabled:cursor-default disabled:opacity-50"
            >
              {t("remote.select")}
            </button>
          </div>
        </div>
      </footer>
    </Modal>
  );
}
