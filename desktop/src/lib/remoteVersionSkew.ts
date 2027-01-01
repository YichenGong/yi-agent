/**
 * 远端组件版本 vs 本机版本的偏斜判定（纯函数）。
 *
 * 握手（`initialize`）会带回远端 `serverInfo.version`。只比三元组且**仅当远端
 * 更旧**才报警：远端更新（例如开发期手装）不该打扰用户，无法解析的版本串
 * （`unknown`、`-dev` 之外的自定义格式）一律不报，宁可漏报也不误报。
 */

/** 从 `initialize` 响应里取 `serverInfo.version`；缺失或空白返回 `null`。 */
export function parseServerVersion(
  initialized: Record<string, unknown>,
): string | null {
  const serverInfo = initialized.serverInfo;
  if (!serverInfo || typeof serverInfo !== "object") return null;
  const version = (serverInfo as { version?: unknown }).version;
  if (typeof version !== "string") return null;
  const trimmed = version.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * 解析 `major.minor.patch` 三元组；允许可选前导 `v` 与任意 `-dev` / `+meta`
 * 后缀（后缀不参与比较，与 `isRemoteVersionOutdated` 下方测试的语义一致）。
 */
export function parseSemverTriplet(
  version: string,
): [number, number, number] | null {
  const match = /^v?(\d+)\.(\d+)\.(\d+)/.exec(version.trim());
  if (!match) return null;
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

/**
 * 远端版本是否严格低于本机版本。
 *
 * 任一侧无法解析即返回 `false`：握手阶段的横幅是「提醒」而不是「阻断」，
 * 误报会训练用户无视它。
 */
export function isRemoteVersionOutdated(
  remoteVersion: string | null | undefined,
  localVersion: string | null | undefined,
): boolean {
  if (!remoteVersion || !localVersion) return false;
  const remote = parseSemverTriplet(remoteVersion);
  const local = parseSemverTriplet(localVersion);
  if (!remote || !local) return false;
  for (let i = 0; i < 3; i += 1) {
    if (remote[i] !== local[i]) return remote[i] < local[i];
  }
  return false;
}
