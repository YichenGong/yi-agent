/**
 * 英文字典。类型是 `Record<MessageKey, string>`，与 `zh-CN.ts` 的 key 集合被
 * `tsc` 强制对齐——漏翻或多出 key 都会编译失败。
 *
 * 与 `zh-CN.ts` 一样只做拼装：每个领域的英文与它对应的中文模块一一配对，
 * 且 `enX` 的类型是 `Record<keyof typeof zhX, string>` —— 漏一条英文 key 在
 * **该领域模块内部**就会编译失败，不必等到聚合器。
 *
 * 原生语言名（`简体中文`、`English`）在两个字典里都保持原生写法。品牌名
 * `Yi-Agent`、斜杠命令名等不翻译。
 */
import type { MessageKey } from "./zh-CN";
import { enCommon } from "./messages/en/common";
import { enSettingsGeneral } from "./messages/en/settings-general";
import { enSettings } from "./messages/en/settings";
import { enShell } from "./messages/en/shell";
import { enCards } from "./messages/en/cards";
import { enKanban } from "./messages/en/kanban";

export const en: Record<MessageKey, string> = {
  ...enCommon,
  ...enSettingsGeneral,
  ...enSettings,
  ...enShell,
  ...enCards,
  ...enKanban,
};
