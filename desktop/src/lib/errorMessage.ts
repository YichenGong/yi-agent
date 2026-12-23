import { connectionErrorText } from "./connectionError";

/**
 * Turn an unknown thrown value into something a person can read.
 *
 * RPC rejections are `RpcError` objects, so `String(e)` would render
 * `[object Object]`. Prefer the `message` field when present, falling back to
 * the default coercion for primitives and other shapes.
 *
 * **连接类失败先翻译**：`rpc client disposed` / `websocket closed (1006)` /
 * `not connected` / 中继的 `no computer connected for this session` 都是内部
 * 实现细节，原样露给用户既看不懂也不知道该做什么。它们在这一个出口统一换成
 * 一句可操作的中文（见 `connectionError.ts`），因此所有 20 多个 `catch` 调用点
 * ——对话横幅、设置页、diff 面板、图片、看板——自动受益，不必逐个改。
 *
 * Lives here rather than in `App.tsx` because the board panel's error paths need
 * the same rendering as the rest of the shell.
 */
export function formatError(e: unknown): string {
  const connection = connectionErrorText(e);
  if (connection !== null) return connection;
  if (e && typeof e === "object" && "message" in e) {
    const m = (e as { message?: unknown }).message;
    if (typeof m === "string") return m;
  }
  return String(e);
}

export const THREAD_BUSY_RPC_CODE = -32028;

export type ActivationErrorKind = "thread_busy";

/** 只用到 `app.runtimeNotReady` 的翻译签名：与 i18n 的 `TranslateFn` 逆变兼容。 */
export type RuntimeNotReadyTr = (
  key: "app.runtimeNotReady",
  params?: { reason: string },
) => string;

/**
 * 识别「会话正被另一个 yi-agent 渠道/进程持有写锁」的拒绝错误。
 *
 * 优先读服务端结构化 `data.code === "thread_busy"` 与错误码 `-32028`；
 * 同时保留对旧服务端 `-32603` 中文提示的兜底，避免客户端先升级时失效。
 */
export function isThreadBusyError(e: unknown): boolean {
  if (e && typeof e === "object") {
    const obj = e as { code?: unknown; data?: unknown };
    if (
      obj.data &&
      typeof obj.data === "object" &&
      (obj.data as { code?: unknown }).code === "thread_busy"
    ) {
      return true;
    }
    if (obj.code === THREAD_BUSY_RPC_CODE) {
      return true;
    }
  }
  return formatError(e).includes("正被另一个");
}

/**
 * 统一格式化激活失败的展示文案。
 *
 * `thread_busy` 属于跨渠道互斥而非运行环境故障，直接展示本身的可操作提示，
 * 不再外包「运行环境未就绪：…」。其余原因保留既有 `app.runtimeNotReady` 包装。
 */
export function formatActivationError(
  tr: RuntimeNotReadyTr,
  reason: string,
  kind?: ActivationErrorKind | null,
): string {
  if (kind === "thread_busy") return reason;
  return tr("app.runtimeNotReady", { reason });
}
