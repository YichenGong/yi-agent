/**
 * 跨环境会话互通的**宿主侧取值**：槽位展示名与「哪些槽位算已连接」。
 *
 * 抽成纯函数是因为这两件事同时服务三处，且三处必须给出**同一个**答案：
 *
 * - `initialize` 的 `slotLabel`（握手，spec §2.2）；
 * - `PeerRelayHub` 的 `labelOf`（回帧里的 `environment_label` / `from_environment_label`）；
 * - 来信气泡的 `environmentLabelOf`（用户看到的来源环境徽标）。
 *
 * 三处各写一遍标签算法，迟早会出现「握手报 A、回帧报 B、气泡显示 C」——用户
 * 在两台机器之间对不上号。故只留这一份实现。
 */
import { LOCAL_SLOT, type Slot } from "./slots";

/** 本机槽位的展示标签（spec §2.2 逐字）。 */
export const LOCAL_SLOT_LABEL = "本机";

/**
 * 算标签所需的最小远端 profile 形状。
 *
 * `EnvironmentServer`（`useRemoteEnvironments`）结构上满足它：`label` 在 Rust
 * 侧已按「空则退回 host」归一过（`remote/rpc.rs`），这里仍再兜一层，因为
 * `remote.json` 可能是手改的、或来自更老的版本。
 */
export interface PeerRelaySlotProfile {
  id: string;
  label?: string;
  host?: string;
}

/**
 * 槽位的展示名：`local` → 「本机」，远端 → profile 名，其次 host，最后退回槽位 id。
 *
 * 永不返回空串：`PeerRelayHub` 会把它写进 `environment_label`，空标签会让用户
 * 在「来自会话」列表里看到一行没名字的环境。
 */
export function peerRelaySlotLabel(
  slot: Slot,
  profiles: readonly PeerRelaySlotProfile[],
): string {
  if (slot === LOCAL_SLOT) return LOCAL_SLOT_LABEL;
  const profile = profiles.find((row) => row.id === slot);
  const label = (profile?.label ?? "").trim();
  if (label !== "") return label;
  const host = (profile?.host ?? "").trim();
  if (host !== "") return host;
  return slot;
}

/**
 * 当前处于 connected 的槽位。
 *
 * 本机由调用方给出「本机那条连接是否已完成握手」（`App` 按本机自己的 client
 * 判断，**不是**共享的 `status`——那个字符串会被任一远端槽位的握手失败写成
 * `error: …`），远端看宿主推来的状态行。这个判据直接决定 `PeerRelayHub` 是
 * 「去问问它」还是「跳过它」：把还在 connecting 的槽位算成在线，用户会为一个
 * 连不上的环境白等 3 秒超时。
 */
export function peerRelayConnectedSlots(args: {
  localConnected: boolean;
  remoteStatuses: Record<string, { status: string }>;
}): Slot[] {
  const slots: Slot[] = [];
  if (args.localConnected) slots.push(LOCAL_SLOT);
  for (const [id, row] of Object.entries(args.remoteStatuses)) {
    if (row.status === "connected") slots.push(id);
  }
  return slots;
}
