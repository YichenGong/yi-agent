/**
 * 槽位标识与事件名。
 *
 * **事件名契约的唯一来源是 `desktop/bridge-events.json`**，三处共用它：
 * 本文件（前端消费）、`desktop/src-tauri/src/bridge.rs`（Rust 生产）与
 * 契约校验单测 `bridge_event_constants_match_shared_json_contract`。
 * 以前是「两边各写一遍」，改一边忘另一边只能靠人肉 review；现在两边都从
 * 同一个 JSON 派生，漂移会在 tsc 或 Rust 单测里直接爆炸。
 *
 * 注意：`resolveJsonModule` 会把 JSON 里的数组/字符串**放宽**成 `string[]` /
 * `string`，所以不能直接 `(typeof contract.kinds)[number]`——那会让 `EventKind`
 * 退化成 `string`，`eventName("typo", …)` 就能编译通过。这里保留字面量联合类型，
 * 并由 `slots.test.ts` 双向往返校验 JSON 与字面量一致，任何一边漂移都会红。
 */

import contract from "../../bridge-events.json";

/** 本地 sidecar 的固定槽位名，与 `ProfileKey::Local.as_str()` 对齐。 */
export const LOCAL_SLOT = "local";

/** 远端槽位名即 `remote.json` 里的 profile id。 */
export type Slot = string;

/** 事件种类，必须与共享契约的 `kinds` 逐字一致（由 `slots.test.ts` 钉住）。 */
export type EventKind = "message" | "request" | "status";

export function eventName(kind: EventKind, slot: Slot): string {
  return `${contract.scheme}${kind}/${slot}`;
}
