/**
 * 旁支视图顶部的轻量上下文返回栏。
 *
 * 为什么需要它：旁支曾经只有 `/back` 这一个出口，提示只写在
 * `MessageInput` 的 placeholder 与状态栏文本里——placeholder 一被用户打字就
 * 盖住，GUI 上等于没有出口。
 *
 * 视觉语言：与正文 `ChatView` 的 `max-w-3xl` 列宽左右对齐，采用与子 agent /
 * 进程详情页一致的轻量顶部上下文栏（细底边 + 左侧 ghost 返回按钮与面包屑父标题 +
 * 右侧 `/side` 语境徽标），不再绑定侧栏宽度。
 *
 * 它**只**表达一件事：退出旁支、回到父会话。退出就是销毁：这一轮回答会被
 * 取消，本次旁问的正文、草稿与用量随之丢弃，下次进入是全新环境
 * （spec §4.3）。/back 与 /side-close 是同一件事，没有「返回但保留」。
 */
import { useI18n } from "../lib/i18n";

export function SideBackBar({
  parentTitle,
  onBack,
}: {
  /** 父会话标题；未知（列表还没到）时传 `null`，此时只显示返回动作与 `/side` 标识。 */
  parentTitle: string | null;
  /**
   * 退出旁支、回到父视图。
   *
   * 本地视图立刻切走（不等网络），并补发一次精确的 `side/exit` 请宿主销毁
   * 这一代；发不出去就留成待补发的退出意图，不会把正文带回来。
   */
  onBack: () => void;
}) {
  const { t } = useI18n();

  return (
    <header
      data-side-back-bar=""
      className="shrink-0 border-b border-line/70 px-4 py-2"
    >
      <div className="mx-auto flex w-full max-w-3xl items-center justify-between gap-3">
        <div className="flex min-w-0 items-center gap-1.5">
          <button
            type="button"
            // 无障碍名只用动作本身，不含父标题：读屏念出「返回主会话：某个标题」
            // 太长，而标题在右侧面包屑与悬停提示里可见。
            aria-label={t("chat.side.back")}
            title={
              parentTitle
                ? t("chat.side.backTitle", { title: parentTitle })
                : t("chat.side.backTitleNoParent")
            }
            onClick={onBack}
            className="inline-flex shrink-0 -ml-2 items-center gap-1.5 rounded-lg px-2 py-1 text-sm font-medium text-fg-muted transition-colors hover:bg-raised/70 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-line-strong"
          >
            <svg
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.75"
              strokeLinecap="round"
              strokeLinejoin="round"
              className="size-4 shrink-0"
              aria-hidden="true"
            >
              <path d="M9.75 3.75 5.5 8l4.25 4.25" />
            </svg>
            <span className="shrink-0">{t("chat.side.back")}</span>
          </button>
          {parentTitle ? (
            <>
              <span aria-hidden="true" className="shrink-0 text-xs text-fg-faint">
                /
              </span>
              <span
                data-side-parent-title=""
                title={parentTitle}
                className="min-w-0 truncate text-xs text-fg-subtle"
              >
                {parentTitle}
              </span>
            </>
          ) : null}
        </div>
        <span
          data-side-badge=""
          className="shrink-0 rounded-full border border-line bg-panel/80 px-2 py-0.5 font-mono text-[11px] leading-4 text-fg-subtle"
        >
          /side
        </span>
      </div>
    </header>
  );
}
