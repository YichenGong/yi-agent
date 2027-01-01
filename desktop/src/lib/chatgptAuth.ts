/**
 * `chatgptAuth/*` 与 `chatgpt_subscription_oauth` 开关的桌面端纯封装。
 *
 * 与 `models.ts` / `skills.ts` 同一层：不碰 React、不碰具体 `RpcClient`，只把
 * 「调用意图」翻成 `method` + `params`，并把宿主回包收敛成稳定的形状。类型直接
 * 取自 ts-rs 生成的 `./generated/Chatgpt*.ts`——线上格式变了先红在编译期。
 *
 * 一条贯穿全文件的约定：**`-32601`（方法不存在）不是错误，是「这个构建没有这个
 * 特性」**。开关关闭的 dev 构建与所有稳定版构建对 6 个 `chatgptAuth/*` 一律回
 * `-32601`，`flags/list` 在非 dev 构建同样。所以调用方（卡片 / 设置页）看到
 * `isChatgptMethodNotFound()` 为真时必须静默降级：不渲染、不弹错、不轮询。
 */
import type { ChatgptAuthStatusResult } from "./generated/ChatgptAuthStatusResult";
import type { ChatgptLoginCancelResult } from "./generated/ChatgptLoginCancelResult";
import type { ChatgptLoginStartResult } from "./generated/ChatgptLoginStartResult";
import type { ChatgptLogoutResult } from "./generated/ChatgptLogoutResult";
import type { ChatgptModelInfo } from "./generated/ChatgptModelInfo";
import type { ChatgptModelsResult } from "./generated/ChatgptModelsResult";
import type { ModelUpsertInput } from "./models";

/**
 * 注入式 RPC 接缝。与 `SettingsModelsTab` 的 `ModelsCall` 同形（结构兼容），
 * 这里独立声明是为了让 `lib/` 不反向依赖某个组件文件。
 */
export type ChatgptAuthCall = (method: string, params: unknown) => Promise<unknown>;

/** 实验开关名：与 runtime 的 `CHATGPT_SUBSCRIPTION_OAUTH_FLAG` 逐字一致。 */
export const CHATGPT_OAUTH_FLAG = "chatgpt_subscription_oauth";

/** 模型清单条目的 `priority` 之外的字段都可空；`token_state` 是五个字面量之一。 */
export type ChatgptTokenState = ChatgptAuthStatusResult["token_state"];

const TOKEN_STATES: readonly ChatgptTokenState[] = [
  "valid",
  "expiring",
  "expired",
  "reauth_required",
  "logged_out",
];

/** 只有错误丢了数字码时才退到文本：`-32601` 或 `method_not_found` / `method not found`。 */
const METHOD_NOT_FOUND_MESSAGE = /-32601|method[ _]not[ _]found/i;

/** 取错误上的 JSON-RPC 数字码（`code` 优先，其次 `rpcCode`）；没有就 `null`。 */
function rpcCodeOf(error: unknown): number | null {
  if (error === null || typeof error !== "object") return null;
  const record = error as { code?: unknown; rpcCode?: unknown };
  if (typeof record.code === "number") return record.code;
  if (typeof record.rpcCode === "number") return record.rpcCode;
  return null;
}

function messageOf(error: unknown): string {
  if (error !== null && typeof error === "object") {
    const message = (error as { message?: unknown }).message;
    if (typeof message === "string") return message;
    return "";
  }
  return typeof error === "string" ? error : "";
}

/**
 * 该错误是否为 JSON-RPC「方法不存在」`-32601`。
 *
 * **有数字码就以码为准**：`-32603` 之类的真失败即使文本里恰好带着
 * `method not found`，也绝不能被当成「特性不存在」而整块吞掉。只有数字码
 * 缺失（某些封装只留了字符串）才退到文本判定，顺序匹配 `-32601` 与
 * `method_not_found` / `method not found` 两种写法。
 */
export function isChatgptMethodNotFound(error: unknown): boolean {
  const code = rpcCodeOf(error);
  if (code !== null) return code === -32601;
  return METHOD_NOT_FOUND_MESSAGE.test(messageOf(error));
}

function normalizeTokenState(value: unknown, loggedIn: boolean): ChatgptTokenState {
  if (typeof value === "string" && (TOKEN_STATES as readonly string[]).includes(value)) {
    return value as ChatgptTokenState;
  }
  // 未知取值：没登录就按未登录，登录了就按有效——比把状态显示成空白诚实。
  return loggedIn ? "valid" : "logged_out";
}

function optionalString(value: unknown): string | null {
  return typeof value === "string" && value.length > 0 ? value : null;
}

/**
 * 把 status / submitCallback 的回包收敛成完整形状。
 *
 * 旧宿主可能缺可选字段；一律补 `null`，视图不必到处写 `?? null`。
 */
export function normalizeChatgptAuthStatus(raw: unknown): ChatgptAuthStatusResult {
  const result = (raw ?? {}) as Partial<ChatgptAuthStatusResult>;
  const loggedIn = result.logged_in === true;
  return {
    logged_in: loggedIn,
    email: optionalString(result.email),
    account_id_masked: optionalString(result.account_id_masked),
    plan_type: optionalString(result.plan_type),
    token_state: normalizeTokenState(result.token_state, loggedIn),
    reauth_reason: optionalString(result.reauth_reason),
    login_pending: result.login_pending === true,
  };
}

/** 读当前登录态（也是 `chatgptAuth/loginSubmitCallback` 的响应形状）。 */
export async function chatgptAuthStatus(call: ChatgptAuthCall): Promise<ChatgptAuthStatusResult> {
  const result = await call("chatgptAuth/status", {});
  return normalizeChatgptAuthStatus(result);
}

/**
 * 开始一次 OAuth 登录。
 *
 * `callback_listening === false` 表示本地回调端口没绑上（典型是 1455 被占），
 * 用户只能走 `chatgptAuthSubmitCallback` 手动粘贴回调链接——调用方据此决定
 * 手动输入区是否默认展开。
 */
export async function chatgptAuthLoginStart(
  call: ChatgptAuthCall,
): Promise<ChatgptLoginStartResult> {
  const result = (await call("chatgptAuth/loginStart", {})) as Partial<ChatgptLoginStartResult> | null;
  return {
    session_id: typeof result?.session_id === "string" ? result.session_id : "",
    auth_url: typeof result?.auth_url === "string" ? result.auth_url : "",
    callback_listening: result?.callback_listening === true,
  };
}

/** 提交用户手动粘贴的回调链接（端口被占 / 没自动跳转时的兜底）。 */
export async function chatgptAuthSubmitCallback(
  call: ChatgptAuthCall,
  sessionId: string,
  callbackInput: string,
): Promise<ChatgptAuthStatusResult> {
  const result = await call("chatgptAuth/loginSubmitCallback", {
    session_id: sessionId,
    callback_input: callbackInput,
  });
  return normalizeChatgptAuthStatus(result);
}

/** 取消进行中的登录；`sessionId` 缺省时让宿主自己清理当前会话。 */
export async function chatgptAuthCancel(
  call: ChatgptAuthCall,
  sessionId?: string | null,
): Promise<ChatgptLoginCancelResult> {
  const result = (await call("chatgptAuth/loginCancel", {
    session_id: sessionId ?? null,
  })) as Partial<ChatgptLoginCancelResult> | null;
  return { cancelled: result?.cancelled === true };
}

/** 退出登录（删掉凭证文件）。 */
export async function chatgptAuthLogout(call: ChatgptAuthCall): Promise<ChatgptLogoutResult> {
  const result = (await call("chatgptAuth/logout", {})) as Partial<ChatgptLogoutResult> | null;
  return { logged_out: result?.logged_out === true };
}

/**
 * 拉取订阅模型目录。
 *
 * `is_fallback === true` 表示这不是上游目录而是内置回退清单（未登录 / 拉取失败
 * / 空目录），用户仍可从中挑模型添加——调用方要显式说出来源，别让人误以为
 * 那就是账号当前的可用清单。
 *
 * `models` 缺失 / 非数组时回空表，非字符串 `slug` 的脏条目直接丢弃：面板只想
 * 渲染，不该因为宿主少发一个字段就整页崩掉。
 */
export async function chatgptAuthModels(call: ChatgptAuthCall): Promise<ChatgptModelsResult> {
  const result = (await call("chatgptAuth/models", {})) as Partial<ChatgptModelsResult> | null;
  const raw: unknown = result?.models;
  const models: ChatgptModelInfo[] = Array.isArray(raw)
    ? raw.flatMap((item): ChatgptModelInfo[] => {
        const info = item as Partial<ChatgptModelInfo> | null;
        const slug = typeof info?.slug === "string" ? info.slug : "";
        if (slug === "") return [];
        return [
          {
            slug,
            display_name:
              typeof info?.display_name === "string" && info.display_name.length > 0
                ? info.display_name
                : slug,
            description: optionalString(info?.description),
            context_window:
              typeof info?.context_window === "number" ? info.context_window : null,
            priority: typeof info?.priority === "number" ? info.priority : 0,
          },
        ];
      })
    : [];
  return { models, is_fallback: result?.is_fallback === true };
}

/**
 * 读 `chatgpt_subscription_oauth` 开关是否开启。
 *
 * **任何失败都是「关」**：`call` 缺省、`flags/list` 在非 dev 构建回 `-32601`、
 * 回包缺 `flags`、网络错误……一律回 `false` 且不抛出——设置页据此静默不渲染
 * 整块 ChatGPT 订阅区域，这本来就是这个开关该有的表现。
 */
export async function readChatgptOAuthFlag(call?: ChatgptAuthCall): Promise<boolean> {
  if (!call) return false;
  try {
    const result = (await call("flags/list", {})) as { flags?: unknown } | null;
    const flags = result?.flags;
    if (!Array.isArray(flags)) return false;
    return flags.some((row) => {
      const flag = row as { name?: unknown; enabled?: unknown } | null;
      return flag?.name === CHATGPT_OAUTH_FLAG && flag?.enabled === true;
    });
  } catch {
    return false;
  }
}

/** 模型名里 slug 的前缀：`gpt-5.3-codex` → `chatgpt/gpt-5.3-codex`。 */
export const CHATGPT_MODEL_PREFIX = "chatgpt/";

/**
 * 把订阅模型目录里的一条翻成 `model/upsert` 的入参。
 *
 * `provider` 固定 `openai_chatgpt`；`api_url` 留空由宿主补默认地址；`api_key`
 * 显式给空串——这个 provider 的鉴权走已登录的订阅凭证，条目本身不需要密钥，
 * 而空串正好与宿主「允许空 key、缺省即保留旧值」的语义区分得开。
 */
export function chatgptModelUpsertInput(slug: string): ModelUpsertInput {
  return {
    name: `${CHATGPT_MODEL_PREFIX}${slug}`,
    provider: "openai_chatgpt",
    api_url: "",
    model: slug,
    api_key: "",
  };
}
