/**
 * `model/*` 与 `thread/setModel` 的桌面端纯封装。
 *
 * 与 `skills.ts` / `mcp.ts` 同一层：不碰 React、不碰具体
 * `RpcClient`，只把「调用意图」翻译成 `method` + `params`，并把宿主错误翻成
 * 一句可判定的谓词。形状取宿主 JSON-RPC 的线格式（`snake_case`），桌面端
 * 其余代码按字段直用，不做二次映射。
 */
import type { ModelListResult } from "./generated/ModelListResult";
import type { ModelProvider } from "./generated/ModelProvider";
import type { SubagentRole } from "./generated/SubagentRole";
import type { RpcCall } from "./rpcCall";
import { RPC } from "./routes";
import { t } from "./i18n";

export type ModelRpc = RpcCall;

// 模型视图类型由 ts-rs 从 `protocol_responses.rs` 生成（`just bindings` 同步）。
// 这里只做再导出，保持既有 `from "./models"` 的导入不发散；不要手写重复定义。
export type { ChannelCapability } from "./generated/ChannelCapability";
export type { EffectiveModel } from "./generated/EffectiveModel";
export type { ModelEntryView } from "./generated/ModelEntryView";
export type { ModelLimits } from "./generated/ModelLimits";
export type { ModelProvider } from "./generated/ModelProvider";
export type { ReasoningCapabilities } from "./generated/ReasoningCapabilities";
export type { SubagentRole } from "./generated/SubagentRole";

/** 角色顺序常量：角标、下拉、计数都按这个顺序走，避免多处各写一份。 */
export const SUBAGENT_ROLES: readonly SubagentRole[] = [
  "explore",
  "plan",
  "coding",
  "review",
  "chore",
];

/**
 * 每个角色的展示文案（标签 + 一句用途说明）。
 *
 * 标签是英文专有名词（Explore/Plan/…），与 wire 值一致，**不翻译**；描述按
 * 当前 locale 取。渲染路径调用它即可随语言切换即时更新。
 */
export function getSubagentRoleMeta(): ReadonlyArray<{
  role: SubagentRole;
  label: string;
  description: string;
}> {
  return [
    { role: "explore", label: "Explore", description: t("common.models.role.explore") },
    { role: "plan", label: "Plan", description: t("common.models.role.plan") },
    { role: "coding", label: "Coding", description: t("common.models.role.coding") },
    { role: "review", label: "Review", description: t("common.models.role.review") },
    { role: "chore", label: "Chore", description: t("common.models.role.chore") },
  ];
}

/** 兼容导出：模块加载时的文案。渲染路径请改用 {@link getSubagentRoleMeta}。 */
export const SUBAGENT_ROLE_META: ReadonlyArray<{
  role: SubagentRole;
  label: string;
  description: string;
}> = getSubagentRoleMeta();

/**
 * `model/list` 的完整回包：清单 + 两个全局引用 + 实际生效的那一份。
 *
 * 形状来自生成的 `ModelListResult`（`subagent_role_models` 在旧服务端可缺省，
 * 读取方一律按 `{}` 兜底）。
 */
export type ModelList = ModelListResult;

/**
 * 读机器级模型清单。
 *
 * `models` 缺失/非数组时回空表、引用缺失时回 `null`：设置面板只想渲染，
 * 不该因为宿主少发一个字段就整页崩掉。
 */
export async function listModels(rpc: ModelRpc): Promise<ModelList> {
  const result = await rpc<Partial<ModelList>>(RPC.modelList, {});
  return {
    models: Array.isArray(result?.models) ? result.models : [],
    default_model: result?.default_model ?? null,
    subagent_model: result?.subagent_model ?? null,
    // 老后端不发该字段：原样透传 `undefined`，类型上的 `?` 迫使读取方按 `{}` 兜底。
    subagent_role_models: result?.subagent_role_models,
    effective: result?.effective ?? null,
  };
}

/**
 * 把 `.env`（兜底层）当前的模型配置导入清单并设为全局默认。
 *
 * 交给宿主**原子**完成：只有它握有明文 key，也避免前端「落条目 / 设默认」两步
 * 半途失败留下半截状态。回包给出新条目名；缺字段回空串，视图只需一个可显示的值。
 */
export async function importEnvModel(rpc: ModelRpc): Promise<{ name: string }> {
  const result = await rpc<{ name?: unknown }>(RPC.modelImportEnv, {});
  return { name: typeof result?.name === "string" ? result.name : "" };
}

/**
 * 上下文窗口（`context_length`）的合法范围，与宿主 `CONTEXT_LENGTH_MIN/MAX` 一致。
 *
 * 前端先拦一道，越界/非整数直接在表单内提示，不发一次注定被拒的 RPC；后端仍会
 * 自己校验，这里不是安全边界。
 */
export const CONTEXT_LENGTH_MIN = 1000;
export const CONTEXT_LENGTH_MAX = 10_000_000;

/** `model/upsert` 的入参：`api_key` 省略 = 保留宿主里已有的 key。 */
export type ModelUpsertInput = {
  name: string;
  /** 重命名既有条目时的旧名；省略 = 按 `name` 匹配既有条目（或新增）。 */
  original_name?: string;
  /** 新增条目时从已有条目继承明文 key（与 `original_name` 互斥）。 */
  copy_key_from?: string;
  /** 与 `ModelEntryView.provider` 同源（`./generated/ModelProvider`），含 `openai_chatgpt`。 */
  provider: ModelProvider;
  api_url: string;
  model: string;
  api_key?: string;
  /** 省略 = 保留宿主里已有的声明（与 `api_key` 同写法）。 */
  api_style?: string;
  /** 省略 = 保留宿主里已有的声明（与 `api_key` 同写法）。 */
  reasoning_effort?: string;
  /**
   * 上下文窗口（tokens），三态：省略 = 保留宿主里已有的声明，`null` = 显式清空，
   * 整数 = 设置（宿主只接受 1000..=10000000）。
   */
  context_length?: number | null;
};

/**
 * 新增或整体覆盖一条模型。
 *
 * `api_key` 只在调用方显式给出时才进参数：省略即「不改 key」——宿主把缺省与
 * `null` 都当作保留，但显式传 `undefined` 会被序列化丢掉语义，所以这里用
 * `!== undefined` 判断，把「保留」这一意图准确地表达成「不出现该字段」。
 */
export async function upsertModel(rpc: ModelRpc, input: ModelUpsertInput): Promise<void> {
  const params: Record<string, unknown> = {
    name: input.name,
    provider: input.provider,
    api_url: input.api_url,
    model: input.model,
  };
  if (input.api_key !== undefined) params.api_key = input.api_key;
  // 同样只在显式给出时才进参数：省略 = 按 `name` 匹配既有条目（或新增），
  // 显式给出 = 重命名该条目（宿主保留旧条目的 key）。
  if (input.original_name !== undefined) params.original_name = input.original_name;
  // 复制已有条目的配置：宿主在锁内代拷明文 key，前端始终不持有明文。
  if (input.copy_key_from !== undefined) params.copy_key_from = input.copy_key_from;
  // 同样只在显式给出时才进参数：省略 = 保留宿主里已有的声明。UI 未动这两个
  // 字段时（`undefined`），写入不携带它们，既有条目因此零改动。
  if (input.api_style !== undefined) params.api_style = input.api_style;
  if (input.reasoning_effort !== undefined) params.reasoning_effort = input.reasoning_effort;
  // 三态：`undefined` 不进参数（保留原值），`null` 显式传出（清空），数字原样写出。
  // 不能用 `!= null`：那会把「显式清空」误当成「保留」。
  if (input.context_length !== undefined) params.context_length = input.context_length;
  await rpc(RPC.modelUpsert, params);
}

/** 按名字删除一条模型；宿主会一并清掉指向它的默认/子代理引用。 */
export async function deleteModel(rpc: ModelRpc, name: string): Promise<void> {
  await rpc(RPC.modelDelete, { name });
}

/** 设全局默认模型；`null` 清除（回落到宿主配置的兜底）。 */
export async function setDefaultModel(rpc: ModelRpc, name: string | null): Promise<void> {
  await rpc(RPC.modelSetDefault, { name });
}

/** 设子代理模型；`null` 清除。 */
export async function setSubagentModel(rpc: ModelRpc, name: string | null): Promise<void> {
  await rpc(RPC.modelSetSubagent, { name });
}

/**
 * 设某个子代理角色的模型覆盖；`null` 清除（回落到子 agent 默认）。
 *
 * 与 `setSubagentModel` 同族，但粒度更细：只改该角色的槽位，其它角色与
 * 子 agent 默认都不动。返回值不需要——页面照旧写后重读 `model/list`。
 */
export async function setSubagentRoleModel(
  rpc: ModelRpc,
  role: SubagentRole,
  name: string | null,
): Promise<void> {
  await rpc(RPC.modelSetSubagentRole, { role, name });
}

/**
 * 设某个会话的模型覆盖；`null` 清除。
 *
 * 覆盖只作用于该 thread，与全局默认分开：用户常在一条会话里试模型，不该
 * 顺手改掉其它会话。
 *
 * 回包带回**解析后的生效模型串**（清单条目的 `model`，不是用户选中的显示名）。
 * 调用方据此回显"现在跑的是哪个真实模型"，而不是拿本地那份可能已被别的客户端
 * 改过的清单去猜——猜出来的名字会和真正生效的模型对不上。缺字段时回空串：
 * 视图只需一个可显示的值，不必让调用方处理 `undefined`。
 */
export async function setThreadModel(
  rpc: ModelRpc,
  threadId: string,
  name: string | null,
): Promise<{ model: string }> {
  const result = await rpc<{ model?: unknown }>(RPC.threadSetModel, { threadId, name });
  return { model: typeof result?.model === "string" ? result.model : "" };
}

/** `thread/setReasoningEffort` 的回包：`effort: null` = 已清除覆盖。 */
export type ThreadEffortResult = { effort: string | null };

/**
 * 设某个会话的 reasoning effort 覆盖；`null` 清除（回落清单条目默认）。
 *
 * 与 `setThreadModel` 同族：覆盖只作用于该 thread。回包 `{ ok, effort }` 带回
 * **已实际应用**的档位（服务端在重建 agent 成功后才落盘、才回包），调用方据此
 * 回显，而不是拿本地选择当事实。host 报 null/缺省即「无覆盖」。 */
export async function setThreadReasoningEffort(
  rpc: ModelRpc,
  threadId: string,
  effort: string | null,
): Promise<ThreadEffortResult> {
  const result = await rpc<{ effort?: unknown }>(RPC.threadSetReasoningEffort, {
    threadId,
    effort,
  });
  return { effort: typeof result?.effort === "string" ? result.effort : null };
}

/**
 * 用当前草稿值（未保存也能测）发一次最小探测。
 *
 * `api_key` 省略即「让服务端按 `name` 取已存明文 key」——桌面端从不持有明文，
 * 与 `upsertModel` 的「省略即保留」同一条安全约定。回包 `ok/reason` 缺字段时
 * 保守地当作失败，避免把「宿主少发字段」误报成连接成功。
 */
export async function testModel(
  rpc: ModelRpc,
  input: { provider: string; model: string; api_url: string; api_key?: string; name?: string },
): Promise<{ ok: boolean; reason: string | null }> {
  const params: Record<string, unknown> = {
    provider: input.provider,
    model: input.model,
    api_url: input.api_url,
  };
  if (input.api_key !== undefined) params.api_key = input.api_key;
  else if (input.name !== undefined) params.name = input.name;
  const result = await rpc<{ ok?: unknown; reason?: unknown }>(RPC.modelTest, params);
  return {
    ok: result?.ok === true,
    reason: typeof result?.reason === "string" ? result.reason : null,
  };
}

/**
 * 启动某个模型条目的能力探测。
 *
 * 只**启动**：宿主立即回 `started`，真实结果最长 30 秒后经
 * `model/capabilitiesChanged` 广播。`started: false` = 同名条目已有一轮在跑
 * （去重），此时等广播即可，不必重试。
 */
export async function probeModel(
  rpc: ModelRpc,
  name: string,
): Promise<{ started: boolean }> {
  const result = await rpc<{ started?: unknown }>(RPC.modelProbe, { name });
  return { started: result?.started === true };
}

/**
 * 该错误是否为「引用了不存在的模型」。
 *
 * 结构化码优先：宿主在 `data.code` 里放稳定的 `model_not_found`（数字码
 * `-32025`）。message 文本作为退路，免得码缺失时 UI 把「模型没了」误报成
 * 未知故障——这两者对用户是两个动作（换个模型 / 重试）。
 */
export function isModelNotFound(error: unknown): boolean {
  const code = (error as { data?: { code?: unknown } } | null)?.data?.code;
  if (code === "model_not_found") return true;
  const text = error instanceof Error ? error.message : String(error ?? "");
  return text.includes("model_not_found");
}

/**
 * OpenAI 兼容接口的地址通常以 `/v1` 结尾。
 *
 * 只做启发式提醒，不下硬结论：`/openai/v1` 这类带前缀的地址同样满足，
 * 因此判定用「去尾部空白与斜杠后是否以 `/v1` 结尾」，而不是「路径里含 /v1」。
 * 写错的后果是 404，而宿主会把它翻成「模型标识不被该地址接受」——这条
 * 提示会误导用户去改模型名，所以必须在保存前提醒。
 *
 * 空白 url **不**提示：它的语义是"用 provider 默认地址"（落盘时补
 * `https://api.openai.com/v1`），报警告只会制造噪音。
 */
export function looksMissingV1(provider: string, apiUrl: string): boolean {
  // `openai_chatgpt` 走订阅账号的固定地址（宿主补默认值），没有 /v1 约定。
  if (provider !== "openai") return false;
  const trimmed = apiUrl.trim();
  if (trimmed === "") return false;
  return !trimmed.replace(/\/+$/, "").endsWith("/v1");
}

/**
 * 为复制已有模型生成不冲突的默认名称：优先 `<source>-copy`，冲突则依次尝试
 * `<source>-copy-2`、`<source>-copy-3`…
 */
export function suggestCopyName(
  sourceName: string,
  existingNames: ReadonlySet<string> | readonly string[],
): string {
  const taken = existingNames instanceof Set ? existingNames : new Set(existingNames);
  const base = `${sourceName}-copy`;
  if (!taken.has(base)) return base;
  let index = 2;
  while (taken.has(`${base}-${index}`)) {
    index += 1;
  }
  return `${base}-${index}`;
}
