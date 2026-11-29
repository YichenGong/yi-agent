import type { Notification } from "./generated/Notification";

/** 服务端定向发给 owner 连接的三类旁支帧（spec §5.2）。 */
export type SideNotification = Extract<
  Notification,
  { method: `side/${string}` }
>;

/**
 * 判别一个通知是否是旁支帧。
 *
 * 不要用 `n.method.startsWith("side/")` 直接当 TS 的类型收窄：`startsWith`
 * 对字符串字面量联合没有收窄能力（`string` 上的判断不会缩小到模板字面量类型），
 * 于是下游仍要 `as`。这里集中做一次真正的判别，调用方拿到的是真类型。
 */
export function isSideNotification(n: Notification): n is SideNotification {
  switch (n.method) {
    case "side/itemUpdated":
    case "side/turnCompleted":
    case "side/closed":
      return true;
    default:
      return false;
  }
}
