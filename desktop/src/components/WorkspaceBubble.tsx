import { useId, useState } from "react";
import type { Workspace } from "../lib/protocol";
import { pathBasename } from "../lib/pathUtil";
import { shortenPath } from "../lib/shortenPath";
import { useI18n } from "../lib/i18n";
import { Popover } from "../ui/Popover";

export interface WorkspaceBubbleProps {
  cwd: string | null;
  workspaces: Workspace[];
  onSelect: (path: string) => void;
  onBrowse: () => void;
  disabled?: boolean;
}

/**
 * 草稿首页的工作区气泡（圆角矩形，非胶囊）。
 *
 * 未选工作区时用虚线边框 + 「选择工作区…」提示，已选时显示目录名并带完整路径
 * 的 title；点开从 `Popover` 下拉里列出工作区（不存在目录禁用）与浏览入口。
 */
export function WorkspaceBubble({
  cwd,
  workspaces,
  onSelect,
  onBrowse,
  disabled,
}: WorkspaceBubbleProps) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const menuId = useId();
  const hasCwd = cwd !== null;

  const close = () => setOpen(false);

  return (
    <div className="relative inline-flex" data-testid="workspace-bubble">
      <button
        type="button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        aria-label={t("home.workspace.aria")}
        title={hasCwd ? cwd : undefined}
        disabled={disabled}
        onClick={() => setOpen((v) => !v)}
        className={`inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium disabled:opacity-50 ${
          hasCwd
            ? "border border-line/80 bg-raised/70 text-fg shadow-xs transition-colors hover:border-line-strong hover:bg-raised"
            : "border border-dashed border-accent-soft-border bg-accent-soft/60 text-fg hover:bg-accent-soft"
        }`}
      >
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
        >
          <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6a1.5 1.5 0 0 1 1.06.44l.9.88h4.44A1.5 1.5 0 0 1 14 5.82v5.68A1.5 1.5 0 0 1 12.5 13h-9A1.5 1.5 0 0 1 2 11.5v-7Z" />
        </svg>
        <span className="max-w-[240px] truncate">
          {hasCwd ? pathBasename(cwd) : t("home.workspace.pick")}
        </span>
        <svg
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          strokeWidth={1.5}
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
          className={`h-3 w-3 shrink-0 opacity-70 transition-transform ${
            open ? "rotate-180" : ""
          }`}
        >
          <path d="m4 6 4 4 4-4" />
        </svg>
      </button>

      <Popover open={open} onClose={close}>
        <div
          id={menuId}
          role="menu"
          className="absolute top-full left-0 z-20 mt-1.5 max-h-[min(20rem,60vh)] min-w-[240px] max-w-[340px] overflow-y-auto rounded-xl border border-line-strong bg-raised p-1 shadow-xl"
        >
          {workspaces.map((workspace) => {
            const selected = workspace.path === cwd;
            const isMissing = !workspace.exists;
            return (
              <button
                key={workspace.path}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                disabled={isMissing}
                title={workspace.path}
                onClick={() => {
                  close();
                  onSelect(workspace.path);
                }}
                className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left transition-colors ${
                  isMissing
                    ? "cursor-not-allowed opacity-50"
                    : "hover:bg-raised/80"
                } ${selected ? "bg-accent-soft/60" : ""}`}
              >
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-xs font-medium text-fg">
                    {pathBasename(workspace.path)}
                  </span>
                  <span className="truncate text-[11px] text-fg-faint">
                    {shortenPath(workspace.path)}
                  </span>
                </span>
                {selected && (
                  <svg
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth={1.5}
                    strokeLinecap="round"
                    strokeLinejoin="round"
                    aria-hidden="true"
                    className="h-3 w-3 shrink-0 text-accent-fg"
                  >
                    <path d="m3.5 8.5 3 3 6-7" />
                  </svg>
                )}
              </button>
            );
          })}

          {workspaces.length > 0 && (
            <div className="my-1 border-t border-line/70" />
          )}

          <button
            type="button"
            role="menuitem"
            onClick={() => {
              close();
              onBrowse();
            }}
            className="flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-fg transition-colors hover:bg-raised/80"
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth={1.5}
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
              className="h-[13px] w-[13px] shrink-0 text-fg-subtle"
            >
              <path d="M2 4.5A1.5 1.5 0 0 1 3.5 3h2.6a1.5 1.5 0 0 1 1.06.44l.9.88h4.44A1.5 1.5 0 0 1 14 5.82v5.68A1.5 1.5 0 0 1 12.5 13h-9A1.5 1.5 0 0 1 2 11.5v-7Z" />
              <path d="M8 7.5v4M6 9.5h4" />
            </svg>
            {t("home.workspace.browse")}
          </button>
        </div>
      </Popover>
    </div>
  );
}
