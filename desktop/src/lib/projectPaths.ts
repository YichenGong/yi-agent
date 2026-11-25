/**
 * 设置面板里各类「按项目配置」的候选项目列表。
 *
 * 技能与 MCP 都按项目存放（`<项目>/.yi-agent/...`），所以调用方可以额外点名
 * 一些项目（例如刚从别处打开过的），它们不必出现在最近目录里。顺序：额外项目
 * 在前，最近目录随后；同一路径只出现一次。纯函数，便于单测。
 */
export function projectPaths(
  workspaces: { path: string }[],
  extra: string[] = [],
): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const push = (path: string | undefined) => {
    const trimmed = path?.trim();
    if (!trimmed || seen.has(trimmed)) return;
    seen.add(trimmed);
    out.push(trimmed);
  };
  for (const path of extra) push(path);
  for (const workspace of workspaces) push(workspace.path);
  return out;
}
