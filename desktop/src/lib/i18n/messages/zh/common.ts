/**
 * 通用文案（跨领域的动作与状态词）。
 *
 * 只放「任何界面都会用到」的短词：确定、取消、加载中……领域专属文案一律进
 * 各自的模块，否则这个文件会重新长成一个大杂烩，并行改动的冲突也就回来了。
 */
export const zhCommon = {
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
} as const;
