/**
 * One-line summary of what a tool call is doing, for the collapsed card header.
 *
 * Mirrors the TUI's field choice (`yi-agent-rs/crates/yi-agent/src/tui/history.rs`
 * `permission_summary`): bash-like tools show the command, file tools show the
 * path. Anything unexpected returns null and the header falls back to the bare
 * tool name — we never stringify an arbitrary payload into the title.
 */

import { t } from "./i18n";
import { shortenPath } from "./shortenPath";

/** Tools whose most informative argument is `command`. */
const COMMAND_TOOLS = new Set(["bash", "process_start"]);
/** Tools whose most informative argument is `path`. */
const PATH_TOOLS = new Set(["read", "write", "edit", "view_image", "Skill"]);
/** Tools whose most informative argument is `pattern`. */
const PATTERN_TOOLS = new Set(["grep", "glob"]);
/** Tools whose most informative argument is `url`. */
const URL_TOOLS = new Set(["web_fetch"]);

const WEB_SEARCH = "web_search";
/** 双向通信工具：普通会话把消息发给本项目组长，并等待组长回执。 */
const ASK_LEAD = "ask_lead";
/** 组长编排工具：由组长会话调用，用于管理它下面的普通会话。 */
const LEAD_CREATE_THREAD = "lead_create_thread";
const LEAD_SEND_MESSAGE = "lead_send_message";
const LEAD_CLOSE_THREAD = "lead_close_thread";
const LEAD_DELETE_THREAD = "lead_delete_thread";
/** 会话互聊工具（`session_messaging` 实验开关）：普通会话之间跨项目发现与异步发消息。 */
const LIST_SESSIONS = "list_sessions";
const SEND_TO_SESSION = "send_to_session";
const MAX_COLUMNS = 80;

function pick(input: unknown, key: string): string | null {
  if (typeof input !== "object" || input === null || Array.isArray(input)) return null;
  const value = (input as Record<string, unknown>)[key];
  if (typeof value !== "string") return null;
  // First line only, with runs of whitespace collapsed: a multi-line heredoc
  // would otherwise render as mojibake in a single-line header.
  const oneLine = value.split("\n")[0].replace(/\s+/g, " ").trim();
  return oneLine === "" ? null : oneLine;
}

function truncate(text: string): string {
  if (text.length <= MAX_COLUMNS) return text;
  return `${text.slice(0, MAX_COLUMNS - 3)}...`;
}

export function toolCallSummary(name: string, input: unknown): string | null {
  let raw: string | null = null;
  if (COMMAND_TOOLS.has(name)) raw = pick(input, "command");
  else if (PATH_TOOLS.has(name)) raw = pick(input, "path");
  else if (PATTERN_TOOLS.has(name)) raw = pick(input, "pattern");
  else if (URL_TOOLS.has(name)) raw = pick(input, "url");
  else if (name === WEB_SEARCH) raw = pick(input, "query");
  else if (name === ASK_LEAD) {
    const message = pick(input, "message");
    raw = message === null ? null : t("common.tool.askLead", { message });
  } else if (name === LEAD_CREATE_THREAD) {
    const title = pick(input, "title");
    raw = title === null
      ? t("common.tool.leadCreateThread")
      : t("common.tool.leadCreateThreadWithTitle", { title });
  } else if (name === LEAD_SEND_MESSAGE) {
    const message = pick(input, "message");
    raw = message === null
      ? t("common.tool.leadSendMessage")
      : t("common.tool.leadSendMessageWithBody", { message });
  } else if (name === LEAD_CLOSE_THREAD) {
    const threadId = pick(input, "thread_id");
    raw = threadId === null
      ? t("common.tool.leadCloseThread")
      : t("common.tool.leadCloseThreadWithId", { id: threadId });
  } else if (name === LEAD_DELETE_THREAD) {
    const threadId = pick(input, "thread_id");
    raw = threadId === null
      ? t("common.tool.leadDeleteThread")
      : t("common.tool.leadDeleteThreadWithId", { id: threadId });
  } else if (name === LIST_SESSIONS) {
    const project = pick(input, "project");
    raw = project === null
      ? t("common.tool.listSessions")
      : t("common.tool.listSessionsInProject", { project });
  } else if (name === SEND_TO_SESSION) {
    const message = pick(input, "message");
    raw = message === null
      ? t("common.tool.sendToSession")
      : t("common.tool.sendToSessionWithBody", { message });
  }
  return raw === null ? null : truncate(raw);
}

/**
 * Same summary choice as {@link toolCallSummary}, but split into what the card
 * shows (`display`, possibly path-abbreviated) and what it keeps in the hover
 * `title` (`full`, unshortened). File-tool paths go through `shortenPath` so a
 * deep path still fits a single-line header; `title` always holds the real path.
 */
export function toolCallSummaryDisplay(
  name: string,
  input: unknown,
): { display: string; full: string } | null {
  if (PATH_TOOLS.has(name)) {
    const full = pick(input, "path");
    if (full === null) return null;
    return { display: truncate(shortenPath(full)), full };
  }
  const s = toolCallSummary(name, input);
  return s === null ? null : { display: s, full: s };
}
