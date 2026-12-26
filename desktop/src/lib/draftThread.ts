/**
 * 新建会话草稿态（DraftThread）的客户端数据结构与共享常量。
 *
 * 草稿态只存在于客户端内存，不对应任何服务端 thread：发首条消息前不发 RPC、
 * 不占侧栏会话行。`App` 持有 `draftThread` 状态，`MainLayout` / `useComposerActions`
 * 等共享这里的类型与待发附件键。
 */
import type { DraftInlineLink } from "./inlineLinks";
import type { ThreadMode } from "./threadPermissionMode";

/**
 * 草稿态待发附件在 `pending` map 里的专用键。
 *
 * 与真实 thread id 隔离：草稿态的附件迁移由 `send` 在 `thread/start` 成功后显式
 * 搬到新 `thread_id` 下，不会误挂到任何已有会话。
 */
export const DRAFT_ATTACHMENT_KEY = "__draft__";

export interface DraftThread {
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
}
