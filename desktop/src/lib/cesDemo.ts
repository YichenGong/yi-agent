import { RPC } from "./routes";

/** `preferences.json` 中「CES Demo 模式」开关的键名（设置 → 特色功能）。 */
export const CES_DEMO_KEY = "ces_demo_enabled";

/** 只认严格布尔 `true`，其余一律 fail-closed 为 `false`。 */
export function parseCesDemo(raw: unknown): boolean {
  return raw === true;
}

/** 从 `ui/settings/read` 应答里提取 CES Demo 开关；缺省或非布尔回退 `false`。 */
export function cesDemoFromSettings(
  settings: Record<string, unknown> | null | undefined,
): boolean {
  if (!settings || typeof settings !== "object") return false;
  return parseCesDemo(settings[CES_DEMO_KEY]);
}

/** 经 `ui/settings/write` 持久化 CES Demo 开关。 */
export async function writeCesDemo(
  call: (method: string, params: Record<string, unknown>) => Promise<unknown>,
  enabled: boolean,
): Promise<void> {
  await call(RPC.uiSettingsWrite, { [CES_DEMO_KEY]: enabled });
}
