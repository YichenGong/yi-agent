import { RpcClient, type RequestFn, type Transport } from "../lib/rpc";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { ClientRegistry } from "../lib/clientRegistry";
import { nextReconnectDelay } from "../lib/reconnect";
import { formatError } from "../lib/errorMessage";
import type { SideCapabilityRegistry } from "../lib/sideCapability";
import type { TraceConnection } from "../lib/subagentTraceSubscription";

/**
 * 连接生命周期（原 `App.tsx` 巨型 effect 内的建连/重连/前台唤醒，约 250 行）。
 *
 * 这里叫「工厂」而不是 hook，理由与 `notificationRouter` 完全相同：这些闭包
 * 必须看到**本次 effect 运行那一帧**的 `prefs` / `board` / `sess`。写成
 * `useCallback` 形状的 hook，依赖要么写不全（抓到旧值，静默错误），要么写全
 * （每次渲染换新身份，把下游 effect 拖进重跑）。故保留「调用方在 effect 里
 * 现建」的形式，依赖由参数显式传入，`tsc` 保证一个不漏。
 *
 * **本模块保留的唯一可变状态**是 `restartTimer` 与 `attempt`，它们由调用方
 * 持有并在多次 `reconnect*` 之间共享——语义是「跨重连保持」，放进工厂内部会
 * 每次重建都归零，退避就失效了。
 */
export interface ConnectionLifecycleDeps {
  activeSlotRef: React.MutableRefObject<Slot>;
  clientRef: React.MutableRefObject<RpcClient | null>;
  registryRef: React.MutableRefObject<ClientRegistry<RpcClient>>;
  /** 一次配对/配置变更对应一轮 effect；轮次内的退避定时器。 */
  restartTimer: { current: number | null };
  /** 连续失败次数。握手成功即清零，所以偶尔一次闪断不背更大的延迟。 */
  attempt: { current: number };
  disposed: () => boolean;
  toppedUp: React.MutableRefObject<Set<string>>;
  setStatus: (v: string) => void;
  transportFactory: (opts: { slot: Slot }) => Transport;
  /**
   * 中继自愈的裸请求钩子。
   *
   * 必须带上**发起它的那条连接**：服务端把连接判为未初始化时，重放 initialize
   * 是对那一条连接做的事。只给 `raw` 的话，重放期间的握手就绪通知无从归属，
   * 子 agent 轨迹会一直停在「未就绪」。
   */
  recoveryRef: React.MutableRefObject<
    ((raw: RequestFn, client: RpcClient, slot: Slot) => Promise<void>) | null
  >;
  /** 由 `createHandshakeRecovery` 提供：新客户端建好后要做的握手。 */
  handshake: (client: RpcClient) => Promise<void>;
  /** 由 `createNotificationRouter` 提供：给新客户端挂回调。 */
  wireClient: (client: RpcClient, slot: Slot) => void;
  /**
   * 登记一条新连接（槽位 + 服务端绑定代际 + 连接代际）。
   *
   * **必须先于 `wireClient`**：路由的回调闭包依赖「这条 client 属于哪个来源」，
   * 而来源只能从登记里查。反了就变成「先收帧、后知道帧该归谁」，早期帧会被
   * 当成未知来源丢掉——恰好是握手后第一段轨迹。
   */
  onTraceConnection: (connection: TraceConnection) => void;
  /** 本槽位当前的服务端绑定代际：换绑（重新配对）才递增，普通重连不变。 */
  serverBindingGeneration: (slot: Slot) => number;
  /** 下一条连接的代际号（单调递增，跨槽位共享）。 */
  nextTraceConnectionGeneration: () => number;
  /**
   * 服务端列表是否已对账（`thread/listAll` 成功）。
   *
   * 新连接 = 新一轮对账：换槽位时必须先复位成「未同步」，否则上一次连接留下
   * 的 `true` 会让手机端在列表还没到时就允许发送（spec §4.5）。
   */
  setListSynced: (v: boolean) => void;
  /**
   * 该槽位被确认**仍然存活**（探活成功，或老电脑端回 `-32601`）。
   *
   * 存活时绝不重建连接，只让 App 静默刷新一次列表与当前会话尾部（stage 3
   * spec §3.1 第 3 条）。缺省不做事：没接这条线的调用方行为不变。
   */
  onSlotAlive?: (slot: Slot, client: RpcClient) => void;
  /**
   * 探活超时（毫秒）。缺省 {@link FOREGROUND_PROBE_TIMEOUT_MS}；单测注入短超时
   * 以便配合 fake timers，不必真的等 1.5s。
   */
  probeTimeoutMs?: number;
  /**
   * 把某槽位的客户端接入跨环境会话中继（spec §6）：注册 `peer/*` 反向请求
   * 处理器，返回取消订阅。缺省不接（手机端与单测夹具不声明中继能力）。
   *
   * **必须随连接一起换**：`attachSlot` 是挂在 client 实例上的，换连接而不摘旧
   * 注册，两条 client 会各自回一次帧——发起方 app-server 把它当协议错误。
   */
  peerRelayAttach?: (slot: Slot, client: RpcClient) => () => void;
  /**
   * 旁支能力登记处（按 client 身份）。
   *
   * 手机为每个远端项目各建一条连接，每条都要**独立**解析自己的能力位：不能拿
   * 本地那条答案去渲染远端项目，也不能因为本地支持就假定远端支持。
   */
  sideCapability: SideCapabilityRegistry;
}

export interface ConnectionLifecycle {
  /** 建某槽位的连接。**只替换该槽位**，绝不动别的槽位。 */
  connectSlot: (slot?: Slot) => RpcClient;
  /**
   * 摘掉某槽位的跨端中继注册（槽位被移除时调用，必须在 `registry.remove` 之前）。
   * 幂等：没有注册或已摘过都是空操作。
   */
  detachPeerRelay: (slot: Slot) => void;
  /** 摘掉全部槽位的跨端中继注册（生命周期卸载时调用）。 */
  detachAllPeerRelay: () => void;
  /** 让 `clientRef` 指向当前活动槽位的客户端。切槽位/重连后都要调一次。 */
  syncActiveClient: () => void;
  connect: () => RpcClient;
  reconnectNow: () => void;
  reconnectSlot: (slot: Slot) => void;
  scheduleReconnect: () => void;
  /**
   * iOS 从后台切回前台时 socket 常已被系统静默掐断，状态不会自己回来。
   *
   * 先发一次 1.5s 超时的 `"ping"` 探活（stage 3 spec §3.1）：连接仍健康就**不**
   * 销毁重建，只经 `onSlotAlive` 静默刷新；超时（半开连接）、传输错误或
   * `-32010`（未初始化）才兜底重连。延迟在这条路径上没有价值，所以重连仍然
   * 立刻发生，只是不再无条件发生。
   *
   * 这里故意**不看** `connected`——被后台掐断的 socket 可能没有 close/exited
   * 事件，于是那个标志会陈旧地停在 true（半开连接），信它就会把恰恰要修的场景
   * 漏过去。这正是探活存在的理由。
   *
   * 遍历**所有**槽位：被后台掐断的远端连接不会自己恢复。只探/只重连当前槽位会让
   * 用户切回其它项目时的前几个请求全部失败。
   */
  onForegroundWake: () => void;
}

/**
 * 前台探活的超时（毫秒）：超过它没有回包就判半开连接（stage 3 spec §3.1）。
 *
 * 实测经公网中继单次 `initialize` 往返约 600ms，叠加网络抖动或单次 TCP 重传常达
 * 1.5–2.5s；原先 1500ms 容易误判健康连接为假死并触发全量重连，3500ms 可覆盖正常
 * 抖动同时仍能对真实半开连接快速收敛。
 */
export const FOREGROUND_PROBE_TIMEOUT_MS = 3500;

/**
 * 老版电脑端不认识 `"ping"`，会回 `-32601 method not found`。
 *
 * 那**不是**连接故障：帧能往返本身证明这条连接是活的、且已完成初始化。判成
 * 失效就会把「老电脑端」变成「每次切前台都重连」，正是本阶段要消灭的抖动。
 */
export function isProbeAliveError(err: unknown): boolean {
  return (
    typeof err === "object" &&
    err !== null &&
    (err as { code?: unknown }).code === -32601
  );
}

export function createConnectionLifecycle(
  deps: ConnectionLifecycleDeps,
): ConnectionLifecycle {
  const {
    activeSlotRef,
    clientRef,
    registryRef,
    restartTimer,
    attempt,
    disposed,
    toppedUp,
    setStatus,
    transportFactory,
    recoveryRef,
    handshake,
    wireClient,
    onTraceConnection,
    serverBindingGeneration,
    nextTraceConnectionGeneration,
    setListSynced,
    onSlotAlive,
    probeTimeoutMs = FOREGROUND_PROBE_TIMEOUT_MS,
    peerRelayAttach,
  } = deps;

  /**
   * 各槽位当前那次中继注册的取消订阅。
   *
   * 由两条路径维护：`connectSlot` 换 client 时按槽位摘除旧的（保证「旧注册先摘、
   * 旧连接再销毁」），槽位被摘掉（用户断开/删除远端服务器、关掉远端总闸）或生命
   * 周期卸载时由 {@link detachPeerRelay} / {@link detachAllPeerRelay} 摘除——否则
   * 表里会留着指向已销毁连接的闭包。
   */
  const peerRelayDetachers = new Map<Slot, () => void>();

  /** 摘掉某槽位当前的中继注册（没有就什么都不做）。幂等。 */
  const detachPeerRelay = (slot: Slot) => {
    const detach = peerRelayDetachers.get(slot);
    if (!detach) return;
    peerRelayDetachers.delete(slot);
    detach();
  };

  /** 摘掉全部槽位的中继注册（生命周期卸载时用）。 */
  const detachAllPeerRelay = () => {
    for (const slot of [...peerRelayDetachers.keys()]) detachPeerRelay(slot);
  };

  /**
   * 建某槽位的连接。**只替换该槽位**，绝不动别的槽位。
   *
   * 销毁旧实例的职责收在 `ClientRegistry.put`：Tauri 事件监听不会随连接关闭
   * 自动停，未 dispose 的旧 transport 会与新的一起消费每条帧，append-only 的
   * `item/delta` 于是被应用两遍（流式文本重复，直到 `item/completed` 按 id
   * 整条覆盖才「收敛」）。
   */
  const connectSlot = (slot: Slot = LOCAL_SLOT): RpcClient => {
    // 新连接 = 新的对账周期：为「none 缓存会话」的静默补齐重新开账（见 `toppedUp`）。
    toppedUp.current.clear();
    // 同上：这一轮还没拿到列表，先按「未同步」处理（spec §4.5）。
    //
    // **只对活动槽位复位**：手机上每个远端项目各有一条连接（见
    // `reconnectSlot`），若每条连接都复位，副项目建连会把「主项目的列表
    // 已对账」这个结论抹掉——它的握手若一直失败，主项目就永久停在「未同步」，
    // 发送被永久拦住。这个布尔描述的是活动槽位手上那份列表。
    if (slot === activeSlotRef.current) setListSynced(false);
    const client: RpcClient = new RpcClient(transportFactory({ slot }), (raw) =>
      recoveryRef.current!(raw, client, slot),
    );
    // 登记先于 wireClient：路由拿到帧时按 client 反查来源，晚一步就会丢帧。
    onTraceConnection({
      slot,
      serverBindingGeneration: serverBindingGeneration(slot),
      connectionGeneration: nextTraceConnectionGeneration(),
      client,
    });
    // 先摘旧的中继注册再 `put`：`put` 内部就会 dispose 上一个实例，而中继的
    // 处理器是挂在实例上的——晚摘一步，旧连接仍可能在销毁前抢答一条帧。
    detachPeerRelay(slot);
    registryRef.current.put(slot, client);
    const peerRelayOff = peerRelayAttach?.(slot, client);
    if (peerRelayOff) peerRelayDetachers.set(slot, peerRelayOff);
    wireClient(client, slot);
    return client;
  };

  /** 让 `clientRef` 指向当前活动槽位的客户端。切槽位/重连后都要调一次。 */
  const syncActiveClient = () => {
    registryRef.current.setActive(activeSlotRef.current);
    clientRef.current = registryRef.current.current() ?? null;
  };

  const connect = (): RpcClient => {
    const client = connectSlot(activeSlotRef.current);
    syncActiveClient();
    return client;
  };

  // 断开后的重连入口：清掉可能已在途的定时器，立刻建客户端重试。前台唤醒
  // 用它做即时重连，exited 处理则用 scheduleReconnect 排队。
  const reconnectNow = () => {
    if (disposed()) return;
    if (restartTimer.current !== null) {
      window.clearTimeout(restartTimer.current);
      restartTimer.current = null;
    }
    let next: RpcClient;
    try {
      next = connect();
    } catch (e) {
      // 建 transport 本身也可能同步抛（落盘 URL 格式坏掉时 `withToken` 里的
      // `new URL` 就会）：这同样是「连不上」，必须继续退避，否则循环就此死掉。
      setStatus(`error: ${formatError(e)}`);
      scheduleReconnect();
      return;
    }
    void handshake(next);
  };

  /**
   * 重建**某个**槽位的连接并握手。
   *
   * 与 `reconnectNow` 的区别：那个只服务「当前活动槽位 + 单一退避定时器」，
   * 这条要给「切回前台时把所有槽位一起唤醒」用——远端槽位被系统掐断后不会
   * 自己恢复，逐个重建才不会有项目静默半死。
   *
   * **只握手、不排队**：这里的调用点是前台唤醒，延迟没有价值；失败了由
   * 该槽位自己的握手失败路径（`scheduleReconnect`）接管。
   */
  const reconnectSlot = (slot: Slot) => {
    if (disposed()) return;
    let next: RpcClient;
    try {
      next = connectSlot(slot);
    } catch (e) {
      setStatus(`error: ${formatError(e)}`);
      return;
    }
    syncActiveClient();
    void handshake(next);
  };

  // 退避排队：只要组件还挂着就绝不停下重试，后端没起来也不会一直卡在 connecting。
  const scheduleReconnect = () => {
    if (disposed() || restartTimer.current !== null) return;
    restartTimer.current = window.setTimeout(() => {
      restartTimer.current = null;
      reconnectNow();
    }, nextReconnectDelay(attempt.current));
    attempt.current += 1;
  };

  /**
   * 正在探活的槽位。
   *
   * 防重入的理由是具体的：用户快速连切前后台会在几毫秒内触发多次
   * `visibilitychange`，没有它就会并发发出多条 `"ping"`、并可能在第一条还没
   * 结论时就重建连接——探活本身成了抖动源。
   */
  const probingSlots = new Set<Slot>();

  /**
   * 对一个槽位做前台探活：`"ping"` 与 `probeTimeoutMs` 赛跑。
   *
   * 存活 → `onSlotAlive`（不重建任何东西）；超时/其它错误 → 兜底重连。两条
   * 分支都先确认「期间没有 dispose、也没有别的路径换掉这个槽位的客户端」，
   * 否则会用一次过期探活的结论去动一条已经不属于它的连接。
   *
   * 活动槽位走 `reconnectNow`（它管主退避定时器与 `clientRef`），其它槽位走
   * `reconnectSlot(slot)` 只重建自己，互不影响。
   */
  const probeSlot = async (slot: Slot) => {
    if (probingSlots.has(slot)) return;
    const existing = registryRef.current.get(slot);
    // 没有客户端 = 这个槽位本来就没连上，探活无从谈起，直接按原逻辑重连。
    if (!existing) {
      if (slot === activeSlotRef.current) reconnectNow();
      else reconnectSlot(slot);
      return;
    }
    probingSlots.add(slot);
    try {
      let timer: number | undefined;
      const timeout = new Promise<never>((_, reject) => {
        timer = window.setTimeout(
          () => reject(new Error("foreground probe timed out")),
          probeTimeoutMs,
        );
      });
      let alive: boolean;
      try {
        // `requestRaw`（不是 `request`）：后者会把 `-32010` 自愈成一次重新握手，
        // 让「服务端已换进程、旧 socket 失效」看起来像探活成功。spec §3.1 要求
        // 这一情形判失效并走重连。
        await Promise.race([existing.requestRaw("ping", {}), timeout]);
        alive = true;
      } catch (err) {
        alive = isProbeAliveError(err);
      } finally {
        if (timer !== undefined) window.clearTimeout(timer);
      }
      // 探活期间被卸载、或该槽位已被别的路径换掉：这次结论已经过期，丢掉。
      if (disposed() || registryRef.current.get(slot) !== existing) return;
      if (alive) {
        onSlotAlive?.(slot, existing);
        return;
      }
      // `reconnectNow` / `reconnectSlot` 自己吞掉同步异常（transport 建不起来的
      // 那条路径会 `setStatus` + 退避，而不是往外抛）。故这里无需 `try/catch`，
      // 也不必 await：`probeSlot` 自身是 `void` 调用的（见 `onForegroundWake`）。
      if (slot === activeSlotRef.current) reconnectNow();
      else reconnectSlot(slot);
    } finally {
      probingSlots.delete(slot);
    }
  };

  const onForegroundWake = () => {
    if (document.visibilityState !== "visible" || disposed()) return;
    attempt.current = 0;
    const slots = registryRef.current.keys();
    // 一条连接都没有：没有可探的对象，退回原语义立刻建连接。
    if (slots.length === 0) {
      reconnectNow();
      return;
    }
    for (const slot of slots) void probeSlot(slot);
  };

  return {
    connectSlot,
    detachPeerRelay,
    detachAllPeerRelay,
    syncActiveClient,
    connect,
    reconnectNow,
    reconnectSlot,
    scheduleReconnect,
    onForegroundWake,
  };
}
