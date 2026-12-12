/**
 * 实时预览台的纯逻辑：URL 白名单校验、时间轴回放步进、视口预设。
 *
 * 这里刻意不依赖 React / Tauri / 生成绑定，方便单测，也让 UI 只做渲染。
 * 安全边界与 `desktop/src-tauri/tauri.conf.json` 的 CSP `frame-src` 一一对应：
 * 只放行 `http://localhost:<port>` 与 `http://127.0.0.1:<port>`。
 */

/** `yi-agent-flags` 里注册的实验开关名。前后端必须是同一个串。 */
export const LIVE_PREVIEW_FLAG = "live_preview";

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
 * - 结构上无法解析 → `invalid_url`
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

  return { ok: true, url: candidate };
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
