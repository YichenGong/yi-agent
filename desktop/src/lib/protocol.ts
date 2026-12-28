/**
 * Wire-protocol types for the `yi-agent app-server` JSON-RPC 2.0 interface.
 *
 * Every shape that mirrors Rust is **generated** by ts-rs into `./generated/`
 * and re-exported here, so existing `from "./lib/protocol"` imports keep working.
 * Do not hand-edit the generated files — edit the Rust and re-run the bindings
 * export (`just bindings` / `cargo test -p yi-agent-app-server export_bindings`).
 *
 * Two conventions still matter when reading the protocol:
 *
 * - Most `params` fields are `snake_case` (`thread_id`, `turn_id`, `item_id`,
 *   `input_tokens`, `output_tokens`), matching serde's default field naming.
 * - The `Item` union is tagged with a camelCase `type` discriminator
 *   (`userMessage` / `agentMessage` / `toolCall` / `userInterjection` /
 *   `thinking`).
 *
 * The only things left hand-written below are pure frontend view state: the
 * client-side `Usage` / `UsageTotals` / `SubagentTotals` normalization shapes and
 * their converters, plus the `ApprovalRequest` composition that stamps the
 * client-side `sourceSlot` routing tag onto the generated `ApprovalRequestParams`.
 *
 * This module is types + a few pure converters — no runtime I/O.
 */

// ---------------------------------------------------------------------------
// ts-rs generated mirrors (do not hand-edit; regenerate via export_bindings)
// ---------------------------------------------------------------------------
export type { RequestId } from "./generated/RequestId";
export type { RpcError } from "./generated/RpcError";
export type { ToolStatus } from "./generated/ToolStatus";
export type { Attachment } from "./generated/Attachment";
export type { ImageRef } from "./generated/ImageRef";
export type { InlineLink } from "./generated/InlineLink";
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
// 子 agent 观测（`agent/children/list`、`agent/trace/*`）。
export type { AgentChild } from "./generated/AgentChild";
export type { AgentChildUsage } from "./generated/AgentChildUsage";
export type { AgentTraceRow } from "./generated/AgentTraceRow";
// `/context`（spec §4.1、§5.1）。`ThreadContextStatus` 是 `thread/context/read`
// 的响应，其余四个是它嵌套的列组成桶。
export type { ThreadContextStatus } from "./generated/ThreadContextStatus";
export type { ContextUsageSourceWire } from "./generated/ContextUsageSourceWire";
export type { ContextBucketWire } from "./generated/ContextBucketWire";
export type { AssistantContextBucketWire } from "./generated/AssistantContextBucketWire";
export type { ContextBreakdownWire } from "./generated/ContextBreakdownWire";
// 第一层应答/参数（Rust 侧 `protocol_responses.rs`）。
export type { AgentChildrenListResult } from "./generated/AgentChildrenListResult";
export type { AgentTraceSnapshotResult } from "./generated/AgentTraceSnapshotResult";
export type { AgentCancelPreviewResult } from "./generated/AgentCancelPreviewResult";
export type { ThreadSummary } from "./generated/ThreadSummary";
export type { WireUsage } from "./generated/WireUsage";
export type { WireTotals } from "./generated/WireTotals";
export type { WireSubagentTotals } from "./generated/WireSubagentTotals";
export type { Workspace } from "./generated/Workspace";
export type { SessionGroup } from "./generated/SessionGroup";
export type { WorkspaceGroup } from "./generated/WorkspaceGroup";
export type { ListAllResponse } from "./generated/ListAllResponse";
export type { ThreadClearParams } from "./generated/ThreadClearParams";
export type { ThreadClearResult } from "./generated/ThreadClearResult";
export type { ThreadCompactParams } from "./generated/ThreadCompactParams";
export type { ThreadCompactResult } from "./generated/ThreadCompactResult";
export type { CommitInfo } from "./generated/CommitInfo";
export type { FileStat } from "./generated/FileStat";
export type { ThreadDiffResult } from "./generated/ThreadDiffResult";
export type { DiffTextResult } from "./generated/DiffTextResult";
// `thread/fs/*`（项目文件浏览器：列目录 / 读文本 / 原子写文本 / 分片读二进制）。
export type { ThreadFsEntry } from "./generated/ThreadFsEntry";
export type { ThreadFsListResult } from "./generated/ThreadFsListResult";
export type { ThreadFsReadTextResult } from "./generated/ThreadFsReadTextResult";
export type { ThreadFsWriteTextResult } from "./generated/ThreadFsWriteTextResult";
export type { ThreadFsReadBinaryResult } from "./generated/ThreadFsReadBinaryResult";
// 第二层镜像（源类型在 `yi-agent-core` / `yi-agent-tools`，在 app-server 建 Wire 镜像）。
export type { RetryCause } from "./generated/RetryCause";
export type { PermissionKind } from "./generated/PermissionKind";
export type { Decision } from "./generated/Decision";
export type { ApprovalRequestParams } from "./generated/ApprovalRequestParams";
export type { ProcessStatus } from "./generated/ProcessStatus";
export type { ProcessInfo } from "./generated/ProcessInfo";
export type { ProcessListResult } from "./generated/ProcessListResult";
export type { ProcessReadResult } from "./generated/ProcessReadResult";

import type { ApprovalRequestParams } from "./generated/ApprovalRequestParams";
import type { WireSubagentTotals as WireSubagentTotalsShape } from "./generated/WireSubagentTotals";
import type { WireTotals as WireTotalsShape } from "./generated/WireTotals";
import type { WireUsage as WireUsageShape } from "./generated/WireUsage";

// ---------------------------------------------------------------------------
// Frontend-only view state (no Rust counterpart)
// ---------------------------------------------------------------------------

/**
 * 审批反向请求。`params` 是服务端下发的线形状（见 `ApprovalRequestParams`）；
 * `id` / `sourceSlot` 是前端在收到 `app-server://request/<slot>` 时盖上的来源戳。
 */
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
  params: ApprovalRequestParams;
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

/**
 * 单回合耗时的线形状（`thread/readItems` 回包里 `turnTimings` 数组的条目，
 * Rust 侧 `TurnTimingRecord` 的镜像）。
 *
 * 字段沿用 snake_case；`completed_at` / `duration_ms` 只会在回合收尾后出现。
 * 老服务端整键省略 `turnTimings`：调用方把缺失当作「没有可合入的历史」。
 */
export interface WireTurnTiming {
  turn_id: string;
  started_at: number;
  completed_at?: number | null;
  duration_ms?: number | null;
}

/**
 * 单个回合的耗时记录（前端形状，`Session.turnTimings` 的 value）。
 *
 * 定义放在这里而不是 `session.ts`：本文件是手写前端视图状态形状与线→前端
 * 转换器的归属地（`Usage` / `UsageTotals` / `SubagentTotals` 也在此），转换器
 * `wireTurnTimingsToTurnTimings` 与本形状同处一文件，避免 `protocol.ts` 反向
 * 依赖 `session.ts` 造成循环导入。`session.ts` 原样再导出本类型，消费方仍可
 * `import type { TurnTiming } from "./session"`。
 */
export interface TurnTiming {
  turnId: string;
  startedAt: number;
  completedAt?: number;
  durationMs?: number;
}

/**
 * 线形状 → 客户端形状。缺失 `turnTimings` 键（老服务端 / 空会话）返回 `null`，
 * 调用方据此跳过合入，而不是写进一个空数组干扰判断。
 *
 * `completed_at` / `duration_ms` 为 `null` 或缺失时不写该键（保持可选字段的
 * 「缺省即未收尾」语义，避免下游把 `undefined` 当数值参与运算）。
 */
export function wireTurnTimingsToTurnTimings(
  w: readonly WireTurnTiming[] | null | undefined,
): TurnTiming[] | null {
  if (!Array.isArray(w)) return null;
  return w.map((t) => ({
    turnId: t.turn_id,
    startedAt: t.started_at,
    ...(typeof t.completed_at === "number" ? { completedAt: t.completed_at } : {}),
    ...(typeof t.duration_ms === "number" ? { durationMs: t.duration_ms } : {}),
  }));
}

/** 三项之和是否为正——即「这个会话到底有没有 subagent 用量」。 */
export function hasSubagentUsage(t: SubagentTotals | null | undefined): boolean {
  if (!t) return false;
  return t.input + t.output + t.cacheRead > 0;
}

/** 线形状 → 客户端形状。缺失 cache 字段按 0 处理。 */
export function wireTotalsToTotals(
  t: WireTotalsShape | null | undefined,
): UsageTotals | null {
  if (!t) return null;
  return {
    input: t.input_tokens,
    output: t.output_tokens,
    cacheRead: t.cache_read_input_tokens ?? 0,
    cacheWrite: t.cache_creation_input_tokens ?? 0,
  };
}

/**
 * 线形状 → 客户端形状。
 *
 * 老服务端不发这个字段，`undefined`/`null` 一律返回 `null`：调用方据此跳过
 * 垫底，而不是写进一个全零值把后续判断搅乱。
 */
export function wireSubagentTotalsToTotals(
  w: WireSubagentTotalsShape | null | undefined,
): SubagentTotals | null {
  if (!w) return null;
  return {
    input: w.input_tokens ?? 0,
    output: w.output_tokens ?? 0,
    cacheRead: w.cache_read_tokens ?? 0,
  };
}

/** 线形状 → 客户端形状。缺失 cache 字段按 0 处理（与通知路径同一口径）。 */
export function wireUsageToUsage(u: WireUsageShape | null | undefined): Usage | null {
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
