/**
 * 主界面外壳：标题栏、侧边栏、对话区、输入区、状态栏。
 *
 * Task 3 只把 Task 2 预置的少量 key 搬进来并接进聚合器，好让后续任务（Task 6）
 * 只往本文件追加 key，不必再改 `zh-CN.ts`——几个任务并行时也就不会在聚合器上撞车。
 */
export const zhShell = {
  // —— 侧边栏 ——
  "sidebar.newThread": "新建会话",
  "sidebar.search": "搜索会话",

  // —— 对话 / 输入 ——
  "chat.send": "发送",
  "chat.stop": "停止",
  "chat.placeholder": "输入消息，回车发送",
} as const;
