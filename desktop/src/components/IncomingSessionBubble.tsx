import type { ReactNode } from "react";
import { useI18n } from "../lib/i18n";
import {
  shiftLinksForBody,
  shortenThreadId,
  type ParsedIncomingSessionMessage,
} from "../lib/incomingSessionMessage";
import type { Item } from "../lib/protocol";
import type { ImageReadCall } from "../lib/useImageData";
import { HighlightText } from "./HighlightText";
import { UserMessageText } from "./UserMessageText";

type UserMessageItem = Extract<Item, { type: "userMessage" }>;

function PeerMessageIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-3.5 w-3.5 shrink-0 text-incoming-peer-accent"
    >
      <path d="M2.5 4.5A2 2 0 0 1 4.5 2.5h7a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2H6.5l-3 2.5V11.5h-.5a.5.5 0 0 1-.5-.5v-6.5Z" />
    </svg>
  );
}

function LeadBadgeIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-3.5 w-3.5 shrink-0 text-incoming-lead-accent"
    >
      <path d="m8 2.2 1.75 3.55 3.92.57-2.84 2.77.67 3.91L8 11.15 4.5 13l.67-3.91-2.84-2.77 3.92-.57L8 2.2Z" />
    </svg>
  );
}

function JumpArrowIcon() {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 12 12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="h-3 w-3 shrink-0 opacity-75 transition-opacity group-hover:opacity-100"
    >
      <path d="M3.5 8.5 8.5 3.5M4.5 3.5h4v4" />
    </svg>
  );
}

/**
 * 跨会话来信气泡：左对齐对话气泡形态，顶部展示来源会话或项目组长徽标，
 * 正文剥离后端拼装的 `[来自会话 ...]` / `[来自项目组长]` 前缀。
 */
export function IncomingSessionBubble({
  item,
  parsed,
  query,
  onOpenThread,
  environmentLabelOf,
  renderImage,
  fileNameOf,
}: {
  item: UserMessageItem;
  parsed: ParsedIncomingSessionMessage;
  threadId: string | null;
  call: ImageReadCall;
  query: string;
  /**
   * 点击来源徽标：跨环境来信带上来源槽位（spec §5.2），宿主据此先切槽位再选会话。
   */
  onOpenThread?: (threadId: string, environment?: string) => void;
  /** 把来源环境 id 翻成展示名（本机 / 远端 profile 名）；缺省直接显示 id。 */
  environmentLabelOf?: (env: string) => string;
  renderImage: (path: string) => ReactNode;
  fileNameOf: (path: string) => string;
}) {
  const { t } = useI18n();
  const { origin, body, bodyByteOffset } = parsed;
  const isLead = origin.kind === "lead";
  const shiftedLinks = shiftLinksForBody(item.links, bodyByteOffset);

  const bubbleToneClass = isLead
    ? "border-incoming-lead-border bg-incoming-lead-bg"
    : "border-incoming-peer-border bg-incoming-peer-bg";
  const chipBgClass = isLead ? "bg-incoming-lead-chip-bg" : "bg-incoming-peer-chip-bg";

  const peerTargetLabel =
    origin.kind === "peer" ? (origin.title ?? shortenThreadId(origin.threadId)) : "";
  const peerTooltipTarget = origin.kind === "peer" ? (origin.title ?? origin.threadId) : "";
  // 来源环境徽标（仅跨端来信有）：环境 id 只用于 title，给人看的是解析后的标签。
  const peerEnvironmentLabel =
    origin.kind === "peer" && origin.environment !== undefined
      ? (environmentLabelOf?.(origin.environment) ?? origin.environment)
      : null;

  return (
    <div
      data-testid="incoming-session-bubble"
      data-incoming-kind={origin.kind}
      aria-label={
        origin.kind === "peer"
          ? t("chat.incoming.peerAria", { target: peerTooltipTarget })
          : t("chat.incoming.leadLabel")
      }
      className={`my-1.5 max-w-[82%] self-start rounded-2xl rounded-tl-sm border px-3.5 py-2.5 text-sm text-fg shadow-xs ${bubbleToneClass}`}
    >
      <div className="mb-1.5 flex flex-wrap items-center gap-1.5 text-xs">
        {origin.kind === "lead" ? (
          <span className="inline-flex items-center gap-1 font-semibold text-incoming-lead-accent">
            <LeadBadgeIcon />
            <span>{t("chat.incoming.leadLabel")}</span>
          </span>
        ) : (
          <>
            {onOpenThread ? (
              <button
                type="button"
                data-testid="incoming-session-jump"
                onClick={() => onOpenThread(origin.threadId, origin.environment)}
                title={t("chat.incoming.jumpToSessionTitle", { target: peerTooltipTarget })}
                aria-label={t("chat.incoming.jumpToSessionAria", { target: peerTooltipTarget })}
                className="group inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1 rounded px-0.5 font-semibold text-incoming-peer-accent hover:underline focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle"
              >
                <PeerMessageIcon />
                <span className="truncate">
                  <HighlightText text={peerTargetLabel} query={query} />
                </span>
                <JumpArrowIcon />
              </button>
            ) : (
              <span
                title={origin.threadId}
                className="inline-flex min-w-0 max-w-full items-center gap-1 font-semibold text-incoming-peer-accent"
              >
                <PeerMessageIcon />
                <span className="truncate">
                  <HighlightText text={peerTargetLabel} query={query} />
                </span>
              </span>
            )}
            {peerEnvironmentLabel !== null && (
              <span
                data-testid="incoming-session-environment"
                title={origin.environment}
                className={`max-w-full truncate rounded-full px-1.5 py-0.5 text-[11px] font-medium text-fg-muted ${chipBgClass}`}
              >
                <HighlightText text={peerEnvironmentLabel} query={query} />
              </span>
            )}
            {origin.project && (
              <span
                className={`max-w-full truncate rounded-full px-1.5 py-0.5 text-[11px] font-medium text-fg-muted ${chipBgClass}`}
              >
                @ <HighlightText text={origin.project} query={query} />
              </span>
            )}
          </>
        )}
      </div>

      {item.attachments && item.attachments.length > 0 && (
        <div className="mb-1.5 flex flex-wrap gap-1">
          {item.attachments.map((a) => (
            <span
              key={a.path}
              className={`max-w-full truncate rounded px-1.5 py-0.5 text-xs text-fg-muted ${chipBgClass}`}
              title={a.path}
              data-testid="bubble-attachment"
            >
              {a.name || fileNameOf(a.path)}
            </span>
          ))}
        </div>
      )}

      {item.images && item.images.length > 0 && (
        <div className="mb-1.5 flex flex-col gap-1">
          {item.images.map((img) => (
            <div key={img.path}>{renderImage(img.path)}</div>
          ))}
        </div>
      )}

      <div className="whitespace-pre-wrap break-words leading-relaxed">
        <UserMessageText text={body} links={shiftedLinks} query={query} tone="surface" />
      </div>
    </div>
  );
}
