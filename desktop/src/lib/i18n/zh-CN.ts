/**
 * 简体中文字典 —— 全部文案的**事实来源**。
 *
 * `MessageKey` 由本文件推导（`keyof typeof zhCN`），`en.ts` 被约束为
 * `Record<MessageKey, string>`：漏翻、拼错或多出任何一个 key，`tsc` 都会直接报错。
 *
 * 为什么拆成 `messages/zh/*` 再在这里聚合：前端国际化按领域分批推进，几个任务
 * 并行改各自的领域模块，若共用一个大文件，每次并行都要在同两个文件上解决冲突。
 * 领域模块各管一段前缀（见 `i18n-conventions.md`），本文件只负责拼装。
 *
 * **不要**往本文件里加 key——加在对应的领域模块里。聚合是对象展开，同一 key
 * 出现在两个模块会被静默覆盖，`i18n.test.tsx` 用「总数 == 各模块之和」把它
 * 暴露成失败。
 *
 * 刻意不翻译的内容：用户消息、项目路径、模型 ID、工具原始输出、后端原始报错、
 * 斜杠命令名（`/clear` 等）、品牌名 `Yi-Agent`。原生语言名 `简体中文` / `English`
 * 在两个字典里都保持原生写法。
 */
import { zhCommon } from "./messages/zh/common";
import { zhSettingsGeneral } from "./messages/zh/settings-general";
import { zhSettings } from "./messages/zh/settings";
import { zhShell } from "./messages/zh/shell";
import { zhCards } from "./messages/zh/cards";
import { zhKanban } from "./messages/zh/kanban";

export const zhCN = {
  ...zhCommon,
  ...zhSettingsGeneral,
  ...zhSettings,
  ...zhShell,
  ...zhCards,
  ...zhKanban,
} as const;

/** 所有可用文案 key；`en.ts` 必须一个不多一个不少地覆盖它。 */
export type MessageKey = keyof typeof zhCN;
