/**
 * 槽位标识与事件名。
 *
 * **事件名契约的唯一来源是 `desktop/bridge-events.json`**，三处共用它：
 * 本文件（前端消费）、`desktop/src-tauri/src/bridge.rs`（Rust 生产）与
 * 契约校验单测 `bridge_event_constants_match_shared_json_contract`。
 * 以前是「两边各写一遍」，改一边忘另一边只能靠人肉 review；现在两边都从
 * 同一个 JSON 派生，漂移会在 tsc 或 Rust 单测里直接爆炸。
 */

import contract from "../../bridge-events.json";

/** 本地 sidecar 的固定槽位名，与 `ProfileKey::Local.as_str()` 对齐。 */
export const LOCAL_SLOT: string = contract.localSlot;

/** 远端槽位名即 `remote.json` 里的 profile id。 */
export type Slot = string;

/** 事件种类，派生自共享契约的 `kinds`。 */
export type EventKind = (typeof contract.kinds)[number];

export function eventName(kind: EventKind, slot: Slot): string {
  return `${contract.scheme}${kind}/${slot}`;
}
