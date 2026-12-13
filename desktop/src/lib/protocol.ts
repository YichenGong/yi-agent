/**
 * Wire-protocol types for the `yi-agent app-server` JSON-RPC 2.0 interface.
 *
 * The shapes that mirror `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs`
 * are **generated** by ts-rs into `./generated/`. This module only re-exports
 * them so existing `from "./lib/protocol"` imports keep working. Do not
 * hand-edit those — edit the Rust and re-run the bindings export.
 *
 * Two conventions still matter when reading the protocol:
 *
 * - Most `params` fields are `snake_case` (`thread_id`, `turn_id`, `item_id`,
 *   `input_tokens`, `output_tokens`), matching serde's default field naming.
 * - The `Item` union is tagged with a camelCase `type` discriminator
 *   (`userMessage` / `agentMessage` / `toolCall` / `userInterjection` /
 *   `thinking`).
 *
 * Everything below the re-exports has **no** counterpart in `protocol.rs`: those
 * are either wire shapes the server assembles with `json!` (no Rust type at all)
 * or types owned by other crates (`yi-agent-core`, `git_diff.rs`,
 * `yi-agent-tools`). They therefore stay hand-written here.
 *
 * This module is types only — no runtime logic.
 */

import type { ThreadMode } from "./threadPermissionMode";
/**
 * 下面这三个生成类型虽然只做再导出，但本文件保留下来的手写定义（在 `protocol.rs`
 * 里没有对应物）仍然**引用**它们，所以还要留一份本地类型绑定，否则那几处会报
 * `Cannot find name`。
 */
import type { AgentChild } from "./generated/AgentChild";
import type { AgentTraceRow } from "./generated/AgentTraceRow";
import type { ThreadStatus } from "./generated/ThreadStatus";

// Generated mirrors of `protocol.rs` (ts-rs). See the header for why the rest of
// this file is still hand-written.
export type { RequestId } from "./generated/RequestId";
export type { RpcError } from "./generated/RpcError";
export type { ToolStatus } from "./generated/ToolStatus";
export type { Attachment } from "./generated/Attachment";
export type { ImageRef } from "./generated/ImageRef";
export type { Item } from "./generated/Item";
export type { TurnStatus } from "./generated/TurnStatus";
export type { ThreadStatus } from "./generated/ThreadStatus";
export type { Notification } from "./generated/Notification";
// 旁支会话（4 RPC + 3 定向通知，spec §5.2）。请求是 camelCase +
// `deny_unknown_fields`，响应是 snake_case——本协议既有的两套约定，照旧各走各的。
export type { SideOpenParams } from "./generated/SideOpenParams";
export type { SideOpenResult } from "./generated/SideOpenResult";
export type { SideTurnStartParams } from "./generated/SideTurnStartParams";
export type { SideTurnStartResult } from "./generated/SideTurnStartResult";
export type { SideTurnInterruptParams } from "./generated/SideTurnInterruptParams";
export type { SideCloseParams } from "./generated/SideCloseParams";
export type { SideCloseResult } from "./generated/SideCloseResult";
export type { SideCloseStateWire } from "./generated/SideCloseStateWire";
export type { SideStatusWire } from "./generated/SideStatusWire";
export type { SideUsageWire } from "./generated/SideUsageWire";
export type { SideTokenTotalsWire } from "./generated/SideTokenTotalsWire";
export type { SideItemUpdatedNotification } from "./generated/SideItemUpdatedNotification";
export type { SideTurnCompletedNotification } from "./generated/SideTurnCompletedNotification";
export type { SideClosedNotification } from "./generated/SideClosedNotification";
export type { AgentChild } from "./generated/AgentChild";
export type { AgentChildUsage } from "./generated/AgentChildUsage";
export type { AgentTraceRow } from "./generated/AgentTraceRow";
// `/context`（spec §4.1、§5.1）。`ThreadContextStatus` 是 `thread/context/read`
// 的响应，其余四个是它嵌套的列组成桶；都由 ts-rs 从 `protocol.rs` 生成。
export type { ThreadContextStatus } from "./generated/ThreadContextStatus";
export type { ContextUsageSourceWire } from "./generated/ContextUsageSourceWire";
export type { ContextBucketWire } from "./generated/ContextBucketWire";
export type { AssistantContextBucketWire } from "./generated/AssistantContextBucketWire";
export type { ContextBreakdownWire } from "./generated/ContextBreakdownWire";

/** `agent/children/list` 的响应。 */
export interface AgentChildrenListResult {
  children: AgentChild[];
}

/** `agent/trace/read` 与 `agent/trace/watch` 的响应。 */
export interface AgentTraceSnapshotResult {
  rows: AgentTraceRow[];
  highWaterId: number;
}

/** `agent/cancel/preview` 的响应：确认取消所需的 token 与它的有效期。 */
export interface AgentCancelPreviewResult {
  confirmationToken: string;
  taskIds: string[];
  expiresInSecs: number;
}

/// Why the turn is being retried, as reported by the server on `turn/retry`.
export type RetryCause =
  | "idle_stall"
  | "request_timeout"
  | "rate_limited"
  | "server_error"
  | "network_error";

export type PermissionKind = "Normal" | { Blacklisted: string };

export interface ApprovalRequest {
  id: string;
  /**
   * 这条审批来自哪个槽位（本地 `local`，或某个 SSH 服务器 id）。
   *
   * 服务端不会发这个字段——它是前端在收到 `app-server://request/<slot>` 时
   * 盖上的来源戳（见 `useNotificationRouter`）。审批响应必须回到**同一个**
   * 槽位的客户端：审批 id 只在发出它的那个 app-server 里有意义。
   *
   * 可选是为了让不经过路由的合成请求（测试、回放）保持原样；读的时候一律按
   * `sourceSlot ?? 当前活动槽位` 兜底。
   */
  sourceSlot?: string;
  params: {
    thread_id: string;
    turn_id: string;
    request_id: number;
    tool_name: string;
    tool_input: unknown;
    prefix_suggestion: string | null;
    kind: PermissionKind;
  };
}

export type Decision =
  | { decision: "allow_once" }
  | { decision: "always_allow_tool" }
  | { decision: "always_allow_prefix"; prefix: string }
  | { decision: "deny" };

/** A persisted thread as returned by `thread/list`. */
export interface ThreadSummary {
  thread_id: string;
  cwd: string;
  model: string;
  created_at: number;
  updated_at: number;
  title: string | null;
  /** Per-thread autonomy mode. 缺省(旧服务端/旧数据)视为 "normal";读取用 `?? "normal"`。 */
  permission_mode?: ThreadMode;
  /** 服务端权威状态；旧服务端缺省视为 "idle"。 */
  status?: ThreadStatus;
  /** 是否置于侧栏顶部的 Pinned 分区。旧服务端缺省视为 false。 */
  pinned?: boolean;
  /** 由驱动方创建时，该会话所属的项目根（绝对路径）。旧服务端缺省视为普通会话。 */
  driver_project?: string;
  /**
   * 由驱动方创建时，驱动方给该会话的**不透明**句柄（宿主不解释其含义）。
   * 旧服务端缺省视为普通会话。
   */
  driver_ref?: string;
  /**
   * 该会话的模型引用（模型清单里的 `name`）。缺省/`null` = 跟随全局默认。
   * 旧服务端不发送此字段，读取时按 `null` 处理。
   */
  model_ref?: string | null;
  /**
   * 会话角色。`"lead"` = 该会话是所属项目的组长。缺省 = 普通会话
   * （旧服务端不发送此字段）。未知取值必须忽略，不得当成组长。
   */
  role?: string;
  /**
   * 颜色标签 id（`threadTags.ts` 的 `TAG_IDS` 之一）。缺省 / `null` = 无标签。
   * 旧服务端不发送此字段；读取时先过 `isValidTagId` 再渲染，脏值按无标签处理。
   */
  tag?: string | null;
  /**
   * 自定义 emoji 头像（组长行渲染）。缺省 = 未设置，前端渲染默认 🧭。
   * 旧服务端不发送此字段；服务端**只在该会话设置了头像时**才下发。
   */
  avatar?: string | null;
  /**
   * 服务端的内容世代。旧服务端不发送此字段：读取时必须按"未知"处理
   * （保守全量 resume），绝不当作"一致"（spec §4.3）。`null` 与缺省同义。
   */
  content_epoch?: number | null;
  /** 服务端最后一条 item 的 id；`null` = 该会话从未有过 item。 */
  last_item_id?: string | null;
  /**
   * 共享已读水位（epoch 毫秒）：**所有客户端共用**的「读到哪了」。
   *
   * 未读由 `last_completed_at > last_read_at` 派生，故断线重连后靠这两个值就能
   * 补回「离线期间跑完的回合」——推送当时没人在听。旧服务端不发送 ⇒ 按 0 处理
   * （那时等于「没读过也没完成过」，不得凭空亮蓝点）。
   */
  last_read_at?: number | null;
  /** 最近一次**回合结束**的时间（epoch 毫秒）。`0` = 从未完成过回合。 */
  last_completed_at?: number | null;
  /**
   * 用户**最后一次输入**的时间（epoch 毫秒），**侧栏排序键**。
   *
   * 与 `updated_at` 分开：`updated_at` 实质是「模型最后输出时间」，而这一列
   * 要回答的是「我最后一次跟它说话是什么时候」。`0` 或缺失 = 旧服务端/旧 meta，
   * 必须回落 `updated_at`（用 `||`，不能用 `??`）。
   */
  last_input_at?: number | null;
}

/** Token 用量(前端归一化后)。`cacheWrite` = 写入 cache,`cacheRead` = 命中 cache。 */
export interface Usage {
  model: string;
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  /**
   * 完整 prompt 总量(上下文占用口径)。`input` 在 Anthropic 原生通道上不含缓存。
   * 老服务端不发送时为 `undefined`,展示层回退 `input`。
   */
  promptTotal?: number;
}

/**
 * `thread/readItems` / `thread/resume` 回包里持久化的上一轮用量（snake_case）。
 *
 * 与实时通知 `thread/tokenUsage/updated` 是同一份数据的两种来源：通知代表
 * 「当前这一轮」，这个字段代表「最后一轮落盘」。
 */
export interface WireUsage {
  model: string;
  input_tokens: number;
  output_tokens: number;
  cache_creation_input_tokens?: number;
  cache_read_input_tokens?: number;
  prompt_total_tokens?: number;
}

/** 会话累计用量（客户端形状）。`cacheWrite` 计入总量与成本，但不单独展示。 */
export interface UsageTotals {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
}

/**
 * 本会话所有 subagent 的累计用量（客户端形状）。
 *
 * 与 {@link UsageTotals} 刻意分开：不含 `cacheWrite`（用户口径只看 cache read），
 * 也**不**并入 `UsageTotals`——`/usage` 与展开面板要把主会话与子 agent 分开显示。
 * 恒为具体数字，没有 subagent 时是三个 0（用 `> 0` 判断是否展示）。
 */
export interface SubagentTotals {
  input: number;
  output: number;
  cacheRead: number;
}

/** 没有 subagent 时的零值。常量而非每次新建，便于 `===` 之外的浅比较稳定。 */
export const NO_SUBAGENTS: SubagentTotals = { input: 0, output: 0, cacheRead: 0 };

/** 三项之和是否为正——即「这个会话到底有没有 subagent 用量」。 */
export function hasSubagentUsage(t: SubagentTotals | null | undefined): boolean {
  if (!t) return false;
  return t.input + t.output + t.cacheRead > 0;
}

/** `thread/readItems` 回包里的累计用量（线形状）。 */
export interface WireTotals {
  input_tokens: number;
  output_tokens: number;
  cache_read_input_tokens?: number;
  cache_creation_input_tokens?: number;
}

/** 线形状 → 客户端形状。缺失 cache 字段按 0 处理。 */
export function wireTotalsToTotals(t: WireTotals | null | undefined): UsageTotals | null {
  if (!t) return null;
  return {
    input: t.input_tokens,
    output: t.output_tokens,
    cacheRead: t.cache_read_input_tokens ?? 0,
    cacheWrite: t.cache_creation_input_tokens ?? 0,
  };
}

/** `thread/readItems` 回包里的 subagent 汇总（线形状，可选）。 */
export interface WireSubagentTotals {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
}

/**
 * 线形状 → 客户端形状。
 *
 * 老服务端不发这个字段，`undefined`/`null` 一律返回 `null`：调用方据此跳过
 * 垫底，而不是写进一个全零值把后续判断搅乱。
 */
export function wireSubagentTotalsToTotals(
  w: WireSubagentTotals | null | undefined,
): SubagentTotals | null {
  if (!w) return null;
  return {
    input: w.input_tokens ?? 0,
    output: w.output_tokens ?? 0,
    cacheRead: w.cache_read_tokens ?? 0,
  };
}

/** 线形状 → 客户端形状。缺失 cache 字段按 0 处理（与通知路径同一口径）。 */
export function wireUsageToUsage(u: WireUsage | null | undefined): Usage | null {
  if (!u) return null;
  return {
    model: u.model,
    input: u.input_tokens,
    output: u.output_tokens,
    cacheRead: u.cache_read_input_tokens ?? 0,
    cacheWrite: u.cache_creation_input_tokens ?? 0,
    promptTotal: u.prompt_total_tokens,
  };
}

/** `workspace/list` 的单项。 */
export interface Workspace {
  path: string;
  exists: boolean;
  /** 该目录被关联到的主根（canonical 绝对路径）；null / 缺省 = 顶层目录。 */
  linked_to?: string | null;
}

/**
 * 一个 workspace 内的会话分组（纯视图层：不改归属、不进模型上下文）。
 *
 * `threadIds` 是**成员表**而非归属声明——会话的权威归属仍是它自己的 `cwd`。
 * 旧服务端不下发分组，故 `WorkspaceGroup.groups` 可缺省，读取时按 `[]` 处理。
 */
export interface SessionGroup {
  id: string;
  name: string;
  description: string;
  threadIds: string[];
}

/** `thread/listAll` 的一个目录分组。 */
export interface WorkspaceGroup {
  workspace: string;
  exists: boolean;
  threads: ThreadSummary[];
  /** 本目录的分组；旧服务端缺省视为无分组。 */
  groups?: SessionGroup[];
}

/** `thread/listAll` 的应答体：命中 `ifNoneMatch` 时只回 `unchanged: true`。 */
export type ListAllResponse =
  | { unchanged: true; etag?: string }
  | {
      unchanged?: false;
      groups: WorkspaceGroup[];
      pinned?: ThreadSummary[];
      etag?: string;
      /** 全局运行中的 subagent 总数；旧服务端缺省视为 0。 */
      running_subagents?: number;
    };

/**
 * `thread/clear` 的参数与结果。清空该 thread 的 agent 上下文并截断持久化日志，
 * 保留 thread 身份（标题 / cwd / 模型）。
 */
export interface ThreadClearParams {
  threadId: string;
}
export type ThreadClearResult = Record<string, never>;

/**
 * `thread/compact` 的参数与结果。`status` 三态：
 * - `compacted`   —— 已压缩
 * - `not_reduced` —— 历史太短，无需压缩（不是错误）
 * - `failed`      —— 压缩失败，`error` 带原因
 *
 * 四个统计字段是**增量**的：只有 `compacted` 且服务端较新时才有。老服务端不会
 * 返回它们，所以全部可选——前端必须优雅降级，绝不把 `undefined` 当数字用。
 */
export interface ThreadCompactParams {
  threadId: string;
}
export interface ThreadCompactResult {
  status: "compacted" | "not_reduced" | "failed";
  error?: string;
  /** 压缩前的消息条数（服务端新版本才有）。 */
  beforeMessages?: number;
  /** 压缩后的消息条数。 */
  afterMessages?: number;
  /** 压缩前的估算 token 数。 */
  beforeTokens?: number;
  /** 压缩后的估算 token 数。 */
  afterTokens?: number;
}

export interface CommitInfo {
  sha: string;
  short: string;
  subject: string;
  author: string;
  timestamp: number;
}

export interface FileStat {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  binary: boolean;
}

/** `thread/diff/read` 的默认响应。 */
export interface ThreadDiffResult {
  base: string | null;
  baseKind: string;
  mergeBase: string | null;
  commits: CommitInfo[];
  files: FileStat[];
  unifiedDiff: string;
  truncated: boolean;
}

/** `thread/diff/read` 的 `commit` / `path` 分支响应。 */
export interface DiffTextResult {
  unifiedDiff: string;
  truncated: boolean;
}

/**
 * 一个受管后台进程的状态。
 *
 * **注意线形状**：Rust 侧 `ProcessStatus` 带
 * `#[serde(tag = "state", rename_all = "snake_case")]`，是内部标记枚举，序列化成
 * **对象**（`{"state":"running"}`），不是裸字符串。`exited` 会带 `code`，
 * `failed_to_start` 会带 `reason`。读取状态一律用 `.state`。
 */
export interface ProcessStatus {
  state: string;
  /** 仅 `exited` 携带；`null` 表示进程没有退出码。 */
  code?: number | null;
  /** 仅 `failed_to_start` 携带。 */
  reason?: string;
}

/** `process/list` 的一项。镜像 Rust 的 `ManagedProcessSnapshot`（snake_case）。 */
export interface ProcessInfo {
  process_id: string;
  name: string | null;
  pid: number | null;
  command: string;
  cwd: string;
  status: ProcessStatus;
  ready: boolean;
  on_exit: "kill" | "keep";
  exit_code: number | null;
  elapsed_sec: number;
  // 后台进程显式请求的防休眠意图（`process_start.prevent_idle_sleep`）。
  // 旧 sidecar 不返回此字段 ⇒ `undefined`，必须按 false 解读。
  // 当前没有 UI 消费者；将来消费时必须用 `info.prevent_idle_sleep ?? false`。
  prevent_idle_sleep?: boolean;
  /**
   * 从该进程输出里探测到的本机 dev-server URL（`http://localhost:<port>` 等）。
   *
   * `process/list` 在服务端扫描输出缓冲得到，**空时省略该字段**（
   * `#[serde(default, skip_serializing_if = "Vec::is_empty")]`），所以读取一律
   * 用 `info.detected_urls ?? []`。实时预览台用它填充地址下拉。
   */
  detected_urls?: string[];
}

/** `process/list` 的响应。 */
export interface ProcessListResult {
  processes: ProcessInfo[];
}

/** `process/read` 的响应。`next_cursor` 是下一次增量读的游标。 */
export interface ProcessReadResult {
  process_id: string;
  name: string | null;
  stdout: string;
  stderr: string;
  next_cursor: number;
  truncated: boolean;
  status: ProcessStatus;
  ready: boolean;
  // 同上：旧 sidecar 缺值按 false 解读。
  prevent_idle_sleep?: boolean;
}
