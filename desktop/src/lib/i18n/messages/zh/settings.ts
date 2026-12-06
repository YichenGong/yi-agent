/**
 * 设置对话框外壳与其余 Tab 的文案。
 *
 * Task 3 只放**对话框外壳**（标题、关闭、返回）与左侧 Tab 名——它们必须随本任务
 * 就绪，否则设置页导航会缺文案。其余 Tab 面板的正文由 Task 5 继续追加到本文件
 * （`settings.` 前缀整体归设置页所有）；Task 5 **不要**重复声明这里已有的 key，
 * 聚合器是对象展开，重复会让 `i18n.test.tsx` 的「无重复 key」断言失败。
 *
 * `settings.tabs.*` 的值必须与翻译前的界面文字**逐字节一致**（`通用`、`特色功能`、
 * `运行参数`、`远程访问`、`网页搜索`、`实验功能` …），仓库里大量既有测试按这些
 * 中文串查 Tab。
 */
export const zhSettings = {
  "settings.dialog.title": "设置",
  "settings.dialog.close": "关闭设置",
  "settings.dialog.back": "返回设置分类",

  "settings.tabs.general": "通用",
  "settings.tabs.features": "特色功能",
  "settings.tabs.runtime": "运行参数",
  "settings.tabs.remote": "远程访问",
  "settings.tabs.models": "模型",
  "settings.tabs.skills": "技能",
  "settings.tabs.mcp": "MCP",
  "settings.tabs.webSearch": "网页搜索",
  "settings.tabs.tags": "标签",
  "settings.tabs.flags": "实验功能",
} as const;
