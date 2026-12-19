/**
 * 跨平台路径工具：按 `/[\\/]+/` 取末段，同时兼容 POSIX 与 Windows（盘符、UNC）。
 *
 * 前端渲染工作区/看板标题时会从路径里取末段做展示名。此前各处手写
 * `split("/")` / `lastIndexOf("/")`，在 Windows 上整条路径都会成为显示名，
 * 所以统一收口到这里。
 */
export function pathBasename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, "");
  const idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
}
