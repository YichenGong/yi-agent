import type { InlineLink } from "./protocol";

export type IncomingSessionOrigin =
  | {
      kind: "peer";
      threadId: string;
      title?: string;
      project?: string;
    }
  | {
      kind: "lead";
    };

export interface ParsedIncomingSessionMessage {
  origin: IncomingSessionOrigin;
  /** 剥离前缀与紧随分隔空白后的正文。 */
  body: string;
  /** `body` 在原始 `text` 中的 UTF-8 字节起点，供 `InlineLink` 平移使用。 */
  bodyByteOffset: number;
}

const LEAD_PREFIX = "[来自项目组长]";
const PEER_PREFIX = "[来自会话 ";
const utf8Encoder = new TextEncoder();

function separatorLengthAt(text: string, index: number): number {
  if (text[index] === " ") return 1;
  if (text[index] === "\n") return 1;
  if (text[index] === "\r" && text[index + 1] === "\n") return 2;
  return 0;
}

/**
 * 解析由后端 `format_peer_message` / `ask_lead` / `lead_send_message` 拼装的
 * 跨会话来源前缀。仅从索引 0 精确匹配，避免误伤普通用户手打的方括号文本。
 */
export function parseIncomingSessionMessage(
  text: string,
): ParsedIncomingSessionMessage | null {
  if (text.startsWith(LEAD_PREFIX)) {
    const sepLen = separatorLengthAt(text, LEAD_PREFIX.length);
    if (sepLen === 0) return null;
    const prefixEnd = LEAD_PREFIX.length + sepLen;
    const body = text.slice(prefixEnd);
    if (body.trim().length === 0) return null;
    return {
      origin: { kind: "lead" },
      body,
      bodyByteOffset: utf8Encoder.encode(text.slice(0, prefixEnd)).length,
    };
  }

  if (!text.startsWith(PEER_PREFIX)) return null;

  const closeIdx = text.indexOf("]", PEER_PREFIX.length);
  if (closeIdx === -1) return null;

  const headerContent = text.slice(PEER_PREFIX.length, closeIdx);
  if (headerContent.includes("\n") || headerContent.includes("\r")) return null;

  const sepLen = separatorLengthAt(text, closeIdx + 1);
  if (sepLen === 0) return null;

  const prefixEnd = closeIdx + 1 + sepLen;
  const body = text.slice(prefixEnd);
  if (body.trim().length === 0) return null;

  const origin = parsePeerHeader(headerContent);
  if (!origin) return null;

  return {
    origin,
    body,
    bodyByteOffset: utf8Encoder.encode(text.slice(0, prefixEnd)).length,
  };
}

function parsePeerHeader(headerContent: string): Extract<IncomingSessionOrigin, { kind: "peer" }> | null {
  if (headerContent.length === 0 || /^\s/.test(headerContent)) return null;

  const firstSpace = headerContent.search(/\s/);
  const threadId = firstSpace === -1 ? headerContent : headerContent.slice(0, firstSpace);
  if (threadId.length === 0) return null;

  const rest = firstSpace === -1 ? "" : headerContent.slice(firstSpace).trim();
  if (rest.length === 0) {
    return { kind: "peer", threadId };
  }

  let titlePart = rest;
  let project: string | undefined;

  const atIdx = rest.lastIndexOf(" @ ");
  if (atIdx !== -1) {
    const candidateProject = rest.slice(atIdx + 3).trim();
    if (candidateProject.length === 0) return null;
    project = candidateProject;
    titlePart = rest.slice(0, atIdx).trim();
  } else if (rest.startsWith("@ ")) {
    const candidateProject = rest.slice(2).trim();
    if (candidateProject.length === 0) return null;
    project = candidateProject;
    titlePart = "";
  }

  let title: string | undefined;
  if (titlePart.length > 0) {
    if (!titlePart.startsWith("|")) return null;
    const candidateTitle = titlePart.slice(1).trim();
    if (candidateTitle.length === 0) return null;
    title = candidateTitle;
  }

  const origin: Extract<IncomingSessionOrigin, { kind: "peer" }> = {
    kind: "peer",
    threadId,
  };
  if (title !== undefined) origin.title = title;
  if (project !== undefined) origin.project = project;
  return origin;
}

/**
 * 将原本基于完整 `item.text` 的 UTF-8 字节链接区间平移到剥离前缀后的 `body` 坐标系。
 */
export function shiftLinksForBody(
  links: InlineLink[] | undefined,
  bodyByteOffset: number,
): InlineLink[] | undefined {
  if (!links || links.length === 0) return undefined;
  const shifted: InlineLink[] = [];
  for (const link of links) {
    if (link.start < bodyByteOffset) continue;
    shifted.push({
      ...link,
      start: link.start - bodyByteOffset,
      end: link.end - bodyByteOffset,
    });
  }
  return shifted.length > 0 ? shifted : undefined;
}

/** 无标题时展示的紧凑 threadId：不超过 12 字符原样显示，否则取前 8 位加省略号。 */
export function shortenThreadId(threadId: string): string {
  return threadId.length <= 12 ? threadId : `${threadId.slice(0, 8)}…`;
}
