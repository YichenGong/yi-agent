import { openUrl } from "@tauri-apps/plugin-opener";
import type { ReactNode } from "react";
import { wireLinksToUtf16 } from "../lib/inlineLinks";
import type { InlineLink } from "../lib/protocol";
import { isRemoteClient, openExternalLink } from "../lib/platform";
import { HighlightText } from "./HighlightText";

/**
 * 用户气泡的正文渲染：普通文本 + 可点击的内联链接 token。
 *
 * `links` 是跨端协议里的 `InlineLink`（UTF-8 字节偏移），先经
 * `wireLinksToUtf16` 转成 UTF-16 区间并做安全过滤（越界/重叠/非 http(s)
 * 一律丢弃），再按区间切分文本。普通段与链接段内都保留搜索 `query` 高亮。
 *
 * 链接点击走 `openExternalLink`（桌面端调 Tauri opener），阻止默认导航，
 * 避免 webview 被链走。
 */
export function UserMessageText({
  text,
  links,
  query = "",
  tone = "user",
}: {
  text: string;
  links?: InlineLink[];
  query?: string;
  tone?: "user" | "surface";
}) {
  const linkClassName =
    tone === "surface"
      ? "rounded bg-raised/80 px-1 text-fg underline decoration-fg-subtle [overflow-wrap:anywhere] hover:bg-raised"
      : "rounded bg-white/20 px-1 underline decoration-white/60 [overflow-wrap:anywhere] hover:bg-white/30";
  const ranges = wireLinksToUtf16(text, links);
  if (ranges.length === 0) {
    return <HighlightText text={text} query={query} />;
  }

  const out: ReactNode[] = [];
  let cursor = 0;
  ranges.forEach((seg, i) => {
    if (seg.start > cursor) {
      out.push(
        <HighlightText key={`t-${i}`} text={text.slice(cursor, seg.start)} query={query} />,
      );
    }
    out.push(
      <a
        key={`l-${i}`}
        href={seg.url}
        title={seg.url}
        data-testid="user-inline-link"
        className={linkClassName}
        onClick={(e) => {
          e.preventDefault();
          void openExternalLink(seg.url, {
            remote: isRemoteClient(),
            native: openUrl,
          }).catch(() => {});
        }}
      >
        <HighlightText text={text.slice(seg.start, seg.end)} query={query} />
      </a>,
    );
    cursor = seg.end;
  });
  if (cursor < text.length) {
    out.push(<HighlightText key="tail" text={text.slice(cursor)} query={query} />);
  }
  return <>{out}</>;
}
