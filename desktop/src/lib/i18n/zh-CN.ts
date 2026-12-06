/**
 * 简体中文字典 —— 全部文案的**事实来源**。
 *
 * `MessageKey` 由本文件推导（`keyof typeof zhCN`），`en.ts` 被约束为
 * `Record<MessageKey, string>`：漏翻、拼错或多出任何一个 key，`tsc` 都会直接报错。
 *
 * 组织方式是**扁平点分 key**，按领域前缀分段（`common.`、`settings.*`、`sidebar.`、
 * `chat.`、`kanban.`、`island.` …）。后续任务只往这里追加各自领域的 key，
 * 与 `en.ts` 同步即可，不需要改本模块结构。
 *
 * 刻意不翻译的内容：用户消息、项目路径、模型 ID、工具原始输出、后端原始报错、
 * 斜杠命令名（`/clear` 等）、品牌名 `Yi-Agent`。
 */
import { zhCommon } from "./messages/zh/common";

export const zhCN = {
  ...zhCommon,
  // —— 通用 ——
  "common.ok": "确定",
  "common.cancel": "取消",
  "common.save": "保存",
  "common.delete": "删除",
  "common.close": "关闭",
  "common.retry": "重试",
  "common.copy": "复制",
  "common.copied": "已复制",
  "common.loading": "加载中…",
  "common.search": "搜索",
  "common.refresh": "刷新",
  "common.none": "无",
  "common.unknown": "未知",
  "common.enabled": "已开启",
  "common.disabled": "已关闭",
  "common.itemCount": "共 {count} 项",

  // —— 设置：Tab 名 ——
  "settings.tabs.general": "通用",
  "settings.tabs.models": "模型",
  "settings.tabs.runtime": "运行参数",
  "settings.tabs.features": "功能",
  "settings.tabs.skills": "技能",
  "settings.tabs.mcp": "MCP",
  "settings.tabs.webSearch": "联网搜索",
  "settings.tabs.remote": "远程",
  "settings.tabs.tags": "标签",
  "settings.tabs.flags": "实验开关",

  // —— 设置：通用 ——
  "settings.general.theme": "主题",
  "settings.general.theme.auto": "跟随系统",
  "settings.general.theme.dark": "深色",
  "settings.general.theme.light": "浅色",
  "settings.general.fontSize": "字体大小",
  "settings.general.fontSize.small": "小",
  "settings.general.fontSize.standard": "标准",
  "settings.general.fontSize.large": "大",
  "settings.general.language": "语言",
  "settings.general.language.auto": "跟随系统",
  "settings.general.language.hint":
    "跟随系统时根据操作系统语言自动在简体中文与英文之间切换。",

  // —— 侧边栏 ——
  "sidebar.newThread": "新建会话",
  "sidebar.search": "搜索会话",

  // —— 对话 / 输入 ——
  "chat.send": "发送",
  "chat.stop": "停止",
  "chat.placeholder": "输入消息，回车发送",

  // —— 看板 ——
  "kanban.title": "看板",
  "kanban.empty": "暂无任务",

  // —— 灵动岛 ——
  "island.running": "进行中",
  "island.finished": "已完成",
} as const;

/** 所有可用文案 key；`en.ts` 必须一个不多一个不少地覆盖它。 */
export type MessageKey = keyof typeof zhCN;
