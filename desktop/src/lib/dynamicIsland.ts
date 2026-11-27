import { RPC } from "./routes";

/**
 * 宿主设置的 RPC 接缝形状。
 *
 * 与 `watchman.ts` 的 `RpcCallFn` 同因：`App` 手上的 `hostCall` 是非泛型的
 * `(method, params) => Promise<unknown>`，声明成泛型会让它无法直接赋值。
 */
export type HostSettingsCall = (
  method: string,
  params: unknown,
) => Promise<unknown>;

/**
 * 「灵动岛」开关——宿主级偏好，落在 `<workdir>/.yi-agent/preferences.json`。
 *
 * 它已经不在 `yi-agent-flags` 里了（那个开关只对 dev 构建生效）。毕业后与主题、
 * 字号、后台值守同源：走 `ui/settings/*`，桌面壳启动时也直接读这个键决定要不要
 * 预先建窗。键名必须与 Rust 侧 `settings_store::DYNAMIC_ISLAND_KEY` 逐字一致。
 */
export const DYNAMIC_ISLAND_KEY = "dynamic_island_enabled";

/**
 * 归一化灵动岛开关。只有真正的 `true` 才算开——与其余偏好不同，这里的缺省是
 * **关**：没有配置、坏值、字符串 `"true"` 一律当关（fail-closed）。旧实验开关
 * 的用户升级后需要重新打开一次，宁可不显示浮窗也不要在用户没要求时冒出窗口。
 */
export function parseDynamicIsland(raw: unknown): boolean {
  return raw === true;
}

/**
 * 从一整份 `ui/settings/read` 应答里取灵动岛开关。
 *
 * 应答缺失（`null`/`undefined`，例如重连还没回来）按关处理，与 parse 同一口径。
 */
export function dynamicIslandFromSettings(
  settings: Record<string, unknown> | null | undefined,
): boolean {
  if (!settings) return false;
  return parseDynamicIsland(settings[DYNAMIC_ISLAND_KEY]);
}

/**
 * 写灵动岛开关。宿主落盘失败会以 RPC 错误抛出，调用方负责展示（此时不做乐观
 * 更新，界面保持原状态，免得出现一个「看着开着、其实没存下来」的开关）。
 */
export async function writeDynamicIsland(
  call: HostSettingsCall,
  enabled: boolean,
): Promise<void> {
  await call(RPC.uiSettingsWrite, { [DYNAMIC_ISLAND_KEY]: enabled });
}
