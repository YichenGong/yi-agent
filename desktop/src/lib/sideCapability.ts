import type { RpcClient } from "./rpc";
import type { Scope } from "./generated/Scope";

/**
 * 一条连接上的旁支能力（spec §7「能力协商」）。
 *
 * 旧契约把「支持旁支」拆成两个能力位（会话位 + 快照生命周期位）再加一个
 * 随机宿主 id，前端据此维护「任意多条、按 (slot, instanceId) 分组」的旁支。
 * 新契约只有**一个**位 `capabilities.side_conversation_v2`：服务端定向把
 * `side/*` 通知发给 owner 连接，客户端不再需要宿主 id，也不再需要分组。
 *
 * 因此这里只剩下「这条连接支不支持」与「能不能下发 Control」两件事。它们
 * 按 **client 身份**登记，不按槽位：手机可以为主项目与每个远端项目各建一条
 * 连接，同一槽位重连后是一个**新** client 对象。
 */
export interface SideCapability {
  /** `capabilities.side_conversation_v2 === true`。 */
  supported: boolean;
  /** 握手 scope 不是 `observe`。Observe 只读，连旁支都不该发起。 */
  canControl: boolean;
}

/**
 * 从 `initialize` 回包解析旁支能力。
 *
 * 缺位一律按「不支持」处理（fail-closed）：对一台还没升级的宿主开放入口，
 * 用户点下去每一条请求都是 `method not found`。回包不是对象时同样返回
 * 「不支持」，但 `canControl` 保留 scope 的答案，避免把「缺能力」说成
 * 「没权限」。
 */
export function parseSideCapability(result: unknown, scope: Scope): SideCapability {
  const canControl = scope !== "observe";
  if (typeof result !== "object" || result === null) {
    return { supported: false, canControl };
  }
  const caps = (result as { capabilities?: unknown }).capabilities;
  const supported =
    typeof caps === "object" &&
    caps !== null &&
    (caps as { side_conversation_v2?: unknown }).side_conversation_v2 === true;
  return { supported, canControl };
}

/**
 * 按 client 身份保存的能力表。
 *
 * 用 `WeakMap` 而不是 `Map`：连接被 `dispose` 后登记项随之消失，不必在每条
 * 断开路径上逐个删除（漏删一次就会拿旧答案渲染新连接）。
 */
export class SideCapabilityRegistry {
  private readonly caps = new WeakMap<RpcClient, SideCapability>();

  set(client: RpcClient, cap: SideCapability): void {
    this.caps.set(client, cap);
  }

  get(client: RpcClient): SideCapability | undefined {
    return this.caps.get(client);
  }

  /**
   * 仅更新已登记连接的 `supported` 位，保留原有的 `canControl`。
   *
   * 用于运行中切换 `side_conversation` 实验开关：未握手的 client 不凭空编造
   * 权限，值未变化时返回 `false` 以便调用方跳过无意义的重渲染。
   */
  updateSupported(client: RpcClient, supported: boolean): boolean {
    const prev = this.caps.get(client);
    if (prev === undefined || prev.supported === supported) return false;
    this.caps.set(client, { supported, canControl: prev.canControl });
    return true;
  }
}
