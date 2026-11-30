import type { SideSession } from "../hooks/useSideSession";

/**
 * 「当前正在看哪一条会话」，判别后的**唯一**形态（spec §6.1）。
 *
 * 正文、输入、动作三者的身份必须来自这同一份值：它们曾经是三处各自
 * `if (side)` 拼出来的，于是「界面显示旁支、发出去却进了父」这种错配只需要
 * 一处漏判就能发生。这里只做一次判别，下面所有分支都从它读。
 *
 * 单活模型下旁支只有一个来源（`useSideSession.active`），不存在「失效目标」
 * 这一态：目标被服务端关闭时 hook 会收到 `side/closed` 并直接清空 `active`，
 * 回到 `main`，不会留下一个「只能显示原因、不能发送」的第三态。
 */
export type CurrentConversation =
  /** 父会话。 */
  | { kind: "main"; hostKey: string; parentId: string | null }
  /** 当前活旁问。 */
  | { kind: "side"; view: SideSession };
