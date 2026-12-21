/**
 * 实时预览台的纯逻辑：URL 白名单校验、时间轴回放步进、视口预设。
 *
 * 这里刻意不依赖 React / Tauri / 生成绑定，方便单测，也让 UI 只做渲染。
 * 安全边界与 `desktop/src-tauri/tauri.conf.json` 的 CSP `frame-src` 一一对应：
 * 只放行 `http://localhost:<port>` 与 `http://127.0.0.1:<port>`。
 */

import { RPC } from "./routes";

/** `preferences.json` 中「实时演播台」开关的键名（设置 → 特色功能）。 */
export const LIVE_STAGE_KEY = "live_stage_enabled";

/** 只认严格布尔 `true`，其余（缺省、字符串、数字、null）一律 fail-closed 为 `false`。 */
export function parseLiveStage(raw: unknown): boolean {
  return raw === true;
}

/** 从 `ui/settings/read` 应答里提取实时演播台开关；缺省或非布尔回退 `false`。 */
export function liveStageFromSettings(
  settings: Record<string, unknown> | null | undefined,
): boolean {
  if (!settings || typeof settings !== "object") return false;
  return parseLiveStage(settings[LIVE_STAGE_KEY]);
}

/** 经 `ui/settings/write` 持久化实时演播台开关。 */
export async function writeLiveStage(
  call: (method: string, params: Record<string, unknown>) => Promise<unknown>,
  enabled: boolean,
): Promise<void> {
  await call(RPC.uiSettingsWrite, { [LIVE_STAGE_KEY]: enabled });
}

/**
 * 时间轴上的一个落盘节点。
 *
 * 与后端 `PreviewStepWire`（ts-rs）字段逐一对齐；此处显式声明，避免前端
 * 单元测试依赖生成文件是否已落盘。
 */
export interface PreviewStep {
  step: number;
  turn_id: string | null;
  timestamp_ms: number;
  files: string[];
  summary: string;
  skipped: boolean;
}

/** URL 校验失败的原因，UI 据此给出不同的提示文案。 */
export type PreviewUrlError = "empty" | "invalid_url" | "disallowed_origin";

export type PreviewUrlResult =
  | { ok: true; url: string }
  | { ok: false; reason: PreviewUrlError };

/** 允许被 `<iframe>` 加载的主机名。与 CSP `frame-src` 的白名单同源。 */
const ALLOWED_HOSTNAMES = new Set(["localhost", "127.0.0.1"]);

/**
 * 裸主机输入（`localhost:5173` / `127.0.0.1:3000/game`）。
 *
 * 必须在校验前识别：`new URL("localhost:5173")` 会把 `localhost` 当成协议名，
 * 于是「补 scheme」不能靠 URL 解析来判断。
 */
const BARE_LOCAL = /^(localhost|127\.0\.0\.1)(?::\d+)?(?:[/?#].*)?$/i;

/**
 * 把用户输入校验成可安全塞进 `<iframe src>` 的本地地址。
 *
 * - 空串 → `empty`
 * - 裸 `localhost:5173` → 自动补 `http://`
 * - 非 http 协议（https / file / javascript / data…）→ `disallowed_origin`
 * - 带 userinfo（`user:pass@` / `host@`）→ `disallowed_origin`
 * - http 但主机不是 localhost / 127.0.0.1 → `disallowed_origin`
 * - 没有显式端口，或端口不在 `1..=65535` → `invalid_url`
 * - 结构上无法解析 → `invalid_url`
 *
 * 返回的 URL 会**把主机名归一化为小写**，其余部分（路径、查询串、片段）逐字
 * 保留——它们对大小写敏感，且现有调用方依赖「输入没有尾斜杠，输出也没有」
 * 这一形状。因此这里不能用 `parsed.href`（它会补尾斜杠，并把显式写出的 `:80`
 * 当成默认端口抹掉）。
 */
export function validatePreviewUrl(raw: string): PreviewUrlResult {
  const trimmed = raw.trim();
  if (trimmed.length === 0) return { ok: false, reason: "empty" };

  const candidate = BARE_LOCAL.test(trimmed) ? `http://${trimmed}` : trimmed;

  let parsed: URL;
  try {
    parsed = new URL(candidate);
  } catch {
    return { ok: false, reason: "invalid_url" };
  }

  // 先卡协议再卡主机：`https://example.com` 属于「来源不允许」，
  // 与 `file:` 这类危险协议归为同一类提示。
  if (parsed.protocol !== "http:") {
    return { ok: false, reason: "disallowed_origin" };
  }
  // userinfo 在 `<iframe src>` 里既无用途又容易被误读成「主机是 localhost」：
  // `http://evil.com@localhost:5173` 的真实主机是 localhost，但展示出的前缀是
  // evil.com。放在主机判定之前，裸输入补 scheme 后同样覆盖。
  if (parsed.username !== "" || parsed.password !== "") {
    return { ok: false, reason: "disallowed_origin" };
  }
  if (!ALLOWED_HOSTNAMES.has(parsed.hostname)) {
    return { ok: false, reason: "disallowed_origin" };
  }

  // 端口从**原始串**的 authority 里取，而不是 `parsed.port`：`new URL` 会把
  // `:80` 当成 http 的默认端口抹成空串，但用户确实写出了端口，不能反过来说
  // 「没有端口」。userinfo 已在上面被拒，故 authority 里不会有 `@`。
  let portText = "";
  let tail = "";
  const schemeEnd = candidate.indexOf("://");
  if (schemeEnd >= 0) {
    const rest = candidate.slice(schemeEnd + 3);
    const authorityEnd = rest.search(/[/?#]/);
    const splitAt = authorityEnd === -1 ? rest.length : authorityEnd;
    const authority = rest.slice(0, splitAt);
    tail = rest.slice(splitAt);
    const colon = authority.indexOf(":");
    portText = colon === -1 ? "" : authority.slice(colon + 1);
  }

  // 没有端口无法定位 dev server；端口必须是十进制且落在 1..=65535。
  if (portText === "" || !/^[0-9]+$/.test(portText)) {
    return { ok: false, reason: "invalid_url" };
  }
  const portNum = Number(portText);
  if (!Number.isInteger(portNum) || portNum < 1 || portNum > 65535) {
    return { ok: false, reason: "invalid_url" };
  }

  // `parsed.hostname` 已由 URL 规范化为小写（且已确认在允许集合内）。
  return {
    ok: true,
    url: `http://${parsed.hostname}:${portText}${tail}`,
  };
}

/**
 * 给 `<iframe src>` 拼上一个刷新用的缓存破坏参数。
 *
 * 为什么不是换 `key`：换 `key` 会让 React 销毁并重建整个 `<iframe>`，页面白屏
 * 后从零加载，滚动位置与已登录状态全丢。只改 `src` 则是一次真正的导航式刷新。
 *
 * `reloadNonce <= 0` 表示「不刷新」，原样返回（首次挂载就是这种情形，避免给
 * 地址栏凭空多出一个参数）。`searchParams.set` 会**替换**同名参数，故反复刷新
 * 不会让 `_yi_reload` 无限累积；其它查询参数与 `#` 片段的位置都不变。
 *
 * **只用于给 `<iframe src>` 拼地址，不要把返回值再交给 `validatePreviewUrl`。**
 * `URL.toString()` 走 WHATWG 序列化：裸源会补上尾斜杠，显式写出的 `:80`
 * 会被当作 http 默认端口抹掉。两者对实际请求完全等价（CSP 的 `http://localhost:*`
 * 也照样匹配 80），但 `validatePreviewUrl` 要求显式端口，回灌会被判成 `invalid_url`。
 */
export function buildIframeSrc(baseUrl: string, reloadNonce: number): string {
  if (!(reloadNonce > 0)) return baseUrl;
  try {
    const parsed = new URL(baseUrl);
    parsed.searchParams.set("_yi_reload", String(reloadNonce));
    return parsed.toString();
  } catch {
    // 非法地址交给调用方原样展示；这里不制造第二个错误来源。
    return baseUrl;
  }
}

/** 未被标记跳过的节点，按 `step` 升序。自动回放与进度条都以它为准。 */
export function activeSteps(steps: PreviewStep[]): PreviewStep[] {
  return steps
    .filter((s) => !s.skipped)
    .slice()
    .sort((a, b) => a.step - b.step);
}

/**
 * 从 `currentStep` 之后找下一个可播放节点。
 *
 * `currentStep` 为 `null` 时取第一个可播放节点；到尾部或剩余节点全被跳过时
 * 返回 `null`（自动回放据此停下，而不是空转）。
 */
export function nextPlayableStep(
  steps: PreviewStep[],
  currentStep: number | null,
): number | null {
  const playable = activeSteps(steps);
  const next = playable.find((s) =>
    currentStep === null ? true : s.step > currentStep,
  );
  return next ? next.step : null;
}

/** 视口预设的稳定 id，也是 UI 切换器的键。 */
export type ViewportId = "auto" | "desktop" | "tablet" | "mobile";

export interface ViewportPreset {
  id: ViewportId;
  /** `null` = 自适应容器（不锁宽度）。 */
  width: number | null;
  /** i18n 文案键，由面板在渲染时翻译。 */
  labelKey: string;
}

/** 与设计稿一致的四个视口宽度。 */
export const VIEWPORT_PRESETS: readonly ViewportPreset[] = [
  { id: "auto", width: null, labelKey: "app.preview.viewport.auto" },
  { id: "desktop", width: 1024, labelKey: "app.preview.viewport.desktop" },
  { id: "tablet", width: 768, labelKey: "app.preview.viewport.tablet" },
  { id: "mobile", width: 390, labelKey: "app.preview.viewport.mobile" },
] as const;

export interface ViewportLayout {
  /** 是否处于等比缩放态（仅当固定预设宽 > 容器宽时为 true）。 */
  scaled: boolean;
  /** 缩放系数，范围 `(0, 1]`；未缩放时为 `1`。 */
  scale: number;
  /** iframe 的逻辑宽度（px）；`auto` 模式为 `null`（使用 `100%`）。 */
  frameWidth: number | null;
  /** iframe 的逻辑高度（px）；未缩放或高度未知时为 `null`（使用 `100%`）。 */
  frameHeight: number | null;
  /** 缩放后的视觉占位宽度（px）；`auto` 模式为 `null`。 */
  stageWidth: number | null;
  /** 缩放后的视觉占位高度（px）；未缩放或高度未知时为 `null`。 */
  stageHeight: number | null;
}

/**
 * 计算预览画布的等比缩放几何。
 *
 * - `presetWidth === null`（`auto`）：完全自适应容器，不做缩放。
 * - 容器宽度未知或 `>= presetWidth`：保持 1:1 渲染，绝不放大失真。
 * - 容器宽度 `< presetWidth`：按 `containerWidth / presetWidth` 缩小 iframe，并把
 *   iframe 逻辑高度按 `ceil(containerHeight / scale)` 反向拉长，使缩放后的视觉高度
 *   正好铺满容器，底部不留大块空白。
 */
export function computeViewportLayout(
  presetWidth: number | null,
  containerWidth: number,
  containerHeight: number,
): ViewportLayout {
  if (presetWidth === null) {
    return {
      scaled: false,
      scale: 1,
      frameWidth: null,
      frameHeight: null,
      stageWidth: null,
      stageHeight: null,
    };
  }

  if (
    !Number.isFinite(containerWidth) ||
    containerWidth <= 0 ||
    containerWidth >= presetWidth
  ) {
    return {
      scaled: false,
      scale: 1,
      frameWidth: presetWidth,
      frameHeight: null,
      stageWidth: presetWidth,
      stageHeight: null,
    };
  }

  const scale = containerWidth / presetWidth;
  const hasHeight = Number.isFinite(containerHeight) && containerHeight > 0;
  return {
    scaled: true,
    scale,
    frameWidth: presetWidth,
    frameHeight: hasHeight ? Math.ceil(containerHeight / scale) : null,
    stageWidth: containerWidth,
    stageHeight: hasHeight ? containerHeight : null,
  };
}
