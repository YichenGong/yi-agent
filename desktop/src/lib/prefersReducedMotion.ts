/**
 * 系统是否要求减少动态效果。
 *
 * 抽成公用是因为有两处要各自判断（`RollingNumber` 的数字翻滚、灵动岛的走马灯
 * 翻页），而两处必须给出同一答案 —— 一处遵守一处不遵守，用户会觉得设置失灵。
 *
 * 环境没有 `matchMedia`（旧 WebView、SSR、部分测试环境）时返回 `false`：
 * 降级到「正常动画」比让整块组件崩掉合适。
 */
export function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}
