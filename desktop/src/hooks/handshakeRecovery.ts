import type {
  ConnectionContext,
  ContentCacheLedger,
} from "./appLedgers";
import type { RpcClient } from "../lib/rpc";
import { isRemoteClient } from "../lib/platform";
import type {
  ListAllResponse,
  ThreadSummary,
  WorkspaceGroup,
} from "../lib/protocol";
import {
  REMOTE_HISTORY_LIMITS,
  type ReadItemsResponse,
} from "../lib/remoteHistory";
import type { SyncAction } from "../lib/syncPlan";
import { supportsGzipDecompression } from "../wsTransport";
import { formatError } from "../lib/errorMessage";
import { parseSyncPlan } from "../lib/syncPlan";
import { parseTheme } from "../lib/theme";
import { parseFontScale } from "../lib/fontScale";
import { parseLanguage } from "../lib/language";
import { dynamicIslandFromSettings } from "../lib/dynamicIsland";
import { onboardingStatus } from "../lib/onboarding";
import { readSelectedThread } from "../lib/selectedThread";
import { writeListCache } from "../lib/sessionCache";
import { clearConnectionErrorFrom } from "../lib/connectionError";
import {
  createHandshakePerf,
  type HandshakePerfSummary,
  type SelectPath,
} from "../lib/handshakePerf";
import type { useSettingsState } from "./useSettingsState";
import { buildListAllParams, type useSessionState } from "./useSessionState";
import { parseSideCapability, type SideCapabilityRegistry } from "../lib/sideCapability";
import { storedRemoteConfig, updateRemoteLanUrls } from "../lib/remoteConfig";
import { inferenceTelemetryFromSettings } from "../lib/inferenceTelemetry";
import { liveStageFromSettings } from "../lib/preview";
import { cesDemoFromSettings } from "../lib/cesDemo";

type SettingsState = ReturnType<typeof useSettingsState>;
type SessionState = ReturnType<typeof useSessionState>;

/**
 * 首屏预取到的那次 `thread/readItems`。
 *
 * `promise` 是**已经发出去**的那个请求：`selectThread` 拿到它就只等结果，不再
 * 重发一遍。`mode` 记录这次读是尾部窗口还是差量，因为两者的分页语义不同
 * （差量不该重建 `hasOlder`）。
 */
export interface PrefetchedTail {
  threadId: string;
  mode: "tail" | "after";
  promise: Promise<ReadItemsResponse>;
}

/**
 * 决定首屏要不要提前发一次 `thread/readItems`，以及发哪一条。
 *
 * 抽成纯函数是因为这里是**唯一**能省掉一个完整中继 RTT 的地方，规则错一条的
 * 代价要么是白花流量（本该差量却拉尾部）、要么是画错内容（`drop` 的会话还在
 * 读）。返回 `null` 一律表示「不预取，按老路走」，失败方向永远是保守的。
 *
 * 三条排除：
 * 1. 桌面端（`!remote`）：stdio 本地连接没有 RTT 可省，且它的首屏语义是
 *    `historyFirst` + `thread/resume`，多一条读只会打乱既有路径。
 * 2. 没有目标会话：不知道读谁。
 * 3. 服务端判 `drop`：这条会话已被删，读它必然 `unknown_thread`，白丢一次错误。
 */
export function planTailPrefetch(args: {
  remote: boolean;
  targetId: string | null;
  syncAction: SyncAction | undefined;
  hasCachedItems: boolean;
  lastServerItemId: string | null;
  limit: number;
}): { threadId: string; mode: "tail" | "after"; params: Record<string, unknown> } | null {
  const { remote, targetId, syncAction, hasCachedItems, lastServerItemId, limit } = args;
  if (!remote || !targetId) return null;
  if (syncAction === "drop") return null;
  // 判 none 且缓存确实有内容：只补尾部差量（与 selectThread 里那条静默补齐
  // 同一个 `afterItemId`），不必重拉整个尾部窗口。
  if (syncAction === "none" && hasCachedItems && lastServerItemId) {
    return {
      threadId: targetId,
      mode: "after",
      params: {
        threadId: targetId,
        afterItemId: lastServerItemId,
        limit,
        compactToolCalls: true,
      },
    };
  }
  return {
    threadId: targetId,
    mode: "tail",
    params: { threadId: targetId, limit, compactToolCalls: true },
  };
}

/** `performance.now()`（缺失时回落 `Date.now()`）：第二阶段的分段计时。 */
const timeNow = (): number =>
  typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();

/**
 * 一次完整握手的**全部**逻辑（原 `App.tsx` 巨型 effect 内 `handshake`，
 * 221 行，L1948–L2170）。每次重连都要重放它，因为新进程的记忆是空的。
 *
 * 与 `notificationRouter` 同样做成「工厂」而非 hook，理由见那里的说明：
 * 原闭包捕获的是 effect 运行那一帧的 `sess`/`prefs`，改成 hook 会
 * 改变取值时机；做成工厂则由调用方在 effect 里现建，依赖由参数显式传入。
 *
 * **三阶段执行**（spec §3.1）：串行门槛只有 `initialize` 一轮 RTT，回来后立刻
 * 宣告连接就绪；随后 6 个互不依赖的只读请求**同一拍并发**发出，各自独立降级。
 * 旧实现把它们一路串起来，经公网中继时 7~8 次串行 RTT 全部叠加，用户体感就是
 * 「连接慢、加载慢」。
 */
/**
 * `createHandshakeRecovery` 的依赖 = 领域账本的窄切片 + 本模块专属的渲染快照
 * / App 闭包。
 *
 * `sess` / `prefs` 仍是渲染快照（两者都是按帧重建的 state 聚合，不是 ref）。
 */
export interface HandshakeRecoveryDeps
  extends Pick<
      ConnectionContext,
      "clientRef" | "registryRef" | "store"
    >,
    Pick<ContentCacheLedger, "syncPlanRef" | "buildResumeHints"> {
  sess: SessionState;
  prefs: SettingsState;
  isMobile: boolean;
  setStatus: (v: string) => void;
  /** 服务端只给**用户覆盖项**；默认名由 `App` 按当前 locale 现算，故这里存原始值。 */
  setTagOverrides: (v: Record<string, string>) => void;
  setCurrentError: (msg: string) => void;
  setBuildKind: (v: "dev" | "nogit" | "release") => void;
  /**
   * `build/info` 报上来的服务端版本（未上报/读失败时为 `null`）。
   *
   * 与 `setBuildKind` 同一趟读取、同一降级口径：读不到就当没有，由壳版本兜底。
   */
  setServerVersion?: (v: string | null) => void;
  setLeadAgentEnabled: (v: boolean) => void;
  /**
   * 长跑持久模式实验开关（`flags/list` 的 `persistent_mode` 行）。
   *
   * 读不到 / 非布尔一律按关（fail-closed）：关着时 `/persistent` 不进补全与帮助
   * 目录，输入也不发 `thread/setPersistentMode`（服务端同样会以 `-32601` 拒绝）。
   */
  setPersistentModeFlagEnabled: (v: boolean) => void;
  /**
   * 可折叠执行过程开关（`flags/list` 的 `collapsible_turn_process`）。
   *
   * UI 实验开关：它描述的是**本机**这块界面，故只认本机槽位（`globalReader`），
   * 连远端项目时也不看远端宿主那份 flags。读不到 / 非布尔 / `-32601` 一律按关
   * （fail-closed）。
   */
  setCollapsibleTurnProcessEnabled: (v: boolean) => void;
  /**
   * 推理速度可视化开关（`ui/settings/read` 的 `inference_telemetry_enabled`）。
   *
   * 已从实验开关毕业成 `preferences.json` 里的普通偏好：与灵动岛同一趟 read
   * 就能拿到，release 构建同样可用。读不到 / 非布尔一律按关（fail-closed）。
   */
  setInferenceTelemetryEnabled: (v: boolean) => void;
  /**
   * 实时演播台开关（`ui/settings/read` 的 `live_stage_enabled`）。
   *
   * 已从实验开关毕业成 `preferences.json` 里的普通偏好：与推理遥测同一趟 read
   * 就能拿到，release 构建同样可用。读不到 / 非布尔一律按关（fail-closed）。
   */
  setLivePreviewEnabled: (v: boolean) => void;
  /**
   * CES Demo 模式开关（`ui/settings/read` 的 `ces_demo_enabled`）。
   *
   * 与实时演播台同一趟 read 就能拿到，release 构建同样可用。读不到 / 非布尔
   * 一律按关（fail-closed）。
   */
  setCesDemoEnabled: (v: boolean) => void;
  /**
   * 灵动岛开关（`ui/settings/read` 的 `dynamic_island_enabled`）。
   *
   * 它已经从 `yi-agent-flags` 毕业成 `preferences.json` 里的普通偏好，所以与
   * 主题同一趟 read 就能拿到，不再多发一次 `flags/list`。
   */
  setIslandEnabled: (v: boolean) => void;
  /**
   * 用户是否已拨过灵动岛开关。
   *
   * 重启重放握手时设置页可能已在屏上，read 在途期间用户拨下的开关不能被这趟
   * 迟到的旧值悄悄拨回去。
   */
  islandTouchedRef: React.MutableRefObject<boolean>;
  /**
   * 用户是否已拨过推理速度可视化开关。
   *
   * 与 `islandTouchedRef` 同一理由：在途的 `ui/settings/read` 迟到时不能把
   * 用户刚拨下的开关悄悄拨回去。
   */
  inferenceTelemetryTouchedRef: React.MutableRefObject<boolean>;
  /**
   * 用户是否已拨过实时演播台开关。
   *
   * 与 `islandTouchedRef` / `inferenceTelemetryTouchedRef` 同一理由：在途的
   * `ui/settings/read` 迟到时不能把用户刚拨下的开关悄悄拨回去。
   */
  liveStageTouchedRef: React.MutableRefObject<boolean>;
  /**
   * 用户是否已拨过 CES Demo 模式开关。
   *
   * 与 `liveStageTouchedRef` 同一理由：在途的 `ui/settings/read` 迟到时不能把
   * 用户刚拨下的开关悄悄拨回去。
   */
  cesDemoTouchedRef: React.MutableRefObject<boolean>;
  /**
   * 用户是否已拨过可折叠执行过程开关。
   *
   * 与 `cesDemoTouchedRef` 同一理由：在途的 `flags/list` 迟到时不能把用户刚
   * 拨下的开关悄悄拨回去。
   */
  collapsibleTurnProcessTouchedRef: React.MutableRefObject<boolean>;
  /**
   * 切会话。返回值是这次首屏选了哪条路（`cache_none` / `running_read` /
   * `full_resume` / `warm` / `unknown`），只用于耗时归因。
   *
   * `void` 是兼容口：尚未改造的调用方（桌面本地端此刻的 `App.tsx`）只回
   * `Promise<void>`，此时按 `unknown` 记。
   */
  selectThread: (
    id: string,
    opts?: { forceResume?: boolean; prefetched?: PrefetchedTail },
  ) => Promise<SelectPath | void>;
  /**
   * 首屏预取的输入：这条会话的裁决、缓存里有没有内容、缓存尾部锚点。
   *
   * 与 `applyPrefetchedTail` 成对：两个都不给 = 完全不预取（未改造的调用方与
   * 单元测试的夹具行为不变）。
   */
  prefetchInputs?: (threadId: string) => {
    syncAction: SyncAction | undefined;
    hasCachedItems: boolean;
    lastServerItemId: string | null;
  } | null;
  /**
   * 预取回包的应用口（在 `thread/listAll` 还扣着时提前把内容画上去）。
   *
   * 只做「装进视图」这一件事：分页/用量/总量的落地口径由 App 侧维护，
   * `selectThread` 稍后拿到同一个 promise 会再走一遍完整路径（upsert 幂等）。
   */
  applyPrefetchedTail?: (
    threadId: string,
    mode: "tail" | "after",
    res: ReadItemsResponse,
  ) => void;
  scheduleReconnect: () => void;
  /** 退避计数清零（握手成功即复位）。 */
  resetAttempt: () => void;
  /**
   * 旁支能力登记处（按 client 身份）。每条连接各自解析能力位，不借 globalReader。
   *
   * 单活模型下不再有「退出补发」这一层：`side/close` 在断线时由服务端
   * `close_for_owner` 兜底，客户端本地状态退出即清空，所以没有跨重连的意图
   * 账本需要补发。
   */
  sideCapability: SideCapabilityRegistry;
  /**
   * 一次握手的开始：返回这一轮的 epoch。
   *
   * 同一条 client 上可能先后跑两次握手（重连很快，前一轮的回包还没到）。只有
   * 最新一轮能宣布「就绪」；否则上一轮的迟到成功会把一条还没初始化完的连接
   * 标成就绪，子 agent 的 watch 就会在 `-32010` 上反复失败。
   */
  onTraceHandshakeStart: (client: RpcClient) => number;
  /** 这一轮握手成功：只有 epoch 仍是最新时才把连接标为就绪。 */
  onTraceHandshakeReady: (client: RpcClient, epoch: number) => void;
  /**
   * 「列表是否已与服务端对过账」。
   *
   * `status` 在 `initialize` 之后就已经是 `connected`，但列表要到
   * `thread/listAll` 回来才算权威（spec §3.1 阶段 3）。这段窗口里界面会拿缓存
   * 列表当首屏，所以需要一个独立布尔量标注「缓存仍可能陈旧」，并挡住此刻发送。
   *
   * 默认 no-op：没接这条线的调用方行为不变。
   */
  setListSynced?: (v: boolean) => void;
  /** 耗时汇总出口。缺省由 tracker 打到 `console.info`；测试用它抓取。 */
  onPerfSummary?: (summary: HandshakePerfSummary) => void;
}

export function createHandshakeRecovery(deps: HandshakeRecoveryDeps) {
  const {
    clientRef,
    registryRef,
    syncPlanRef,
    sess,
    prefs,
    store,
    isMobile,
    setStatus,
    setTagOverrides,
    setCurrentError,
    setBuildKind,
    setServerVersion,
    setLeadAgentEnabled,
    setPersistentModeFlagEnabled,
    setCollapsibleTurnProcessEnabled,
    setInferenceTelemetryEnabled,
    setLivePreviewEnabled,
    setIslandEnabled,
    islandTouchedRef,
    inferenceTelemetryTouchedRef,
    liveStageTouchedRef,
    setCesDemoEnabled,
    cesDemoTouchedRef,
    collapsibleTurnProcessTouchedRef,
    selectThread,
    prefetchInputs,
    applyPrefetchedTail,
    scheduleReconnect,
    resetAttempt,
    buildResumeHints,
    sideCapability,
    onTraceHandshakeStart,
    onTraceHandshakeReady,
    setListSynced: setListSyncedDep,
    onPerfSummary,
  } = deps;

  const setListSynced = setListSyncedDep ?? (() => {});

  /**
   * 这一轮握手是否已经被更新的连接取代。
   *
   * 两个判据用「且」连起来：既不是当前客户端、也不再是注册表里那个实例。
   * 单元测试里 `registryRef` 是一个空的 `ClientRegistry`，`current()` 恒为
   * `undefined`，此时由 `clientRef.current !== client` 单独裁决——与改造前
   * 「回包只看 `clientRef`」的行为一致。
   */
  const stalenessOf = (client: RpcClient) => () =>
    clientRef.current !== client && registryRef.current.current() !== client;

  return async (client: RpcClient) => {
    // 在第一个 await 之前取 epoch：此后这条 client 上开始的更新一轮握手
    // 会让本轮的结果失效。
    const epoch = onTraceHandshakeStart(client);
    const isStale = stalenessOf(client);

    // hints 只算一次：它既进 `initialize` 的载荷，又进耗时汇总的 `hintsCount`，
    // 两处必须是同一份（`buildResumeHints` 会读缓存元数据，两次调用之间可能变）。
    const remote = isRemoteClient();
    const hints = remote ? buildResumeHints() : undefined;

    const perf = createHandshakePerf({
      remote,
      hintsCount: Array.isArray(hints) ? hints.length : 0,
      report: onPerfSummary,
    });
    // `finish` 只能有一次：失败路径与成功路径都写它，重复调用会打两行日志。
    let finished = false;
    const finish = (ok: boolean) => {
      if (finished) return;
      finished = true;
      perf.finish(ok);
    };
    /** 包一层只读请求：结算时（成功或失败）记一条分段耗时。 */
    const timed = async <T>(name: string, fn: () => Promise<T>): Promise<T> => {
      const beganAt = timeNow();
      try {
        return await fn();
      } finally {
        perf.markMeta(name, timeNow() - beganAt);
      }
    };

    try {
      // ── 阶段 1：串行门槛（仅 initialize） ────────────────────────────────
      // 压缩只在手机端协商：桌面端走 stdio，没有中继带宽这回事，而让老服务端
      // 看到未知参数是没有必要的风险。`supportsGzipDecompression()` 判的是本
      // webview 有没有 `DecompressionStream`——没有就不能收，更不能要。
      const wantedCompression =
        remote && supportsGzipDecompression() ? { compression: ["gzip"] } : {};
      const initialized = await client.request<Record<string, unknown>>(
        "initialize",
        remote ? { resumeHints: hints, ...wantedCompression } : {},
      );
      // 旧连接的迟到回包：一个字段都不写，也不输耗时。
      if (isStale()) return;
      perf.markInit();
      syncPlanRef.current = parseSyncPlan(initialized);
      // 电脑可能刚换 Wi-Fi / 换 IP：每次远端握手都拿最新的局域网地址覆盖缓存，
      // 下一次重连或切回前台就能直接走新地址。老服务端不带该字段 ⇒ 原样保留。
      if (remote && Array.isArray(initialized.lanUrls)) {
        updateRemoteLanUrls(localStorage, initialized.lanUrls as string[]);
      }
      // 旁支能力必须按**这条连接**解析（spec §7）：本地和每个远端项目各跑一个
      // app-server，它们各自的能力位互不相干。借 `globalReader`（永远本地）的
      // 答案，会让一台还没升级的远端项目看起来「支持旁支」，点下去每一条请求
      // 都是 method not found。
      //
      // scope 取持久化的配对结果：远端设备的能力由 token 决定，本地 stdio
      // 连接始终是 Admin。缺省按 control（与配对协议一致）。
      const scope = isRemoteClient()
        ? (storedRemoteConfig(localStorage)?.scope ?? "control")
        : "admin";
      sideCapability.set(client, parseSideCapability(initialized, scope));

      // **立即宣告连接就绪**：登记、transport 连上、`initialize` 回来，这三件
      // 事都已完成——此后任何 watch 都不会再撞 `-32010`。列表与设置属于「内容
      // 加载」，不该让状态栏继续停在「正在连接…」（spec §3.1）。
      //
      // 退避计数**不在这里**清零，见 listAll 成功处的 `resetAttempt()`。
      // 就绪必须在 `setStatus("connected")` 之前：轨迹侧看到 ready 才挂 watch。
      onTraceHandshakeReady(client, epoch);
      setStatus("connected");
      // 上一条「连接已断开」现在过期了：自动重连常常几秒就成功，留着那条红条
      // 会让人以为问题还在、还在等。只收连接类文案——服务端拒绝、参数错误那类
      // 与连接无关，仍要让人看见。
      // 遍历与「是否真有清理」的判断收进 store：只有真的清掉才通知一次
      // （`clearConnectionErrors` 内部走 `batch`），故这里不再需要手动重渲染。
      store.clearConnectionErrors(clearConnectionErrorFrom);
      // 真的连上了：重新武装"凭据被移除"的自动提示。此前用户可能已点过返回
      // （那次拒绝的对象是旧凭据）；此后凭据若再失效，是一件新事，该再提示一次。
      prefs.repairDismissedRef.current = false;

      // ── 阶段 2：6 个只读请求并发（同一拍发出，各自降级） ────────────────
      // `build/info` 问**本地**槽位（spec §5.2）：远端跑的是它自己的二进制，
      // 它报的 build kind 描述的是那台机器。拿远端的答案渲染本机的「实验功能」
      // 面板，会得到一个恰好看起来合理、来源却完全错误的值。
      //
      // `flags/list` 是例外，见下方：`lead_agent` 按**活动槽位**读（spec §6.3-1），
      // 因为组长是「这个项目有没有」的属性，而项目属于用户眼下的那条连接。
      const globalReader = registryRef.current.forGlobalReads() ?? client;

      // 构建类型只在 dev 上开放「实验功能」；读失败按 release 处理（fail-closed，
      // 与 Rust 侧的硬闸同一口径），不让面板因为一次网络抖动冒出来。
      const buildInfoP = timed("build/info", async () => {
        try {
          const info = await globalReader.request<{
            build_kind?: unknown;
            version?: unknown;
          }>("build/info", {});
          if (isStale()) return;
          const kind = info.build_kind;
          setBuildKind(kind === "dev" || kind === "nogit" ? kind : "release");
          const rawVersion =
            typeof info.version === "string" ? info.version.trim() : "";
          setServerVersion?.(rawVersion || null);
        } catch {
          if (isStale()) return;
          setBuildKind("release");
          setServerVersion?.(null);
        }
      });

      // 组长开关：与 `build/info` 同一时机读一次。失败按关处理（fail-closed），
      // 与 Rust 侧 `is_lead_agent_enabled(None)` 同一口径。
      //
      // 与 `build/info` 不同,这里问的是**当前活动槽位**而不是 `globalReader`:
      // 组长是"这个项目有没有"的属性,而项目属于用户眼下的连接。问本地槽位会让
      // 连远端项目时按本机开关值渲染组长样式,而远端宿主的开关关着。`-32601`
      // (老宿主没有这个方法)同样落到 fail-closed 分支。
      //
      // 灵动岛、推理速度可视化、实时演播台与看板**都不在这里**读：
      // - 灵动岛、推理速度可视化与实时演播台已从实验开关毕业成
      //   `preferences.json` 里的普通偏好，随下面 `ui/settings/read` 一起回来。
      // - 看板已转正为默认功能，不再经 `flags/list` 门控：入口对 release 与 dev
      //   一律可见，故握手不再消费 `superpowers_kanban`（老宿主磁盘上即便还留着
      //   这个键也不看）。
      // 可折叠执行过程（`collapsible_turn_process`）与组长不同：它是 **UI 实验
      // 开关**，描述的是本机这块界面，故只认本机槽位（`globalReader`）。活动槽位
      // 就是本机时（`globalReader === client`）直接复用同一次 `flags/list` 响应，
      // 不多发 RPC；活动槽位是远端时单独问本机槽位一次（远端那份描述的是那台
      // 机器）。失败与 `-32601` 一律 fail-closed 为 false；用户已拨过开关时
      // （`collapsibleTurnProcessTouchedRef`）迟到的回包不得覆盖。
      const localIsActive = globalReader === client;
      let localFlagsP: Promise<void> | null = null;
      if (!localIsActive) {
        localFlagsP = (async () => {
          try {
            const localFlags = await globalReader.request<{
              flags?: Array<{ name?: unknown; enabled?: unknown }>;
            }>("flags/list", {});
            if (isStale()) return;
            if (collapsibleTurnProcessTouchedRef.current) return;
            const localRows = localFlags.flags ?? [];
            setCollapsibleTurnProcessEnabled(
              localRows.find((f) => f.name === "collapsible_turn_process")?.enabled === true,
            );
          } catch {
            if (isStale()) return;
            if (collapsibleTurnProcessTouchedRef.current) return;
            setCollapsibleTurnProcessEnabled(false);
          }
        })();
      }
      let leadOn = false;
      const flagsP = timed("flags/list", async () => {
        try {
          const flags = await client.request<{
            flags?: Array<{ name?: unknown; enabled?: unknown }>;
          }>("flags/list", {});
          if (isStale()) return;
          const rows = flags.flags ?? [];
          const read = (name: string) =>
            rows.find((f) => f.name === name)?.enabled === true;
          leadOn = read("lead_agent");
          setLeadAgentEnabled(leadOn);
          setPersistentModeFlagEnabled(read("persistent_mode"));
          if (localIsActive && !collapsibleTurnProcessTouchedRef.current) {
            setCollapsibleTurnProcessEnabled(read("collapsible_turn_process"));
          }
        } catch {
          if (isStale()) return;
          // fail-closed：读不到就当关，与 Rust 侧同一口径。
          leadOn = false;
          setLeadAgentEnabled(false);
          setPersistentModeFlagEnabled(false);
          if (localIsActive && !collapsibleTurnProcessTouchedRef.current) {
            setCollapsibleTurnProcessEnabled(false);
          }
        } finally {
          // 活动槽位是远端时，本机槽位那份 flags/list 与上面并行发出；等它一并落定，
          // 握手完成即意味着 UI 实验开关已经采纳完毕。
          if (localFlagsP !== null) await localFlagsP;
        }
      });

      // 设置只是一屏偏好：读失败绝不能拖住列表与首屏会话（spec §4.3）。用户该
      // 继续能用缓存/默认的主题、字号与开关读到会话。
      const settingsP = timed("ui/settings/read", async () => {
        let settings: {
          theme?: unknown;
          /** 灵动岛开关：已从实验开关毕业成普通偏好（缺省关）。 */
          dynamic_island_enabled?: unknown;
          /** 推理速度可视化开关：同样已毕业成普通偏好（缺省关）。 */
          inference_telemetry_enabled?: unknown;
          /** 实时演播台开关：同样已毕业成普通偏好（缺省关）。 */
          live_stage_enabled?: unknown;
          /** CES Demo 模式开关：同样已毕业成普通偏好（缺省关）。 */
          ces_demo_enabled?: unknown;
          relay_url?: unknown;
          tag_names?: unknown;
          /** 字号档位：两个平台各一个键，客户端只认自己那个。 */
          font_scale_desktop?: unknown;
          font_scale_ios?: unknown;
          /** 界面语言偏好：三态（auto / zh-CN / en），两端共用同一个键。 */
          language?: unknown;
        };
        try {
          // 全局设置一律问本机槽位（CONTRACTS「Frontend slot semantics」）：
          // 远端跑的是它自己的二进制，它回的偏好描述的是那台机器。拿远端的
          // 主题/字号/开关渲染本机，会得到一个来源错误的界面。
          settings = await globalReader.request("ui/settings/read", {});
        } catch (e) {
          if (isStale()) return;
          // 记一条日志即可：保留缓存/默认值，等下一次握手或用户手动刷新。
          console.warn("ui/settings/read failed during handshake:", e);
          return;
        }
        if (isStale()) return;
        // 中继地址没有「用户正在改」的触碰标记：设置页是模态的，首屏 read 回来
        // 时用户还没法编辑它，直接采纳权威值即可。未配置（null）→ 空串。
        prefs.setRelayUrl(
          typeof settings.relay_url === "string" ? settings.relay_url : "",
        );
        // 只有在此之后没有更新的主题选择时才采纳权威值：read 在途期间用户改了
        // 主题或收到 ui/settings/updated，更新的那个才是当前选择。
        if (!prefs.themeTouchedRef.current) {
          const authoritative = parseTheme(settings.theme);
          prefs.confirmedThemeRef.current = authoritative;
          prefs.setTheme(authoritative);
        }
        // 语言：与主题同一处、同一守卫。`parseLanguage` 把缺省与非法值都归一成
        // "auto"，所以这里不需要 `parseFontScale` 那种「null 即保持现值」的分支：
        // 没设过语言就等于跟随系统，这正是默认语义。
        if (!prefs.languageTouchedRef.current) {
          const authoritative = parseLanguage(settings.language);
          prefs.confirmedLanguageRef.current = authoritative;
          prefs.setLanguage(authoritative);
        }
        // 字号：只认本平台那个键。`parseFontScale` 对未设置/非法值返回 `null`，
        // 此时**保持当前值**（首屏缓存或平台默认），不要把它抹成默认——
        // 那会让手机端刚改的档位在握手后被悄悄重置。
        prefs.setFontScaleFromServer(
          parseFontScale(
            isMobile ? settings.font_scale_ios : settings.font_scale_desktop,
          ),
        );
        // 灵动岛：同一趟 read 里就有 `dynamic_island_enabled`，缺省关（fail-closed）。
        // 只在用户还没拨过开关时采纳——重启重放握手时面板可能已在屏上。
        if (!islandTouchedRef.current) {
          const islandOn = dynamicIslandFromSettings(
            settings as Record<string, unknown>,
          );
          setIslandEnabled(islandOn);
          // 开关是开的时候必须让**壳**把浮窗建出来，不能指望壳自己的 `setup`。
          //
          // 壳在启动时按 `preferences.json` 建窗，但两种情形它建不出来：窗口在
          // 运行中被销毁过（用户拨关过一次），或者重连恢复时前端才发现开关是开
          // 的。这一步是自愈，幂等：`ensure_window` 见到窗口已存在直接返回。
          //
          // 只在**本机**发：远端项目跑的是另一台机器的二进制，浮窗属于用户面前
          // 这台机器。失败只记日志——浮窗是附加能力，不该让握手失败。
          if (islandOn && !isRemoteClient()) {
            void (async () => {
              try {
                const { invoke } = await import("@tauri-apps/api/core");
                await invoke("island_set_enabled", { enabled: true });
              } catch {
                // 浏览器环境（vitest / 纯 web）没有这条命令，静默跳过。
              }
            })();
          }
        }
        // 推理速度可视化：同一趟 read 里就有 `inference_telemetry_enabled`，
        // 缺省关（fail-closed）。只在用户还没拨过开关时采纳——重启重放握手时
        // 设置页可能已在屏上。
        if (!inferenceTelemetryTouchedRef.current) {
          setInferenceTelemetryEnabled(inferenceTelemetryFromSettings(settings));
        }
        // 实时演播台：同一趟 read 里就有 `live_stage_enabled`，缺省关
        // （fail-closed）。只在用户还没拨过开关时采纳——重启重放握手时设置页
        // 可能已在屏上。
        if (!liveStageTouchedRef.current) {
          setLivePreviewEnabled(liveStageFromSettings(settings));
        }
        // CES Demo 模式：同一趟 read 里就有 `ces_demo_enabled`，缺省关
        // （fail-closed）。只在用户还没拨过开关时采纳——重启重放握手时设置页
        // 可能已在屏上。
        if (!cesDemoTouchedRef.current) {
          setCesDemoEnabled(cesDemoFromSettings(settings));
        }
        // 标签显示名：服务端只回**用户覆盖项**。默认名不在这里合并——那会把
        // 合并时的 locale 冻结进 state，切语言后标签停在旧语言。存原始值让
        // `App` 每次渲染按当前 locale 现算（见 `tagNames` 的 useMemo）。
        setTagOverrides(
          settings.tag_names && typeof settings.tag_names === "object"
            ? (settings.tag_names as Record<string, string>)
            : {},
        );
      });

      // 首启引导：读不到状态(宿主老、RPC 报错、字段缺失)一律按「不需要」处理，
      // 绝不因为一个读失败弹向导、更不挡住主界面。
      const onboardingP = timed("onboarding/status", async () => {
        try {
          const status = await onboardingStatus((m, p) => client.request(m, p));
          if (isStale()) return;
          prefs.setOnboarding({
            needed: status.needed && !status.dismissed,
            reasons: status.reasons,
          });
        } catch {
          if (isStale()) return;
          prefs.setOnboarding({ needed: false, reasons: [] });
        }
      });

      // 工作区列表：`refreshWorkspaces` 内部已吞错并自校验 `rpc()`；这里再包一层
      // try 只是不让一个辅助能力把整批并发拖进 catch。
      const workspacesP = timed("workspace/list", async () => {
        try {
          await sess.refreshWorkspaces();
        } catch {
          // 保留空/旧值即可：目录面板晚一拍出现，不影响会话与首屏。
        }
      });

      // 首屏尾部预取（spec §3.1 阶段 3）。
      //
      // `thread/readItems` 与 `thread/listAll` 互不依赖：列表回答「有哪些会话」，
      // 读回答「选中的那条长什么样」。过去是串行——列表回来才知道选哪条、才去
      // 读——于是冷开要多付一整个中继 RTT。这里把读**提前到同一拍**发出。
      //
      // 目标会话用「当前会话 → 上次选中」推断，与 listAll 回包里的回落顺序
      // 一致。猜错（会话已被删）的代价只是那一次读白花：回 `unknown_thread`
      // 被吞掉，随后 listAll 选出的 `pickId` 与预取目标不等，走常规路径。
      const prefetchTargetId = sess.currentIdRef.current ?? readSelectedThread();
      // `prefetchInputs` 返回 `null` = 这条会话这一步根本不需要补读（例如本来就
      // 在订阅窗口里的 warm 会话）。强行预取只会多一条请求，故一并跳过。
      const prefetchVerdict =
        prefetchInputs && prefetchTargetId
          ? prefetchInputs(prefetchTargetId)
          : null;
      const prefetchPlan =
        prefetchVerdict && prefetchTargetId
          ? planTailPrefetch({
              remote,
              targetId: prefetchTargetId,
              limit: REMOTE_HISTORY_LIMITS.initialSize,
              ...prefetchVerdict,
            })
          : null;
      let prefetchedTail: PrefetchedTail | null = null;
      if (prefetchPlan) {
        // 实时流提前就位：订阅与读互不依赖，早订阅可以在读回包之后立刻续上
        // 线上增量，而不必等 listAll → selectThread 之后才补订阅。
        void client
          .request("thread/subscribe", { threadIds: [prefetchPlan.threadId] })
          .catch(() => {});
        const prefetchP = client.request<ReadItemsResponse>(
          "thread/readItems",
          prefetchPlan.params,
        );
        prefetchedTail = {
          threadId: prefetchPlan.threadId,
          mode: prefetchPlan.mode,
          promise: prefetchP,
        };
        // 早落地：`listAll` 还没回来时就把内容画上去，用户看到的首屏不再等到
        // 列表结算。**必须**挂 catch：这条 promise 稍后还会被 `selectThread`
        // await 一次，而这里的早落地分支绝不能把它变成未处理的拒绝。
        prefetchP.then(
          (res) => {
            if (isStale()) return;
            // 用户已经换到别的会话：这条内容不再是首屏，交给稍后的常规路径。
            const viewing = sess.currentIdRef.current;
            if (viewing !== null && viewing !== prefetchPlan.threadId) return;
            applyPrefetchedTail?.(prefetchPlan.threadId, prefetchPlan.mode, res);
          },
          // 预取失败一律吞掉：它是加速手段，不是握手的前置条件。最坏情况是退回
          // selectThread 的常规读（那里有自己的失败态）。
          () => {},
        );
      }

      // `thread/listAll` 是这段里**唯一的关键依赖**：会话列表与首屏会话都靠它。
      // 它在成功后就地做全部落地并把 `selectThread` 起起来（不 await 在别的
      // 请求后面），失败则抛给外层 catch 统一上报并排队重连。
      let selectPromise: Promise<SelectPath | void> = Promise.resolve(undefined);
      const listP = (async () => {
        const fetchList = async (params: Record<string, unknown>): Promise<ListAllResponse> => {
          try {
            return await timed("thread/listAll", () =>
              client.request<ListAllResponse>("thread/listAll", params),
            );
          } catch (e) {
            // 列表没对账上：首屏仍是缓存，必须显式告诉界面「还没同步」。
            if (!isStale()) setListSynced(false);
            throw e;
          }
        };
        const applyFull = (
          full: Extract<ListAllResponse, { unchanged?: false }>,
        ): { groups: WorkspaceGroup[]; pinned: ThreadSummary[] } => {
          const nextEtag =
            typeof full.etag === "string" && full.etag.length > 0 ? full.etag : null;
          sess.listEtagRef.current = nextEtag;
          const groups = full.groups;
          const pinned = full.pinned ?? [];
          sess.setGroups(groups);
          sess.setPinned(pinned);
          // 冷启动/重连的权威计数来自全量回包（spec §3.2）。`send_if_modified`
          // 只在数字变化时广播，若此刻已有 subagent 在跑且数量不再变，仅靠广播
          // 会一直停在 0；旧服务端不带该字段时保持默认 0。
          if (typeof full.running_subagents === "number") {
            sess.setRunningSubagents(full.running_subagents);
          }
          if (isRemoteClient()) {
            writeListCache(localStorage, groups, pinned, store.currentId, undefined, nextEtag);
          }
          return { groups, pinned };
        };

        const reqParams = buildListAllParams(
          isRemoteClient(),
          sess.groupsRef.current,
          sess.pinnedRef.current,
          sess.listEtagRef.current,
        );
        const rawList = await fetchList(reqParams);
        if (isStale()) return;

        // 兜底：`unchanged: true` 回来了，但此刻本地内存列表是空的。
        //
        // 前提（能走到这里，恰恰说明这条回包不可能是「拿一份陈旧全量列表的 etag
        // 换来的 304」）：
        // 1. 请求参数是在本段开头用 `buildListAllParams(..., groups, pinned, etag)`
        //    现算的——`groups` 与 `pinned` 只要有一个非空就必然带上 `ifNoneMatch`。
        //    因此这里 `groups`/`pinned` 双空 ⇒ 发出时它们也是双空 ⇒ 请求里**没有**
        //    `ifNoneMatch`，服务端的 304 不是由我们的 etag 触发的（老客户端、或
        //    服务端缓存条目等），不构成「旧列表被钉住」。
        // 2. 反向的通道是「请求发出后才被清空」：唯一的清空点是
        //    `useSessionState` 的 `pairingVersion` effect，它会**同时**把
        //    `listEtagRef` 置 null 并换客户端实例 → 本轮的 `isStale()`（clientRef
        //    失配）在上一行就返回，走不到这里。重连（`reconnectNow` /
        //    `reconnectSlot`）根本不碰 `groups`/`pinned`，故「同客户端重连清空列表
        //    却保留 etag」这条通道在代码里不存在——本分支纯粹是防御性的。
        //
        // 故安全性依赖：「空列表 ⇒ 不带 ifNoneMatch」这条请求规则 + 「换服务端 ⇒
        // 换 client 且清 etag」。任何一条被破坏（例如给空列表也带 etag），这里就会
        // 变成拿 A 服务端的 etag 在 B 上换回 304 并接受一个空列表。
        //
        // 因此不信任 `unchanged`：先丢弃 etag，再补一次**无条件**全量请求。第二次若
        // 仍是 `unchanged`（服务端没有可回的全量）就按空列表收尾；否则采纳全量。
        // 注意第二次请求刻意不带 `ifNoneMatch`——正是要绕过服务端的「未变」判定。
        let resolvedGroups: WorkspaceGroup[];
        let resolvedPinned: ThreadSummary[];
        if (rawList.unchanged === true) {
          const memGroups = sess.groupsRef.current;
          const memPinned = sess.pinnedRef.current;
          if (memGroups.length === 0 && memPinned.length === 0) {
            sess.listEtagRef.current = null;
            const full = await fetchList({});
            if (isStale()) return;
            if (full.unchanged === true) {
              resolvedGroups = [];
              resolvedPinned = [];
            } else {
              const applied = applyFull(full);
              resolvedGroups = applied.groups;
              resolvedPinned = applied.pinned;
            }
          } else {
            if (typeof rawList.etag === "string" && rawList.etag.length > 0) {
              sess.listEtagRef.current = rawList.etag;
            }
            resolvedGroups = memGroups;
            resolvedPinned = memPinned;
          }
        } else {
          const applied = applyFull(rawList);
          resolvedGroups = applied.groups;
          resolvedPinned = applied.pinned;
        }

        perf.markList();
        // 冷启 304 路径也做一次轻量纯内存 seed，确保 ThreadStore 元信息与全量路径等价。
        store.seed(resolvedGroups.flatMap((g) => g.threads));
        // 列表已经是服务端的权威快照：缓存徽标可以撤掉，发送也不再需要拦。
        setListSynced(true);
        // 退避计数到此才算清零：`initialize` 能通、只有 `thread/listAll` 一直
        // 失败时（服务端半死），计数若在阶段 1 就归零，重连会永远停在 500ms
        // 疯狂重试。放在这里则 500→1s→2s→…→10s 正常增长。
        resetAttempt();
        // 置顶分区在最上方，服务端给的顺序就是首屏该选中的第一个。
        // 握手（含重连/切回前台）**不是**「用户换了页面」：当前会话——冷启从缓存
        // 恢复的、或用户正看着的——必须保持，把它踢回第一条会让人丢掉正在看的
        // 东西，桌面端与手机端一致。并且重连后新进程记忆为空（warm 与订阅窗口在
        // exited 时已清），必须对它再走一次 selectThread：冷则补 resume、running
        // 则补 readItems（不打断在途回合）、warm 则补 subscribe，否则视图留着而
        // 该会话的实时更新会静默停摆。仅当当前会话不在服务端新列表里（被删）或
        // 根本没有已选会话时，才回落第一条。
        // 回落顺序：当前会话 → 上次选中的（冷启动没有当前会话）→ 列表第一条。
        // 记住值同样要过服务端列表这一关：会话可能已被别的端删掉。
        selectPromise = (async (): Promise<SelectPath> => {
          const keptId = sess.currentIdRef.current ?? readSelectedThread();
          const kept =
            keptId !== null &&
            resolvedGroups.some((g) =>
              g.threads.some((t) => t.thread_id === keptId),
            );
          // 预取的那次读交给 `selectThread` 复用——但**只**在目标就是这次要选的
          // 会话时。目标已被删/换了会话时两者不等，传下去只会让 `selectThread`
          // 去等一条不相干的读，故一律丢弃（它自己会发常规读）。
          //
          // 早落地是否已经装过内容不影响这里：早落地只负责「列表回来之前先画」，
          // 而 `warm`/`confirmedHistory`/落盘这些对账后的记账由 `selectThread`
          // 统一完成。它也**不会**因为已装过就重发读——复用的是同一个在途
          // promise，一条请求只走一趟线。
          const prefetchFor = (pickId: string): PrefetchedTail | undefined =>
            prefetchedTail && prefetchedTail.threadId === pickId
              ? prefetchedTail
              : undefined;
          let path: SelectPath;
          if (kept) {
            path =
              (await selectThread(keptId!, { prefetched: prefetchFor(keptId!) })) ??
              "unknown";
          } else {
            const first =
              resolvedPinned[0] ?? resolvedGroups.flatMap((g) => g.threads)[0];
            if (first) {
              path =
                (await selectThread(first.thread_id, {
                  prefetched: prefetchFor(first.thread_id),
                })) ?? "unknown";
            } else {
              // 否则保持空态,等用户选目录新建(设计 §7.2:不再自动在 $HOME 建对话)。
              path = "empty";
            }
          }
          // `selectMs` 必须在 selectThread 自己完成的那一刻打点，不能等外面
          // `Promise.all` 里最慢的辅助元数据接口（如 workspace/list）一起收口，
          // 否则 `selectMs` 会把无关接口的延迟算进去。
          if (!isStale()) perf.markSelect(path);
          return path;
        })();
        // 失败姿态与改造前一致：`selectThread` 抛错同样进外层 catch（上报 +
        // 排队重连）。先挂一个空 catch 只是不让它在被 await 之前被 Node 判成
        // 「未处理的拒绝」——`await selectPromise` 该抛的仍然会抛。
        selectPromise.catch(() => {});
      })();

      await Promise.all([
        buildInfoP,
        flagsP,
        settingsP,
        onboardingP,
        workspacesP,
        listP,
      ]);

      // 组长由服务端 `thread/listAll` 懒建（Task 3）：客户端不再补建,故这里
      // 只等首屏会话,没有额外的补建轮次。`leadOn` 仍用于上面 `setLeadAgentEnabled`。

      await selectPromise;
      // 被新一轮连接取代：静默丢弃这一轮（不输出耗时，免得日志混淆）。
      if (isStale()) return;
      finish(true);
    } catch (e) {
      // 被取代的旧连接不该弹错误、也不该排队重连——新连接正在接管。
      if (isStale()) return;
      const msg = formatError(e);
      setCurrentError(msg);
      setStatus(`error: ${msg}`);
      // 握手失败同样是"没连上"：必须排队重试，否则会永久停在 error。
      // （经中继时"电脑未连接"正是这条路径——见 rpc.ts 的无 id 错误帧。）
      scheduleReconnect();
      finish(false);
    }
  };
}
