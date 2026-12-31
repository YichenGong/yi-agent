/**
 * 新建会话草稿态（DraftThread）的客户端数据结构与共享常量。
 *
 * 草稿态只存在于客户端内存，不对应任何服务端 thread：发首条消息前不发 RPC、
 * 不占侧栏会话行。`App` 持有 `draftThread` 状态，`MainLayout` / `useComposerActions`
 * 等共享这里的类型与待发附件键。
 */
import type { PendingAttachment } from "./attachmentLimits";
import type { DraftInlineLink } from "./inlineLinks";
import type { PendingQuote } from "./textQuoteAnchor";
import type { ThreadMode } from "./threadPermissionMode";
import { LOCAL_SLOT, type Slot } from "./slots";

/**
 * 草稿态待发附件在 `pending` map 里的专用键。
 *
 * 与真实 thread id 隔离：草稿态的附件迁移由 `send` 在 `thread/start` 成功后显式
 * 搬到新 `thread_id` 下，不会误挂到任何已有会话。
 */
export const DRAFT_ATTACHMENT_KEY = "__draft__";

export interface DraftThread {
  /**
   * 草稿所属槽位（spec §3.3 / §6.1）：`"local"` 或远端服务器 id。
   *
   * 缺省按 `"local"` 处理（旧草稿对象可能没有该字段）。发首条消息时据此把
   * `activeSlot` 对齐到该槽位，确保 `thread/start` 发给正确的机器。
   */
  slot?: Slot;
  /** 目标工作区绝对路径；当前环境无可用工作区时为 null。 */
  cwd: string | null;
  /** 权限模式，默认读取本槽位记忆值，回退 "normal"。 */
  mode: ThreadMode;
  /** 模型清单条目名；null 表示跟随全局默认。 */
  modelRef: string | null;
  /** 推理档位覆盖；null 表示跟随所选模型默认档位。 */
  reasoningEffort: string | null;
  /** 输入框草稿正文。 */
  text: string;
  /** 行内链接状态。 */
  links: DraftInlineLink[];
  /**
   * 草稿态下通过 `/persistent` 预开的会话级持久模式（仅对本次新建会话生效，
   * 不写入新会话全局默认；首条消息建线成功后下发 `thread/setPersistentMode`）。
   */
  persistentMode?: boolean;
}

/**
 * 判断草稿是否含有值得在切换会话时保留的未发送内容。
 *
 * 与发送闸门同口径：非空白文本、行内链接、待发附件或待发引用任一非空即视为有内容；
 * 仅空白字符且无附件/引用视为空草稿，离开时不暂存，避免抢占下次新建时的默认 cwd。
 */
export function hasDraftContent(
  draft: DraftThread | null,
  attachments: readonly PendingAttachment[] = [],
  quotes: readonly PendingQuote[] = [],
): boolean {
  if (draft !== null && (draft.text.trim().length > 0 || draft.links.length > 0)) {
    return true;
  }
  return attachments.length > 0 || quotes.length > 0;
}

/** 草稿所属槽位；缺省 `"local"`（旧草稿/旧调用方不带 `slot`）。 */
export function draftSlot(draft: DraftThread | null | undefined): Slot {
  return draft?.slot ?? LOCAL_SLOT;
}
