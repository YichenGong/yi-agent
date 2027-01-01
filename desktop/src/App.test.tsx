/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor, cleanup, act, within } from "@testing-library/react";
import { StrictMode } from "react";
import type { ReactElement } from "react";
import { CONNECTION_DISCONNECTED_TEXT, ConnectionError } from "./lib/connectionError";
import { notifyRuntimeSettingsInvalidated } from "./lib/runtimeSettingsBus";
import { resetNewThreadDefaultsCache } from "./lib/newThreadDefaults";

type Mode = "normal" | "yolo";
type ThreadSeed = {
  thread_id: string;
  title: string | null;
  permission_mode: Mode;
  driver_project?: string;
  driver_ref?: string;
};

const { clients, state, dragDrop, runtimeNative, tauriEvents } = vi.hoisted(() => ({
  clients: [] as Array<{
    requests: { method: string; params: unknown }[];
    // The recovery hook the App injects as `RpcClient`'s 2nd constructor arg.
    // A test invokes it to prove the wiring: after a relay bridge restart the
    // App re-handshakes the *current* client (see the "relay handshake
    // recovery" suite). Its arg is the raw request fn the real client passes.
    recover?: ((raw: (m: string, a: unknown) => Promise<unknown>) => Promise<void>) | null;
    /** 该连接是否已被宿主判死（见 mock 的 `dead`）。 */
    dead?: boolean;
  }>,
  // 本机壳命令的留痕。App 测试跑在没有 Tauri host 的 jsdom 里，真 `invoke`
  // 会直接抛错——那正是既有用例的既有环境。`calls` 只用来断言「发了什么」
  // （灵动岛两条命令），不提供任何回答。
  runtimeNative: {
    calls: [] as Array<{ cmd: string; args: unknown }>,
  },
  state: {
    mode: "normal" as Mode,
    failSet: false,
    failList: false,
    // When set, `thread/listAll` succeeds for the first `failListAfter` calls
    // and throws afterwards. Used to fail only the *post-resume* lookup while
    // letting the mount-time listing succeed.
    failListAfter: null as number | null,
    // `null` → fall back to a single t1 whose mode follows `state.mode`
    // (keeps the legacy tests terse). Tests that need a second thread or
    // per-thread modes set this explicitly.
    threads: null as ThreadSeed[] | null,
    notifHandlers: [] as Array<(n: unknown) => void>,
    approvalHandlers: [] as Array<(r: unknown) => void>,
    /**
     * 反向请求订阅者（Task 4 起审批与 `peer/*` 中继帧共用一条分发面）。
     * 中继挂载时会为每个槽位的连接注册两个 `peer/*` 处理器，这里记下来好让
     * 用例能像真实客户端那样把它们摘掉（`dispose`）。
     */
    reverseHandlers: [] as Array<(r: { method: string; id: string }) => void>,
    // Status callbacks the App registers on each client; a test fires an
    // "exited" status to simulate a sidecar crash + host restart.
    statusHandlers: [] as Array<(s: unknown) => void>,
    // Method -> error code. Any method can be forced to reject, so a test can
    // force the `-32013` / `-32012` disagreement the server can report — or a
    // `thread/clear` rejection (`-32012`, the accepted post-turn window).
    rejectCode: {} as Record<string, number>,
    // Status reported by `thread/listAll` for every seeded thread.
    listStatus: "idle" as "idle" | "running" | "awaiting_approval",
    // 共享已读水位（`last_read_at` / `last_completed_at`），按 thread_id。
    // 未读由 `last_completed_at > last_read_at` 派生，故列表要报这两个值才能
    // 模拟「另一台设备读过 / 离线期间跑完一轮」这两种跨端状态。
    watermarks: {} as Record<string, { read: number; completed: number }>,
    // 顶层 pinned 列表（thread_id 顺序即渲染顺序）。服务端把已置顶的会话
    // 同时留在它自己的分组内（带 pinned:true）并在这个顶层数组里重复一份。
    pinnedIds: [] as string[],
    // Paths the native file picker hands back, in order. `null` = cancelled.
    // Tests push what they need; an empty queue resolves to `null`. An entry
    // that is itself an array models a **multi-select** `open()` (the document
    // picker in Task 10), which returns every chosen path in one call.
    picks: [] as (string | string[] | null)[],
    // Workspace groups `thread/listAll` reports. `null` → a single "/w".
    groupWorkspaces: null as string[] | null,
    // `build/info` 回的构建类型。默认 dev（既有用例里「实验功能」Tab 依赖它）。
    // 要看 release 路径（例如看板转正后的入口）时显式设成 release，
    // `flags/*` 也应随之不可用。
    buildKind: "dev" as "dev" | "nogit" | "release",
    // `build/info` 回的版本号。默认 `test`（既有用例不关心版本）；握手期「远端
    // 版本偏斜」横幅的用例把它设成与远端 `serverInfo.version` 可比的三元组。
    buildVersion: "test",
    // 会话分组：`thread/listAll` 把它们挂到同 workspace 的分组上。
    workspaceGroups: [] as Array<{
      workspace: string;
      id: string;
      name: string;
      description: string;
      threadIds: string[];
    }>,
    // Per-test RPC override: method -> a data source for its response. Lets a
    // test hand back a pending promise so an in-flight request (e.g. the startup
    // theme read) can be interleaved with a notification or user action. Takes
    // precedence over the canned responses below.
    dataSources: {} as Record<string, (params: unknown) => unknown>,
    // UA the mocked `platform.isIos()` answers from. Empty → desktop, so every
    // pre-existing test shape keeps its behavior; the iOS pairing test sets a
    // phone UA and persists a config where it needs one.
    platformUa: "",
    // `process/list` 返回的进程;默认空,需要时由用例填充。
    processes: [] as Array<Record<string, unknown>>,
    // 「服务端已种下组长」的目录：mock 的 `thread/listAll` 据此在这些分组里
    // 多报一条 `role: "lead"` 的会话——模拟服务端懒建后真的落盘了组长 meta。
    // 组长只由服务端建，客户端不补建。默认空：既有用例的分组里没有组长。
    leadCwds: [] as string[],
    // 每次 `thread/lead` 调用都记一笔它请求的 cwd。客户端不该补建组长，
    // 故断言它始终为空，比「首屏照常渲染」这种两边都成立的弱断言更有力。
    leadAttempts: [] as string[],
    // `flags/list` 里 `lead_agent` 的值。默认**开**：既有用例（首屏渲染组长
    // 条目、组内第一行归位）测的都是"开关打开时的行为"，缺省成关会让它们
    // 全部变成在测另一条分支。
    leadFlagEnabled: true,
    // `flags/list` 里 `persistent_mode` 的值。默认**开**：既有用例（`/help`
    // 目录与补全弹窗）测的都是「完整目录」，缺省成关会让它们变成在测被滤过的
    // 另一条分支。要看关着时的行为，用例自己把它设为 false。
    persistentModeFlag: true,
    // `ui/settings/read` 里 `inference_telemetry_enabled` 的值。默认**关**：这是
    // 可选特色功能，关着时状态栏徽章与「推理速度」Tab 都不该出现。它已从实验
    // 开关毕业成 preferences 里的普通偏好，故不再由 `flags/list` 承载。
    inferenceTelemetryPreference: false,
    // `ui/settings/read` 里 `live_stage_enabled` 的值。默认**关**：关着时右侧栏
    // 不出现「实时演播台」Tab。已从实验开关毕业成 preferences 里的普通偏好。
    liveStagePreference: false,
    // `ui/settings/read` 里 `ces_demo_enabled` 的值。默认**关**：CES Demo 模式
    // 是可选特色功能，只有 `true` 才算开。
    cesDemoPreference: false,
    // 该宿主是否声明旁支契约（`capabilities.side_conversation_v2`）。默认**关**：
    // 旁支是新增能力，既有用例（都是老宿主）不该因为多了一条通知命名空间而改变行为。
    sideSupported: false,
    // 当前开的旁问（`side/open` 后存在，`side/close` 后消失）。
    sideOpen: null as { sideId: string; parentThreadId: string } | null,
    // 让 `side/open` 抛错（测失败分支）。
    sideOpenError: null as { code: number; message: string } | null,
    // 让 `side/turnStart` 抛错（测首问失败回填草稿）。
    sideTurnStartError: null as { code: number; message: string } | null,
    // `side/turnStart` 返回的 turn id。
    sideTurnId: "side-turn-1",
    // `ui/settings/read` 里 `dynamic_island_enabled` 的值。默认**关**：既有用例
    // 都不该因为多了一个浮窗上报而多出没预期的 invoke 调用。灵动岛已从实验开关
    // 毕业成 preferences 里的普通偏好，故不再由 `flags/list` 承载。
    islandEnabledPreference: false,
    // 前台探活 `"ping"` 的答案，按客户端连接代际排队（第 n 个客户端取第 n 项，
    // 超出则用末项）。默认 `"hang"`：等价「半开连接 / 老 code 没有分支」——
    // 只关心别的东西、从不到前台的用例因此完全不受影响。
    pingAnswers: ["hang"] as Array<"ok" | "method_not_found" | "error" | "hang">,
    // 已建立的客户端个数。客户端按它取 `pingAnswers` 的下标，故「新连接」是否
    // 被探活可以精确到某一条连接，而不用依赖数组下标猜测。
    connectionCount: 0,
    // 远端环境（`remote_*` 壳命令）的假宿主。默认关：既有用例全是本机，
    // 除 `remote_enabled` 外的调用都不该出现，行为与「没有 Tauri host」一致。
    remote: {
      enabled: false,
      servers: [] as Array<{
        id: string;
        label: string;
        host: string;
        port?: number | null;
        binary_version?: string | null;
        workspaces?: string[];
      }>,
      slots: {} as Record<string, { status: string; errorCode?: string }>,
      connectCalls: [] as string[],
      /** `remote_connect` 的返回值；用例挂住它来制造切换竞态。 */
      connectGate: undefined as Promise<void> | undefined,
      /**
       * 远端槽位（gen > 0 的连接）握手回给的 `serverInfo.version`。
       * `null` = 不回 `serverInfo`（既有用例的行为）。
       */
      initializeServerInfo: null as string | null,
      /** 每次 `remote_upsert` 的 `server` payload，按调用顺序留痕。 */
      upsertCalls: [] as Array<Record<string, unknown>>,
    },
  },
  // 捕获 `@tauri-apps/api/webview` 注册的拖放 handler，供用例驱动事件。
  dragDrop: { fn: null as null | ((event: unknown) => void) },
  // 捕获 `@tauri-apps/api/event` 注册的监听器，供用例手动触发灵动岛事件。
  // `App` 用动态 import 订阅 `island://open-thread`，故必须在模块边界桩掉它。
  tauriEvents: { handlers: new Map<string, (e: { payload: unknown }) => void>() },
}));

// 内容缓存模块级替换：每个用例本地/远端各一份内存实现。App 懒建，故用
// `??=` 记录「本次用例创建的那个」，用例既可读它、也可在 `beforeEach` 里清空
// 后由用例自己塞一份预置内容（见 "App mobile local cache"）。
const { unifiedWorkspaceCalls, selectionCapture } = vi.hoisted(() => ({
  // 每次 `mergeUnifiedWorkspaces` 调用留痕：用来断言 App 传进去的
  // `localWorkspaces` 确实是 local 槽位那份，而不是活动槽位的派生视图。
  unifiedWorkspaceCalls: [] as Array<{
    localPaths: string[];
    result: Array<{ kind: string; key: string; path: string; slot: string }>;
  }>,
  // 捕获 App 交给 `useWorkspaceActions` 的 `selectThread`（即槽位感知包装），
  // 以便直接驱动跨槽位选择的竞态用例——侧栏当前还没有带 slot 的调用点。
  selectionCapture: {
    selectThread: null as null | ((
      id: string,
      opts?: { slot?: string; reveal?: boolean; forceResume?: boolean },
    ) => Promise<unknown>),
  },
}));

vi.mock("./lib/unifiedWorkspace", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./lib/unifiedWorkspace")>();
  return {
    ...actual,
    mergeUnifiedWorkspaces: (...args: Parameters<typeof actual.mergeUnifiedWorkspaces>) => {
      const result = actual.mergeUnifiedWorkspaces(...args);
      unifiedWorkspaceCalls.push({
        localPaths: args[0].map((w) => w.path),
        result: result.map((w) => ({ kind: w.kind, key: w.key, path: w.path, slot: w.slot })),
      });
      return result;
    },
  };
});

vi.mock("./hooks/useWorkspaceActions", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./hooks/useWorkspaceActions")>();
  return {
    ...actual,
    useWorkspaceActions: (deps: Parameters<typeof actual.useWorkspaceActions>[0]) => {
      selectionCapture.selectThread = deps.selection
        .selectThread as unknown as NonNullable<typeof selectionCapture.selectThread>;
      return actual.useWorkspaceActions(deps);
    },
  };
});

const { contentStore } = vi.hoisted(() => ({
  contentStore: {
    current: null as null | import("./lib/contentStore").AsyncContentStore,
    desktop: null as null | import("./lib/contentStore").AsyncContentStore,
  },
}));
vi.mock("./lib/contentStore", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./lib/contentStore")>();
  return {
    ...actual,
    // Distinct local/remote stores per test, matching the production DB boundary.
    createContentStore: (options?: { desktop?: boolean }) => options?.desktop
      ? (contentStore.desktop ??= new actual.MemoryContentStore())
      : (contentStore.current ??= new actual.MemoryContentStore()),
  };
});

// The board panel's enqueue control opens the native picker twice. Stub it at
// the module boundary the component imports lazily.
// 壳命令：默认与"没有 Tauri host"时一致地抛错，避免改动既有用例的行为。
// App 里没有托管运行时的 IPC 路径了，需要成功回答的只有灵动岛两条。
vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (cmd: string, args: unknown) => {
    runtimeNative.calls.push({ cmd, args });
    // 灵动岛的两条壳命令：jsdom 里没有真窗口，静默成功即可。调用本身已在上面的
    // `calls.push` 里留痕，用例据此断言「发了什么」。
    if (cmd === "island_report" || cmd === "island_set_enabled") return undefined;
    // 远端环境（`remote_*`）：只有用例显式打开闸门才回答，否则仍按「没有宿主」抛。
    if (state.remote.enabled) {
      switch (cmd) {
        case "remote_enabled":
          return true;
        case "remote_list":
          return { enabled: true, servers: state.remote.servers };
        case "remote_status":
          return { slots: state.remote.slots };
        case "remote_connect":
          state.remote.connectCalls.push(
            String((args as { serverId?: string })?.serverId ?? ""),
          );
          // 用例可以把它挂住来模拟「远端还在建连时用户又切走了」。
          return state.remote.connectGate;

        case "remote_disconnect":
        case "kill_remote_slots":
          return undefined;
        case "remote_trust_host":
          return undefined;
        case "remote_upsert": {
          // 版本偏斜横幅的「升级到本机版本」经此把手动版本锁清成
          // `binary_version: null`。像真宿主一样合并进已有条目（保留 workspaces）。
          const { server } = args as {
            server: {
              id?: string;
              label?: string;
              host?: string;
              port?: number | null;
              binary_version?: string | null;
            };
          };
          state.remote.upsertCalls.push(server as Record<string, unknown>);
          state.remote.servers = state.remote.servers.map((existing) =>
            existing.id === server.id
              ? {
                  ...existing,
                  label: server.label ?? existing.label,
                  host: server.host ?? existing.host,
                  port: server.port ?? existing.port,
                  binary_version:
                    server.binary_version === undefined
                      ? existing.binary_version
                      : server.binary_version,
                }
              : existing,
          );
          return { enabled: true, servers: state.remote.servers };
        }
        case "remote_workspace_add": {
          const { serverId, path } = args as { serverId: string; path: string };
          state.remote.servers = state.remote.servers.map((server) =>
            server.id === serverId
              ? {
                  ...server,
                  workspaces: Array.from(
                    new Set([...(server.workspaces ?? []), path]),
                  ),
                }
              : server,
          );
          return { enabled: true, servers: state.remote.servers };
        }
        case "remote_workspace_remove": {
          const { serverId, path } = args as { serverId: string; path: string };
          state.remote.servers = state.remote.servers.map((server) =>
            server.id === serverId
              ? {
                  ...server,
                  workspaces: (server.workspaces ?? []).filter((p) => p !== path),
                }
              : server,
          );
          return { enabled: true, servers: state.remote.servers };
        }
      }
    }
    if (cmd === "remote_enabled") return false;
    throw new Error(`no tauri host: ${cmd}`);
  },
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: async () => state.picks.shift() ?? null,
}));

// `PdfFileView` 在模块顶层以 `?url` 引 pdf.js 的 worker 资源；jsdom 没有 worker，
// 与 `FileTabView.test.tsx` / `ThreadDetailPanel.test.tsx` 同款桩。顺带让 App 的
// 巨型依赖图在 worktree 里也能被 vitest 收集（`node_modules` 是指向主仓库的软链，
// `?url` 资源解析出的绝对路径会落在 Vite 的 fs allow 之外）。
vi.mock("pdfjs-dist/build/pdf.worker.min.mjs?url", () => ({
  default: "test-pdf-worker-url",
}));

vi.mock("./lib/rpc", () => ({
  RpcClient: class {
    requests: { method: string; params: unknown }[] = [];
    listCalls = 0;
    /**
     * 这条连接的序号（从 1 起），`pingAnswers` 按它取值。
     *
     * 必须有「按连接」的粒度：前台探活的对象是**具体某条**连接。模拟「切后台
     * 期间 socket 被掐断」时，要让旧连接回包失败、重连后的新连接正常，只能
     * 落在连接这一层；用全局开关会让两种判断互相污染。
     */
    readonly gen: number;
    /**
     * 该连接是否已被宿主判死（`exited` 或 `dispose`）。真实的半开 socket 上，
     * 请求会 reject 而不是永远挂着——探活据此判失效并兜底重连。
     */
    dead = false;
    // The recovery hook the App passes as the 2nd ctor arg (see the
    // "relay handshake recovery wiring" suite).
    recover: ((raw: (m: string, a: unknown) => Promise<unknown>) => Promise<void>) | null = null;
    // Callbacks this instance registered, so `dispose` can remove exactly them —
    // mirroring the real client tearing down its transport subscription.
    private registered: Array<{ list: unknown[]; cb: unknown }> = [];
    /** 在途请求的 reject，`dispose` 时统一失败（对齐真实客户端的契约）。 */
    private pending: Array<(e: unknown) => void> = [];
    constructor(
      _transport?: unknown,
      recover?: (raw: (m: string, a: unknown) => Promise<unknown>) => Promise<void>,
    ) {
      clients.push(this);
      this.gen = state.connectionCount++;
      if (recover) this.recover = recover;
    }
    private track(list: unknown[], cb: unknown) {
      this.registered.push({ list, cb });
      list.push(cb);
      return () => {
        const i = list.indexOf(cb);
        if (i >= 0) list.splice(i, 1);
      };
    }
    onNotification(cb: (n: unknown) => void) {
      return this.track(state.notifHandlers, cb);
    }
    onApproval(cb: (r: unknown) => void) {
      return this.track(state.approvalHandlers, cb);
    }
    onStatus(cb: (s: unknown) => void) {
      return this.track(state.statusHandlers, cb);
    }
    /** 与真实 `RpcClient` 同形：按 `method` 过筛的反向请求订阅。 */
    onReverseRequest(method: string, cb: (r: { method: string; id: string }) => void) {
      const filtered = (request: { method: string; id: string }) => {
        if (request.method !== method) return;
        cb(request);
      };
      return this.track(state.reverseHandlers, filtered);
    }
    /** 回帧（中继处理器唯一会用到的出口）；本假实现只记录、不核查。 */
    async respondRaw() {
      return undefined;
    }
    dispose() {
      this.dead = true;
      for (const { list, cb } of this.registered) {
        const i = list.indexOf(cb);
        if (i >= 0) list.splice(i, 1);
      }
      this.registered.length = 0;
      // 与真实 `RpcClient.dispose` 同一契约：在途请求全部失败，调用方不会
      // 永远等一个已经被换掉的连接。抛的是结构化连接错误（`formatError`
      // 会把它翻成人话），这正是「手机端不该看到 rpc client disposed」的现场。
      for (const reject of this.pending.splice(0)) {
        reject(new ConnectionError("disconnected", "rpc client disposed"));
      }
    }
    /**
     * 探活走的不自愈入口（`RpcClient.requestRaw`）。这个假实现从不模拟
     * `-32010` 自愈，所以两个入口同语义；分开写是为了让探活的调用路径
     * 在类型上成立，而不是靠假实现替真实客户端兜底。
     */
    async requestRaw(method: string, params: unknown) {
      return this.request(method, params);
    }
    async request(method: string, params: unknown) {
      // 前台探活先于记录判定：关掉的连接不再接受任何请求（真实 socket 同理），
      // 若在这里照常记录，正文循环也会看见一条来自死连接的 ping。
      if (method === "ping") {
        if (this.dead) throw new ConnectionError("disconnected", "rpc client disposed");
        const answers = () => state.pingAnswers;
        const seq = answers();
        const answer = seq[Math.min(this.gen, seq.length - 1)] ?? "hang";
        this.requests.push({ method, params });
        switch (answer) {
          case "ok":
            return { ok: true };
          // 老电脑端：连接活着，只是不认识这个方法。
          case "method_not_found":
            throw { code: -32601, message: "method not found" };
          case "error":
            throw { code: -32010, message: "server not initialized" };
          case "hang":
            return new Promise(() => {});
        }
      }
      this.requests.push({ method, params });
      const forced = state.rejectCode[method];
      if (forced !== undefined) throw { code: forced, message: `forced ${forced}` };
      // Per-test override hook — see `state.dataSources`. Its return value is
      // awaited by callers, so returning a pending promise defers the response.
      // 若它永不 resolve，这条请求就算「在途」，`dispose` 时必须把它拒掉
      // （与真实客户端一致），否则调用方会永远挂在一个已废弃的连接上。
      const dataSource = state.dataSources[method];
      if (dataSource) {
        const result = dataSource(params);
        if (result instanceof Promise) {
          // 登记 reject，好让 `dispose` 能像真实客户端那样把它拒掉。
          return new Promise((resolve, reject) => {
            this.pending.push(reject);
            result.then(resolve, reject);
          });
        }
        return result;
      }
      if (method === "thread/listAll") {
        this.listCalls += 1;
        if (state.failList) throw { code: -1, message: "list failed" };
        if (state.failListAfter !== null && this.listCalls > state.failListAfter) {
          throw { code: -1, message: "list failed" };
        }
        const seeds =
          state.threads ??
          [{ thread_id: "t1", title: "one", permission_mode: state.mode }];
        const workspaces = state.groupWorkspaces ?? ["/w"];
        const leadEntries = (workspace: string) =>
          state.leadCwds.includes(workspace)
            ? [
                {
                  thread_id: `lead-${workspace}`,
                  cwd: workspace,
                  model: "m",
                  created_at: 0,
                  updated_at: 0,
                  title: "组长",
                  role: "lead",
                  status: "idle",
                  pinned: false,
                },
              ]
            : [];
        return {
          groups: workspaces.map((workspace, index) => ({
            workspace,
            exists: true,
            threads:
              index === 0
                ? [
                    ...seeds.map((t) => ({
                      thread_id: t.thread_id,
                      cwd: workspace,
                      model: "m",
                      created_at: 0,
                      updated_at: 0,
                      title: t.title,
                      permission_mode: t.permission_mode,
                      status: state.listStatus,
                      pinned: state.pinnedIds.includes(t.thread_id),
                      driver_project: t.driver_project,
                      driver_ref: t.driver_ref,
                      last_read_at: state.watermarks[t.thread_id]?.read ?? 0,
                      last_completed_at: state.watermarks[t.thread_id]?.completed ?? 0,
                    })),
                    ...leadEntries(workspace),
                  ]
                : leadEntries(workspace),
            groups: state.workspaceGroups
              .filter((g) => g.workspace === workspace)
              .map((g) => ({
                id: g.id,
                name: g.name,
                description: g.description,
                threadIds: g.threadIds,
              })),
          })),
          // 置顶项照旧留在分组里（服务端为向后兼容不摘除），顶层这里只是重排一份。
          pinned: state.pinnedIds.map((id) => ({
            thread_id: id,
            cwd: "/w",
            model: "m",
            created_at: 0,
            updated_at: 0,
            // 与分组内该 thread 的 seed 保持一致：summary 是同一个 thread 的
            // 两种视图，title/permission_mode 不一致会让测试验证到假行为。
            title: (seeds.find((s) => s.thread_id === id)?.title ?? null),
            permission_mode: seeds.find((s) => s.thread_id === id)?.permission_mode,
            pinned: true,
            last_read_at: state.watermarks[id]?.read ?? 0,
            last_completed_at: state.watermarks[id]?.completed ?? 0,
          })),
        };
      }
      if (method === "workspace/list") return { workspaces: [] };
      if (method === "initialize") {
        // 远端槽位（本机客户端是 gen 0）：握手带回真实组件版本，是主界面
        // 「远端版本偏斜」横幅的判据来源。
        if (state.remote.enabled && state.remote.initializeServerInfo !== null && this.gen > 0) {
          return { serverInfo: { version: state.remote.initializeServerInfo } };
        }
        // 与真宿主同形：单一能力位在 `capabilities` 里。默认都不给——老宿主的
        // 握手本来就没有这个字段。
        if (!state.sideSupported) return {};
        return { capabilities: { side_conversation_v2: true } };
      }
      if (method === "side/open") {
        if (state.sideOpenError !== null) throw state.sideOpenError;
        const p = params as { parentThreadId: string };
        const sideId = state.sideOpen?.sideId ?? "side-1";
        state.sideOpen = { sideId, parentThreadId: p.parentThreadId };
        return {
          side_id: sideId,
          parent_thread_id: p.parentThreadId,
          status: "idle",
          model: "m",
          usage: {
            total: { input: 0, output: 0, cache_creation: 0, cache_read: 0, reasoning: 0 },
            complete: true,
          },
        };
      }
      if (method === "side/close") {
        state.sideOpen = null;
        return { state: "closed" };
      }
      if (method === "side/turnStart") {
        if (state.sideTurnStartError !== null) throw state.sideTurnStartError;
        const p = params as { sideId: string };
        return { side_id: p.sideId, turn_id: state.sideTurnId };
      }
      if (method === "side/turnInterrupt") return {};
      // 缺省 dev：既有用例里「实验功能」Tab 依赖它。不 mock 会让请求落空、
      // 前端回落到 release，于是 `flags/*` 根本不存在。要看 release 路径的
      // 用例把 `state.buildKind` 设成 release。
      if (method === "build/info")
        return { build_kind: state.buildKind, version: state.buildVersion };
      if (method === "flags/list") {
        return {
          flags: [
            {
              name: "lead_agent",
              summary: "组长",
              enabled: state.leadFlagEnabled,
              expires_on: "2027-01-31",
              source: state.leadFlagEnabled ? "file" : "default",
            },
            {
              name: "persistent_mode",
              summary: "长跑持久模式",
              enabled: state.persistentModeFlag,
              expires_on: "2027-01-31",
              source: state.persistentModeFlag ? "file" : "default",
            },
          ],
        };
      }
      if (method === "flags/set") {
        // 真实宿主会落盘，下一次 `flags/list` 就能读到新值。mock 必须照做，
        // 否则"设置页拨完开关，界面要跟着变"这条路径根本测不出来。
        const { name, enabled } = params as { name: string; enabled: boolean };
        if (name === "lead_agent") state.leadFlagEnabled = enabled;
        if (name === "persistent_mode") state.persistentModeFlag = enabled;
        return { name, enabled };
      }
      if (method === "thread/lead") {
        const cwd = (params as { cwd?: string } | undefined)?.cwd;
        if (typeof cwd === "string") state.leadAttempts.push(cwd);
        if (typeof cwd === "string" && !state.leadCwds.includes(cwd)) {
          state.leadCwds.push(cwd);
        }
        return { thread_id: `lead-${cwd ?? "default"}`, created: true };
      }
      if (method === "thread/resume") {
        const { threadId } = params as { threadId: string };
        const seeds = state.threads ?? [{ thread_id: "t1", title: "one", permission_mode: state.mode }];
        // 服务端现在的 resume 响应直接带权威 permission_mode（修复的一部分）。
        return {
          thread_id: threadId,
          cwd: "/w",
          model: "m",
          permission_mode: seeds.find((t) => t.thread_id === threadId)?.permission_mode,
        };
      }
      if (method === "thread/start") {
        const id = `new-${this.requests.length}`;
        return { thread_id: id, cwd: "/w", model: "m", permission_mode: "normal" };
      }
      if (method === "ui/settings/read") {
        return {
          theme: "dark",
          dynamic_island_enabled: state.islandEnabledPreference,
          inference_telemetry_enabled: state.inferenceTelemetryPreference,
          live_stage_enabled: state.liveStagePreference,
          ces_demo_enabled: state.cesDemoPreference,
        };
      }
      // 「运行参数」Tab 的读：所有用例共用一个字段，够 App 层接线断言用。
      if (method === "settings/read") {
        return {
          live_apply_version: 1,
          path: "/tmp/settings.json",
          fields: [
            {
              key: "agent.max_turns",
              group: "agent",
              label: "最大轮次",
              type: "number",
              value: 200,
              default: "200",
              description: "",
              options: [],
              min: 1,
              max: null,
            },
          ],
        };
      }
      if (method === "ui/settings/write") {
        // 真实宿主会落盘，下一次 read 就能读到新值。mock 必须照做，否则
        // 「拨完开关，界面与握手要跟着变」这条路径根本测不出来。
        const body = (params ?? {}) as {
          dynamic_island_enabled?: unknown;
          inference_telemetry_enabled?: unknown;
          live_stage_enabled?: unknown;
          ces_demo_enabled?: unknown;
        };
        if (typeof body.dynamic_island_enabled === "boolean") {
          state.islandEnabledPreference = body.dynamic_island_enabled;
        }
        if (typeof body.inference_telemetry_enabled === "boolean") {
          state.inferenceTelemetryPreference = body.inference_telemetry_enabled;
        }
        if (typeof body.live_stage_enabled === "boolean") {
          state.liveStagePreference = body.live_stage_enabled;
        }
        if (typeof body.ces_demo_enabled === "boolean") {
          state.cesDemoPreference = body.ces_demo_enabled;
        }
        return { ok: true };
      }
      if (method === "thread/setPermissionMode") {
        if (state.failSet) throw { code: -32011, message: "unknown thread" };
        return {};
      }
      if (method === "thread/setReasoningEffort") {
        return { ok: true, effort: (params as { effort: string | null }).effort };
      }
      if (method === "thread/clear") return {};
      if (method === "thread/setPersistentMode") {
        const p = params as { threadId: string; enabled: boolean };
        // 真实宿主广播 `thread/persistentModeChanged` 作权威状态；mock 照做，
        // 前端徽章与 `/persistent` 的本地回写因此能在同一条链路里验证。
        for (const cb of state.notifHandlers) {
          cb({
            method: "thread/persistentModeChanged",
            params: { threadId: p.threadId, enabled: p.enabled },
          });
        }
        return { enabled: p.enabled };
      }
      if (method === "thread/compact") return { status: "compacted" };
      if (method === "process/list") {
        return { processes: state.processes };
      }
      if (method === "process/read") {
        return {
          process_id: (params as { process_id: string }).process_id,
          name: "dev",
          stdout: "ready on 3000\n",
          stderr: "",
          next_cursor: 0,
          truncated: false,
          status: { state: "running" },
          ready: false,
        };
      }
      if (method === "process/kill") return { ok: true };
      return {};
    }
  },
}));

// 拖放订阅走动态 import 的 `@tauri-apps/api/webview`；在模块边界桩掉它，
// 并把注册的 handler 记在 `dragDrop.fn` 上。Tauri 交来的是事件对象
// （`{ payload }`），故这里回放时也要包一层——`App` 的 subscribe 只转发 payload。
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({
    onDragDropEvent: async (handler: (event: unknown) => void) => {
      dragDrop.fn = handler;
      return () => {};
    },
  }),
}));

// 灵动岛跳转事件走动态 import 的 `@tauri-apps/api/event`。桩掉后在
// `tauriEvents.handlers` 留痕，用例手动触发 `island://open-thread`。
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, handler: (e: { payload: unknown }) => void) => {
    tauriEvents.handlers.set(event, handler);
    return () => tauriEvents.handlers.delete(event);
  },
}));

/** jsdom 的 rect 恒为 0，落点判定需要一个真矩形。 */
function stubRect(el: HTMLElement, r: { left: number; top: number; right: number; bottom: number }) {
  el.getBoundingClientRect = () =>
    ({ ...r, width: r.right - r.left, height: r.bottom - r.top, x: r.left, y: r.top, toJSON: () => ({}) }) as DOMRect;
}

vi.mock("./transportFactory", () => ({ transportFactory: () => ({}) }));

// iOS-vs-desktop 的唯一判定入口。只换掉 `isIos`：其余（`isRemoteClient` 等）
// 保持真身，否则会连带打断既有的远端分支用例。UA 由 `state.platformUa` 摆布：
// 空串即桌面，所以既有用例一条都不改道。
vi.mock("./lib/platform", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./lib/platform")>();
  return {
    ...actual,
    isIos: () => /\biPhone\b|\biPad\b|\biPod\b/i.test(state.platformUa),
  };
});

import App, { REPAIR_REMOVED_TEXT } from "./App";
import { EXPANDED_WORKSPACES_STORAGE_KEY } from "./lib/workspaceExpansion";
import { MemoryContentStore } from "./lib/contentStore";
import { __setClearThreadContent } from "./lib/cacheScope";
import { nextReconnectDelay } from "./lib/reconnect";
import { FOREGROUND_PROBE_TIMEOUT_MS } from "./hooks/connectionLifecycle";
import { ErrorBoundary } from "./ui/ErrorBoundary";
import { TranscriptPlaceholder } from "./components/TranscriptPlaceholder";
import { restoreTauriHost, stubTauriHost } from "./test/tauriHost";
import * as appVersionModule from "./lib/appVersion";

const PHONE_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

// jsdom 没有 `URL.createObjectURL`，而待发图片的 chip 会经 `AttachmentThumb` →
// `useImageData` 真的去 `image/read` 取字节、建对象 URL（hook 的缓存按 path 全局
// 共享，用一个稳定桩即可，无需每个用例重置）。没有它，带图片的用例会在这里炸。
URL.createObjectURL = vi.fn(() => "blob:test-thumb");
URL.revokeObjectURL = vi.fn();

beforeEach(() => {
  // 这组用例模拟 Tauri 桌面壳（IPC + 本地侧车）。jsdom 默认 window 没有
  // `__TAURI_INTERNALS__`，不显式打桩会被当成浏览器 Web UI（`isRemoteClient()` 为真）。
  stubTauriHost();
  clients.length = 0;
  state.mode = "normal";
  state.failSet = false;
  state.failList = false;
  state.failListAfter = null;
  state.threads = null;
  state.notifHandlers.length = 0;
  state.approvalHandlers.length = 0;
  state.reverseHandlers.length = 0;
  state.statusHandlers.length = 0;
  state.rejectCode = {};
  state.listStatus = "idle";
  state.watermarks = {};
  state.pinnedIds = [];
  state.picks = [];
  state.groupWorkspaces = null;
  state.buildKind = "dev";
  state.buildVersion = "test";
  state.workspaceGroups = [];
  state.dataSources = {};
  state.platformUa = "";
  state.processes = [];
  runtimeNative.calls.length = 0;
  state.leadCwds = [];
  state.leadAttempts = [];
  state.leadFlagEnabled = true;
  state.persistentModeFlag = true;
  state.inferenceTelemetryPreference = false;
  state.liveStagePreference = false;
  state.cesDemoPreference = false;
  // 旁支的 fixture 同样要逐用例清：摘要/快照是「服务端此刻有什么」的替身，
  // 留着上一条用例的 side-1 会让下一条用例莫名其妙看到一个已存在、状态却过期的
  // 旁支（表现为「Stop 按钮不出现」这类看似 UI bug 的失败）。
  state.sideSupported = false;
  state.sideOpen = null;
  state.sideOpenError = null;
  state.sideTurnStartError = null;
  state.sideTurnId = "side-turn-1";
  state.islandEnabledPreference = false;
  state.pingAnswers = ["hang"];
  state.connectionCount = 0;
  // 远端环境逐用例复位：闸门默认关，否则每条用例都会多出
  // `remote_list`/`remote_connect` 这些既有断言没预期的壳调用。
  state.remote.enabled = false;
  state.remote.servers = [];
  state.remote.slots = {};
  state.remote.connectCalls = [];
  state.remote.connectGate = undefined;
  state.remote.initializeServerInfo = null;
  state.remote.upsertCalls = [];
  unifiedWorkspaceCalls.length = 0;
  selectionCapture.selectThread = null;
  dragDrop.fn = null;
  tauriEvents.handlers.clear();
  contentStore.current = null;
  contentStore.desktop = null;
  Element.prototype.scrollIntoView = vi.fn();
  // 主题是全局 DOM 状态，用例间必须清掉，否则首例会污染后续。
  delete document.documentElement.dataset.theme;
  localStorage.clear();
  resetNewThreadDefaultsCache();
  // 侧栏工作区自 2026-12-09 起**默认收起**，展开态持久化在
  // `EXPANDED_WORKSPACES_STORAGE_KEY`。本文件绝大多数用例断言的是「侧栏里能看到
  // 某条会话行」这类与折叠无关的事，故统一预置为「全部展开」，保持改动前的语义；
  // 专门验证冷启动默认收起的用例在 render 前显式 `removeItem` 该键。
  //
  // 路径集合来自本文件全部 `state.groupWorkspaces` 取值（默认 `["/w"]`）
  // 与 `data-ws-header` 断言（`/proj` / `/plain` / `/boarded` / `/proj/docs`）。
  // 多写未渲染的路径无害：侧栏只查 `groups` 里出现的路径。
  localStorage.setItem(
    EXPANDED_WORKSPACES_STORAGE_KEY,
    JSON.stringify(["/w", "/proj", "/plain", "/boarded", "/proj/docs"]),
  );
});

afterEach(async () => {
  cleanup();
  restoreTauriHost();
  // 应用 owner 的卸载终结检查是**0ms 之后**的一次性确认（spec §6.4）：它的用意
  // 就是「活过这次 cleanup」。用例必须等它跑完，否则它会带着上一条用例的
  // client/票据冲进下一条用例的 fixture（表现为「另一个用例的旁支莫名消失」）。
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 5));
  });
});

const modeTrigger = () => screen.getByRole("button", { name: /mode/i });

/**
 * 远端冷开的就绪判据（第二阶段）。
 *
 * 手机端冷开一个会话**不再**发 `thread/resume`，改发有界只读尾部
 * `thread/readItems({ threadId, limit: 60 })`。因此「应用/会话已就绪」的旧判据
 * （等一条 resume 出现）已不再成立：要等的是那条尾部读发出、并从 syncing 收敛
 * （否则发送会被「正在同步」拦下）。
 */
async function waitForColdOpen() {
  await waitFor(() =>
    expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
  );
  await waitFor(() => expect(screen.queryByText(/正在同步/)).toBeNull());
}

/** Open the chip menu → pick YOLO → confirm. */
function enableYolo() {
  fireEvent.click(modeTrigger());
  fireEvent.click(screen.getByRole("menuitemradio", { name: /yolo/i }));
  fireEvent.click(screen.getByRole("button", { name: /confirm/i }));
}

/**
 * 右栏的浏览器式多标签：初始标签是「新建标签页」启动器，单例标签要先从启动器
 * 卡片打开（或在已开的标签条里点它）。下面三个帮助函数把测试里反复出现的
 * 「点开面板 → 切到某标签」收敛成一处，用例仍只断言它们关心的可见结果。
 */
const DETAIL_TAB_NAME: Record<
  "subagents" | "processes" | "inference" | "preview",
  string | RegExp
> = {
  subagents: /子 agent/,
  processes: /后台进程/,
  inference: "推理速度",
  preview: "实时演播台",
};

async function ensureDetailPanelOpen(): Promise<HTMLElement> {
  const toggle = await screen.findByLabelText("会话详情面板");
  if (toggle.getAttribute("aria-expanded") !== "true") fireEvent.click(toggle);
  return screen.findByLabelText("会话详情");
}

/**
 * 打开右栏并在需要时从启动器打开目标单例标签（已在标签条里就直接点它）。
 */
async function openDetailTab(kind: keyof typeof DETAIL_TAB_NAME): Promise<void> {
  await ensureDetailPanelOpen();
  const existing = screen.queryByRole("tab", { name: DETAIL_TAB_NAME[kind] });
  if (existing) {
    fireEvent.click(existing);
    return;
  }
  const selector = `[data-workspace-card="${kind}"]`;
  if (document.querySelector(selector) === null) {
    fireEvent.click(await screen.findByLabelText("新建标签页"));
  }
  const card = await waitFor(() => {
    const el = document.querySelector<HTMLElement>(selector);
    expect(el).not.toBeNull();
    return el!;
  });
  fireEvent.click(card);
}

describe("App YOLO wiring", () => {
  it("settles on mount, derives mode from listAll, and renders the ModeChip", async () => {
    render(<App />);

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const methods = clients[0].requests.map((r) => r.method);
    expect(methods).toContain("initialize");
    expect(methods).toContain("thread/listAll");
    expect(methods).toContain("thread/resume");
    expect(modeTrigger().textContent).toContain("Normal");
  });

  it("requests thread/setPermissionMode with the right params and applies it on success", async () => {
    render(<App />);
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));

    enableYolo();

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/setPermissionMode",
        params: { threadId: "t1", mode: "yolo" },
      }),
    );
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
  });

  it("does not change local mode when setPermissionMode fails, and surfaces the error", async () => {
    state.failSet = true;
    render(<App />);
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));

    enableYolo();

    await waitFor(() => expect(screen.getByText("unknown thread")).toBeTruthy());
    // The RPC was attempted (with the right params) but rejected…
    expect(clients[0].requests).toContainEqual({
      method: "thread/setPermissionMode",
      params: { threadId: "t1", mode: "yolo" },
    });
    // …so the chip must still advertise Normal.
    expect(modeTrigger().textContent).toContain("Normal");
    expect(modeTrigger().textContent).not.toContain("YOLO");
  });

  it("initializes the chip to YOLO when listAll reports permission_mode=yolo", async () => {
    state.mode = "yolo";
    render(<App />);
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
  });

  it("reflects the new thread's mode when switching threads", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "yolo" },
    ];
    render(<App />);
    // Auto-resumes the first thread → Normal.
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));

    // Clicking the sidebar row bubbles to its onSelect handler.
    fireEvent.click(screen.getByText("two"));

    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/resume",
        params: expect.objectContaining({ threadId: "t2", historyFirst: true, historyToken: expect.any(String) }),
      }),
    );
  });

  it("still stops the running turn after switching to YOLO mid-turn", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // A turn is running: the button reads "Stop".
    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
    await waitFor(() => expect(screen.getByRole("button", { name: /stop/i })).toBeTruthy());

    // Switch to YOLO while it runs.
    enableYolo();
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/setPermissionMode",
        params: { threadId: "t1", mode: "yolo" },
      }),
    );

    // Stop must still interrupt the running turn.
    fireEvent.click(screen.getByRole("button", { name: /stop/i }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "turn/interrupt",
        params: { threadId: "t1" },
      }),
    );
  });

  it("drops a stale Stop when a status push says the thread went idle", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
    await waitFor(() => expect(screen.getByRole("button", { name: /stop/i })).toBeTruthy());

    // `turn/completed` 丢了，但状态推送到了：服务端说这条 thread 已 idle。
    // 这是比「某条通知有没有到」更强的证据，界面必须回到 Send。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "thread/status/updated", params: { thread_id: "t1", status: "idle" } });
    });

    await waitFor(() =>
      expect(screen.getByRole("button", { name: /^send$/i })).toBeTruthy(),
    );
  });

  it("drops a stale Stop when the server answers that nothing was running", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 一轮开始 → 按钮变成 Stop。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
    await waitFor(() => expect(screen.getByRole("button", { name: /stop/i })).toBeTruthy());

    // `turn/completed` 在出站队列被灌满时丢了；服务端其实已经空闲。
    // 此时点 Stop，服务端回 `alreadyIdle: true` —— 界面必须就地回到 Send。
    state.dataSources["turn/interrupt"] = () => ({ alreadyIdle: true });
    fireEvent.click(screen.getByRole("button", { name: /stop/i }));

    await waitFor(() =>
      expect(screen.getByRole("button", { name: /^send$/i })).toBeTruthy(),
    );
  });

  it("does not falsely claim Normal when thread/listAll fails", async () => {
    state.failList = true;
    render(<App />);

    // The mount path throws and surfaces a failure status. 底栏显示的是中文说法
    // （原始 `error: …` 只在 `title` 里），所以这里断言那一句。
    await waitFor(() => expect(screen.getByText("连接失败，正在重试…")).toBeTruthy());

    const chip = modeTrigger() as HTMLButtonElement;
    expect(chip.disabled).toBe(true);
    expect(chip.textContent).not.toContain("Normal");
    expect(chip.textContent).not.toContain("YOLO");
  });

  it("takes the mode from the resume response even when the post-resume listAll lookup fails", async () => {
    // Server-side thread is YOLO; only the mount-time listing succeeds, the
    // follow-up lookup that the resume triggers fails.
    state.mode = "yolo";
    state.failListAfter = 1;
    render(<App />);

    // Auto-resume still happens, so we reach the failing post-resume lookup.
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBeGreaterThanOrEqual(2),
    );

    // The mode is no longer hostage to the listing: the resume *response* is
    // authoritative, so the chip still shows YOLO. (Before the fix this test
    // asserted "unknown" — the very flakiness being fixed.)
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
  });

  it("synchronizes the chip when another client changes the mode (broadcast)", async () => {
    render(<App />);
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));

    // Another client (e.g. the desktop) switched this thread to YOLO; the
    // server broadcasts `thread/permissionModeChanged`.
    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "thread/permissionModeChanged", params: { thread_id: "t1", mode: "yolo" } });
    });

    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
  });
});

describe("App approval overlay scope", () => {
  it("leaves the composer usable so Stop stays clickable behind an approval", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
    await waitFor(() => expect(screen.getByRole("button", { name: /stop/i })).toBeTruthy());

    // A tool call in this turn needs approval. The dialog is modal for the
    // transcript, but it must NOT own the composer: the overlay used to be
    // `absolute inset-0` inside `.app-main`, which painted over the input card
    // and its Stop button. The user then could not interrupt a turn that was
    // blocked waiting for an approval (a deadlock the user could only escape by
    // answering the prompt).
    state.approvalHandlers[0]({
      id: "perm-1",
      params: {
        thread_id: "t1",
        turn_id: "u1",
        request_id: 1,
        tool_name: "bash",
        tool_input: { command: "rm -rf /tmp/x" },
        prefix_suggestion: null,
        kind: "Normal",
      },
    });
    await waitFor(() => expect(screen.getByRole("dialog")).toBeTruthy());

    const overlay = screen.getByRole("dialog").parentElement as HTMLElement;
    // `absolute inset-0` paints over the *containing block*, so what matters is
    // which positioned ancestor the overlay resolves against. jsdom has no layout
    // engine, so walk up to the nearest positioned ancestor and assert that the
    // composer is outside it: that is the geometric guarantee, expressed in the
    // DOM, that the overlay cannot cover the input card.
    expect(overlay.className.split(/\s+/)).toContain("absolute");
    expect(overlay.className.split(/\s+/)).toContain("inset-0");
    const stop = screen.getByRole("button", { name: /stop/i });
    let scope: HTMLElement | null = overlay.parentElement;
    while (scope && !scope.className.split(/\s+/).includes("relative")) {
      scope = scope.parentElement;
    }
    expect(scope, "the overlay must have a positioned ancestor").not.toBeNull();
    expect(
      scope!.contains(stop),
      "an `inset-0` overlay inside this ancestor would paint over the composer's Stop",
    ).toBe(false);
    expect((stop as HTMLButtonElement).disabled).toBe(false);

    // And it still works: interrupting while an approval is pending.
    fireEvent.click(stop);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "turn/interrupt",
        params: { threadId: "t1" },
      }),
    );
  });
});

/**
 * 跨端未读同步（用户报的问题：「手机上的未读和电脑 App 不一致」）。
 *
 * 未读由**服务端**两个水位派生（`last_completed_at > last_read_at`），不再是每个
 * 客户端进程内存里的布尔位。于是「一端读过」必须同时做到三件事：
 *   1. 向服务端推进共享水位（`thread/markRead`）——否则重连/刷新后会被旧水位
 *      重新算成未读；
 *   2. 服务端向**所有**客户端广播 `thread/readStateChanged`；
 *   3. 收到广播的端就地清掉蓝点，不依赖自己有没有订阅该会话的内容。
 * 这三条缺任何一条，用户看到的就是「手机读过了、电脑还亮着」。
 */
describe("App cross-device unread sync", () => {
  const unreadDot = () => document.querySelector('[aria-label="Unread"]');
  const markReadCallsFor = (id: string) =>
    clients[0].requests.filter(
      (r) => r.method === "thread/markRead" && (r.params as { threadId: string }).threadId === id,
    ).length;

  it("reports the thread as read when the user opens it", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    fireEvent.click(screen.getByText("two"));

    // 只清本地蓝点是不够的：服务端水位不动，重连后蓝点会「复活」。
    await waitFor(() => expect(markReadCallsFor("t2")).toBe(1));
  });

  it("clears a background thread's dot when another device reads it", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    // t2 在**这台设备**没看着时跑完了一轮：服务端记下完成水位，未读派生为真。
    state.watermarks = { t2: { read: 100, completed: 200 } };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    await waitFor(() => expect(unreadDot()).not.toBeNull());

    // 另一端（手机）点开了 t2：服务端推进已读水位并广播到这台设备。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "thread/readStateChanged",
          params: { thread_id: "t2", last_read_at: 200, last_completed_at: 200 },
        });
    });

    await waitFor(() => expect(unreadDot()).toBeNull());
  });

  it("keeps a dot that appeared after the other device's read", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.watermarks = { t2: { read: 200, completed: 200 } };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(unreadDot()).toBeNull();

    // 手机读过之后，t2 又跑完一轮：这是**新**的未读，必须再亮。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "thread/readStateChanged",
          params: { thread_id: "t2", last_read_at: 200, last_completed_at: 300 },
        });
    });

    await waitFor(() => expect(unreadDot()).not.toBeNull());
  });

  it("shows the dot for a turn that finished while this device was offline", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    // 断线期间跑完的回合：推送当时没人在听，只有落盘的完成水位记得它跑完了。
    // 这是「重连后补回未读」的唯一来源。
    state.watermarks = { t2: { read: 100, completed: 200 } };
    render(<App />);

    await waitFor(() => expect(unreadDot()).not.toBeNull());
  });

  it("marks the thread read when a turn completes in the thread being viewed", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 用户正看着 t1，t1 里跑完一轮：他就在看，本地不亮蓝点；但服务端水位仍停在
    // 这一轮之前，不上报的话重连后蓝点会「复活」。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "turn/completed",
          params: {
            thread_id: "t1",
            turn_id: "u1",
            status: "completed",
            completed_at: 500,
          },
        });
    });

    // 必须**真的**再来一次（而不只是切过去时那一次），否则服务端水位停在
    // 这一轮之前，重连后蓝点复活。
    await waitFor(() => expect(markReadCallsFor("t1")).toBeGreaterThanOrEqual(2));
    expect(unreadDot()).toBeNull();
  });

  it("leaves a background thread's dot alone when its turn completes", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "turn/completed",
          params: {
            thread_id: "t2",
            turn_id: "u2",
            status: "completed",
            completed_at: 500,
          },
        });
    });

    await waitFor(() => expect(unreadDot()).not.toBeNull());
    // 后台会话跑完**不该**被自动标已读：那样用户永远看不到「有新内容」。
    expect(
      clients[0].requests.some(
        (r) => r.method === "thread/markRead" && (r.params as { threadId: string }).threadId === "t2",
      ),
    ).toBe(false);
  });
});

/**
 * 离线时不画未读点（spec §3.2）。
 *
 * 手机离线时列表来自本地缓存，两个水位都是上次同步的快照。缓存里的「未读」可能
 * 早被另一台设备读掉了——照画就是在误导用户，也正是「手机与电脑不一致」的一部分。
 * 门控限定 `isMobile && offline`：桌面端不受影响。
 */
describe("App offline unread suppression", () => {
  const asRemote = () => {
    // 已配对的手机：手机布局现在由 isIos()/窄视口决定，不再由配对信号推断。
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
  };
  const unreadDot = () => document.querySelector('[aria-label="Unread"]');

  it("hides the unread dot on the phone while disconnected", async () => {
    asRemote();
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.watermarks = { t2: { read: 100, completed: 200 } };
    render(<App />);
    await waitFor(() => expect(state.statusHandlers.length).toBeGreaterThan(0));

    // 连上时照常显示：这是服务端权威值，可信。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "connected" });
    });
    await waitFor(() => expect(unreadDot()).not.toBeNull());

    // 断线 → 列表变回缓存快照，未读不再可信。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited" });
    });
    await waitFor(() => expect(unreadDot()).toBeNull());
  });

  it("still shows the dot on the desktop while disconnected", async () => {
    // 桌面端恒为「在线」语义（不显示缓存相关 UI），故不受这条门控影响。
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.watermarks = { t2: { read: 100, completed: 200 } };
    render(<App />);
    await waitFor(() => expect(state.statusHandlers.length).toBeGreaterThan(0));

    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited" });
    });
    await waitFor(() => expect(unreadDot()).not.toBeNull());
  });
});

describe("App approval focus", () => {
  it("does not steal focus from an in-progress thread rename", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // A turn is running on t1.
    state.notifHandlers[0]({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    // The user starts renaming t1 while it runs.
    fireEvent.doubleClick(screen.getByText("one"));
    const field = document.querySelector<HTMLInputElement>("[data-rename-input]")!;
    expect(field).not.toBeNull();
    expect(document.activeElement).toBe(field);
    fireEvent.change(field, { target: { value: "half-typed" } });

    // The running turn asks for tool approval: the dialog mounts.
    state.approvalHandlers[0]({
      id: "perm-1",
      params: {
        thread_id: "t1",
        turn_id: "u1",
        request_id: 1,
        tool_name: "bash",
        tool_input: {},
        prefix_suggestion: null,
        kind: "Normal",
      },
    });
    await waitFor(() => expect(screen.getByRole("dialog")).toBeTruthy());

    // The dialog must not yank focus out of the rename field: the field's
    // onBlur commits, so a stolen focus silently keeps a half-typed title and
    // unmounts the field.
    const stillThere = document.querySelector<HTMLInputElement>("[data-rename-input]");
    expect(stillThere, "rename field must survive the approval dialog").not.toBeNull();
    expect(stillThere!.value).toBe("half-typed");
    expect(document.activeElement).toBe(stillThere);
    expect(clients[0].requests.some((r) => r.method === "thread/rename")).toBe(false);
  });

  it("focuses Deny when the user is not editing a text field", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // No text field in play: the dialog keeps its deliberate safe default, so a
    // reflexive Enter/Space cannot approve a destructive tool call.
    (document.activeElement as HTMLElement | null)?.blur();
    state.approvalHandlers[0]({
      id: "perm-1",
      params: {
        thread_id: "t1",
        turn_id: "u1",
        request_id: 1,
        tool_name: "bash",
        tool_input: {},
        prefix_suggestion: null,
        kind: "Normal",
      },
    });

    await waitFor(() => expect(screen.getByRole("dialog")).toBeTruthy());
    expect((document.activeElement as HTMLElement).textContent).toBe("Deny");
  });
});

describe("App parallel threads", () => {
  it("does not re-resume a warm thread when switching back to it", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));

    fireEvent.click(screen.getByText("two")); // 冷 thread → resume 一次
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );
    fireEvent.click(screen.getByText("one")); // warm → 不再 resume
    await new Promise((r) => setTimeout(r, 0));
    expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2);
  });

  it("re-derives the chip on a warm switch (per-thread mode)", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "yolo" },
    ];
    render(<App />);
    // Auto-resumes t1 → Normal.
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));

    fireEvent.click(screen.getByText("two")); // 冷 → resume → YOLO
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));

    // 切回已 resume 过的 t1（warm，不再 resume）——chip 必须回到 Normal,
    // 而不是停留在 t2 的 YOLO。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));
    expect(modeTrigger().textContent).not.toContain("YOLO");
    expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2);
  });

  it("uses turn/interject instead of turn/start while a turn is running", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // The server is authoritative for "a turn is running".
    state.notifHandlers[0]({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "follow-up" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/interject")).toBe(true),
    );
    const methods = clients[0].requests.map((r) => r.method);
    expect(methods).not.toContain("turn/start");
    expect(
      clients[0].requests.find((r) => r.method === "turn/interject")?.params,
    ).toMatchObject({ threadId: "t1", input: [{ type: "text", text: "follow-up" }] });
  });

  it("still uses turn/start when the thread is idle", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "fresh" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    expect(clients[0].requests.map((r) => r.method)).not.toContain("turn/interject");
  });

  /**
   * 发完消息立刻重排：不等 `turn/completed`，也不依赖 `running` 通知
   * （`turn/interject` 时会话已在 running，不再重推）。
   * 服务端在 `prepare_turn_core` / `turn/interject` 里就落了盘，响应返回时新顺序已可读。
   */
  it("re-lists threads right after a successful send", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const listAllCount = () =>
      clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    const before = listAllCount();
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    await waitFor(() => expect(listAllCount()).toBeGreaterThan(before));
  });

  it("does not re-list threads when send fails", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // 两种送法都失败 ⇒ 走不到成功分支，故不该多拉一次列表。
    state.rejectCode = { "turn/interject": -32013, "turn/start": -32012 };
    const listAllCount = () =>
      clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    const before = listAllCount();
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "doomed" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    // 两种送法都试过 ⇒ 发送彻底失败。此时再断言没有多拉列表：
    // 用「两种请求都已发出」作为同步点，避免对异步 refreshThreads 竞态。
    await waitFor(() => {
      const methods = clients[0].requests.map((r) => r.method);
      expect(methods).toContain("turn/start");
      expect(methods).toContain("turn/interject");
    });
    // 草稿仍在（没被当成已发送清掉），进一步证明走的是失败分支。
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("doomed");
    expect(listAllCount()).toBe(before);
  });

  it("keeps each thread's unsent draft out of the others", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    // Auto-resumes t1; wait until the composer belongs to it.
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const box = () => screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box(), { target: { value: "for one" } });
    expect(box().value).toBe("for one");

    // Switch to t2: the box must start empty, not carry t1's draft over.
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );
    expect(box().value).toBe("");

    // t2 gets its own draft.
    fireEvent.change(box(), { target: { value: "for two" } });

    // Back to t1 (warm): its draft is restored; t2's stayed in t2.
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(box().value).toBe("for one"));

    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(box().value).toBe("for two"));
  });

  it("does not lose a background thread's timeline when switching", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );

    // 后台 t1 流式输出（当前看的是 t2）。
    const notify = state.notifHandlers[0];
    notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: "bg" } });

    fireEvent.click(screen.getByText("one")); // 切回 t1（warm，不 resume）
    await waitFor(() => expect(screen.getByText("bg")).toBeTruthy());
  });

  it("shows a banner for a background approval and jumps on click", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    fireEvent.click(screen.getByText("two")); // 当前 = t2
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );

    state.approvalHandlers[0]({
      id: "perm-1",
      params: {
        thread_id: "t1",
        turn_id: "u1",
        request_id: 1,
        tool_name: "bash",
        tool_input: {},
        prefix_suggestion: null,
        kind: "Normal",
      },
    });

    await waitFor(() => expect(screen.getByRole("button", { name: /jump/i })).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: /jump/i }));
    // 跳到 t1 后显示其审批模态。
    await waitFor(() => expect(screen.getByText(/bash/)).toBeTruthy());
  });
});

/**
 * The server and the client can disagree about whether a turn is active:
 * `turn/completed` reaches the client before the server flips the thread back
 * to idle, so a send can pick the wrong method. The server answers with a
 * specific code (`-32013` for `turn/interject` with nothing running, `-32012`
 * for `turn/start` while one is), and the client must read it, switch method,
 * and still deliver the text.
 */
describe("App send recovery from a status disagreement", () => {
  const sendFromInput = async (text: string) => {
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: text } });
    // Send stays independent from Stop while desktop turns are active.
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
  };

  /**
   * Make `thread/listAll` report t1 as running, so the very first listing the
   * app does puts the cached status into the disagreed state. (Firing
   * `turn/started` instead would flip the button to "Stop" and there would be
   * no Send button left to click.)
   */
  const seedRunning = () => {
    state.listStatus = "running";
  };

  it("falls back to turn/start when turn/interject answers -32013", async () => {
    seedRunning();
    render(<App />);
    // 运行中的会话不再走 resume（那会打断在跑的 turn），改用只读 readItems 补齐。
    // 等它发出即证明 listAll 的 running 状态已落进 store。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    state.rejectCode = { "turn/interject": -32013 };

    await sendFromInput("late message");

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    expect(clients[0].requests.map((r) => r.method)).toContain("turn/interject");
    // The text was delivered, not dropped on the error.
    expect(clients[0].requests.find((r) => r.method === "turn/start")?.params).toMatchObject({
      threadId: "t1",
      input: [{ type: "text", text: "late message" }],
    });
    expect(screen.queryByText(/no turn is running/i)).toBeNull();
  });

  it("falls back to turn/interject when turn/start answers -32012", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // The client believes the thread is idle; the server already started a turn.
    state.rejectCode = { "turn/start": -32012 };

    await sendFromInput("raced message");

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/interject")).toBe(true),
    );
    expect(clients[0].requests.map((r) => r.method)).toContain("turn/start");
    expect(clients[0].requests.find((r) => r.method === "turn/interject")?.params).toMatchObject({
      threadId: "t1",
      input: [{ type: "text", text: "raced message" }],
    });
  });

  it("does not ping-pong when both methods fail, and surfaces the error", async () => {
    seedRunning();
    render(<App />);
    // 同上：运行中的会话以 readItems 补齐，不再 resume。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    state.rejectCode = { "turn/interject": -32013, "turn/start": -32012 };

    await sendFromInput("doomed");

    await waitFor(() => expect(screen.getByText(/forced -32012/)).toBeTruthy());
    const methods = clients[0].requests.map((r) => r.method);
    expect(methods.filter((m) => m === "turn/interject")).toHaveLength(1);
    expect(methods.filter((m) => m === "turn/start")).toHaveLength(1);
    // Nothing was accepted, so the draft is kept for a retry rather than
    // silently dropped.
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("doomed");
  });

  it("picks the method the UI is showing after the turn completes", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    state.notifHandlers[0]({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "u1", status: "completed" },
    });

    await sendFromInput("follow-up");

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    expect(clients[0].requests.map((r) => r.method)).not.toContain("turn/interject");
  });
});

describe("App slash commands", () => {
  it("renders /help as a grouped card without touching the agent", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/help" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("help-card");
    expect(screen.getByText("可用命令")).toBeTruthy();
    // 分组骨架：三组标题都在，命令说明也在。
    expect(screen.getByText("会话")).toBeTruthy();
    expect(screen.getByText("状态")).toBeTruthy();
    expect(screen.getByText("清空对话上下文")).toBeTruthy();
    expect(
      clients[0].requests.some((r) => r.method === "turn/start"),
    ).toBe(false);
  });

  it("renders /help <command> as that command's detail card", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/help usage" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByText("命令 /usage");
    expect(screen.getByText("查看 token 用量与上下文占用")).toBeTruthy();
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("renders an unknown slash command as the same help card with an error line", async () => {
    // 打错一个字符不该掉回旧的纯文本形态：`/nope` 与 `/help nope` 同一张卡。
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/nope" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("help-card");
    expect(screen.getByText("未知命令: /nope")).toBeTruthy();
    expect(screen.getByText("清空对话上下文")).toBeTruthy();
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("says the thread has no usage yet instead of a vague 'no data'", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/usage" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByText(/本会话还没有用量记录/);
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("renders the live usage with context occupancy from the session config", async () => {
    state.dataSources["config/read"] = () => ({
      provider: "anthropic",
      model: "claude-sonnet-4",
      compact_threshold: 160_000,
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    act(() => {
      state.notifHandlers[0]({
        method: "thread/tokenUsage/updated",
        params: {
          thread_id: "t1",
          model: "claude-sonnet-4",
          input_tokens: 12_345,
          output_tokens: 678,
          cache_creation_input_tokens: 0,
          cache_read_input_tokens: 10_000,
        },
      });
    });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/usage" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    // /usage 的输出是卡片，不是一段灰字：notice 容器没有 pre-wrap，
    // 多行文本会被折叠成一行。
    await screen.findByTestId("usage-card");
    expect(screen.getByText("本轮用量")).toBeTruthy();
    expect(screen.getByText("12,345 / 160,000 (7.7%)")).toBeTruthy();
    expect(screen.getByText("12,345")).toBeTruthy();
    expect(screen.getByText("678")).toBeTruthy();
    // 读的是当前会话的阈值,不是进程级快照。
    expect(clients[0].requests.find((r) => r.method === "config/read")?.params).toEqual({
      threadId: "t1",
    });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("updates the status bar totals on every provider call", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const push = (totals: { in: number; out: number; cache: number }) =>
      act(() => {
        state.notifHandlers[0]({
          method: "thread/tokenUsage/updated",
          params: {
            thread_id: "t1",
            model: "claude-sonnet-4",
            input_tokens: 100,
            output_tokens: 10,
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: 900,
            total_input_tokens: totals.in,
            total_output_tokens: totals.out,
            total_cache_creation_input_tokens: 0,
            total_cache_read_input_tokens: totals.cache,
          },
        });
      });

    /** 折叠态三组数字的「位数 + 单位」快照，逐位滚动的 DOM 里只有这种稳定结构。 */
    const layout = () => {
      const bar = document.querySelector(".app-statusbar")!;
      return Array.from(bar.querySelectorAll(".rolling-number")).map(
        (n) =>
          `${n.querySelectorAll(".rolling-digit").length}${
            n.querySelector(".rolling-point") ? "." : ""
          }${n.querySelector(".rolling-unit")?.textContent ?? ""}`,
      );
    };

    // 每次调用推送一次累计值，右下角的数字必须跟着变（这正是用户要的实时感）。
    push({ in: 1_000, out: 100, cache: 9_000 });
    // 1.0k / 9.0k / 100
    await waitFor(() => expect(layout()).toEqual(["2.k", "2.k", "3"]));

    push({ in: 2_500, out: 300, cache: 20_000 });
    // 2.5k / 20.0k / 300
    await waitFor(() => expect(layout()).toEqual(["2.k", "3.k", "3"]));
    // 精确句子也同步更新（读屏与文本查询走这一份）。
    expect(
      document.querySelector(".app-statusbar .sr-only")?.textContent,
    ).toBe("2,500 cumulative input / 20,000 cumulative cache read / 300 cumulative output");
  });

  it("reports cumulative usage while context occupancy stays on the snapshot", async () => {
    state.dataSources["config/read"] = () => ({
      provider: "anthropic",
      model: "claude-sonnet-4",
      compact_threshold: 160_000,
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 一次调用只占 12,345 输入，但整个会话累计已消耗 100 万——两套数必须分开：
    // 累计值是 `/usage` 的主体，上下文占用只能用快照算。
    act(() => {
      state.notifHandlers[0]({
        method: "thread/tokenUsage/updated",
        params: {
          thread_id: "t1",
          model: "claude-sonnet-4",
          input_tokens: 12_345,
          output_tokens: 678,
          cache_creation_input_tokens: 0,
          cache_read_input_tokens: 10_000,
          total_input_tokens: 1_000_000,
          total_output_tokens: 5_000,
          total_cache_creation_input_tokens: 0,
          total_cache_read_input_tokens: 800_000,
        },
      });
    });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/usage" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("usage-card");
    // 有累计值时标题是 Token 用量（不是「本轮用量」）。
    expect(screen.getByText("Token 用量")).toBeTruthy();
    expect(screen.getByText("1,000,000")).toBeTruthy();
    expect(screen.getByText("800,000")).toBeTruthy();
    expect(screen.getByText("5,000")).toBeTruthy();
    // 上下文仍是最后一次调用的 12,345，不是累计的 100 万。
    expect(screen.getByText("12,345 / 160,000 (7.7%)")).toBeTruthy();
  });

  it("renders /config as a card without touching the agent", async () => {
    state.dataSources["config/read"] = () => ({
      provider: "anthropic",
      model: "claude-sonnet-4",
      sandbox: "WorkspaceWrite",
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/config" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("config-card");
    expect(screen.getByText("当前配置")).toBeTruthy();
    expect(screen.getByText("workspace-write")).toBeTruthy();
    // 读的是**当前会话**的生效配置，不是 sidecar 进程启动时的快照：
    // 进程快照的 workdir/model/provider 与用户正在用的会话无关。
    const read = clients[0].requests.find((r) => r.method === "config/read");
    expect(read?.params).toEqual({ threadId: "t1" });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("shows a failed /config read inside the card", async () => {
    state.rejectCode["config/read"] = -1;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/config" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("config-card");
    expect(screen.getByText(/读取配置失败/)).toBeTruthy();
  });

  it("renders /context as a card read from thread/context/read", async () => {
    state.dataSources["thread/context/read"] = () => ({
      model: "claude-sonnet-4",
      used_tokens: 12_345,
      used_source: "measured",
      estimated_total_tokens: 12_345,
      context_window: 160_000,
      context_window_is_default: false,
      compact_threshold: 128_000,
      compact_ratio: 80,
      remaining_to_window: 147_655,
      remaining_to_compact: 115_655,
      request_max_images: 5,
      preserve_thinking: false,
      message_count: 4,
      breakdown: {
        system_prompt_tokens: 12_345,
        builtin_tools: { tokens: 0, count: 0 },
        mcp_tools: { tokens: 0, count: 0 },
        user_messages: { tokens: 0, count: 0 },
        assistant_messages: { tokens: 0, thinking_tokens: 0, count: 0 },
        tool_activity: { tokens: 0, count: 0 },
        images: { tokens: 0, count: 0 },
      },
      is_cold: false,
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/context" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("context-card");
    expect(screen.getByText("上下文状态")).toBeTruthy();
    // 读的是当前会话的上下文快照。
    expect(
      clients[0].requests.find((r) => r.method === "thread/context/read")?.params,
    ).toEqual({ threadId: "t1" });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("runs /context during an active turn without waiting for it to end", async () => {
    state.dataSources["thread/context/read"] = () => ({
      model: "claude-sonnet-4",
      used_tokens: 1_000,
      used_source: "estimated",
      estimated_total_tokens: 1_000,
      context_window: 160_000,
      context_window_is_default: false,
      compact_threshold: 128_000,
      compact_ratio: 80,
      remaining_to_window: 159_000,
      remaining_to_compact: 127_000,
      request_max_images: 5,
      preserve_thinking: false,
      message_count: 2,
      breakdown: {
        system_prompt_tokens: 1_000,
        builtin_tools: { tokens: 0, count: 0 },
        mcp_tools: { tokens: 0, count: 0 },
        user_messages: { tokens: 0, count: 0 },
        assistant_messages: { tokens: 0, thinking_tokens: 0, count: 0 },
        tool_activity: { tokens: 0, count: 0 },
        images: { tokens: 0, count: 0 },
      },
      is_cold: false,
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 服务端权威地告诉前端「有轮次在跑」。
    state.notifHandlers[0]({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/context" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    // `availableDuringTurn: true`：必须真的发请求、画卡片，而不是回「需等待当前任务结束」。
    await screen.findByTestId("context-card");
    expect(
      clients[0].requests.some((r) => r.method === "thread/context/read"),
    ).toBe(true);
    expect(screen.queryByText(/需等待当前任务结束/)).toBeNull();
  });

  it("shows a failed /context read inside the card", async () => {
    state.rejectCode["thread/context/read"] = -1;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/context" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByTestId("context-card");
    expect(screen.getByText(/读取上下文状态失败/)).toBeTruthy();
  });

  it("sends thread/clear and empties the transcript on /clear", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 先造一条消息,让 clear 有东西可清。
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    await screen.findByText("hello");

    fireEvent.change(textarea, { target: { value: "/clear" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/clear")).toBe(true),
    );
    await waitFor(() => expect(screen.queryByText("hello")).toBeNull());
    await screen.findByText(/对话已清空/);
  });

  it("surfaces a rejected /clear without clearing the transcript", async () => {
    state.rejectCode = { "thread/clear": -32012 };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await screen.findByText("hello");

    fireEvent.change(textarea, { target: { value: "/clear" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/clear")).toBe(true),
    );

    // 主对话流默认折叠已完结回合的过程项，命令回执 notice 也在折叠区内；先展开折叠条再看回执。
    const toggle = document.querySelector(
      "[data-turn-process-top-toggle]",
    ) as HTMLButtonElement;
    fireEvent.click(toggle);
    await screen.findByText(/清空失败|-32012/);
    expect(screen.getByText("hello")).toBeTruthy();
  });

  it("sends thread/compact and reports the server's verdict", async () => {
    // 老服务端只回 `{}`：没有 `status`，也没有四个统计字段。前端必须降级成
    // 一张 `failed` 卡并写明「未知结果」，而不是仍按普通文本提示。
    state.dataSources["thread/compact"] = () => ({});
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/compact")).toBe(true),
    );
    await screen.findByText("压缩失败");
    expect(screen.getByText("未知结果")).toBeTruthy();
    expect(screen.getByTestId("compact-card")).toBeTruthy();
    // 没有任何数字行：缺统计时绝不渲染 NaN / undefined。
    expect(screen.queryByText(/NaN/)).toBeNull();
  });

  it("releases the compact lock and shows the error when thread/compact rejects", async () => {
    // spec §8「压缩请求网络中断 / RPC 报错」：请求被拒时不是静默挂死，而是卡片就地
    // 切为 failed、显示 `formatError` 的文案，并在 finally 里释放 `compacting`。
    // 若 catch/finally 任一环断掉，Send 会永久停在「压缩中…」置灰态——spec 明令
    // 禁止的「卡死」，也是最难从成功的降级路径（回 `{}`）里看出来的回归。
    state.dataSources["thread/compact"] = () => {
      throw new Error("compact rpc failed");
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/compact")).toBe(true),
    );

    // 1. 卡片就地切到失败态
    await screen.findByText("压缩失败");
    // 2. formatError 把注入的 Error.message 原样透出
    expect(screen.getByText("compact rpc failed")).toBeTruthy();
    // 3. 锁已释放：「压缩中…」已不存在
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "压缩中…" })).toBeNull(),
    );
    // 空草稿时 Send 因「无内容」而置灰，与锁无关；必须输入内容才能证明锁真的放了。
    // 若 `compacting` 没复位，即便有内容 Send 也会一直置灰。
    fireEvent.change(textarea, { target: { value: "下一个问题" } });
    await waitFor(() =>
      expect(
        (screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement).disabled,
      ).toBe(false),
    );
    // 4. 失败卡不泄漏数字
    expect(screen.queryByText(/NaN/)).toBeNull();
  });

  it("keeps Send enabled in another thread while /compact is in flight", async () => {
    // `/compact` 是一次长请求（要调 provider 生成摘要）。它挂起期间，输入框的
    // 「提交未回包」状态必须是**按会话**的：用户切到 B 之后，B 的 Send 不能因为
    // A 还在等压缩结果而变灰——那会让整个应用看起来被一个会话锁死了。
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let accept!: (value: unknown) => void;
    state.dataSources["thread/compact"] = () =>
      new Promise<unknown>((resolve) => {
        accept = resolve;
      });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "/compact" } });
    fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/compact")).toBe(true),
    );

    const box = () => screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );
    // 切到 t2 之后再输入：草稿按会话走，空着的就是 t2。
    await waitFor(() => expect(box().value).toBe(""));
    fireEvent.change(box(), { target: { value: "hi from t2" } });
    await waitFor(() => expect(box().value).toBe("hi from t2"));
    const send = screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement;
    expect(send.disabled).toBe(false);

    await act(async () => {
      accept({ status: "compacted" });
    });
  });

  it("clears /compact immediately on submit, renders running card, protects new draft, and updates in place", async () => {
    let resolveCompact!: (value: unknown) => void;
    state.dataSources["thread/compact"] = () =>
      new Promise<unknown>((resolve) => {
        resolveCompact = resolve;
      });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    // 请求尚未返回时：输入框已立即清空、对话流已出现压缩中卡片、按钮变为「压缩中…」
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/compact")).toBe(true),
    );
    expect(textarea.value).toBe("");
    expect(screen.getByText("正在压缩上下文")).toBeTruthy();
    const compactBtn = screen.getByRole("button", { name: "压缩中…" }) as HTMLButtonElement;
    expect(compactBtn.disabled).toBe(true);

    // 压缩期间用户在输入框草拟下一条消息
    fireEvent.change(textarea, { target: { value: "压缩后要问的问题" } });
    expect(textarea.value).toBe("压缩后要问的问题");

    // 服务端返回带量化统计的结果
    await act(async () => {
      resolveCompact({
        status: "compacted",
        beforeMessages: 24,
        afterMessages: 4,
        beforeTokens: 32000,
        afterTokens: 8000,
      });
    });

    await screen.findByText("上下文已压缩");
    expect(screen.getByText("32,000 → 8,000")).toBeTruthy();
    expect(screen.getByText("-75%")).toBeTruthy();
    expect(screen.getByText("24 条 → 4 条")).toBeTruthy();
    // 只有同一张卡片原地更新，不残留 running 态
    expect(screen.queryByText("正在压缩上下文")).toBeNull();
    // 压缩期间的新草稿完好保留
    expect(textarea.value).toBe("压缩后要问的问题");
    // 按钮恢复为 Send
    expect((screen.getByRole("button", { name: /^send$/i }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("retries compact in place from a failed CompactCard", async () => {
    let callCount = 0;
    state.dataSources["thread/compact"] = () => {
      callCount += 1;
      if (callCount === 1) return { status: "failed", error: "temporary outage" };
      return {
        status: "compacted",
        beforeMessages: 10,
        afterMessages: 2,
        beforeTokens: 5000,
        afterTokens: 1000,
      };
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByText("压缩失败");
    expect(screen.getByText("temporary outage")).toBeTruthy();
    expect(textarea.value).toBe("");

    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    await screen.findByText("上下文已压缩");
    expect(screen.getAllByTestId("compact-card")).toHaveLength(1);
    expect(screen.getByText("5,000 → 1,000")).toBeTruthy();
  });

  /**
   * 把一条会话推进到「有一张 `failed` 压缩卡」的状态：`thread/compact` 第一次
   * 回 `failed`，之后那条路径的「重试」就会渲染出来。返回重试按钮的查询函数，
   * 调用方据此断言它在各种进行中状态下的 disabled。
   */
  async function failedCompactCard(): Promise<HTMLButtonElement> {
    state.dataSources["thread/compact"] = () => ({
      status: "failed",
      error: "temporary outage",
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await screen.findByText("压缩失败");
    return screen.getByRole("button", { name: "重试" }) as HTMLButtonElement;
  }

  function pushStatus(status: "idle" | "running" | "awaiting_approval") {
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({ method: "thread/status/updated", params: { thread_id: "t1", status } });
      }
    });
  }

  it("disables compact retry while a turn is active and re-enables it when idle", async () => {
    // `runCompact` 在 `session.turnActive` 时会直接拒绝重试。若按钮仍可点，
    // 用户会看到「点了没反应」——所以这颗按钮必须跟着那道门一起变灰。
    const retry = await failedCompactCard();
    // 空闲：可以重试。
    expect(retry.disabled).toBe(false);

    act(() => {
      for (const cb of state.notifHandlers) {
        cb({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
      }
    });
    await waitFor(() => expect(retry.disabled).toBe(true));

    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "turn/completed",
          params: { thread_id: "t1", turn_id: "u1", status: "completed" },
        });
      }
    });
    await waitFor(() => expect(retry.disabled).toBe(false));
  });

  it("disables compact retry when the thread is running without an active turn", async () => {
    // 这正是修掉的洞：`view.status` 会被列表快照与 `thread/status/updated`
    // 单独写成 `running`，而 `session.turnActive` 只认 `turn/started`。两者
    // 一旦分叉，旧谓词只看 `turnActive` 就会把按钮留在可点状态，而 `runCompact`
    // 内部的三条件门会静默拒绝——点下去毫无反馈。
    const retry = await failedCompactCard();
    expect(retry.disabled).toBe(false);

    pushStatus("running");
    await waitFor(() => expect(retry.disabled).toBe(true));

    pushStatus("awaiting_approval");
    await waitFor(() => expect(retry.disabled).toBe(true));

    // 服务端说回到空闲：按钮恢复可点。
    pushStatus("idle");
    await waitFor(() => expect(retry.disabled).toBe(false));
  });

  it("renders the notice when remote cold activation fails before /compact", async () => {
    // 远端冷会话先走 `ensureRuntimeActive`；激活失败时 `runCompact` 走早退分支写
    // `session.notice("运行环境尚未就绪，压缩已取消")`。若该分支漏了 `force`，
    // `case "compact"` 又直接 return 绕过 `onSlashCommand` 共享末尾的 `force`，
    // 用户界面上就什么提示都看不到。
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    state.dataSources["thread/readItems"] = () => ({
      items: [{ type: "agentMessage", id: "h1", text: "历史消息" }],
      hasOlder: false,
    });
    state.dataSources["thread/resume"] = () => {
      throw new Error("activation boom");
    };
    render(<App />);
    await screen.findByText("历史消息");

    const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(textarea, { target: { value: "/compact" } });
    // 远端（手机端）回车是换行，要走 Send 按钮才会触发发送/斜杠命令。
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await screen.findByText("运行环境尚未就绪，压缩已取消");
    expect(clients[0].requests.some((r) => r.method === "thread/compact")).toBe(false);
  });

  it("creates a copy from the sidebar without switching threads", async () => {
    // fork 之后 App 会 `refreshThreads()`：桩的 `thread/listAll` 只回 `state.threads`，
    // 新会话不在里面就会被当成「已不存在」。故 fork 时要把它推进 seed。
    state.dataSources["thread/fork"] = () => {
      state.threads = [
        { thread_id: "thread-copy", title: "源 (fork)", permission_mode: state.mode },
        ...(state.threads ?? []),
      ];
      return { thread_id: "thread-copy", title: "源 (fork)" };
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const resumeCountBefore = clients[0].requests.filter((r) => r.method === "thread/resume").length;

    // 右键当前会话行，点「创建副本」。选择器要排除组长行（`data-lead-row`）：
    // 它同样带 `data-thread-row`，但没有会话菜单。
    const row = document.querySelector<HTMLElement>("[data-thread-row]:not([data-lead-row])");
    expect(row).not.toBeNull();
    fireEvent.contextMenu(row!);
    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本" }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/fork")).toBe(true),
    );
    // 侧栏入口刻意不切会话：不该多出一次 resume。
    expect(
      clients[0].requests.filter((r) => r.method === "thread/resume").length,
    ).toBe(resumeCountBefore);
  });

  it("forks on /fork and carries the message into the new thread's draft", async () => {
    // 与侧栏用例同理：`refreshThreads` 之后新会话必须能从 listAll 里读到，
    // 否则 `selectThread` 的对账会把它判成「服务端已删除」。
    state.dataSources["thread/fork"] = () => {
      state.threads = [
        { thread_id: "thread-forked", title: "源 (fork)", permission_mode: state.mode },
        ...(state.threads ?? []),
      ];
      return { thread_id: "thread-forked", title: "源 (fork)" };
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/fork 换个思路试试" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/fork")).toBe(true),
    );
    // 切到新会话：之后必须为它发一次 resume。
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) => r.method === "thread/resume" && (r.params as any)?.threadId === "thread-forked",
        ),
      ).toBe(true),
    );
    // /fork 后面的文字成为新会话的草稿，不自动发送。
    await waitFor(() =>
      expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("换个思路试试"),
    );
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("leaves the new thread's draft empty when /fork has no message", async () => {
    state.dataSources["thread/fork"] = () => {
      state.threads = [
        { thread_id: "thread-forked", title: "源 (fork)", permission_mode: state.mode },
        ...(state.threads ?? []),
      ];
      return { thread_id: "thread-forked", title: "源 (fork)" };
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/fork" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) => r.method === "thread/resume" && (r.params as any)?.threadId === "thread-forked",
        ),
      ).toBe(true),
    );
    // 命令文本不能被当成草稿搬到新会话。
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("");
  });

  it("explains a refused /fork instead of switching threads", async () => {
    state.rejectCode = { "thread/fork": -32012 };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const resumeCountBefore = clients[0].requests.filter((r) => r.method === "thread/resume").length;

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/fork" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await screen.findByText(/正在运行，跑完再 fork/);
    expect(
      clients[0].requests.filter((r) => r.method === "thread/resume").length,
    ).toBe(resumeCountBefore);
  });

  it("toggles persistent mode via /persistent and shows the status bar badge", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 新会话默认普通模式：状态栏没有徽章。
    expect(screen.queryByTestId("persistent-badge")).toBeNull();

    const textarea = screen.getByRole("textbox");
    // flag 开着时 `/help` 目录里列出 /persistent（与关着时的那条用例互为对照）。
    fireEvent.change(textarea, { target: { value: "/help" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    const helpCard = await screen.findByTestId("help-card");
    // 目录行渲染成 `/persistent [on|off]`（名字 + 用法同一单元格）。
    expect(helpCard.textContent).toContain("/persistent");

    fireEvent.change(textarea, { target: { value: "/persistent" } });
    fireEvent.keyDown(textarea, { key: "Enter" });

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/setPersistentMode",
        params: { threadId: "t1", enabled: true },
      }),
    );
    await screen.findByText(/已开启持久模式（仅对当前会话生效）/);

    // 状态栏出现 `∞ Persistent` 徽章。
    const badge = await screen.findByTestId("persistent-badge");
    expect(badge.getAttribute("data-persistent-mode")).toBe("persistent");
    expect(badge.textContent).toContain("Persistent");

    // 再切一次回到关闭：徽章消失。
    fireEvent.change(textarea, { target: { value: "/persistent" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/setPersistentMode",
        params: { threadId: "t1", enabled: false },
      }),
    );
    await waitFor(() => expect(screen.queryByTestId("persistent-badge")).toBeNull());
    await screen.findByText(/已关闭持久模式/);
  });

  it("shows the sleeping badge with duration and reason, and clears it when the turn completes", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 先开持久模式，再模拟服务端下发休眠通知。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({ method: "thread/persistentModeChanged", params: { threadId: "t1", enabled: true } });
        cb({
          method: "turn/sleepStarted",
          params: { threadId: "t1", turnId: "u1", seconds: 30, reason: "wait for build" },
        });
      }
    });
    const badge = await screen.findByTestId("persistent-badge");
    expect(badge.getAttribute("data-persistent-mode")).toBe("sleeping");
    expect(badge.textContent).toContain("Sleeping");
    const title = badge.getAttribute("title") ?? "";
    expect(title).toContain("30");
    expect(title).toContain("wait for build");

    // 回合完成 → 清理本地 sleeping，徽章回到「已开启」（不是残留 Sleeping）。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({ method: "turn/completed", params: { thread_id: "t1", turn_id: "u1", status: "completed" } });
      }
    });
    await waitFor(() =>
      expect(screen.getByTestId("persistent-badge").getAttribute("data-persistent-mode")).toBe(
        "persistent",
      ),
    );
  });

  it("hides /persistent when the persistent_mode flag is off and refuses it with a hint", async () => {
    state.persistentModeFlag = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "/help" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    const helpCard = await screen.findByTestId("help-card");
    // 开关关着时 `/help` 目录里不该列出 /persistent。
    expect(helpCard.textContent).not.toContain("/persistent");

    // 直接输入仍可执行到命令分支，但给出明确的「先去设置开启」提示，不发 RPC。
    fireEvent.change(textarea, { target: { value: "/persistent" } });
    fireEvent.keyDown(textarea, { key: "Enter" });
    await screen.findByText(/需先在设置 → 实验功能中开启 persistent_mode/);
    expect(
      clients[0].requests.some((r) => r.method === "thread/setPersistentMode"),
    ).toBe(false);
    expect(screen.queryByTestId("persistent-badge")).toBeNull();
  });
});

describe("App driven-session sidebar refresh", () => {
  it("lists a newly started running card session before its turn completes", async () => {
    state.groupWorkspaces = ["/proj"];
    state.threads = [{ thread_id: "t1", title: "discussion", permission_mode: "normal" }];
    render(<App />);

    await waitFor(() =>
      expect(clients[0].requests.some((request) => request.method === "thread/resume")).toBe(true),
    );

    // 插件驱动的会话由服务端直接建好、turn 立刻开跑；桌面端只靠 running 状态
    // 通知得知它的存在，之后由 `thread/listAll` 刷出分组。
    state.threads.push({
      thread_id: "card-thread",
      title: "driven · card-1",
      permission_mode: "yolo",
      driver_project: "/proj",
      driver_ref: "card-1",
    });
    state.listStatus = "running";
    act(() => {
      for (const notify of state.notifHandlers) {
        notify({
          method: "thread/status/updated",
          params: { thread_id: "card-thread", status: "running" },
        });
      }
    });

    await waitFor(() => expect(screen.getByText("看板会话 (1)")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("看板会话"));
    expect(screen.getByText("driven · card-1")).toBeTruthy();
  });
});


describe("App session pinning", () => {
  it("renders a pinned thread in the Pinned section from thread/listAll", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.pinnedIds = ["t2"];
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getAllByText("two").length).toBeGreaterThan(0));
    // Pinned 分区标题存在。
    expect(container.textContent).toContain("Pinned");
  });

  it("sends thread/setPinned and re-lists when the pin button is clicked", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    const before = clients[0].requests.filter((r) => r.method === "thread/listAll").length;
    fireEvent.click(container.querySelector('[aria-label="Pin thread"]')!);
    await waitFor(() => {
      expect(clients[0].requests.some((r) => r.method === "thread/setPinned")).toBe(true);
    });
    await waitFor(() => {
      const after = clients[0].requests.filter((r) => r.method === "thread/listAll").length;
      expect(after).toBeGreaterThan(before);
    });
  });

  it("auto-selects the first pinned thread on mount", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "yolo" },
    ];
    state.pinnedIds = ["t2"];
    render(<App />);
    // 服务端给了顺序：置顶的 t2 先于分组的 t1 → 首屏落在 t2 的 yolo 上。
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
    expect(clients[0].requests).toContainEqual({
      method: "thread/resume",
      params: expect.objectContaining({ threadId: "t2", historyFirst: true, historyToken: expect.any(String) }),
    });
  });

  it("reads a pinned thread's mode back from the top-level pinned list", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "yolo" },
    ];
    state.pinnedIds = ["t2"];
    render(<App />);
    // 首屏自动选中 t2；resume 后从 listAll 回读权限模式。
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));

    // 切回 t1 再回 t2（warm，不再 resume）：回读路径必须能扫到顶层 pinned，
    // 否则 chip 会落空成 unknown，而不是 t2 的 YOLO。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(modeTrigger().textContent).toContain("Normal"));
    // 置顶分区与分组里各有一行 t2（服务端不摘除、前端不隐藏分组的场景由侧栏
    // 负责），这里点第一行（置顶区）即可。
    fireEvent.click(screen.getAllByText("two")[0]);
    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
  });

  it("renders a pinned thread in the Pinned section and hides it from its group", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.pinnedIds = ["t2"];
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getAllByText("two").length).toBeGreaterThan(0));

    // 服务端把置顶项同时留在分组里；侧栏必须只渲染一次——在置顶分区，不在分组行。
    const pinnedRows = Array.from(container.querySelectorAll<HTMLElement>("[data-pinned-row]"));
    expect(pinnedRows.map((r) => r.textContent)).toEqual([expect.stringContaining("two")]);
    const groupRows = Array.from(container.querySelectorAll<HTMLElement>("[data-group-row]"));
    expect(groupRows.some((r) => r.textContent!.includes("two"))).toBe(false);
    expect(screen.getAllByText("two")).toHaveLength(1);
  });

  it("sends thread/reorderPinned with the new top-to-bottom order on drop", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.pinnedIds = ["t1", "t2"];
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getAllByText("two").length).toBeGreaterThan(0));

    const rows = container.querySelectorAll<HTMLElement>("[data-pinned-row]");
    expect(rows).toHaveLength(2);
    // 把第一行拖到第二行位置（指针拖拽：HTML5 拖放在 Tauri 的 WKWebView 里
    // 收不到 dragover/drop，见 `ThreadSidebar` 的 `dragOrigin` 注释）。
    fireEvent.pointerDown(rows[0], { clientX: 10, clientY: 10, button: 0, pointerId: 1 });
    fireEvent.pointerMove(window, { clientX: 24, clientY: 10, pointerId: 1 });
    fireEvent.pointerEnter(rows[1], { pointerId: 1 });
    fireEvent.pointerUp(window, { pointerId: 1 });

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/reorderPinned",
        params: { threadIds: ["t2", "t1"] },
      }),
    );
  });
});

describe("App settings & theme wiring", () => {
  /** 推进到 initialize 之后（App 挂载即发 initialize）。 */
  async function settle() {
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
  }

  /** 把一帧服务端通知交给 App 注册的通知回调。 */
  function notify(method: string, params: unknown) {
    act(() => {
      for (const cb of state.notifHandlers) cb({ method, params });
    });
  }

  it("applies the theme returned by ui/settings/read", async () => {
    render(<App />);
    await settle();
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
  });

  it("writes the theme when the settings dialog switches it", async () => {
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { theme: "light" },
      }),
    );
    expect(document.documentElement.dataset.theme).toBe("light");
  });

  it("writes follow-system when the settings dialog picks it", async () => {
    // 自动档是这次新增的第三档：它必须和深/浅色一样真的写进宿主，
    // 否则「跟随系统」只在本机生效，重启就被 preferences.json 里的旧值盖回去。
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    // 「通用」页现在有两组「跟随系统」（主题与界面语言各一组），
    // 按文字查会撞车，故在主题那一节里找。
    const themeSection = within(
      document.querySelector<HTMLElement>('[data-settings-section="theme"]')!,
    );
    fireEvent.click(themeSection.getByRole("button", { name: "跟随系统" }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { theme: "auto" },
      }),
    );
  });

  it("routes settings/changed to the settings tab that subscribes on that client", async () => {
    // 端到端接线：宿主推 `settings/changed` → 设置页的订阅回调被调用。
    // 这条通知**没有** thread_id，如果路由走到会话过滤分支就会被静默丢弃。
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("tab", { name: "运行参数" }));
    // 运行参数页是两级目录：「最大轮次」在 Agent 组的 Level-2 明细页里。
    fireEvent.click(await screen.findByRole("button", { name: /Agent/ }));

    // 订阅发生在挂载那一刻，故先确认面板已读到值（挂载完成的信号）。
    const input = (await screen.findByLabelText("最大轮次")) as HTMLInputElement;
    expect(input).toBeTruthy();
    const readsBefore = clients[0].requests.filter((r) => r.method === "settings/read").length;

    notify("settings/changed", { revision: "2", changed_keys: ["agent.max_turns"] });

    // 订阅方自己去重读：宿主推的值不放进通知（只有 revision 与键名）。
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "settings/read").length,
      ).toBeGreaterThan(readsBefore),
    );
  });

  it("does not refresh settings for a notification from a different host", async () => {
    // 通知按 client 身份隔离：另一个宿主的保存不该刷新这台主机的设置页。
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("tab", { name: "运行参数" }));
    fireEvent.click(await screen.findByRole("button", { name: /Agent/ }));
    await screen.findByLabelText("最大轮次");
    const readsBefore = clients[0].requests.filter((r) => r.method === "settings/read").length;

    // 另一个（未挂载的）客户端身份发出的通知。
    act(() => {
      notifyRuntimeSettingsInvalidated({} as never);
    });
    await new Promise((r) => setTimeout(r, 30));
    expect(clients[0].requests.filter((r) => r.method === "settings/read").length).toBe(
      readsBefore,
    );
  });

  it("follows a ui/settings/updated notification", async () => {
    render(<App />);
    await settle();
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    notify("ui/settings/updated", { theme: "light" });
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("light"));
  });

  it("switches the whole shell to English when the settings dialog picks it", async () => {
    // 端到端：设置页分段按钮 → `ui/settings/write` 落盘 → 偏好 state → <html lang>
    // → 整棵树重新渲染。这条覆盖的不只是「写了一个 RPC」，而是「界面真的换语言」：
    // 语言只在本机高亮、其它文案还是中文，是这类功能最常见的漏接线。
    render(<App />);
    await settle();
    await waitFor(() => expect(document.documentElement.lang).toBe("zh-CN"));

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    // 语言那一节里有 `English`（母语自称，两种界面语言下都一样）。
    const languageSection = within(
      document.querySelector<HTMLElement>('[data-settings-section="language"]')!,
    );
    fireEvent.click(languageSection.getByRole("button", { name: "English" }));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { language: "en" },
      }),
    );

    // `<html lang>` 立刻跟上，Tab 名与页内标题同步切成英文。
    await waitFor(() => expect(document.documentElement.lang).toBe("en"));
    expect(screen.getByRole("tab", { name: "General" })).toBeTruthy();
    expect(screen.getByRole("tab", { name: "Models" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Language" })).toBeTruthy();

    // 另一台设备把偏好推回简体中文：整棵树要跟着回来，而不只是那个分段按钮。
    notify("ui/language/updated", { language: "zh-CN" });
    await waitFor(() => expect(document.documentElement.lang).toBe("zh-CN"));
    expect(screen.getByRole("tab", { name: "通用" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "语言" })).toBeTruthy();
  });

  it("follows a ui/language/updated notification", async () => {
    // 端到端接线：通知 → 路由分支 → prefs.setLanguage → effect → <html lang>。
    // 单测只验证路由器那一跳，这里验证它真的接到了 App 的偏好状态上。
    render(<App />);
    await settle();
    expect(document.documentElement.lang).toBe("zh-CN");

    notify("ui/language/updated", { language: "en" });
    await waitFor(() => expect(document.documentElement.lang).toBe("en"));

    // 语言是可逆的三态：切回「跟随系统」时测试环境解析为 zh-CN。
    notify("ui/language/updated", { language: "auto" });
    await waitFor(() => expect(document.documentElement.lang).toBe("zh-CN"));
  });

  it("reflects a thread/titleChanged in the sidebar without re-listing", async () => {
    render(<App />);
    await settle();
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    const listCallsBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;
    // 首轮 LLM 标题生成成功后服务端推来的权威标题。
    notify("thread/titleChanged", { thread_id: "t1", title: "修复登录报错" });
    await waitFor(() => expect(screen.getByText("修复登录报错")).toBeTruthy());
    // 就地把权威值落笔，不该为此再拉一次全量 thread/listAll。
    expect(clients[0].requests.filter((r) => r.method === "thread/listAll").length).toBe(
      listCallsBefore,
    );
  });

  it("re-lists threads on a thread/groupsChanged notification", async () => {
    render(<App />);
    await settle();
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    const listCallsBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    // 组表只住服务端，通知里不带内容，客户端只能整份重拉。
    state.workspaceGroups = [
      { workspace: "/w", id: "g1", name: "登录模块", description: "三条线", threadIds: ["t1"] },
    ];
    notify("thread/groupsChanged", { workspace: "/w" });
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/listAll").length).toBe(
        listCallsBefore + 1,
      ),
    );
    await waitFor(() => expect(screen.getByText("登录模块")).toBeTruthy());
  });

  it("reflects a thread/tagChanged in the sidebar without re-listing", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await settle();
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    const listCallsBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    notify("thread/tagChanged", { thread_id: "t1", tag: "red" });
    await waitFor(() =>
      expect(document.querySelector('[data-thread-tag="red"]')).toBeTruthy(),
    );
    // 就地把权威值落笔，不该为此再拉一次全量 thread/listAll。
    expect(clients[0].requests.filter((r) => r.method === "thread/listAll").length).toBe(
      listCallsBefore,
    );
  });

  it("reflects ui/tagNames/updated in the existing dot's label", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    render(<App />);
    await settle();
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());

    notify("thread/tagChanged", { thread_id: "t1", tag: "red" });
    await waitFor(() => expect(document.querySelector('[data-thread-tag="red"]')).toBeTruthy());

    notify("ui/tagNames/updated", { tag_names: { red: "紧急" } });
    await waitFor(() =>
      expect(
        document.querySelector('[data-thread-tag="red"]')?.getAttribute("aria-label"),
      ).toBe("紧急"),
    );
  });

  it("does not tag optimistically, and re-lists once thread/setTag resolves", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    // Hold the RPC open so we can observe the UI *before* the server answers.
    let release: () => void = () => {};
    state.dataSources["thread/setTag"] = () =>
      new Promise<void>((resolve) => {
        release = () => resolve();
      });
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    const listCallsBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
    fireEvent.click(screen.getByRole("menuitemradio", { name: "红" }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/setTag")).toBe(true),
    );
    expect(clients[0].requests.find((r) => r.method === "thread/setTag")!.params).toEqual({
      threadId: "t1",
      tag: "red",
    });
    // 不做乐观更新：回包之前 UI 不能显示色点，也不能为此重拉列表。
    expect(document.querySelector('[data-thread-tag="red"]')).toBeNull();
    expect(clients[0].requests.filter((r) => r.method === "thread/listAll").length).toBe(
      listCallsBefore,
    );

    act(() => release());
    await waitFor(() => {
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBeGreaterThan(listCallsBefore);
    });
  });

  it("surfaces the error and still re-lists when thread/setTag rejects", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.rejectCode["thread/setTag"] = -32011;
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    const listCallsBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;

    fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
    fireEvent.click(screen.getByRole("menuitemradio", { name: "红" }));

    await waitFor(() => expect(screen.getByText(/forced -32011/)).toBeTruthy());
    // 失败同样重拉：本地不假装成功，以服务端为权威。
    await waitFor(() => {
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBeGreaterThan(listCallsBefore);
    });
    expect(document.querySelector('[data-thread-tag="red"]')).toBeNull();
  });

  it("writes only the changed key when a tag name is edited in settings", async () => {
    state.dataSources["ui/settings/read"] = () => ({ theme: "dark", tag_names: {} });
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("tab", { name: "标签" }));
    const input = document.querySelector<HTMLInputElement>('[data-tag-name-input="red"]')!;
    fireEvent.change(input, { target: { value: "紧急" } });
    fireEvent.blur(input);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { tag_names: { red: "紧急" } },
      }),
    );
    // 只提交改动的那一个键：其余 5 色不得出现在同一请求里。
    const write = clients[0].requests.find((r) => r.method === "ui/settings/write")!;
    expect(Object.keys((write.params as { tag_names: Record<string, string> }).tag_names)).toEqual([
      "red",
    ]);
  });

  it("reflects a thread/modelChanged from another client in that thread's picker", async () => {
    render(<App />);
    await settle();
    // t1 自动选中（跟随全局默认），初始生效模型来自 seed 的 "m"。
    const trigger = () => screen.getByRole("button", { name: /模型/ });
    await waitFor(() => expect(trigger().textContent).toContain("m"));
    // 另一个客户端（如手机）改了 t1 的生效模型：桌面端必须跟着更新。
    notify("thread/modelChanged", { thread_id: "t1", model: "model-from-phone" });
    await waitFor(() => expect(trigger().textContent).toContain("model-from-phone"));
  });

  /** Defer `ui/settings/read` so a test can interleave a newer theme choice. */
  function deferRead() {
    type ReadValue = { theme?: unknown };
    let resolveRead: (v: ReadValue) => void = () => {};
    state.dataSources["ui/settings/read"] = () =>
      new Promise((resolve) => {
        resolveRead = resolve;
      });
    return async (value: ReadValue) => {
      await act(async () => resolveRead(value));
    };
  }

  it("does not let the in-flight startup read clobber a ui/settings/updated theme", async () => {
    const resolveRead = deferRead();
    render(<App />);
    await settle();
    // read 在途：先跟随一条 ui/settings/updated。
    notify("ui/settings/updated", { theme: "light" });
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("light"));
    // 迟到的权威 read 带回旧值 dark，必须被忽略。
    await resolveRead({ theme: "dark" });
    expect(document.documentElement.dataset.theme).toBe("light");
  });

  it("does not let the in-flight startup read clobber the user's theme choice", async () => {
    const resolveRead = deferRead();
    render(<App />);
    await settle();
    // read 在途：用户先在设置里选了浅色。
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("light"));
    // 迟到的权威 read 带回旧值 dark，必须被忽略。
    await resolveRead({ theme: "dark" });
    expect(document.documentElement.dataset.theme).toBe("light");
  });

  it("reverts the theme when ui/settings/write rejects", async () => {
    state.dataSources["ui/settings/write"] = () =>
      Promise.reject({ code: -32000, message: "disk full" });
    render(<App />);
    await settle();
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { theme: "light" },
      }),
    );
    // 写失败：UI 必须回退到之前的值，不能停在服务端并未接受的浅色上。
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
  });

  it("reverts to the last confirmed theme, not a stale optimistic value, when overlapping writes fail", async () => {
    // 两次写入都挂起，由测试按序决定各自的结局。
    const deferred: Array<{ reject: (e: unknown) => void }> = [];
    state.dataSources["ui/settings/write"] = () =>
      new Promise((_resolve, reject) => {
        deferred.push({ reject });
      });
    render(<App />);
    await settle();
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(screen.getByRole("button", { name: "浅色" }));
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("light"));
    fireEvent.click(screen.getByRole("button", { name: "深色" }));
    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
    await waitFor(() => expect(deferred.length).toBe(2));

    // 两次都失败，且旧的那次先回。服务端从未接受过任何一个写入，故权威值
    // 仍是 read 回来的 dark；UI 绝不能停在第二次调用时刻的乐观值 light 上。
    await act(async () => deferred[0].reject({ code: -32000, message: "first failed" }));
    await act(async () => deferred[1].reject({ code: -32000, message: "second failed" }));

    await waitFor(() => expect(document.documentElement.dataset.theme).toBe("dark"));
  });

  it("re-handshakes on a fresh client after the sidecar exits and the host restarts it", async () => {
    render(<App />);
    await settle();
    await waitFor(() => expect(clients.length).toBe(1));
    expect(clients[0].requests.some((r) => r.method === "thread/listAll")).toBe(true);

    // 宿主报告 sidecar 退出(bridge 会随即自动重启它)。App 必须建一个新客户端
    // 并重放握手,而不是让用户去重启 App。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));

    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );
  });
});

// 断线韧性:后端重启/网络闪断时 iOS 端不能只试一次就永远卡在 connecting。
// 每个用例都开假定时器,免得真的等 8s/10s 的退避。
describe("App reconnect resilience", () => {
  /** 断线(宿主报告 sidecar 退出)。 */
  const exit = () =>
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });

  /** 冲掉在途的微任务/React 更新,好让 `clients` 数组稳定下来。 */
  const flush = async () => {
    for (let i = 0; i < 3; i++) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
    }
  };

  /** 等首连接把 initialize 发出去(等价旧 suite 里的 settle)。 */
  const waitMounted = async () => {
    await flush();
    expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true);
  };

  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("schedules a reconnect after a disconnect (single shot is not enough)", async () => {
    render(<App />);
    await waitMounted();
    expect(clients.length).toBe(1);

    exit();
    // 退避尚未到点:不立刻重连(restartTimer 还没烧完)。
    expect(clients.length).toBe(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    expect(clients.length).toBe(2);
    await flush();
    expect(clients[1].requests.some((r) => r.method === "initialize")).toBe(true);
  });

  it("schedules a reconnect when the handshake itself fails", async () => {
    // 首连接握手失败（如经中继时电脑未连接）：必须退避重试，而不是停在 error。
    state.rejectCode["initialize"] = -32000;
    render(<App />);
    await flush();
    expect(clients.length).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(1));
    });
    expect(clients.length).toBe(2);
    await flush();
    expect(clients[1].requests.some((r) => r.method === "initialize")).toBe(true);
  });

  it("does not double-apply notifications after a foreground reconnect", async () => {
    render(<App />);
    await waitMounted();
    await flush();
    expect(state.notifHandlers.length).toBe(1);
    // 切回前台时 socket 已被系统掐断（半开连接）：探活会失败，于是兜底重连，
    // 这正是本用例要观察的「重建后��监听必须被摘掉」。不给答案 = 半开挂死。
    // （活着的连接现在**不**重建，见本套里的 ping 探活用例。）

    // 切后台再回前台:App 重建客户端(新 transport + 新监听)。真实环境里旧
    // transport 在未 dispose 时会继续投递同一帧,于是逐字流被应用两次——文本
    // 重复,直到 item/completed 按 id 整条替换才"收敛"。
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await flush();
    // 探活超时（FOREGROUND_PROBE_TIMEOUT_MS）之后才判超时并重建客户端。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(FOREGROUND_PROBE_TIMEOUT_MS);
    });
    await flush();
    expect(clients.length).toBe(2);
    // 旧监听必须已被注销,否则每条通知都会被应用两遍。
    expect(state.notifHandlers.length).toBe(1);

    act(() => {
      for (const cb of state.notifHandlers) {
        cb({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: "hello" } });
      }
    });
    await flush();
    expect(screen.getByText("hello")).toBeTruthy();
  });

  it("unlistens the dead client as soon as its transport exits", async () => {
    render(<App />);
    await waitMounted();
    await flush();
    expect(state.notifHandlers.length).toBe(1);

    // 断开(侧车退出)。在退避定时器到点之前,死客户端的监听就该已被摘掉:
    // 宿主随即拉起的新侧车会继续向同一事件名投递帧。
    exit();
    expect(state.notifHandlers.length).toBe(0);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    await flush();
    expect(clients.length).toBe(2);
    expect(state.notifHandlers.length).toBe(1);
  });

  it("keeps retrying with increasing delays when attempts keep failing", async () => {
    // 卡住 initialize:每个新客户端都建得起来,却永远握不上手,等价于"后端
    // 还没起来"。这样每次重连都会在退避链上再排一轮,而不是止步于一次。
    state.dataSources["initialize"] = () => new Promise(() => {});
    render(<App />);
    await flush();
    expect(clients.length).toBe(1);
    expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true);

    exit(); // attempt 0 → 500ms
    // 499ms 还不到,必须仍然只有一个客户端。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0) - 1);
    });
    expect(clients.length).toBe(1);
    // 到点:第 2 个客户端出现,但它的握手仍卡着(initialize 未 resolve),
    // 于是它达不到 connected。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(clients.length).toBe(2);

    // 第 2 次尝试同样失败:第 2 个客户端也报 exited。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    // 下一次必须按 1000ms(而不是又一次 500ms)排队。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    expect(clients.length).toBe(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(1) - nextReconnectDelay(0));
    });
    expect(clients.length).toBe(3);

    // 第 3 次也一样:2000ms 后才轮到第 4 个客户端。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(2) - 1);
    });
    expect(clients.length).toBe(3);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(clients.length).toBe(4);
  });

  it("resets the backoff after a successful handshake", async () => {
    render(<App />);
    await waitMounted(); // 第一趟握手走通:connected,attempt 归零
    expect(clients.length).toBe(1);

    // 一次断开 → 一次重连 → 再握手成功:回来后 attempt 又是 0。
    exit();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    expect(clients.length).toBe(2);
    await flush();
    expect(clients[1].requests.some((r) => r.method === "thread/listAll")).toBe(true);
    expect(screen.getByText("已连接")).toBeTruthy();

    // 成功之后的这一次断开,必须从 base(而不是被抬高过的档位)重新起算。
    exit();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0) - 1);
    });
    expect(clients.length).toBe(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(clients.length).toBe(3);
  });

  it("shows a disconnect in plain Chinese and drops it once reconnected", async () => {
    // 用户在这一场景里什么都不用做：退避重连是自动的。所以红条既要说清「发生了
    // 什么」，也不能在已经连回来之后还挂着——那会让人以为问题还在。
    render(<App />);
    await waitMounted();
    await flush();
    // 发一条消息，但服务端不回：这条请求正挂在线上时连接被换掉（dispose）。
    state.dataSources["turn/start"] = () => new Promise(() => {});
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await flush();

    exit();
    await flush();
    // 在途请求被旧客户端拒绝：这句是 `rpc client disposed` 的翻译。
    // 假定时器下 `waitFor` 不推进时间，故 flush 后直接断言。
    expect(screen.getByText(CONNECTION_DISCONNECTED_TEXT)).toBeTruthy();
    // 原始英文一个都不该露面。
    expect(screen.queryByText(/rpc client disposed/)).toBeNull();

    // 重连并握手成功后，这条提示自动收起。
    state.dataSources = {};
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    await flush();
    expect(screen.queryByText(CONNECTION_DISCONNECTED_TEXT)).toBeNull();
  });

  it("keeps a business error when the connection comes back", async () => {
    // 服务端的拒绝与连接无关：网通了也不该顺手把它抹掉。
    render(<App />);
    await waitMounted();
    await flush();
    state.rejectCode["turn/start"] = -32602;
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await flush();
    expect(screen.getByText(/forced -32602/)).toBeTruthy();

    exit();
    state.rejectCode = {};
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    await flush();
    // 握手成功（底栏回到「已连接」），但那条业务错误仍在。
    expect(screen.getByText("已连接")).toBeTruthy();
    expect(screen.getByText(/forced -32602/)).toBeTruthy();
  });

  it("re-resumes a thread after a crash even though its status was live-running", async () => {
    // 崩溃前该会话在跑（推送把状态标为 "live" running）。侧车重启后新进程对
    // 它没有内存 agent，listAll 报 idle。若不清掉那条推送状态，`seed` 不会覆盖
    // 它 → selectThread 误判"仍在跑" → 跳过 resume → 新进程里 agent 永不重建
    // → 之后发送撞 -32011 且无法自愈。这条用例钉住"重连后必须重新 resume"。
    render(<App />);
    await waitMounted();
    await flush();
    // 让 t1 进入 live-running（推送流），并把后续 listAll 改为报 idle。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({ method: "thread/status/updated", params: { thread_id: "t1", status: "running" } });
      }
    });
    state.dataSources["thread/readItems"] = () => ({ items: [] });

    // 重连之前：视图确实停在 running。
    exit();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    await flush();

    // 新客户端上必须出现 thread/resume（而不是被陈旧 running 拦住）。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0));
    });
    await flush();
    expect(
      clients[1].requests.some((r) => r.method === "thread/resume"),
    ).toBe(true);
  });

  it("reconnects on foreground wake when the connection is provably dead", async () => {
    render(<App />);
    await waitMounted();
    expect(clients.length).toBe(1);

    // 切到后台再回前台,而 socket 已死(状态 exited)。
    exit();
    expect(clients.length).toBe(1); // 退避还没到点
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    // 已判死的连接上探活必然失败（mock 在 `dead` 时直接 reject，与真实 socket
    // 一致）→ 立即兜底重连，不等退避。
    await flush();
    expect(clients.length).toBe(2);
    await flush();
    expect(clients[1].requests.some((r) => r.method === "initialize")).toBe(true);
  });

  it("forces a fresh connect+handshake on foreground while the stale flag still says connected", async () => {
    render(<App />);
    await waitMounted();
    // 首连接握手成功:`connected` 已是 true(状态栏也这么说)。
    expect(clients.length).toBe(1);
    expect(screen.getByText("已连接")).toBeTruthy();

    // iOS 场景:切后台期间 socket 被系统静默掐断,却没有 close/exited 事件,
    // 于是 `connected` 一直停在 true。回到前台时不能信这个陈旧标志——判活的
    // 唯一依据是**真的发一次请求**。半开连接不会回包，探活超时后必须重建
    // 客户端并重放一整趟握手。（`pingAnswers` 保持默认的 "hang" = 半开。）
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    // 探活以 FOREGROUND_PROBE_TIMEOUT_MS 为上限：到点前一个客户端都不新建。
    await flush();
    expect(clients.length).toBe(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(FOREGROUND_PROBE_TIMEOUT_MS);
    });

    // 超时 → 新客户端出现（不等退避），并对它重放一整趟握手。
    expect(clients.length).toBe(2);
    await flush();
    expect(clients[1].requests.filter((r) => r.method === "initialize").length).toBe(1);
  });
});

describe("App multi-slot wiring", () => {
  /**
   * 全局只读（`build/info` / `flags/list`）必须落在**本地**槽位。
   *
   * 这里直接对注册表断言而不是经 `App`：测试里的 fake transport 不区分槽位，
   * 经 App 断言只能证明「问了一次」，证明不了「问的是哪一条连接」——而后者
   * 正是本用例要钉住的东西（spec §5.2：问远端会得到那台机器的答案）。
   */
  it("reads build kind and flags from the local slot, never a remote one", async () => {
    const { ClientRegistry } = await import("./lib/clientRegistry");
    const registry = new ClientRegistry<{ dispose: () => void; name: string }>();
    const local = { name: "local", dispose: () => {} };
    const remote = { name: "remote", dispose: () => {} };
    registry.put("local", local);
    registry.put("proj-foo", remote);
    // 用户正看着远端项目：活动槽位是远端，但全局只读仍须走本地。
    registry.setActive("proj-foo");
    expect(registry.current()).toBe(remote);
    expect(registry.forGlobalReads()).toBe(local);
  });

  it("reconnects every connected slot on foreground, not just the active one", async () => {
    const { ClientRegistry } = await import("./lib/clientRegistry");
    const registry = new ClientRegistry<{ dispose: () => void }>();
    registry.put("local", { dispose: () => {} });
    registry.put("proj-foo", { dispose: () => {} });
    // 前台唤醒的遍历依据就是这个列表：漏掉哪个槽位，哪个项目就永久半死。
    expect(registry.keys().sort()).toEqual(["local", "proj-foo"]);
  });
});

describe("App iOS first-launch pairing", () => {
  const IPHONE_UA =
    "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

  it("shows the pairing screen on iOS with no persisted config (never a dead-end transport)", () => {
    state.platformUa = IPHONE_UA;
    render(<App />);

    // 死路的定义就是「没有配置还去建 transport」：iOS 上那会落到 tauriTransport。
    expect(clients.length).toBe(0);
    expect(screen.getByRole("form", { name: "配对" })).toBeTruthy();
    expect(screen.getByLabelText("服务器地址")).toBeTruthy();
    expect(screen.getByLabelText("配对码")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "设置" })).toBeNull();
  });

  it("keeps the desktop app on the main view even with the same phone UA absent", () => {
    // 平台分支必须只认 iOS：桌面（UA 为空）照旧走握手，配对表单不出现。
    render(<App />);
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
    expect(clients.length).toBe(1);
  });

  it("goes straight to the main app on iOS once a config is persisted", async () => {
    state.platformUa = IPHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    render(<App />);

    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true));
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
  });

  it("pairs over the relay by redeeming on a frame, then connects", async () => {
    state.platformUa = IPHONE_UA;
    // The relay URL (?session=) cannot carry ?pair= (the relay forwards frames
    // but not the upgrade query), so the app must open a tokenless ws to the
    // relay and redeem via initialize -> pair/redeem. This fake speaks that
    // protocol and records the URL + frames so the test can assert the path.
    const opened: string[] = [];
    const frames: Array<{ id?: number; method?: string; params?: unknown }> = [];
    class FakeSocket {
      onopen: (() => void) | null = null;
      onmessage: ((e: { data: unknown }) => void) | null = null;
      onclose: ((e: { code: number }) => void) | null = null;
      onerror: unknown = null;
      constructor(readonly url: string) {
        opened.push(url);
        queueMicrotask(() => this.onopen?.());
      }
      send(raw: string) {
        const frame = JSON.parse(raw) as { id?: number; method?: string; params?: unknown };
        frames.push(frame);
        if (frame.id === 1) {
          queueMicrotask(() =>
            this.onmessage?.({
              data: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }),
            }),
          );
        } else if (frame.id === 2) {
          queueMicrotask(() =>
            this.onmessage?.({
              data: JSON.stringify({
                jsonrpc: "2.0",
                id: 2,
                result: { device_id: "dev-1", token: "yia_new", scope: "control" },
              }),
            }),
          );
        }
      }
      close() {}
    }
    vi.stubGlobal("WebSocket", FakeSocket);
    try {
      render(<App />);
      fireEvent.change(screen.getByLabelText("服务器地址"), {
        target: { value: "wss://relay.test/ws?session=s1" },
      });
      fireEvent.change(screen.getByLabelText("配对码"), { target: { value: "ABCD-EFGH" } });
      fireEvent.click(screen.getByRole("button", { name: "配对" }));

      // The pairing socket is the relay URL **without** a ?pair= query.
      await waitFor(() => expect(opened.length).toBeGreaterThan(0));
      expect(opened[0]).toBe("wss://relay.test/ws?session=s1");
      // It redeemed on a frame, in order.
      expect(frames.map((f) => f.method)).toEqual(["initialize", "pair/redeem"]);
      expect((frames[1].params as { code: string }).code).toBe("ABCD-EFGH");

      // After persisting, App must rebuild the transport (version bump) and
      // start handshaking, not wait for a restart.
      await waitFor(() =>
        expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
      );
      const persisted = JSON.parse(localStorage.getItem("yi-agent.remote")!);
      // scope 也落盘：旁支必须知道本设备是 Observe 还是 Control，而配对那一刻
      // 服务端已经把这个答案给了我们（这个 fixture 回的是 "control"）。
      expect(persisted).toEqual({
        url: "wss://relay.test/ws?session=s1",
        token: "yia_new",
        scope: "control",
      });
      expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("reports a failed redemption without persisting a config", async () => {
    state.platformUa = IPHONE_UA;
    render(<App />);
    fireEvent.change(screen.getByLabelText("服务器地址"), {
      target: { value: "wss://relay.test/ws" },
    });
    fireEvent.change(screen.getByLabelText("配对码"), { target: { value: "BAD-CODE" } });

    // 兑换必然失败（下面没有可用的 WebSocket）——重点是不能把界面留在"配对中"。
    fireEvent.click(screen.getByRole("button", { name: "配对" }));

    await waitFor(() => expect(screen.getByRole("button", { name: "配对" })).toBeTruthy());
    expect(screen.getByRole("alert")).toBeTruthy();
    expect(localStorage.getItem("yi-agent.remote")).toBeNull();
    expect(clients.length).toBe(0);
  });
});

describe("App mobile repair path", () => {
  const IPHONE_UA =
    "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
  const RELAY = "wss://relay.test/ws?session=abc";

  /** 冲掉在途的微任务/React 更新。 */
  const settle = async () => {
    for (let i = 0; i < 3; i++) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
    }
  };

  /**
   * 已配对但连不上的手机。
   *
   * 必须悬停 initialize：否则 mock 的握手会立即成功、status 变成 connected，
   * `offline` 为 false，状态栏入口本就不该出现——用例会因错误的原因失败。
   */
  const pairedPhone = () => {
    state.platformUa = IPHONE_UA;
    localStorage.setItem("yi-agent.remote", JSON.stringify({ url: RELAY, token: "yia_tok" }));
    state.dataSources["initialize"] = () => new Promise(() => {});
  };

  // 本套用 `vi.advanceTimersByTimeAsync` 推进 React 更新，必须有假定时器。
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows a re-pair entry in the status bar while offline", async () => {
    pairedPhone();
    render(<App />);
    await settle();
    // 假定时器下 findBy* 的轮询不会自行推进，故 settle 后直接断言。
    expect(screen.getByRole("button", { name: "重新配对" })).toBeTruthy();
  });

  it("opens the pairing screen prefilled with the persisted url", async () => {
    pairedPhone();
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "重新配对" }));

    expect(screen.getByRole("form", { name: "配对" })).toBeTruthy();
    expect((screen.getByLabelText("服务器地址") as HTMLInputElement).value).toBe(RELAY);
  });

  it("returns to the main view without clearing the persisted config", async () => {
    pairedPhone();
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "重新配对" }));
    fireEvent.click(screen.getByRole("button", { name: "返回" }));

    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
    // 非破坏性：返回不清配置（默认清零发生在配对成功那一刻，不是这里）。
    expect(localStorage.getItem("yi-agent.remote")).not.toBeNull();
    expect(clients.length).toBe(1);
  });

  it("rebuilds the connection after a successful re-pair", async () => {
    pairedPhone();
    const opened: string[] = [];
    class FakeSocket {
      onopen: (() => void) | null = null;
      onmessage: ((e: { data: unknown }) => void) | null = null;
      onclose: ((e: { code: number }) => void) | null = null;
      onerror: unknown = null;
      constructor(readonly url: string) {
        opened.push(url);
        queueMicrotask(() => this.onopen?.());
      }
      send(raw: string) {
        const frame = JSON.parse(raw) as { id?: number };
        if (frame.id === 1) {
          queueMicrotask(() =>
            this.onmessage?.({ data: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) }),
          );
        } else if (frame.id === 2) {
          queueMicrotask(() =>
            this.onmessage?.({
              data: JSON.stringify({
                jsonrpc: "2.0",
                id: 2,
                result: { device_id: "dev-2", token: "yia_new", scope: "control" },
              }),
            }),
          );
        }
      }
      close() {}
    }
    vi.stubGlobal("WebSocket", FakeSocket);
    try {
      render(<App />);
      await settle();
      expect(clients.length).toBe(1);
      fireEvent.click(screen.getByRole("button", { name: "重新配对" }));
      fireEvent.change(screen.getByLabelText("配对码"), { target: { value: "ABCD-EFGH" } });
      fireEvent.click(screen.getByRole("button", { name: "配对" }));

      // 重配成功后必须真的重建连接：inited 守卫已放开，新 client 重新握手。
      // 假定时器下 waitFor 不推进时间，故用 settle 冲掉微任务后再断言。
      await settle();
      expect(clients.length).toBe(2);
      expect(clients[1].requests.some((r) => r.method === "initialize")).toBe(true);
      expect(opened[0]).toBe(RELAY);
      expect(JSON.parse(localStorage.getItem("yi-agent.remote")!).token).toBe("yia_new");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("opens the pairing screen automatically when the server rejects the token", async () => {
    pairedPhone();
    render(<App />);
    await settle();
    // 服务端以 4401 明确拒绝这个 token（ws.rs 的 close_unauthorized）：
    // 重试无意义，直接送上重配界面并说明原因。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 4401 });
    });
    expect(screen.getByRole("form", { name: "配对" })).toBeTruthy();
    expect(screen.getByText(REPAIR_REMOVED_TEXT)).toBeTruthy();
  });

  it("leaves an ordinary disconnect to the backoff loop (no repair screen)", async () => {
    pairedPhone();
    render(<App />);
    await settle();
    // 普通断线（1006 等）：这是"网络抖了一下"，必须继续退避重连，不弹重配。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1006 });
    });
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
  });

  it("does not re-open after the user dismisses an automatic offer", async () => {
    pairedPhone();
    render(<App />);
    await settle();
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 4401 });
    });
    expect(screen.getByRole("form", { name: "配对" })).toBeTruthy();

    // 用户明确「返回」：后台退避重连会再次撞上 4401，但不得把他弹回去——
    // 否则「返回」形同虚设（每轮重连都撤销一次用户的决定）。
    fireEvent.click(screen.getByRole("button", { name: "返回" }));
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(nextReconnectDelay(0) + 1);
    });
    await settle();
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 4401 });
    });
    expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
  });

  it("re-arms the automatic offer after a successful connection", async () => {
    pairedPhone();
    // 先让握手真的成功一次（status -> connected），这会把自动提示重新武装。
    state.dataSources = {};
    render(<App />);
    await settle();
    // 假定时器下 waitFor 不推进时间，settle 后直接断言。
    expect(clients[0].requests.some((r) => r.method === "thread/listAll")).toBe(true);

    // 连接成功后凭据才失效（例如桌面撤销了这台设备）：此时应当自动提示。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 4401 });
    });
    expect(screen.getByRole("form", { name: "配对" })).toBeTruthy();
  });

  it("never offers the entry on the desktop", async () => {
    render(<App />);
    await settle();
    expect(screen.queryByRole("button", { name: "重新配对" })).toBeNull();
  });

  it.each(["resolve", "reject"] as const)(
    "A16 late %s after repair return keeps the old client",
    async (outcome) => {
      pairedPhone();
      const originalRaw = localStorage.getItem("yi-agent.remote")!;
      let reply: (() => void) | null = null;
      class FakeSocket {
        onopen: (() => void) | null = null;
        onmessage: ((e: { data: unknown }) => void) | null = null;
        onclose: ((e: { code: number }) => void) | null = null;
        onerror: unknown = null;
        constructor() {
          queueMicrotask(() => this.onopen?.());
        }
        send(raw: string) {
          const frame = JSON.parse(raw) as { id?: number; method?: string };
          if (frame.method === "initialize") {
            queueMicrotask(() =>
              this.onmessage?.({
                data: JSON.stringify({ jsonrpc: "2.0", id: frame.id, result: {} }),
              }),
            );
          } else if (frame.method === "pair/redeem") {
            reply = () =>
              this.onmessage?.({
                data: JSON.stringify(
                  outcome === "resolve"
                    ? {
                        jsonrpc: "2.0",
                        id: frame.id,
                        result: { device_id: "dev-2", token: "yia_late", scope: "control" },
                      }
                    : {
                        jsonrpc: "2.0",
                        id: frame.id,
                        error: { code: -32001, message: "invalid or expired pairing code" },
                      },
                ),
              });
          }
        }
        close() {}
      }
      vi.stubGlobal("WebSocket", FakeSocket);
      try {
        render(<App />);
        await settle();
        expect(clients.length).toBe(1);
        fireEvent.click(screen.getByRole("button", { name: "重新配对" }));
        fireEvent.change(screen.getByLabelText("配对码"), {
          target: { value: "ABCD-EFGH" },
        });
        fireEvent.click(screen.getByRole("button", { name: "配对" }));
        await settle();
        expect(reply).toBeTypeOf("function");
        expect(screen.getByRole("status", { name: "配对进度" })).toBeTruthy();

        fireEvent.click(screen.getByRole("button", { name: "返回" }));
        await settle();
        act(() => {
          reply!();
        });
        await settle();

        expect(localStorage.getItem("yi-agent.remote")).toBe(originalRaw);
        expect(clients.length).toBe(1);
        expect(screen.queryByRole("form", { name: "配对" })).toBeNull();
        expect(screen.queryByText("app render failed")).toBeNull();
      } finally {
        cleanup();
        vi.unstubAllGlobals();
      }
    },
  );

  it("A13 invalid code while still on the repair page keeps the old config", async () => {
    pairedPhone();
    const originalRaw = localStorage.getItem("yi-agent.remote")!;
    class FakeSocket {
      onopen: (() => void) | null = null;
      onmessage: ((e: { data: unknown }) => void) | null = null;
      onclose: ((e: { code: number }) => void) | null = null;
      onerror: unknown = null;
      constructor() {
        queueMicrotask(() => this.onopen?.());
      }
      send(raw: string) {
        const frame = JSON.parse(raw) as { id?: number; method?: string };
        if (frame.method === "initialize") {
          queueMicrotask(() =>
            this.onmessage?.({
              data: JSON.stringify({ jsonrpc: "2.0", id: frame.id, result: {} }),
            }),
          );
        } else if (frame.method === "pair/redeem") {
          queueMicrotask(() =>
            this.onmessage?.({
              data: JSON.stringify({
                jsonrpc: "2.0",
                id: frame.id,
                error: { code: -32001, message: "invalid or expired pairing code" },
              }),
            }),
          );
        }
      }
      close() {}
    }
    vi.stubGlobal("WebSocket", FakeSocket);
    try {
      render(<App />);
      await settle();
      fireEvent.click(screen.getByRole("button", { name: "重新配对" }));
      fireEvent.change(screen.getByLabelText("配对码"), {
        target: { value: "BAD-CODE" },
      });
      fireEvent.click(screen.getByRole("button", { name: "配对" }));
      await settle();
      await settle();

      expect(screen.getByRole("alert").textContent).toBe(
        "配对码无效或已过期，请在桌面重新生成",
      );
      expect(screen.queryByRole("status", { name: "配对进度" })).toBeNull();
      expect(localStorage.getItem("yi-agent.remote")).toBe(originalRaw);
      expect(clients.length).toBe(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("drops A's sessions from memory after re-pairing to B", async () => {
    class FakeSocket {
      onopen: (() => void) | null = null;
      onmessage: ((e: { data: unknown }) => void) | null = null;
      onclose: ((e: { code: number }) => void) | null = null;
      onerror: unknown = null;
      constructor(readonly url: string) {
        queueMicrotask(() => this.onopen?.());
      }
      send(raw: string) {
        const frame = JSON.parse(raw) as { id?: number };
        // `redeemPairCodeViaRelay` 的握手是两帧：
        //   1) 连上后发 id=1 `initialize`，收到回包才发 id=2 `pair/redeem`。
        // 少回 id=1 的话兑换会一直等到 15s 超时，用例以「配对超时」失败。
        if (frame.id === 1) {
          queueMicrotask(() =>
            this.onmessage?.({ data: JSON.stringify({ jsonrpc: "2.0", id: 1, result: {} }) }),
          );
        } else if (frame.id === 2) {
          queueMicrotask(() =>
            this.onmessage?.({
              data: JSON.stringify({
                jsonrpc: "2.0",
                id: 2,
                result: { device_id: "dev-2", token: "yia_new", scope: "control" },
              }),
            }),
          );
        }
      }
      close() {}
    }

    // A：已配对的手机 + 一条有内容的会话 `a1`（打开过 ⇒ 进了 warm）。
    state.platformUa = IPHONE_UA;
    localStorage.setItem("yi-agent.remote", JSON.stringify({ url: RELAY, token: "yia_tok" }));
    state.threads = [{ thread_id: "a1", title: "from-A", permission_mode: "normal" as const }];
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "a1", savedAt: 1, lastServerItemId: "x",
      items: [{ type: "agentMessage", id: "x", text: "A content" }],
      trimmed: false, bytes: 9,
    });

    // jsdom 没有 indexedDB，`cacheScope` 的真实清理是 no-op；而本文件的
    // `createContentStore` 被替换成了每个用例一份的内存库。两者必须接上，
    // 否则「盘上属于 A 的内容被清掉」这一条在本环境里永远观测不到（不是实现
    // 有 bug，而是测试替身与真实副作用脱钩）。`__setClearThreadContent` 正是
    // 为这种场景留的注入点。
    __setClearThreadContent(async () => {
      for (const k of await contentStore.current!.keys()) {
        await contentStore.current!.delete(k);
      }
    });

    vi.stubGlobal("WebSocket", FakeSocket);
    try {
      render(<App />);
      await settle();
      expect(screen.getByText("from-A")).toBeTruthy();
      expect(screen.getByText("A content")).toBeTruthy();

      // B 上**同一个 thread_id** 是另一台机器的另一条会话（还是空的）。
      // 这正是用户报的「换电脑后看到上一台的会话内容」：id 相同，`store` 里
      // 那条 A 的视图若没被清，`selectThread` 会因 `warm` 命中而早退，
      // 既不 resume 也不换内容，屏上就是 A 的旧对话。
      state.threads = [{ thread_id: "a1", title: "from-B", permission_mode: "normal" as const }];
      const URL_B = "wss://relay-b.test/ws?session=def";

      // 连接正常时「重新配对」按钮不出现，靠服务端 4401 拉起重配界面
      // （与 "re-arms the automatic offer after a successful connection" 同一条
      // 路径），正是「A 撤销了这台设备、用户改连 B」的真实情形。
      act(() => {
        for (const cb of state.statusHandlers) cb({ state: "exited", code: 4401 });
      });
      await settle();
      fireEvent.change(screen.getByLabelText("服务器地址"), { target: { value: URL_B } });
      fireEvent.change(screen.getByLabelText("配对码"), { target: { value: "ABCD-EFGH" } });
      fireEvent.click(screen.getByRole("button", { name: "配对" }));
      await settle();
      await settle();

      // 换服成功后 `resetCacheScope` 会按规格清掉持久化的展开集合（远端客户端
      // 切换服务端 URL 即清缓存），所以侧栏此刻回到「默认收起」——这里顺带钉住
      // 这条规格行为，否则下面的展开点击会变成静默 no-op。本用例关心的是 A 的
      // 会话内容是否离场，与折叠状态无关：先把 /w 展开，再看 B 的列表。
      const wsHeader = document.querySelector('[data-ws-header="/w"]');
      expect(wsHeader).not.toBeNull();
      const expandCaret = wsHeader!.querySelector<HTMLElement>(
        '[aria-label="Expand"]',
      );
      expect(expandCaret).not.toBeNull();
      fireEvent.click(expandCaret!);
      await settle();

      // 标题换成了 B 的（列表来自新服务端）。
      expect(screen.getByText("from-B")).toBeTruthy();
      // **A 的内容必须离场**：这条是本用例的核心。`warm` 不清则 a1 被判
      // 「已 resume 过」，早退分支留下 A 的对话在屏上。
      expect(screen.queryByText("A content")).toBeNull();
      // 且必须真的对 a1 重新读一次尾部：新服务端上的 a1 是另一条会话，冷开走
      // `thread/readItems`（第二阶段不再 resume）。warm 若没被清，这次冷开会因
      // 「已 resume 过」而早退，A 的对话就留在屏上——本断言钉住它确实被重新打开。
      const latest = clients[clients.length - 1];
      expect(
        latest.requests.some(
          (r: { method: string; params: unknown }) =>
            r.method === "thread/readItems" &&
            (r.params as { threadId: string }).threadId === "a1",
        ),
      ).toBe(true);
      // 盘上属于 A 的内容也必须没了（resetCacheScope 的异步段清 IndexedDB）。
      expect(await contentStore.current!.keys()).not.toContain("a1");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});

describe("deleting a thread that still runs subagents", () => {
  const deleteButton = () => screen.getByRole("button", { name: /delete thread/i });

  /** Reveal the sidebar row's controls, then click its Delete button. */
  async function clickDelete() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );
    const row = screen.getByText("one");
    fireEvent.mouseEnter(row.closest("[data-thread-id]") ?? row);
    fireEvent.click(deleteButton());
  }

  it("asks the user first, and re-sends with force only after they agree", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.dataSources["thread/delete"] = () => ({
      status: "needs_confirmation",
      active_children: 2,
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      await clickDelete();

      // The backend refused; the UI must have asked, quoting how many are live.
      await waitFor(() => expect(confirm).toHaveBeenCalled());
      expect(String(confirm.mock.calls[0][0])).toContain("2");

      // Once agreed, the same delete is re-issued with force — nothing else.
      await waitFor(() =>
        expect(clients[0].requests).toContainEqual({
          method: "thread/delete",
          params: { threadId: "t1", force: true },
        }),
      );
    } finally {
      confirm.mockRestore();
    }
  });

  it("leaves the thread alone when the user declines", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.dataSources["thread/delete"] = () => ({
      status: "needs_confirmation",
      active_children: 1,
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    try {
      await clickDelete();

      await waitFor(() => expect(confirm).toHaveBeenCalled());
      // Declined: never force, and the thread is still listed.
      expect(clients[0].requests).not.toContainEqual({
        method: "thread/delete",
        params: { threadId: "t1", force: true },
      });
      expect(screen.getByText("one")).toBeTruthy();
    } finally {
      confirm.mockRestore();
    }
  });

  it("把 worktree 将被删除写进确认框（即便没有子代理）", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    // active_children 为 0：这一回要求确认的是 worktree，而非子代理。
    state.dataSources["thread/delete"] = () => ({
      status: "needs_confirmation",
      active_children: 0,
      worktree: {
        path: "/proj/.worktrees/kanban/card-1",
        action: "remove",
        reason: "worktree 有未提交改动，确认后将永久丢弃",
      },
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    try {
      await clickDelete();

      await waitFor(() => expect(confirm).toHaveBeenCalled());
      const message = String(confirm.mock.calls[0][0]);
      // 用户必须看见：删的是哪个目录、为什么、以及不可逆。
      expect(message).toContain("/proj/.worktrees/kanban/card-1");
      expect(message).toContain("永久丢弃");
      expect(message).toContain("继续？");

      // 同意后照旧以 force 重发。
      await waitFor(() =>
        expect(clients[0].requests).toContainEqual({
          method: "thread/delete",
          params: { threadId: "t1", force: true },
        }),
      );
    } finally {
      confirm.mockRestore();
    }
  });

  it("worktree 将被保留时如实告知，且不谎称删除", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.dataSources["thread/delete"] = () => ({
      status: "needs_confirmation",
      active_children: 0,
      worktree: {
        path: "/proj/not-a-worktree",
        action: "keep",
        reason: "cwd 不是本项目登记在册的看板 worktree，拒绝删除",
      },
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(false);
    try {
      await clickDelete();

      await waitFor(() => expect(confirm).toHaveBeenCalled());
      const message = String(confirm.mock.calls[0][0]);
      // 必须说"保留"，且绝不能反过来说"将一并删除"。
      expect(message).toContain("将保留");
      expect(message).not.toContain("将一并删除");
      expect(message).toContain("继续？");
    } finally {
      confirm.mockRestore();
    }
  });

  it("同意后 worktree 删除失败时弹窗告知，不让目录无声成为孤儿", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.dataSources["thread/delete"] = (p: any) =>
      p?.force
        ? {
            worktree: {
              action: "remove",
              removed: false,
              path: "/proj/.worktrees/kanban/card-1",
              reason: "fatal: cannot remove a locked working tree",
            },
          }
        : {
            status: "needs_confirmation",
            active_children: 0,
            worktree: {
              path: "/proj/.worktrees/kanban/card-1",
              action: "remove",
              reason: "worktree 有未提交改动，确认后将永久丢弃",
            },
          };
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const alert = vi.spyOn(window, "alert").mockImplementation(() => {});
    try {
      await clickDelete();

      await waitFor(() => expect(alert).toHaveBeenCalled());
      const message = String(alert.mock.calls[0][0]);
      // 会话已被删除、无法在应用内重删，必须当场把残留路径与原因讲清楚。
      expect(message).toContain("/proj/.worktrees/kanban/card-1");
      expect(message).toContain("fatal: cannot remove a locked working tree");

      // 确认后照旧以 force 重发。
      expect(clients[0].requests).toContainEqual({
        method: "thread/delete",
        params: { threadId: "t1", force: true },
      });
    } finally {
      alert.mockRestore();
      confirm.mockRestore();
    }
  });

  it("无需确认的静默删除若 worktree 删除失败，也弹窗告知", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.dataSources["thread/delete"] = () => ({
      worktree: {
        action: "remove",
        removed: false,
        path: "/proj/.worktrees/kanban/card-1",
        reason: "boom",
      },
    });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const alert = vi.spyOn(window, "alert").mockImplementation(() => {});
    try {
      await clickDelete();

      await waitFor(() => expect(alert).toHaveBeenCalled());
      expect(String(alert.mock.calls[0][0])).toContain("/proj/.worktrees/kanban/card-1");
      // 后端没要求确认，就不该多问一句。
      expect(confirm).not.toHaveBeenCalled();
    } finally {
      alert.mockRestore();
      confirm.mockRestore();
    }
  });

  it("worktree 正常删除时不弹多余提示", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    state.dataSources["thread/delete"] = (p: any) =>
      p?.force ? {} : { status: "needs_confirmation", active_children: 1 };
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    const alert = vi.spyOn(window, "alert").mockImplementation(() => {});
    try {
      await clickDelete();

      await waitFor(() =>
        expect(clients[0].requests).toContainEqual({
          method: "thread/delete",
          params: { threadId: "t1", force: true },
        }),
      );
      expect(alert).not.toHaveBeenCalled();
    } finally {
      alert.mockRestore();
      confirm.mockRestore();
    }
  });
});

describe("App remote subscription wiring (S2)", () => {
  /** Persist a relay binding, which is what makes `isRemoteClient()` true. */
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  it("subscribes to a thread when a remote client selects it", async () => {
    asRemote();
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/subscribe")).toBe(true),
    );
    const sub = clients[0].requests.find((r) => r.method === "thread/subscribe");
    // The window holds the selected thread; that is the whole warm set.
    expect((sub?.params as { threadIds: string[] }).threadIds).toContain("t1");
  });

  it("never subscribes on the desktop build", async () => {
    render(<App />); // no persisted config → desktop, even with a phone UA absent
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(clients[0].requests.some((r) => r.method === "thread/subscribe")).toBe(false);
    expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(false);
  });

  it("does not interrupt a running thread on the desktop build", async () => {
    // 桌面端过去没有这层保护（它被 `isRemoteClient()` 关在远端分支里）：点开
    // 一张正在跑的看板卡会话就会 resume，而 resume 会先中断在跑的 turn。这条
    // 用例把「看一眼 = 只读」钉死为**两种客户端共有**的不变量。
    state.listStatus = "running";
    state.dataSources["thread/readItems"] = () => ({ items: [] });
    render(<App />); // no persisted config → desktop

    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) =>
            r.method === "thread/readItems" &&
            (r.params as { threadId: string }).threadId === "t1",
        ),
      ).toBe(true),
    );
    // The defining property: looking at a running thread never resumes it.
    expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(0);
    // Desktop still never subscribes; that stays remote-only.
    expect(clients[0].requests.some((r) => r.method === "thread/subscribe")).toBe(false);
  });

  it("hydrates the mode chip when the desktop opens a running thread", async () => {
    // 回归：本卡把「运行中→只读 readItems」提为两种客户端共有后，桌面端点开一个
    // 运行中的会话不再 resume，而 mode 过去只由 resume 回包/推送写入——于是 chip
    // 停在未知（"Mode"、禁用）。清单快照本就带 permission_mode，这里钉住它必须在
    // 这条路径上补上。卡会话跑 YOLO，桌面端点开时必须看得见 YOLO。
    state.listStatus = "running";
    state.mode = "yolo";
    state.dataSources["thread/readItems"] = () => ({ items: [] });
    render(<App />); // no persisted config → desktop

    await waitFor(() => expect(modeTrigger().textContent).toContain("YOLO"));
    // 仍然不打断：running 会话不 resume。
    expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(0);
  });

  it("still resumes a cold idle thread on the desktop build", async () => {
    // 回归护栏：把「运行中才只读」这条边钉住。若有人把 running 判断写错成
    // 「一律不 resume」，冷会话就再也合不进服务端历史（resume 是它唯一的就绪
    // 途径，turn/start 对冷会话返回 -32011）。
    render(<App />); // listStatus 默认 idle
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(false);
  });

  it("catches a cold running thread up with readItems instead of resume", async () => {
    asRemote();
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    // Every seeded thread reports running: a passive look must not interrupt it.
    state.listStatus = "running";
    // 补齐读能带 `afterItemId` 时才有差量可拉；这里模拟「没有可用游标」（服务端
    // 退化成有界尾部窗口）并回 `hasOlder: true`。
    state.dataSources["thread/readItems"] = (params) =>
      (params as { afterItemId?: string }).afterItemId
        ? { items: [] }
        : {
            items: [{ type: "agentMessage" as const, id: "i-tail", text: "tail window" }],
            hasOlder: true,
            oldestItemId: "i-tail",
          };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/subscribe")).toBe(true),
    );

    fireEvent.click(screen.getByText("two")); // 冷 + running → readItems，不 resume

    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) =>
            r.method === "thread/readItems" &&
            (r.params as { threadId: string }).threadId === "t2",
        ),
      ).toBe(true),
    );
    // The defining property: looking at a running thread never resumes it.
    expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(0);
    // 运行态补齐同样有界：没有可用游标时必须退化成有界尾部窗口（limit 10），
    // 而不是让服务端把整段历史经 relay 重发。
    const viewed = clients[0].requests.filter(
      (r) =>
        r.method === "thread/readItems" &&
        (r.params as { threadId: string }).threadId === "t2",
    );
    // 手机端的有界尾部读一律要摘要（大 toolCall 不随首屏过中继）。
    expect(viewed[0]!.params).toEqual({ threadId: "t2", limit: 10, compactToolCalls: true });
    // 尾部窗口回了 hasOlder：分页状态必须跟着这次回包重建，上翻入口才出得来。
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "加载更早消息" })).toBeTruthy(),
    );
  });
});

// 手机端布局：桌面是两列常驻，390pt 的屏幕上聊天区会被挤到看不清。手机把会话
// 侧栏改成抽屉（默认收起、选中即收），并隐藏子 agent 栏；桌面 build 完全不变。
describe("App mobile layout (phone client)", () => {
  /** 已配对的手机：配对决定传输，UA 决定布局（见 `useIsMobile`）。 */
  const asRemote = () => {
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
  };

  it("keeps the session drawer closed until the toggle opens it", async () => {
    asRemote();
    const { container } = render(<App />);
    // 首次渲染即带抽屉按钮（auto-select 尚未跑完时也已经能开抽屉）。
    await waitFor(() => expect(screen.getByLabelText("会话列表")).toBeTruthy());
    const sidebar = container.querySelector(".app-sidebar")!;
    expect(sidebar).not.toBeNull();
    expect(sidebar.className).not.toContain("sidebar-open");

    fireEvent.click(screen.getByLabelText("会话列表"));
    expect(container.querySelector(".app-sidebar")!.className).toContain("sidebar-open");

    // 点背板收起。
    fireEvent.click(container.querySelector(".app-sidebar-backdrop")!);
    expect(container.querySelector(".app-sidebar")!.className).not.toContain("sidebar-open");
  });

  it("closes the drawer once a thread is selected", async () => {
    asRemote();
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByLabelText("会话列表")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("会话列表"));
    expect(container.querySelector(".app-sidebar")!.className).toContain("sidebar-open");

    fireEvent.click(await screen.findByText("one")); // 选中 t1
    expect(container.querySelector(".app-sidebar")!.className).not.toContain("sidebar-open");
  });

  it("leaves the desktop layout untouched", async () => {
    render(<App />); // 无持久化配置 → 桌面
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    expect(screen.queryByLabelText("会话列表")).toBeNull();
  });

  it("floats the toggle over the chat column instead of a fixed rail", async () => {
    asRemote();
    render(<App />);
    const toggle = await screen.findByLabelText("会话列表");
    // 浮在主列内（.app-main），而不是一条 in-flow、通栏高的竖条列。
    expect(toggle.closest(".app-main")).not.toBeNull();
    expect(toggle.className).toContain("absolute");
    // 手机端唯一会话入口：44px 触控目标（Apple HIG）不能丢。
    expect(toggle.className).toContain("size-11");
    // 菜单按钮不带衬底色块，直接透明浮在正文背景上。
    expect(toggle.className).not.toMatch(/\bbg-/);
    // 收起态：抽屉未打开时按钮必须报 aria-expanded="false"。
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
  });
});

// 打开抽屉时顺手静默对账一次列表。
//
// 手机端的会话列表默认收在抽屉里，其它端新建/删除/改名会话时它不会自己刷新
// （见 `docs/superpowers/specs/2026-11-28-ios-thread-list-sync-design.md` §3.4）。
// 打开抽屉是用户表达「我要看列表」的最强信号，此刻拉一次是零成本的兜底。
// 只在已连接时拉：未连接时 `refreshThreads` 也发不出去，但别白开一次请求路径。
describe("App mobile sidebar drawer refreshes the list", () => {
  /** 已配对的手机：配对决定传输，UA 决定布局。 */
  const asRemote = () => {
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
  };

  const listCalls = () => clients[0].requests.filter((r) => r.method === "thread/listAll").length;

  it("opens mobile sidebar on a connected client and re-lists threads", async () => {
    asRemote();
    const { container } = render(<App />);
    // 先等握手真的走通：`status` 停在 `connected` 是这次刷新的前提。
    await waitFor(() =>
      expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"),
    );
    const before = listCalls();

    fireEvent.click(screen.getByLabelText("会话列表"));

    expect(container.querySelector(".app-sidebar")!.className).toContain("sidebar-open");
    await waitFor(() => expect(listCalls()).toBe(before + 1));
  });

  it("opens mobile sidebar while offline without re-listing threads", async () => {
    asRemote();
    // 悬停 `initialize`：握手永远走不到 `connected`，等价「已配对但连不上」。
    state.dataSources["initialize"] = () => new Promise(() => {});
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByLabelText("会话列表")).toBeTruthy());
    // 没连上的连接连首屏那次 `thread/listAll` 都没发过。
    expect(listCalls()).toBe(0);

    fireEvent.click(screen.getByLabelText("会话列表"));
    expect(container.querySelector(".app-sidebar")!.className).toContain("sidebar-open");

    // 给在途的微任务/请求一拍时间：若实现漏了连接判断，这里会多出一条。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(listCalls()).toBe(0);
  });
});


// 中继路径的关键接缝：全 session 只有**一条**电脑侧桥接连接被所有手机共享。
// app-server 换进程后桥接重连会换成新 `ws-<uuid>`（`initialized=false`），而
// 手机的 socket 挂在中继上从未断开、不会自己重发 `initialize`，于是切 session
// 撞上 `-32010`。修法落在 `RpcClient.request`（收到 `-32010` 先重新握手再重发），
// 本套用例钉死 App 侧把「重新握手」正确注入了**当前**客户端。
describe("relay handshake recovery wiring", () => {
  /** A raw (no-auto-recovery) request fn that records what the hook replays. */
  const recorder = () => {
    const calls: Array<{ method: string; params: unknown }> = [];
    const raw = async (method: string, params: unknown) => {
      calls.push({ method, params });
      return {};
    };
    return { calls, raw };
  };

  it("injects a recovery hook that re-handshakes the current client", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    // 未注入该钩子，`RpcClient` 就无从在桥接重启后重新握手。
    expect(typeof clients[0].recover).toBe("function");

    const { calls, raw } = recorder();
    await act(async () => {
      await clients[0].recover!(raw);
    });
    expect(calls.some((c) => c.method === "initialize")).toBe(true);
  });

  it("targets the current client, not a disposed one, after a reconnect", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );

    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));
    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "initialize")).toBe(true),
    );

    // 钩子在调用时解析**当前**客户端：外层 lambda 必须把恢复交给 clientRef
    // 当时的那一个。第 2 个客户端调它时，不能打回已 dispose 的第 1 个。
    const { calls, raw } = recorder();
    await act(async () => {
      await clients[1].recover!(raw);
    });
    expect(calls.some((c) => c.method === "initialize")).toBe(true);
  });

  it("replays the subscription window so background threads keep streaming", async () => {
    // 经中继时新进程不记得任何订阅；只重发 initialize 会让后台会话静默停更。
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    render(<App />);
    // 远端首屏会选中第一个会话并订阅它。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/subscribe")).toBe(true),
    );

    const { calls, raw } = recorder();
    await act(async () => {
      await clients[0].recover!(raw);
    });
    // 先握手，再重放订阅——顺序不能反（订阅在 initialize 前会被 -32010 拒）。
    expect(calls.map((c) => c.method)).toEqual(["initialize", "thread/subscribe"]);
    expect((calls[1].params as { threadIds: string[] }).threadIds).toContain("t1");
  });
});

// 状态栏图标管的是**右侧会话详情栏**（子 agent / 后台进程 / 实时演播台 / 推理速度）的开合。它是与左侧
// 会话侧栏同级的独立列，取代了此前的「底部详情面板 + 独立子 agent 栏」两处：
//  - 栏：状态栏图标开，栏页眉的「关闭」关——两条路都作用于同一个 `panelOpen`；
//  - 子 agent 的卡片列表与轨迹详情都收在该栏的「子 agent」Tab 内（点卡片下钻、
//    轨迹面包屑的「‹ 全部」退回），不再有单独的「收起子 agent」按钮，也不再有
//    详情态外层那个重复的「← 返回子 agent 列表」。
describe("App 会话详情栏的开合", () => {
  it("keeps the detail panel open when the same thread is selected again", async () => {
    // 重连与「点已选中的那一行」都会走 selectThread；会话没变就不该把右侧
    // 面板、进程详情当成"上一个会话的残留"清掉。
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const toggle = await screen.findByLabelText("会话详情面板");
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.getAttribute("aria-expanded")).toBe("true"));
    // 再点一次同一会话：默认夹具里它叫 "one"（见 App.test.tsx 的 listAll 桩）。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(1),
    );
    // 面板没有被当成"上一个会话的残留"收起。
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
  });

  it("状态栏图标开合详情栏，栏页眉可关闭", async () => {
    render(<App />);
    await screen.findByLabelText("会话详情面板");

    // 栏初始不渲染：没有会话详情的 aside。
    expect(screen.queryByLabelText("会话详情")).toBeNull();

    const toggle = await screen.findByLabelText("会话详情面板");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);
    expect(await screen.findByLabelText("会话详情")).toBeTruthy();
    // 初始是「新建标签页」启动器：没有子 agent / 后台进程标签，启动器卡片可见。
    expect(screen.queryByRole("tab", { name: /子 agent/ })).toBeNull();
    expect(screen.queryByRole("tab", { name: /后台进程/ })).toBeNull();
    expect(document.querySelector('[data-workspace-card="subagents"]')).not.toBeNull();
    await openDetailTab("subagents");
    expect(screen.getByRole("tab", { name: "子 agent" })).toBeTruthy();
    expect(screen.getByLabelText("会话详情面板").getAttribute("aria-expanded")).toBe("true");

    fireEvent.click(screen.getByRole("button", { name: "关闭详情" }));
    expect(screen.queryByLabelText("会话详情")).toBeNull();
  });

  /**
   * 冷启动进入会话：子 agent 列表必须能拿到。
   *
   * 服务端的 `agent/children/list` 先过 `require_known_thread`，而 `threads`
   * 表只在 resume/start 时插入；`selectThread` 的首拉发生在 resume **之前**，
   * 必被拒（-32011），且拒绝被静默 catch。服务端现在在 resume 里自己建守望者，
   * 推送因此通了；但推送只在列表**变化**时发，首屏这份仍要客户端在 resume
   * 成功后再拉一次，否则右侧栏要空到下一次状态变化。
   */
  it("冷启动进入会话后仍能拿到子 agent 列表", async () => {
    state.dataSources["agent/children/list"] = () => {
      // 真实服务端：resume 之前线程不在表里，必然回未知线程。
      const resumed = clients[0].requests.some((r) => r.method === "thread/resume");
      if (!resumed) return Promise.reject({ code: -32011, message: "unknown thread: t1" });
      return {
        children: [
          { taskId: "task-1", objective: "整理日志", state: "running", lastStep: "读文件" },
        ],
      };
    };
    render(<App />);

    await openDetailTab("subagents");
    expect(await screen.findByRole("button", { name: /查看子 agent task-1/ })).toBeTruthy();
  });

  /**
   * 新建会话后派生子 agent：右侧栏必须能收到列表。
   *
   * `thread/start` 之后不拉一次列表，新会话里派出的子 agent 就要等到下一次
   * 列表变化才由推送带出来（服务端已在 `thread/start` 建好守望者，但首帧
   * 只在变化时发）。
   */
  it("新建会话后能拿到子 agent 列表", async () => {
    state.groupWorkspaces = ["/w"];
    state.workspaceGroups = [];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/w", exists: true }],
    });
    // 服务端：只有已 start 的会话才认得。
    state.dataSources["agent/children/list"] = (params) => {
      const { threadId } = params as { threadId: string };
      const started = clients[0].requests.some(
        (r) => r.method === "thread/start",
      );
      if (!started) return Promise.reject({ code: -32011, message: `unknown thread: ${threadId}` });
      return {
        children: [
          { taskId: "task-9", objective: "写报告", state: "queued", lastStep: null },
        ],
      };
    };
    render(<App />);
    await screen.findByText("one");
    // 侧栏「+ 新建会话」直接进入草稿；发送第一条消息才真正创建会话。
    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    expect(await screen.findByTestId("workspace-bubble")).toBeTruthy();
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );

    await openDetailTab("subagents");
    expect(await screen.findByRole("button", { name: /查看子 agent task-9/ })).toBeTruthy();
  });

  it("状态栏入口在收起时也能看到有子 agent 在跑", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [
        { taskId: "task-1", objective: "整理日志", state: "running", lastStep: null },
        { taskId: "task-2", objective: "写报告", state: "waiting_for_permission", lastStep: null },
        { taskId: "task-3", objective: "已完成", state: "completed", lastStep: null },
      ],
    });
    render(<App />);
    const entry = await screen.findByLabelText("会话详情面板");

    // 面板还收着：入口按钮本身就带着旋转环与活跃/总数。
    await waitFor(() => expect(entry.textContent).toContain("2/3"));
    const icon = entry.querySelector("[data-subagent-status-icon]");
    expect(icon).not.toBeNull();
    expect(icon!.getAttribute("data-variant")).toBe("ring");
  });

  /**
   * 入口与 Tab 栏是同一批子 agent 的两个视图，数字必须一致。
   *
   * 桌面端右侧分栏（标签即会话）：`/side` 打开 `side_chat` 标签但不收起右栏，
   * 状态栏入口的活跃数仍必须与 Tab 栏一致——「子 agent」标签上的「2/3」在打开
   * 旁支前后都不变。
   */
  it("旁支标签与详情标签并存，入口与 Tab 栏给出同一个活跃数", async () => {
    state.sideSupported = true;
    state.dataSources["agent/children/list"] = () => ({
      children: [
        { taskId: "task-1", objective: "整理日志", state: "running", lastStep: null },
        { taskId: "task-2", objective: "写报告", state: "waiting_for_permission", lastStep: null },
        { taskId: "task-3", objective: "已完成", state: "completed", lastStep: null },
      ],
    });
    state.dataSources["agent/trace/watch"] = () => ({ rows: [], highWaterId: 0 });
    render(<App />);

    const entry = await screen.findByLabelText("会话详情面板");
    await openDetailTab("subagents");
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: /子 agent/ }).textContent).toContain("2/3"),
    );

    // 进旁支：右栏展开并激活 `side_chat` 标签；详情栏与「子 agent」标签仍在。
    const box = screen
      .getByTestId("composer-card")
      .querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "/side" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() => expect(screen.getByTestId("side-chat-panel")).toBeTruthy());
    expect(screen.getByLabelText("会话详情")).toBeTruthy();

    // 入口仍报同一句话：活跃/总数（2/3），而不是只剩总数「3」。
    expect(entry.textContent).toContain("2/3");

    // 点回「子 agent」标签：Tab 栏仍是「2/3」，旁支标签保持打开（不互斥）。
    clients[0].requests.length = 0;
    fireEvent.click(screen.getByRole("tab", { name: /子 agent/ }));
    const restoredTab = await screen.findByRole("tab", { name: /子 agent/ });
    await waitFor(() => expect(restoredTab.textContent).toContain("2/3"));
    expect(entry.textContent).toContain("2/3");
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();
    expect(
      clients[0].requests.some((r) => r.method === "side/close"),
    ).toBe(false);
  });

  it("栏宽度可拖拽调整", async () => {
    render(<App />);
    fireEvent.click(await screen.findByLabelText("会话详情面板"));
    const section = (await screen.findByLabelText("会话详情")) as HTMLElement;
    const before = section.style.width;
    const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
    fireEvent.mouseDown(handle, { clientX: 800 });
    fireEvent.mouseMove(document, { clientX: 740 });
    fireEvent.mouseUp(document);
    expect(section.style.width).not.toBe(before);
  });

  it("手机端不渲染场景入口（那里栏与面板都是抽屉）", async () => {
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    render(<App />);
    await waitFor(() => expect(screen.getByLabelText("会话列表")).toBeTruthy());
    expect(screen.queryByLabelText("会话详情面板")).toBeNull();
  });

  it("点子 agent 卡片在栏内下钻到轨迹，可返回列表", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [{ taskId: "task-1", objective: "整理日志", state: "running", lastStep: "读文件" }],
    });
    // 轨迹由 watch 的完整快照一次送到：`agent/trace/read` 不再是入口。
    state.dataSources["agent/trace/watch"] = () => ({
      rows: [
        {
          eventId: 1,
          taskId: "task-1",
          kind: "assistant_text",
          payloadJson: JSON.stringify({ type: "assistant_text", text: "开始工作" }),
        },
      ],
      highWaterId: 1,
    });
    render(<App />);
    // 卡片列表在「子 agent」Tab 内：打开栏即可见，点它下钻到轨迹。
    await openDetailTab("subagents");
    fireEvent.click(await screen.findByRole("button", { name: /查看子 agent task-1/ }));

    // 轨迹正文直接可见，没有「展开轨迹」这道门。
    expect(await screen.findByText("开始工作")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /展开轨迹/ })).toBeNull();
    expect(
      clients[0].requests.filter((r) => r.method === "agent/trace/read"),
    ).toHaveLength(0);
    expect(clients[0].requests).toContainEqual({
      method: "agent/trace/watch",
      params: { threadId: "t1", taskId: "task-1" },
    });

    // 返回列表：退出的路只有轨迹自己的面包屑；卡片重新出现，且该任务的流已停。
    expect(screen.queryByRole("button", { name: /返回子 agent 列表/ })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: /全部/ }));
    expect(await screen.findByRole("button", { name: /查看子 agent task-1/ })).toBeTruthy();
    expect(screen.queryByText("开始工作")).toBeNull();
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "agent/trace/unwatch",
        params: { threadId: "t1" },
      }),
    );
  });

  /**
   * 轨迹的归属门禁：迟到帧不得落进别的任务/别的会话。
   *
   * 这些用例都在**App 层**跑而不是只测控制器，因为它们要证的是「接线」：
   * 通知带的那条连接是否真的被判成订阅的持有者。控制器自己的单测覆盖不到
   * 「router 把 client 传错了」这一类错误。
   */
  it("迟到的轨迹帧不会落进另一个任务", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [{ taskId: "task-2", objective: "新任务", state: "running", lastStep: null }],
    });
    state.dataSources["agent/trace/watch"] = () => ({ rows: [], highWaterId: 0 });
    render(<App />);
    await openDetailTab("subagents");
    fireEvent.click(await screen.findByRole("button", { name: /查看子 agent task-2/ }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "agent/trace/watch")).toBe(true),
    );

    // 一帧属于 task-1 的事件（例如上一个任务的在途流）不得出现在当前视图。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "agent/trace/event",
          params: {
            threadId: "t1",
            taskId: "task-1",
            row: {
              eventId: 1,
              taskId: "task-1",
              kind: "assistant_text",
              payloadJson: JSON.stringify({ type: "assistant_text", text: "别处的内容" }),
            },
          },
        });
      }
    });
    expect(screen.queryByText("别处的内容")).toBeNull();

    // 属于当前任务的帧照常落地。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "agent/trace/event",
          params: {
            threadId: "t1",
            taskId: "task-2",
            row: {
              eventId: 2,
              taskId: "task-2",
              kind: "assistant_text",
              payloadJson: JSON.stringify({ type: "assistant_text", text: "本任务的进展" }),
            },
          },
        });
      }
    });
    expect(await screen.findByText("本任务的进展")).toBeTruthy();
  });

  it("切换会话后旧任务在途的轨迹回包不再出现", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let release: ((value: unknown) => void) | null = null;
    state.dataSources["agent/children/list"] = () => ({
      children: [{ taskId: "task-1", objective: "整理日志", state: "running", lastStep: null }],
    });
    state.dataSources["agent/trace/watch"] = () =>
      new Promise((resolve) => {
        release = resolve;
      });
    render(<App />);
    await openDetailTab("subagents");
    fireEvent.click(await screen.findByRole("button", { name: /查看子 agent task-1/ }));

    // 换会话：面板收起，轨迹视图作废。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(screen.queryByLabelText("会话详情")).toBeNull());
    expect(screen.queryByLabelText("向这个 agent 发送消息")).toBeNull();

    // 旧连接的 watch 这时才回来：不许把内容画回屏幕。
    await act(async () => {
      release?.({
        rows: [
          {
            eventId: 9,
            taskId: "task-1",
            kind: "assistant_text",
            payloadJson: JSON.stringify({ type: "assistant_text", text: "过期内容" }),
          },
        ],
        highWaterId: 9,
      });
      await Promise.resolve();
    });
    expect(screen.queryByText("过期内容")).toBeNull();
  });

  it("普通重连保留草稿，只把轨迹标成断开", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [{ taskId: "task-1", objective: "整理日志", state: "running", lastStep: null }],
    });
    state.dataSources["agent/trace/watch"] = () => ({ rows: [], highWaterId: 0 });
    render(<App />);
    await openDetailTab("subagents");
    fireEvent.click(await screen.findByRole("button", { name: /查看子 agent task-1/ }));
    const box = (await screen.findByLabelText("向这个 agent 发送消息")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "别丢我" } });
    expect(box.value).toBe("别丢我");

    // sidecar 退出：连接没了，但用户没走。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited" });
    });

    // 草稿还在，连接状态明确报出来。
    expect(
      ((await screen.findByLabelText("向这个 agent 发送消息")) as HTMLTextAreaElement).value,
    ).toBe("别丢我");
    expect(await screen.findByText(/连接已断开/)).toBeTruthy();
  });

  it("重配时清掉上一个服务端的轨迹绑定", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [{ taskId: "task-1", objective: "整理日志", state: "running", lastStep: null }],
    });
    state.dataSources["agent/trace/watch"] = () => ({ rows: [], highWaterId: 0 });
    render(<App />);
    await openDetailTab("subagents");
    fireEvent.click(await screen.findByRole("button", { name: /查看子 agent task-1/ }));
    expect(await screen.findByLabelText("向这个 agent 发送消息")).toBeTruthy();

    // 换一台服务端：新实例的列表里没有这条会话，轨迹视图必须跟着作废。
    state.threads = [{ thread_id: "z1", title: "other", permission_mode: "normal" }];
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited" });
    });
    await waitFor(() => expect(screen.queryByLabelText("向这个 agent 发送消息")).toBeNull());
  });

  it("离开子 agent Tab 让取消预览失效，回来时不残留", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [{ taskId: "task-1", objective: "整理日志", state: "running", lastStep: null }],
    });
    state.dataSources["agent/trace/watch"] = () => ({ rows: [], highWaterId: 0 });
    state.dataSources["agent/cancel/preview"] = () => ({
      confirmationToken: "tok-1",
      taskIds: ["task-1"],
      expiresInSecs: 30,
    });
    render(<App />);
    await openDetailTab("subagents");
    fireEvent.click(await screen.findByRole("button", { name: /查看子 agent task-1/ }));
    fireEvent.click(await screen.findByRole("button", { name: "停止任务" }));
    expect(await screen.findByRole("button", { name: "确认停止" })).toBeTruthy();

    // 切到「后台进程」：确认区必须消失（它只属于可见的那一栏）。
    await openDetailTab("processes");
    expect(screen.queryByRole("button", { name: "确认停止" })).toBeNull();

    // 回到子 agent Tab：不残留旧令牌，需要重新预览。Tab 名带活跃计数，故用匹配式。
    fireEvent.click(screen.getByRole("tab", { name: /子 agent/ }));
    expect(await screen.findByRole("button", { name: "停止任务" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "确认停止" })).toBeNull();
  });

});

describe("App 关联文件夹接线", () => {
  /** 打开某个目录分组的右键菜单。 */
  const openGroupMenu = (ws: string) => {
    fireEvent.contextMenu(document.querySelector<HTMLElement>(`[data-ws-header="${ws}"]`)!);
  };

  it("links the picked folder to the group it was invoked from", async () => {
    state.groupWorkspaces = ["/proj"];
    state.picks = ["/proj/docs"];
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("关联文件夹…"));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "workspace/link",
        params: { primary: "/proj", child: "/proj/docs" },
      }),
    );
  });

  it("does nothing when the native picker is cancelled", async () => {
    state.groupWorkspaces = ["/proj"];
    state.picks = [null];
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("关联文件夹…"));

    await waitFor(() => expect(state.picks).toHaveLength(0));
    expect(clients[0].requests.some((r) => r.method === "workspace/link")).toBe(false);
  });

  it("unlinks a folder from its linked-child section menu", async () => {
    state.groupWorkspaces = ["/proj", "/proj/docs"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [
        { path: "/proj", exists: true, linked_to: null },
        { path: "/proj/docs", exists: true, linked_to: "/proj" },
      ],
    });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-linked-child="/proj/docs"]')).not.toBeNull(),
    );

    fireEvent.contextMenu(
      document.querySelector<HTMLElement>('[data-linked-child="/proj/docs"]')!,
    );
    fireEvent.click(screen.getByText("取消关联"));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "workspace/unlink",
        params: { child: "/proj/docs" },
      }),
    );
  });

  it("surfaces a server-side link rejection instead of pretending it worked", async () => {
    // 服务端会拒掉成环 / 链式关联（-32602）。吞掉它就等于让用户以为关联成功。
    state.groupWorkspaces = ["/proj"];
    state.picks = ["/proj/outer"];
    state.dataSources["workspace/link"] = () => {
      throw { code: -32602, message: "主根本身已是附属根" };
    };
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("关联文件夹…"));

    await screen.findByText("主根本身已是附属根");
  });
});

describe("App 附件接线", () => {
  // 文档与图片共用一个入口（合并后只有一个「附加文件」按钮）。
  const attachButton = () => screen.getByRole("button", { name: "附加文件" });
  const sendButton = () => screen.getByRole("button", { name: /^send$/i });

  /** 点附件入口触发原生多选，并等界面吸收结果（chips 或错误横幅）。 */
  async function pickAttachments(picked: string | string[] | null) {
    state.picks = [picked];
    await act(async () => {
      fireEvent.click(attachButton());
    });
  }

  /**
   * 断言待发图片 chip 上的缩略图是**中性占位**，而不是画出来的 `<img>`。
   *
   * 待发图片的路径来自 OS 文件对话框，是 `/tmp/...` 这类**绝对**路径，而
   * `image/read` 以会话 cwd 为根（安全边界），必然读不回来——这是预期内的事实。
   * 故此处的期望就是占位：`attachment-thumb` 锚点存在但**不是** `<img>`；那个
   * 假「读到字节」的结果并不代表真实行为，不能替它渲染一张图。真正可读的路径
   * （服务端回显的 workspace 相对引用）才该画出 `<img>`，由 Task 11 覆盖。
   */
  function expectThumbPlaceholder() {
    const thumb = screen.getByTestId("attachment-thumb");
    expect(thumb.tagName).not.toBe("IMG");
  }

  it("sends attachments as input blocks before the text block", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await pickAttachments(["/tmp/报告.pdf"]);
    // 多选回传一个数组：chip 是"确实进了待发列表"的可见证据。
    expect(screen.getByText("报告.pdf")).toBeTruthy();

    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "总结一下" } });
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const call = clients[0].requests.find((r) => r.method === "turn/start");
    // 顺序是契约：所有附件 block 必须在文本 block **之前**。
    expect(call?.params).toEqual({
      threadId: "t1",
      input: [
        { type: "attachment", path: "/tmp/报告.pdf" },
        { type: "text", text: "总结一下" },
      ],
    });
  });

  it("sends a pending image as an image block before the text block", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 图片走它自己的按钮（Task 10）：chip 出现即「图片确实进了待发列表」的可见
    // 证据；chip 上的缩略图（此处是占位）证明 kind 被记成了 "image"。
    //
    // 待发图片的路径来自 dialog，是 `/tmp/...` 这种**绝对**路径，`image/read` 以
    // 会话 cwd 为根（安全边界）必然拒绝它——桩客户端默认对未知方法回 `{}`，那会
    // 被伪造成一张空的「成功」图。这里照实模拟该拒绝，chip 才走到中性占位。
    state.rejectCode["image/read"] = -1;
    await pickAttachments(["/tmp/截图.png"]);
    expect(screen.getByText("截图.png")).toBeTruthy();
    expectThumbPlaceholder();

    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "看看这个" } });
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const call = clients[0].requests.find((r) => r.method === "turn/start");
    // 图片走内容块（`{type:"image", path}`），与文档附件一样排在文本**之前**；
    // 服务端按顺序读，图片先入场，文本里只留问题本身。
    expect(call?.params).toEqual({
      threadId: "t1",
      input: [
        { type: "image", path: "/tmp/截图.png" },
        { type: "text", text: "看看这个" },
      ],
    });
  });

  it("sends images before documents before the text block, and echoes only documents", async () => {
    const { container } = render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 同上一例：模拟 `image/read` 对待发绝对路径的拒绝（否则空桩会被伪造成图）。
    state.rejectCode["image/read"] = -1;
    // 一次选择里混选文档与图片，是合并入口的核心路径：分类由扩展名决定。
    await pickAttachments(["/tmp/报告.pdf", "/tmp/截图.png"]);
    expect(screen.getByText("截图.png")).toBeTruthy();
    expect(screen.getByText("报告.pdf")).toBeTruthy();
    expectThumbPlaceholder();

    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "看看这些" } });
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    // 顺序是契约：图片块、文档块，最后才是文本块。
    expect(clients[0].requests.find((r) => r.method === "turn/start")?.params).toEqual({
      threadId: "t1",
      input: [
        { type: "image", path: "/tmp/截图.png" },
        { type: "attachment", path: "/tmp/报告.pdf" },
        { type: "text", text: "看看这些" },
      ],
    });

    // 乐观回显只带文档：图片由服务端在回显的 item 上带 `images` 引用（本地此刻
    // 不知道 media_type/size）。文档 chip 出现在气泡里，图片名不在。
    // 正文现在包在 `[data-quotable="true"]` 容器里（文本引用功能），不再是气泡
    // div 的直接文本子节点；改用 textContent 包含匹配（仅限用户气泡，输入框不在其中）。
    const bubbles = Array.from(container.querySelectorAll("div.self-end")).filter((d) =>
      (d.textContent ?? "").includes("看看这些"),
    );
    expect(bubbles).toHaveLength(1);
    expect(within(bubbles[0] as HTMLElement).getByText("报告.pdf")).toBeTruthy();
    expect(within(bubbles[0] as HTMLElement).queryByText("截图.png")).toBeNull();
  });

  it("surfaces a local pre-check failure instead of sending", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // `.mov` 不在 `ATTACHMENT_EXTENSIONS` 里，本地预检必须就地拒绝。
    await pickAttachments(["/tmp/演示.mov"]);

    // 拒绝原因写进会话错误（渲染成错误横幅），没有变成 chip。
    await waitFor(() => expect(screen.getByText(/不支持的文件类型/)).toBeTruthy());
    expect(screen.queryByText("演示.mov")).toBeNull();

    // 仅凭失效的附件不能发送：附件没进待发列表，文本框为空则 Send 禁用。
    expect((sendButton() as HTMLButtonElement).disabled).toBe(true);
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("sends with attachments alone and no text", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await pickAttachments(["/tmp/报告.pdf"]);
    await waitFor(() => expect(screen.getByText("报告.pdf")).toBeTruthy());

    // 附件本身即消息：文本框留空，Send 也必须可用。
    expect((sendButton() as HTMLButtonElement).disabled).toBe(false);
    await act(async () => {
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const call = clients[0].requests.find((r) => r.method === "turn/start");
    expect(call?.params).toEqual({
      threadId: "t1",
      input: [
        { type: "attachment", path: "/tmp/报告.pdf" },
        { type: "text", text: "" },
      ],
    });
  });

  it("keeps the attachments for retry when the send fails, and rolls back the bubble", async () => {
    // 非 -32012/-32013 的失败：不会自愈重试，直接走失败路径。
    state.rejectCode = { "turn/start": -1 };
    const { container } = render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await pickAttachments(["/tmp/报告.pdf"]);
    await waitFor(() => expect(screen.getByText("报告.pdf")).toBeTruthy());

    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "总结一下" } });
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    // 乐观气泡回滚：失败的发送不能留下一条幻觉用户消息。
    // 只看用户气泡本身——不扫整个 document（输入框也叫"总结一下"），也不用文本
    // 相等（带附件的气泡含 chip 子元素，textContent 不再等于纯文本）；正文包在
    // `[data-quotable="true"]` 容器里，用包含匹配。
    const bubbles = () =>
      Array.from(container.querySelectorAll("div.self-end")).filter((d) =>
        (d.textContent ?? "").includes("总结一下"),
      );
    await waitFor(() => expect(bubbles()).toHaveLength(0));
    // 但附件**留着**：用户的文件必须能直接重试，而不是重新挑一遍。
    expect(screen.getByText("报告.pdf")).toBeTruthy();
  });

  it.each(["/tmp/报告.pdf", "/tmp/截图.png"])("rejects a mid-turn attachment %s without losing it", async (path) => {
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some(r => r.method === "thread/resume")).toBe(true));
    await pickAttachments([path]);
    act(() => {
      state.notifHandlers[0]({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "总结一下" } });
    fireEvent.click(sendButton());
    await screen.findByText("当前任务进行中，附件需等待结束或先停止后发送");
    expect(clients[0].requests.filter(r => r.method.startsWith("turn/"))).toHaveLength(0);
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("总结一下");
    expect(screen.getByTestId("attachment-chips").textContent).toContain(path.split("/").pop());
  });

  it("clears the pending attachments only after a successful send", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await pickAttachments(["/tmp/报告.pdf"]);
    await waitFor(() => expect(screen.getByText("报告.pdf")).toBeTruthy());

    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "总结一下" } });
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    // 发送成功：chip 行清空，不会把同一个文件重复带去下一轮。
    // 名字此时仍在 transcript 的用户气泡上（Task 11），所以断言要限定在待发 chip 行。
    await waitFor(() => expect(screen.queryByTestId("attachment-chips")).toBeNull());
  });

  it("keeps each thread's pending attachments out of the others", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await pickAttachments(["/tmp/报告.pdf"]);
    await waitFor(() => expect(screen.getByText("报告.pdf")).toBeTruthy());

    // 切到 t2：t1 的附件不跟过来。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );
    expect(screen.queryByText("报告.pdf")).toBeNull();

    // 切回 t1（warm）：附件还在原处，等着被发送。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(screen.getByText("报告.pdf")).toBeTruthy());
  });

  it("removes a single chip without disturbing the others", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await pickAttachments(["/tmp/a.pdf", "/tmp/b.md"]);
    await waitFor(() => expect(screen.getByText("a.pdf")).toBeTruthy());
    expect(screen.getByText("b.md")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "移除 a.pdf" }));

    expect(screen.queryByText("a.pdf")).toBeNull();
    expect(screen.getByText("b.md")).toBeTruthy();

    // 只有剩下的那个会进发送参数，且仍在文本 block 之前。
    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "b のみ" } });
      fireEvent.click(sendButton());
    });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    expect(
      clients[0].requests.find((r) => r.method === "turn/start")?.params,
    ).toEqual({
      threadId: "t1",
      input: [
        { type: "attachment", path: "/tmp/b.md" },
        { type: "text", text: "b のみ" },
      ],
    });
  });
});

describe("App first-run onboarding gate", () => {
  it("shows the onboarding wizard when the host reports needed", async () => {
    state.dataSources["onboarding/status"] = () => ({
      needed: true,
      dismissed: false,
      reasons: ["api_key"],
    });
    render(<App />);
    // 握手完成后向导应盖住主界面。
    expect(await screen.findByText("欢迎使用 Yi-Agent")).toBeTruthy();
  });

  it("skips the wizard when the host reports ready", async () => {
    state.dataSources["onboarding/status"] = () => ({
      needed: false,
      dismissed: false,
      reasons: [],
    });
    render(<App />);
    // 等到握手真正走完（resume 已发出），向导仍不出现。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(screen.queryByText("欢迎使用 Yi-Agent")).toBeNull();
  });

  it("closes the wizard after a successful apply (models.json only)", async () => {
    state.dataSources["onboarding/status"] = () => ({
      needed: true,
      dismissed: false,
      reasons: ["api_key"],
    });
    // 单写清单：宿主回 { ok, name }。没有「部分成功」态，故不该出现任何收尾横幅。
    state.dataSources["onboarding/apply"] = () => ({ ok: true, name: "gpt-4o" });
    // 门禁：保存按钮只有在连接测试通过后才可点。
    state.dataSources["onboarding/test"] = () => ({ ok: true, reason: null });
    render(<App />);
    // 走完向导：欢迎 → 选格式 → 填必填项 → 测试通过 → 保存。
    fireEvent.click(await screen.findByRole("button", { name: /开始/ }));
    fireEvent.click(screen.getByRole("button", { name: "openai" }));
    fireEvent.click(screen.getByRole("button", { name: /下一步/ }));
    fireEvent.change(await screen.findByLabelText("API 密钥"), { target: { value: "sk-x" } });
    fireEvent.change(screen.getByLabelText("模型标识"), { target: { value: "gpt-4o" } });
    fireEvent.click(screen.getByRole("button", { name: /测试连接/ }));
    await screen.findByText("连接正常");
    fireEvent.click(screen.getByRole("button", { name: /保存/ }));

    // 向导退场，且没有遗留的「未纳入模型清单」横幅。
    await waitFor(() => expect(screen.queryByText("欢迎使用 Yi-Agent")).toBeNull());
    expect(screen.queryByText(/未纳入模型清单/)).toBeNull();
  });
});

// 远端（iOS）图片：没有共享文件系统，也不该弹 Tauri dialog——入口是 webview 自带的
// `<input type="file">`，选中的字节经 `image/upload/*` 分片送到服务端，待发附件记的是
// **服务端返回的工作区相对路径**（`image/read` 以会话 cwd 为根，故 chip 缩略图能读回）。
describe("App 远端图片上传", () => {
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
  // 远端没有文档附件：合并后的单一入口在远端回落为图片选择器。
  const attachButton = () => screen.getByRole("button", { name: "附加文件" });
  const sendButton = () => screen.getByRole("button", { name: /^send$/i });

  /**
   * 远端（iOS）没有 Tauri dialog：附件入口会当场造一个 `<input type="file">`
   * 挂进 body、点了它，再在 change 时摘掉。这里等它出现，把选中的 File 塞进 `files`
   * 并派发 change。
   */
  async function pickImagesRemote(files: File[]) {
    await act(async () => {
      fireEvent.click(attachButton());
    });
    const input = await waitFor(() => {
      const el = document.body.querySelector('input[type="file"]');
      expect(el).not.toBeNull();
      return el as HTMLInputElement;
    });
    // 系统相册的选择器由这两个属性决定：只收图片、可多选。
    expect(input.accept).toBe("image/*");
    expect(input.multiple).toBe(true);
    await act(async () => {
      fireEvent.change(input, { target: { files } });
    });
  }

  /** 一个会说 `image/upload/*` 的假服务端（与 `imageUpload.test.ts` 同形）。 */
  function uploadServer(opts: { failBeginFor?: string } = {}) {
    /** 每次 begin→commit 记录一行，用来断言「送上去的是哪个文件的哪些字节」。 */
    const uploads: Array<{ name: string; mime: string; size: number; bytes: number[] }> = [];
    let seq = 0;
    let staging: { name: string; size: number; received: number[] } | null = null;
    state.dataSources["image/upload/begin"] = (params) => {
      const p = params as { name: string; mime: string; size: number };
      if (opts.failBeginFor && p.name.includes(opts.failBeginFor)) {
        throw { code: -32602, message: "begin refused" };
      }
      staging = { name: p.name, size: p.size, received: [] };
      uploads.push({ name: p.name, mime: p.mime, size: p.size, bytes: [] });
      return { uploadId: `u${++seq}`, chunkSize: 512 * 1024 };
    };
    state.dataSources["image/upload/chunk"] = (params) => {
      const p = params as { index: number; data: string };
      const bin = atob(p.data);
      for (let i = 0; i < bin.length; i += 1) staging!.received.push(bin.charCodeAt(i));
      return {};
    };
    state.dataSources["image/upload/commit"] = () => {
      const path = `.yi-agent/attachments/t1/ab-${staging!.name}`;
      uploads[uploads.length - 1].bytes = staging!.received;
      return { path, mediaType: "image/png", size: staging!.size };
    };
    state.dataSources["image/upload/abort"] = () => ({});
    return { uploads };
  }

  /**
   * 装好 HEIC→JPEG 转码环境（与 `imageUpload.test.ts` 的桩同形）。
   *
   * iOS 相册默认给 HEIC，转码走 `createImageBitmap` + canvas；jsdom 两样都没有，
   * 所以这里造一个只会回 JPEG 的桩，让「HEIC 也能进上传」这条路在测试里真的跑通。
   * 返回的 `restore` 必须在本用例结束时调用（否则桩会漏给同文件后续用例）。
   */
  function stubHeicTranscoder() {
    const bitmap = { width: 4, height: 3, close: vi.fn() };
    const createImageBitmap = vi.fn(async () => bitmap as unknown as ImageBitmap);
    vi.stubGlobal("createImageBitmap", createImageBitmap);
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
      drawImage: vi.fn(),
    } as unknown as CanvasRenderingContext2D);
    const jpeg = new Blob([new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 1, 2, 3])], {
      type: "image/jpeg",
    });
    const toBlob = vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation((cb: BlobCallback) => {
      cb(jpeg);
    });
    return {
      createImageBitmap,
      toBlob,
      restore: () => {
        toBlob.mockRestore();
        vi.restoreAllMocks();
        vi.unstubAllGlobals();
      },
    };
  }

  it("transcodes a picked .HEIC and uploads it as JPEG (iOS default camera format)", async () => {
    asRemote();
    const server = uploadServer();
    const t = stubHeicTranscoder();
    try {
      render(<App />);
      await waitForColdOpen();

      // iPhone 相机的默认格式：扩展名与 MIME 都是 HEIC。不转码的话服务端不认，
      // 但**也不能在客户端预检就被当「不支持的图片类型」拦下**——那会让这条路永
      // 远走不到转码。
      await pickImagesRemote([
        new File([new Uint8Array([0xa0, 0xa1, 0xa2, 0xa3])], "IMG_1234.HEIC", {
          type: "image/heic",
        }),
      ]);

      // chip 出现即「上传完成、进了待发列表」。chip 上的名字是**用户选中的文件名**
      // （与报告里 pending 名的既有行为一致，属展示层）；转码成 JPEG 这件事由下面
      // 的 `begin` 名字/MIME 与路径证明。
      await waitFor(() => expect(screen.getByText("IMG_1234.HEIC")).toBeTruthy());
      expect(screen.getByTitle(".yi-agent/attachments/t1/ab-IMG_1234.jpg")).toBeTruthy();
      // 服务端收到的是**转码后的** JPEG：名字换成 .jpg，MIME 换成 image/jpeg。
      expect(server.uploads).toEqual([
        { name: "IMG_1234.jpg", mime: "image/jpeg", size: 7, bytes: [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3] },
      ]);

      await act(async () => {
        fireEvent.click(sendButton());
      });
      await waitFor(() =>
        expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
      );
      expect(clients[0].requests.find((r) => r.method === "turn/start")?.params).toEqual({
        threadId: "t1",
        // 手机端的 turn/start 现在带上下文锚点（Task 12，spec §7.1）：该会话尚未
        // 对过账，故 contentEpoch 为初始 0、游标为 null。
        contextAnchor: { contentEpoch: 0, lastItemId: null },
        input: [{ type: "uploaded_image", uploadId: "u1" }, { type: "text", text: "" }],
      });
    } finally {
      t.restore();
    }
  });

  it("uploads picked Files and assembles an uploaded_image block on send", async () => {
    asRemote();
    const server = uploadServer();
    render(<App />);
    await waitForColdOpen();

    await pickImagesRemote([new File([new Uint8Array([1, 2, 3])], "截图.png", { type: "image/png" })]);

    // chip 出现即「上传完成、进了待发列表」；名字取自选中的文件。
    expect(await screen.findByText("截图.png")).toBeTruthy();
    expect(server.uploads).toEqual([
      { name: "截图.png", mime: "image/png", size: 3, bytes: [1, 2, 3] },
    ]);
    // begin → chunk → commit，各一次（小文件一块）。
    const methods = clients[0].requests.map((r) => r.method);
    expect(methods.filter((m) => m === "image/upload/begin")).toHaveLength(1);
    expect(methods.filter((m) => m === "image/upload/chunk")).toHaveLength(1);
    expect(methods.filter((m) => m === "image/upload/commit")).toHaveLength(1);

    await act(async () => {
      fireEvent.change(screen.getByRole("textbox"), { target: { value: "看看这个" } });
      fireEvent.click(sendButton());
    });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    // 已上传的图片按**句柄**送（`{type:"uploaded_image", uploadId}`），路径只有本地
    // 渲染用（桌面端那条 `{type:"image", path}` 一个字都没变）。
    expect(clients[0].requests.find((r) => r.method === "turn/start")?.params).toEqual({
      threadId: "t1",
      // 手机端 turn/start 携带上下文锚点（Task 12，spec §7.1）。
      contextAnchor: { contentEpoch: 0, lastItemId: null },
      input: [
        { type: "uploaded_image", uploadId: "u1" },
        { type: "text", text: "看看这个" },
      ],
    });
  });

  it("silently pre-warms a cold remote thread as soon as images are picked before upload finishes", async () => {
    asRemote();
    let releaseUpload: (() => void) | null = null;
    state.dataSources["image/upload/begin"] = async () => {
      await new Promise<void>((resolve) => { releaseUpload = resolve; });
      return { uploadId: "u1", chunkSize: 1024 };
    };
    state.dataSources["image/upload/chunk"] = () => ({});
    state.dataSources["image/upload/commit"] = () => ({
      uploadId: "u1",
      path: ".yi-agent/uploads/u1.png",
    });
    state.dataSources["thread/resume"] = (params) => ({
      thread_id: (params as { threadId: string }).threadId,
      cwd: "/w",
      model: "m",
      permission_mode: "normal",
    });
    render(<App />);
    await waitForColdOpen();

    // 启动选图（上传会卡在 begin），预热必须已经发出。
    const picking = pickImagesRemote([
      new File([new Uint8Array([1, 2, 3])], "截图.png", { type: "image/png" }),
    ]);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const resumeReq = clients[0].requests.find((r) => r.method === "thread/resume");
    expect((resumeReq?.params as { skipHistory?: boolean })?.skipHistory).toBe(true);

    // 等分片上传真的进到被扣住的 `begin`（此刻 `releaseUpload` 已就绪），再放行。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "image/upload/begin")).toBe(true),
    );
    // TS 的控制流把闭包内赋值的 `let` 收窄成 never（同既有 `releaseActivation` 用例），
    // 故显式取回可调用类型再放行上传。
    (releaseUpload as (() => void) | null)?.();
    await picking;
  });

  it("does not pre-warm a cold remote thread when the image picker is cancelled", async () => {
    asRemote();
    uploadServer();
    state.dataSources["thread/resume"] = (params) => ({
      thread_id: (params as { threadId: string }).threadId,
      cwd: "/w",
      model: "m",
      permission_mode: "normal",
    });
    render(<App />);
    await waitForColdOpen();

    // 空文件列表 = 用户取消了系统相册。`files.length === 0` 早退，不该唤醒运行环境。
    await pickImagesRemote([]);

    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
    expect(clients[0].requests.some((r) => r.method === "image/upload/begin")).toBe(false);
  });

  it("keeps the successful files and reports the failed ones in place", async () => {
    asRemote();
    uploadServer({ failBeginFor: "坏的" });
    render(<App />);
    await waitForColdOpen();

    // 一次多选里混着好坏是常态：坏的只报它自己，好的照样入列。
    await pickImagesRemote([
      new File([new Uint8Array([1, 2, 3])], "好的.png", { type: "image/png" }),
      new File([new Uint8Array([4, 5, 6])], "坏的.png", { type: "image/png" }),
    ]);

    await waitFor(() => expect(screen.getByText(/begin refused/)).toBeTruthy());
    expect(screen.getByText("好的.png")).toBeTruthy();
    expect(screen.queryByText("坏的.png")).toBeNull();
  });

  it("still uses the plugin-dialog path on the desktop build", async () => {
    uploadServer();
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 桌面（无 relay 绑定）走原生对话框，与既有行为逐字不变。
    state.picks = [["/tmp/截图.png"]];
    await act(async () => {
      fireEvent.click(attachButton());
    });

    expect(screen.getByText("截图.png")).toBeTruthy();
    expect(clients[0].requests.some((r) => r.method.startsWith("image/upload/"))).toBe(false);
  });
});

describe("App 输入框提示按平台分流", () => {
  const asRemote = () => {
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
  };

  it("shows the newline hint (no Shift+Enter) on the phone client", async () => {
    asRemote();
    render(<App />);
    const textarea = await screen.findByRole("textbox");
    await waitFor(() => {
      expect(textarea.getAttribute("placeholder")).toContain("tap Send");
    });
    expect(textarea.getAttribute("placeholder")).not.toContain("Shift");
  });

  it("keeps the Shift+Enter hint on the desktop build", async () => {
    render(<App />);
    const textarea = await screen.findByRole("textbox");
    await waitFor(() => {
      expect(textarea.getAttribute("placeholder")).toContain("Shift+Enter");
    });
  });
});

// 手机端本地缓存：冷启首屏即有列表与内容，连上后由服务端覆盖。
describe("App mobile local cache", () => {
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  /** Defer `thread/listAll` until the returned resolver is called. */
  const stallList = () => {
    let release!: () => void;
    state.dataSources["thread/listAll"] = () =>
      new Promise((resolve) => {
        release = () =>
          resolve({
            groups: [
              {
                workspace: "/w",
                exists: true,
                threads: [
                  {
                    thread_id: "srv1", cwd: "/w", model: "m", created_at: 0, updated_at: 0,
                    title: "server-only", permission_mode: "normal", status: "idle",
                  },
                ],
              },
            ],
            pinned: [],
          });
      });
    return () => release();
  };

  const seedListCache = (threads: { thread_id: string; title: string }[], selectedId: string | null) =>
    localStorage.setItem(
      "yi-agent.threadListCache",
      JSON.stringify({
        version: 1,
        savedAt: Date.now(),
        selectedId,
        pinned: [],
        groups: [
          {
            workspace: "/w",
            exists: true,
            threads: threads.map((t) => ({
              thread_id: t.thread_id, cwd: "/w", model: "m", created_at: 0, updated_at: 0,
              title: t.title, permission_mode: "normal", status: "idle",
            })),
          },
        ],
      }),
    );

  /**
   * 派发一次「切到后台」。**必须在函数内复位**：jsdom 的 `document` 是整个文件
   * 共用的，`visibilityState` 被改成 `hidden` 后若不还原，后面的用例（前台重连、
   * 补齐尾部）会按「仍在后台」走，失败原因与缓存毫无关系，极难归因。
   */
  const hidePage = () => {
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    document.dispatchEvent(new Event("visibilitychange"));
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
  };

  it("paints the cached list before thread/listAll resolves", async () => {
    asRemote();
    seedListCache([{ thread_id: "t1", title: "cached-one" }], null);
    const release = stallList();
    render(<App />);
    // 缓存列表已在屏上，而服务端列表仍被扣着。
    expect(screen.getByText("cached-one")).toBeTruthy();
    // `thread/listAll` 是异步发出的（在 initialize → ui/settings/read →
    // workspace/list 之后），所以扣住它的 resolver 只有在请求真的上了线才存在：
    // 先等这条请求出现，再放行，让服务端列表覆盖缓存。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );
    release();
    await waitFor(() => expect(screen.getByText("server-only")).toBeTruthy());
  });

  it("cold-opens the cached selected thread instead of the first server thread", async () => {
    asRemote();
    seedListCache([{ thread_id: "t1", title: "cached-one" }], "t1");
    render(<App />);
    // 第二阶段远端冷开读尾部（`thread/readItems`），不再 resume；恢复出的选中项
    // 必须仍是 t1，而不是服务端列表的第一条。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    const opened = clients[0].requests
      .filter((r) => r.method === "thread/readItems")
      .map((r) => (r.params as { threadId: string }).threadId);
    expect(opened).toEqual(["t1"]);
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });


  it("keeps a cache-restored selection over the first server thread on the first handshake", async () => {
    asRemote();
    // 服务端列表是 [t1, t2]，而缓存里选中 t2：恢复出的是 t2 而不是第一条。
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    seedListCache([{ thread_id: "t2", title: "two" }], "t2");
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    const opened = clients[0].requests
      .filter((r) => r.method === "thread/readItems")
      .map((r) => (r.params as { threadId: string }).threadId);
    expect(opened).toContain("t2");
    expect(opened).not.toContain("t1");
  });


  it("prefills cached content, then the server replay replaces it in place", async () => {
    asRemote();
    seedListCache([{ thread_id: "t1", title: "one" }], "t1");
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "A",
      items: [{ type: "agentMessage", id: "A", text: "cached text" }], trimmed: false, bytes: 11,
    });
    // The server replays a *different* item for the same thread.
    state.dataSources["thread/resume"] = () => ({ thread_id: "t1", cwd: "/w", model: "m", permission_mode: "normal" });
    render(<App />);
    await waitFor(() => expect(screen.getByText("cached text")).toBeTruthy());
    // The test double's resume carries no replay frames, so the reconcile guard
    // treats the empty set as "nothing to reconcile" and leaves the prefill in
    // place (on the real path the guard is a no-op too, since every replay carries
    // at least thread/started). The server's authoritative item then replaces the
    // cached one in place by id.
    act(() => {
      for (const h of state.notifHandlers)
        h({ method: "item/completed", params: { thread_id: "t1", item: { type: "agentMessage", id: "A", text: "server text" } } });
    });
    await waitFor(() => expect(screen.getByText("server text")).toBeTruthy());
    expect(screen.queryByText("cached text")).toBeNull();
  });

  it("drops cached content the server's full verdict invalidated, before reading the tail", async () => {
    asRemote();
    seedListCache([{ thread_id: "t1", title: "one" }], "t1");
    // 服务端判 full：缓存属于旧世代（2 → 4），整段内容失效。第二条 "B" 在服务端
    // 早已不存在，它绝不能留在屏上——那是「幽灵内容」。第二阶段冷开不再回放历史，
    // 故「对账」发生在两处：full 裁决的 adoptEpoch 清空 + 随后的尾部读填权威内容。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "full", epoch: 4, reason: "epoch_changed" }],
      });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "B", contentEpoch: 2,
      items: [
        { type: "agentMessage", id: "A", text: "keep me" },
        { type: "agentMessage", id: "B", text: "ghost" },
      ], trimmed: false, bytes: 20,
    });
    // 服务端的真实尾巴只有 A。
    state.dataSources["thread/readItems"] = () => ({
      items: [{ type: "agentMessage", id: "A", text: "keep me" }],
      hasOlder: false,
    });
    render(<App />);
    await waitFor(() => expect(screen.getByText("keep me")).toBeTruthy());
    // B 在服务端已不存在 ⇒ 必须离场，而不是留在缓存内容里。
    expect(screen.queryByText("ghost")).toBeNull();
    // 且不 resume：冷开走有界只读尾部（spec §3.3）。
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });


  it("keeps remote list snapshots out of the desktop first paint", async () => {
    localStorage.setItem("yi-agent.threadListCache", JSON.stringify({
      version: 1, savedAt: 1, selectedId: "t1", pinned: [],
      groups: [{ workspace: "/w", exists: true, threads: [{ thread_id: "t1", cwd: "/w", model: "m", created_at: 0, updated_at: 0, title: "cached-one", permission_mode: "normal", status: "idle" }] }],
    }));
    contentStore.current = null;
    render(<App />); // no relay binding → desktop
    // The desktop build must not have painted from the cache…
    expect(screen.queryByText("cached-one")).toBeNull();
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy()); // server list
    // …and must not have constructed the remote content store.
    expect(contentStore.current).toBeNull();

    // Deleting a thread is reachable on the desktop build too — it is the
    // sidebar row's onDelete. Routing the cache eviction through the gated
    // helper must keep the desktop path free of any remote store construction;
    // otherwise `thread/delete` builds an IndexedDB-backed store here.
    // The server answers the post-delete refresh with an empty list, so the row
    // disappearing proves the eviction (before `refreshThreads`) has run.
    state.dataSources["thread/delete"] = () => {
      state.threads = [];
      return {};
    };
    const row = screen.getByText("one");
    fireEvent.mouseEnter(row.closest("[data-thread-row]") ?? row);
    fireEvent.click(screen.getByRole("button", { name: "Delete thread" }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/delete")).toBe(true),
    );
    await waitFor(() => expect(screen.queryByText("one")).toBeNull());
    expect(contentStore.current).toBeNull();
  });

  it("cold-opens a thread the server flagged full, and drops the ghost content", async () => {
    asRemote();
    // 服务端说这个会话 epoch 变了（期间被 clear 过）。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "full", epoch: 4, reason: "epoch_changed" }],
      });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "ghost", contentEpoch: 2,
      items: [{ type: "agentMessage", id: "ghost", text: "stale content" }],
      trimmed: false, bytes: 1,
    });
    state.dataSources["thread/readItems"] = () => ({
      items: [{ type: "agentMessage", id: "i-42", text: "fresh tail" }],
      hasOlder: false,
    });

    render(<App />);
    // 冷开读尾部（不再 resume）；幽灵内容必须被清掉，而不是留在屏上。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    await waitFor(() => expect(screen.queryByText("stale content")).toBeNull());
    await waitFor(() => expect(screen.getByText("fresh tail")).toBeTruthy());
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });


  it("reuses the handshake prefetch for a none-verdict thread instead of reading twice", async () => {
    asRemote();
    // 判 none + 缓存有效 = 只补一次差量。首屏预取已经发过一次（差量形态），
    // 静默补齐分支必须复用它；再发一条就是同一次补齐打两遍线，「每连接一次」
    // 的契约也会形同虚设。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = () => ({
      items: [{ type: "agentMessage", id: "i-new", text: "fresh tail" }],
      hasOlder: false,
    });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "i-old", contentEpoch: 3,
      items: [{ type: "agentMessage", id: "i-old", text: "cached head" }],
      trimmed: false, bytes: 1,
    });
    localStorage.setItem("yi-agent.selectedThread", "t1");

    render(<App />);

    await waitFor(() => expect(screen.getByText("fresh tail")).toBeTruthy());
    // 恰好一条：预取的那条读被静默补齐复用，没有第二条。
    //
    // 形态是**尾部窗口**而非差量：握手发出预取时索引库里的缓存还没读回来
    // （`prefillFromCache` 是异步的），于是「有没有内容可续」无从判断，按保守
    // 的尾部窗口读。这不影响正确性——尾部窗口照样把落后的那几条补上，缓存的
    // 头部由 `upsertItems` 合并保留。
    expect(
      clients[0].requests
        .filter((r) => r.method === "thread/readItems")
        .map((r) => r.params),
    ).toEqual([{ threadId: "t1", limit: 10, compactToolCalls: true }]);
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });

  it("reuses a trimmed cache instead of forcing a full resume, and pages the head on demand", async () => {
    asRemote();
    // 服务端**正确地说 none**（同世代、锚点仍在）。第二阶段删掉了「裁剪 ⇒ 强升
    // full」这条客户端例外：裁剪缓存直接复用，缺掉的头部改由 `hasOlder` +
    // `beforeItemId` 按需补（spec §3.2）。本用例过去钉的是相反的行为，现在钉新契约：
    // 不 resume、缓存尾部直接渲染、头部缺口由分页补上。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = (params) => {
      const p = params as { beforeItemId?: string; afterItemId?: string };
      if (p.beforeItemId === "i-tail") {
        return {
          items: [{ type: "agentMessage", id: "i-head", text: "older head" }],
          hasOlder: false,
          oldestItemId: "i-head",
        };
      }
      // 静默尾部补齐（afterItemId）与其它读：没有新内容。
      return { items: [], hasOlder: false };
    };
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "i-tail", contentEpoch: 3,
      items: [{ type: "agentMessage", id: "i-tail", text: "tail only" }],
      trimmed: true, bytes: 1,
    });

    render(<App />);
    // 缓存直接渲染，绝不 resume。
    await waitFor(() => expect(screen.getByText("tail only")).toBeTruthy());
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
    // 「被裁过」投影成「还有更早」：入口出现，来自缓存自身而非服务端 hasOlder。
    fireEvent.click(await screen.findByRole("button", { name: "加载更早消息" }));
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) =>
            r.method === "thread/readItems" &&
            (r.params as { beforeItemId?: string }).beforeItemId === "i-tail",
        ),
      ).toBe(true),
    );
    await waitFor(() => expect(screen.getByText("older head")).toBeTruthy());
    // 补齐到顶：入口消失。
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "加载更早消息" })).toBeNull(),
    );
  });


  it("catches up a thread the server marked none so a stale tail is filled", async () => {
    asRemote();
    // 服务端说 none：缓存**有效**，但这只表示"不必作废"，**不表示"已是最新"**。
    // 会话在两轮之间又长了几条，而客户端的锚点仍有效，故服务端不会给 full
    // （spec §4.2：落后是正常的并存形状，补齐交给常规路径）。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = () => ({
      items: [{ type: "agentMessage", id: "i-new", text: "fresh tail" }],
    });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "i-old", contentEpoch: 3,
      items: [{ type: "agentMessage", id: "i-old", text: "cached head" }],
      trimmed: false, bytes: 1,
    });

    render(<App />);
    // 必须真的补一次尾部（只读 readItems，不打断任何在途回合）——否则用户永远停在
    // 缓存尾部却以为内容是最新的，而 `turn/start` 又会因"锚点仍在"被放行，正是
    // 本特性要消除的"拿旧信息操作"。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    // 带游标的补齐同样有界：走 `afterItemId` 的差量读也必须带
    // `REMOTE_HISTORY_LIMITS.initialSize`（10），否则服务端可以回无边界的增量
    // （brief Step 3.2 要求 with / without `afterItemId` 两种形态都被钉住；
    // 无游标的形态见 "catches a cold running thread up ..."）。
    expect(
      clients[0].requests.find((r) => r.method === "thread/readItems")?.params,
    ).toEqual({ threadId: "t1", afterItemId: "i-old", limit: 10, compactToolCalls: true });
    await waitFor(() => expect(screen.getByText("fresh tail")).toBeTruthy());
  });

  it("re-tops-up a none thread on a live foreground wake without reconnecting", async () => {
    asRemote();
    // 场景：切回前台时连接**仍然活着**（前一节 `onForegroundWake` 的 `"ping"`
    // 探活判存活）。此时不得重建连接，但覆盖「切后台期间的回合可能已跑完」，
    // 仍要静默补一次当前会话的尾部差量。
    //
    // 这条替代了旧实现里「每次切回一律重连、于是靠重连顺带重补」的行为：
    // 新版判定存活后**没有**重建，故补齐必须单独走 `onSlotAlive`，否则
    // warm idle 会话会永远停在缓存尾部（C2 的残留缺口）。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = () => ({ items: [] });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "i-old", contentEpoch: 3,
      items: [{ type: "agentMessage", id: "i-old", text: "cached head" }],
      trimmed: false, bytes: 1,
    });

    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    const first = clients[0].requests.filter((r) => r.method === "thread/readItems").length;
    expect(first).toBe(1);

    // 活着的前台切回：**不重建**连接，静默补一次当前会话尾部。
    state.pingAnswers = ["ok"];
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/readItems").length,
      ).toBe(2),
    );
    // 存活路径绝不新建客户端：这是本阶段要消灭的抖动。
    expect(clients.length).toBe(1);
    // 且补的是**差量**：带上原连接的尾部游标。
    const reads = clients[0].requests.filter((r) => r.method === "thread/readItems");
    // 差量补齐同样有界：`limit` 恒为 REMOTE_HISTORY_LIMITS.initialSize（10）。
    // 且手机端一律要摘要：大 toolCall 不随补齐过中继。
    expect(reads[reads.length - 1]!.params).toEqual({
      threadId: "t1",
      afterItemId: "i-old",
      limit: 10,
      compactToolCalls: true,
    });

    // 再切回一次：连接依旧存活，故**仍然**不重建，并再补一次差量。
    //
    // 这里有意断言「每次都补」而不是「每连接只补一次」：`onSlotAlive` 是前台
    // 探活的直通路径，不参与 `toppedUp` 的每连接每会话去重（那套只服务于
    // resume 路径的静默补齐）。重复补是安全的——`readItems` 是只读差量、
    // `upsertItems` 按 id 幂等——所以每次切回都对齐一次尾部是本路径的**真实**
    // 契约。若将来到此也加去重，这条会失败并迫使改动者显式面对该决定。
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/readItems").length,
      ).toBe(3),
    );
    expect(clients.length).toBe(1);
    const reads2 = clients[0].requests.filter((r) => r.method === "thread/readItems");
    expect(reads2[reads2.length - 1]!.params).toEqual({
      threadId: "t1",
      afterItemId: "i-old",
      limit: 10,
      compactToolCalls: true,
    });
  });

  it("re-tops-up a none thread on a new connection after a foreground reconnect", async () => {
    asRemote();
    // 半开连接（切后台期间 socket 被掐断、没有 exited）：探活超时 → 兜底重连，
    // 新连接必须为这个会话**再补一次**尾部。
    state.pingAnswers = ["hang"];
    // 服务端裁决 none：缓存不必作废，但可能落后于尾部 ⇒ 静默补齐。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = () => ({ items: [] });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "i-old", contentEpoch: 3,
      items: [{ type: "agentMessage", id: "i-old", text: "cached head" }],
      trimmed: false, bytes: 1,
    });

    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    const first = clients[0].requests.filter((r) => r.method === "thread/readItems").length;
    expect(first).toBe(1);

    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    // 本套用真实定时器：探活要真的走满 `FOREGROUND_PROBE_TIMEOUT_MS` 才判半开
    //（超时预算宽于它）。
    await waitFor(() => expect(clients.length).toBeGreaterThan(1), { timeout: 4000 });
    const last = clients[clients.length - 1];
    await waitFor(() =>
      expect(last.requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
  });

  it("does not let a late cache read re-inject content judged stale", async () => {
    asRemote();
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "full", epoch: 4, reason: "epoch_changed" }],
      });
    // 缓存读故意延迟到 adoptEpoch 之后才 resolve。只延迟**第二次**读（prefill 的
    // 那次）：第一次是挂载预热，必须放行，否则 cacheMetaRef 为空、裁决无从播种
    // 缓存世代，测试就退化成「什么都没验」的空洞用例（曾实测）。读返回**快照**
    // 而非 resolve 时刻的 store：App 会在读到之前把已清空的会话落盘覆盖 ghost。
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    const real = new MemoryContentStore();
    await real.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "ghost", contentEpoch: 2,
      items: [{ type: "agentMessage", id: "ghost", text: "must not come back" }],
      trimmed: false, bytes: 1,
    });
    const ghostSnapshot = (await real.read("t1"))!;
    let reads = 0;
    contentStore.current = {
      read: async (id: string) => {
        if (id === "t1" && (reads += 1) > 1) await gate;
        return id === "t1" ? ghostSnapshot : real.read(id);
      },
      write: (e) => real.write(e),
      delete: (id) => real.delete(id),
      keys: () => real.keys(),
    };

    render(<App />);
    // 冷开读尾部（第二阶段不再 resume）；等到这条读发出即说明裁决已落定。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    // 此刻裁决已判 full 并 adoptEpoch（世代 2→4）。
    release();
    // 读回是异步的：给它足够的 tick 走到回调里，否则断言会早于回调求值而空洞通过。
    await act(async () => { await new Promise((r) => setTimeout(r, 60)); });
    expect(screen.queryByText("must not come back")).toBeNull();
  });

  it("blocks sending on a running thread until its catch-up lands", async () => {
    asRemote();
    state.listStatus = "running";
    contentStore.current = new MemoryContentStore();
    // readItems 挂住：模拟补尾部在途。
    let release!: (v: unknown) => void;
    state.dataSources["thread/readItems"] = () =>
      new Promise((resolve) => { release = resolve; });

    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );

    // 同步中：提示条在（文案「正在同步…」，带省略号），且发送被拦（不发出 turn/start）。
    await waitFor(() => expect(screen.getByText(/正在同步…/)).toBeTruthy());
    const before = clients[0].requests.filter((r) => r.method === "turn/start").length;
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    expect(clients[0].requests.filter((r) => r.method === "turn/start").length).toBe(before);

    // 补完 ⇒ 解禁，提示条退场，且此时真的发得出去。
    // 断言用带省略号的提示条文案，而非裸 `/正在同步/`：被拦时写入的错误文案
    // 「正在同步，请稍候」同样含该子串，会在同步结束后仍留在会话上，裸正则必然
    // 恒不匹配（计划自带的这条断言在计划自己的实现下不可能通过，已实测确认）。
    release({ items: [{ type: "agentMessage", id: "a1", text: "done" }] });
    await waitFor(() => expect(screen.queryByText(/正在同步…/)).toBeNull());
    const turnsBefore = clients[0].requests.filter(
      (r) => r.method === "turn/start" || r.method === "turn/interject",
    ).length;
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(
        clients[0].requests.filter(
          (r) => r.method === "turn/start" || r.method === "turn/interject",
        ).length,
      ).toBe(turnsBefore + 1),
    );
  });

  it("converges out of syncing even when the catch-up fails", async () => {
    asRemote();
    state.listStatus = "running";
    contentStore.current = new MemoryContentStore();
    state.dataSources["thread/readItems"] = () => { throw new Error("boom"); };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    // 失败也必须收敛，否则永久无法发送（spec §11 风险 3）。
    await waitFor(() => expect(screen.queryByText(/正在同步/)).toBeNull());
  });

  it("shows no syncing notice on the desktop path", async () => {
    // 桌面：不调 asRemote()。
    state.listStatus = "running";
    render(<App />);
    // 桌面端 running 会话走只读 readItems（不 resume、不置 syncing），等它落地即可。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    expect(screen.queryByText(/正在同步/)).toBeNull();
    expect(screen.queryByText(/离线内容/)).toBeNull();
  });

  it("does not block sending on switching back to a warm idle thread", async () => {
    asRemote();
    contentStore.current = new MemoryContentStore();
    render(<App />);
    await waitForColdOpen();
    // 尾部已读回并置 warm；此刻会话 idle 且已在订阅窗口内 —— 切回不应置 syncing
    // 也绝不能让用户永久无法发送（设计 §11 风险 3）。
    await waitFor(() => expect(screen.queryByText(/正在同步/)).toBeNull());
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hi" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
  });

  it("sends a contextAnchor and does not resend after stale_context", async () => {
    asRemote();
    contentStore.current = new MemoryContentStore();
    // `turn/start` 报 stale_context（顶层方法的失败由 dataSources 抛出）。
    state.dataSources["turn/start"] = () => {
      throw { code: -32026, data: { code: "stale_context" } };
    };
    render(<App />);
    await waitForColdOpen();

    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));

    await waitFor(() => {
      const turns = clients[0].requests.filter((r) => r.method === "turn/start");
      expect(turns).toHaveLength(1);
      expect((turns[0].params as { contextAnchor?: unknown }).contextAnchor).toBeTruthy();
    });

    // 不自动重发：只提示 + 触发重同步。第二阶段的重同步是再读一次尾部
    // （`thread/readItems`），不是重放全量历史（spec §3.3 第 3 点）。
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/readItems").length,
      ).toBeGreaterThan(1),
    );
    // 发送没有成功：乐观回声（用户气泡）必须回滚，否则转录里会留下一条「已发出」
    // 的幽灵消息；草稿必须保留，用户确认后能重发（spec §7.3「草稿保留」）。
    // 只查**气泡**（用户消息气泡那个 class），不查裸文本：草稿框的值也是 "hello"。
    await waitFor(() =>
      expect(document.querySelector(".bg-blue-600.self-end")).toBeNull(),
    );
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("hello");
    expect(clients[0].requests.filter((r) => r.method === "turn/start")).toHaveLength(1);
  });

  it("does not send a contextAnchor from the desktop path", async () => {
    // 桌面：不调 asRemote()。
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const turn = clients[0].requests.find((r) => r.method === "turn/start");
    expect((turn?.params as { contextAnchor?: unknown } | undefined)?.contextAnchor).toBeUndefined();
  });

  it("declares resumeHints on initialize for a remote client", async () => {
    asRemote();
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: 5, lastServerItemId: "i1", contentEpoch: 3,
      items: [], trimmed: false, bytes: 1,
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    // hints 从缓存元数据组装；缓存是异步读的，故轮询等待那一次 initialize 带上它。
    await waitFor(() => {
      const init = clients[0].requests.find((r) => r.method === "initialize");
      const hints = (init?.params as { resumeHints?: unknown[] } | undefined)?.resumeHints;
      expect(Array.isArray(hints)).toBe(true);
    });
  });

  it("carries a sync-index entry into the very first initialize and prunes zombies after IDB hydration", async () => {
    asRemote();
    // 只预置**同步索引**，不写 IndexedDB：
    // 1) 首帧 `initialize` 必须立即带上该条目（不依赖异步 IDB 遍历）；
    // 2) 随后的 IDB 水合发现盘上其实没有 `t-sync` 时，必须把它从同步索引里清掉，
    //    避免僵尸条目永远留着、每次冷启都错报给服务端。
    localStorage.setItem(
      "yi-agent.contentMetaIndex",
      JSON.stringify({
        version: 1,
        entries: [
          { threadId: "t-sync", savedAt: 42, lastServerItemId: "i9", trimmed: false, contentEpoch: 7 },
        ],
      }),
    );
    render(<App />);
    await waitFor(() => {
      const init = clients[0].requests.find((r) => r.method === "initialize");
      const hints = (init?.params as { resumeHints?: Array<{ threadId: string }> })
        ?.resumeHints;
      expect(hints?.map((h) => h.threadId)).toContain("t-sync");
    });
    await waitFor(() => {
      const raw = localStorage.getItem("yi-agent.contentMetaIndex");
      const parsed = raw ? JSON.parse(raw) : null;
      expect(parsed?.entries ?? []).toEqual([]);
    });
  });

  it("does not send resumeHints from the desktop path", async () => {
    // 不调 asRemote()：桌面路径。
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    const init = clients[0].requests.find((r) => r.method === "initialize");
    expect((init?.params as { resumeHints?: unknown } | undefined)?.resumeHints).toBeUndefined();
  });

  it("drops a deleted thread's cached content and its cache entry", async () => {
    asRemote();
    // 服务端说这个会话已不存在（被另一端删除）——它因此不会出现在 listAll 里。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "drop", epoch: 0, reason: "deleted" }],
      });
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "ghost", contentEpoch: 2,
      items: [{ type: "agentMessage", id: "ghost", text: "deleted transcript" }],
      trimmed: false, bytes: 1,
    });
    render(<App />);
    // 该会话是当前选中：它会被 drop、缓存被删、屏上不留内容。
    await waitFor(() => expect(screen.queryByText("deleted transcript")).toBeNull());
    await waitFor(async () => expect(await contentStore.current!.read("t1")).toBeNull());
  });

  it("keeps a real thread's content when many empty threads are flushed", async () => {
    asRemote();
    // 12 个空会话 + 1 个有内容的会话，塞满 store。
    const ids = Array.from({ length: 12 }, (_, i) => `empty${i}`);
    const allThreads = [
      ...ids.map((id) => ({ thread_id: id, title: id, permission_mode: "normal" as const })),
      { thread_id: "real", title: "real", permission_mode: "normal" as const },
    ];
    state.threads = allThreads;
    seedListCache(allThreads.map((t) => ({ thread_id: t.thread_id, title: t.title })), null);
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "real", savedAt: 1, lastServerItemId: "A",
      items: [{ type: "agentMessage", id: "A", text: "precious" }],
      trimmed: false, bytes: 10,
    });
    state.dataSources["thread/listAll"] = () => ({
      groups: [{
        workspace: "/w", exists: true,
        threads: allThreads.map((t) => ({
          thread_id: t.thread_id, cwd: "/w", model: "m", created_at: 0, updated_at: 0,
          title: t.title, permission_mode: "normal", status: "idle",
        })),
      }],
      pinned: [],
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );
    // 触发页面隐藏 → flushAll
    act(() => hidePage());
    await waitFor(async () => {
      const keys = await contentStore.current!.keys();
      expect(keys).toContain("real");
      // 空会话一个都不该落盘（无论 12 个都写还是只写部分，只要不挤掉 real）
      expect(keys.length).toBe(1);
    });
  });

  it("writes a session with unchanged content only once across two flushes", async () => {
    asRemote();
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" as const }];
    seedListCache([{ thread_id: "t1", title: "one" }], "t1");
    contentStore.current = new MemoryContentStore();
    render(<App />);
    await waitForColdOpen();
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());

    // **必须先有真实内容**：空会话的 `persistContent` 走 `skipped`（Task 2），
    // 一次 `write()` 都不会发生，`writes` 恒为 0，这条用例会以「一次都没写」假绿。
    // 用一条 `item/completed` 通知把内容放进会话。
    act(() => {
      for (const h of state.notifHandlers) {
        h({
          method: "item/completed",
          params: { thread_id: "t1", item: { type: "agentMessage", id: "s1", text: "hello" } },
        });
      }
    });
    await waitFor(() => expect(screen.getByText("hello")).toBeTruthy());

    const before = (contentStore.current as unknown as MemoryContentStore).writes;
    act(() => hidePage());
    await waitFor(() =>
      expect((contentStore.current as unknown as MemoryContentStore).writes).toBeGreaterThan(before),
    );
    const afterFirst = (contentStore.current as unknown as MemoryContentStore).writes;
    act(() => hidePage());   // 内容没变：不应再写
    await new Promise((r) => setTimeout(r, 20));
    expect((contentStore.current as unknown as MemoryContentStore).writes).toBe(afterFirst);
  });

  it("flushes a cold thread whose content arrived only via resume replay", async () => {
    asRemote();
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" as const }];
    seedListCache([{ thread_id: "t1", title: "one" }], null);
    contentStore.current = new MemoryContentStore();
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    // 冷会话走 `thread/resume`（plan 缺失 ⇒ full）。测试替身的 resume **不投递
    // 任何回放帧**（见本文件既有用例的注释），所以内容必须由测试自己派发一条
    // `item/completed` 送进来。resume 成功后的 `flushContent`（App.tsx:913）是
    // 直接调用的，**不经** `schedulePersist` 的防抖——本用例钉的就是这条路径。
    act(() => {
      for (const h of state.notifHandlers) {
        h({
          method: "item/completed",
          params: { thread_id: "t1", item: { type: "agentMessage", id: "A", text: "server text" } },
        });
      }
    });
    await waitFor(() => expect(screen.getByText("server text")).toBeTruthy());
    act(() => hidePage());
    await waitFor(async () => {
      const entry = await contentStore.current!.read("t1");
      expect(entry?.items.map((i) => i.id)).toEqual(["A"]);
    });
  });
});

describe("App mobile offline UX", () => {
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  const seed = (listStatus: "idle" | "running", selectedId: string | null) =>
    localStorage.setItem("yi-agent.threadListCache", JSON.stringify({
      version: 1, savedAt: Date.now(), selectedId, pinned: [],
      groups: [{ workspace: "/w", exists: true, threads: [
        { thread_id: "t1", cwd: "/w", model: "m", created_at: 0, updated_at: 0, title: "one", permission_mode: "normal", status: listStatus },
      ] }],
    }));

  it("marks a cached running badge as possibly stale while offline", async () => {
    asRemote();
    seed("running", "t1");
    // Never resolve the list: stay in `connecting`.
    state.dataSources["thread/listAll"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(screen.getByLabelText("Thread status")).toBeTruthy());
    expect(screen.getByLabelText("Thread status").getAttribute("data-stale")).toBe("true");
  });

  it("keeps the stale badge and send gate on a connected-but-unsynced mobile client, then clears once synced", async () => {
    asRemote();
    seed("running", "t1");
    // `initialize` 立刻成功（状态栏「已连接」），但先扣住 `thread/listAll` ⇒ 尚未对账。
    let resolveList!: (value: unknown) => void;
    state.dataSources["thread/listAll"] = () =>
      new Promise((resolve) => {
        resolveList = resolve;
      });
    render(<App />);
    // 1) 连接态已就绪：状态栏不再停在「正在连接…」。
    await waitFor(() =>
      expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"),
    );
    // 2) 但缓存徽标仍在：列表没到，屏上还是缓存快照。
    expect(document.querySelector('[data-stale="true"]')).not.toBeNull();
    // 3) 发送被拦，草稿保留。
    const box = await screen.findByPlaceholderText(/Type a message/);
    fireEvent.change(box, { target: { value: "wait for sync" } });
    fireEvent.click(screen.getByRole("button", { name: /send/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false),
    );
    expect((box as HTMLTextAreaElement).value).toBe("wait for sync");
    // 4) `thread/listAll` 返回后对账完成：缓存徽标消失。
    resolveList({
      groups: [
        {
          workspace: "/w",
          exists: true,
          threads: [
            {
              thread_id: "t1",
              cwd: "/w",
              model: "m",
              created_at: 0,
              updated_at: 0,
              title: "one",
              permission_mode: "normal",
              status: "running",
            },
          ],
        },
      ],
    });
    await waitFor(() =>
      expect(document.querySelector('[data-stale="true"]')).toBeNull(),
    );
  });

  it("does not mark desktop cached badges stale when the list is unsynced", async () => {
    // 桌面路径（不调 asRemote）：`setListSynced` 也走 false，但这三道闸门都套了
    // `isRemoteClient()`，桌面端行为必须与改造前一致（spec §4.5）。
    //
    // 桌面读的是**另一个**缓存键。写错键会让会话根本不出现、徽标自然也不 stale，
    // 那样这条用例会空转通过——断言必须钉在「行确实渲染出来了」之上。
    localStorage.setItem(
      "yi-agent.desktop.threadListCache",
      JSON.stringify({
        version: 1, savedAt: Date.now(), selectedId: "t1", pinned: [],
        groups: [{ workspace: "/w", exists: true, threads: [
          { thread_id: "t1", cwd: "/w", model: "m", created_at: 0, updated_at: 0, title: "desk-one", permission_mode: "normal", status: "running" },
        ] }],
      }),
    );
    state.dataSources["thread/listAll"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"),
    );
    // 行必须先存在（证明我们真的在看一个「有缓存内容」的桌面首屏）。
    await waitFor(() => expect(screen.getByText("desk-one")).toBeTruthy());
    // 状态点必须真的渲染出来（它是 stale 唯一的表现形式）：没有它，下面那条
    // `[data-stale=true] 为 null` 只是「什么都没画」，不是「画了但没标脏」。
    const dot = screen.getByLabelText("Thread status");
    expect(dot.getAttribute("data-status")).toBe("running");
    expect(dot.getAttribute("data-stale")).toBeNull();
  });

  it("refuses to send while offline and keeps the draft", async () => {
    asRemote();
    seed("idle", "t1");
    state.dataSources["thread/listAll"] = () => new Promise(() => {});
    render(<App />);
    const box = await screen.findByPlaceholderText(/Type a message/);
    fireEvent.change(box, { target: { value: "hello offline" } });
    fireEvent.click(screen.getByRole("button", { name: /send/i }));
    // No turn/start went out, and the text is still there.
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false));
    expect((box as HTMLTextAreaElement).value).toBe("hello offline");
  });

  /**
   * 用户报的「更新时间显示 20xxxd」。
   *
   * 现场条件（全部是冷启动的正常形状，不需要任何异常）：
   * ① 手机端首帧 `status` 还不是 `connected` ⇒ `offline` 为真；
   * ② 从列表缓存恢复的会话正在 `thread/resume`（`syncState === "syncing"`）；
   * ③ 该会话**没有**内容缓存条目（首屏缓存里只有列表、或内容已被 LRU 淘汰）
   *    ⇒ `cachedAt` 里没有它。
   *
   * 旧代码把 ② 当成「离线内容」，`savedAt` 取 `cachedAt.get(id) ?? null` 再被
   * `?? 0` 兜成 0，`formatRelativeTime(0)` = 1970 年 ⇒ 渲染「更新于 20758d」。
   * 提示条本该只在「确实正显示缓存内容」时出现，时间未知时也不该编造天数。
   */
  it("never renders a bogus day count in the offline notice", async () => {
    asRemote();
    seed("idle", "t1");
    contentStore.current = new MemoryContentStore();
    // 握手顺序是 initialize → listAll → selectThread(冷开读尾部) → setStatus("connected")，
    // 故让那条尾部读挂起就足以同时满足 ①②：status 仍停在 connecting（offline 为真），
    // 而该会话的 syncState 已被置为 syncing。
    state.dataSources["thread/readItems"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    const notice = await screen.findByText(/离线内容|正在同步|内容未缓存/);
    expect(notice.textContent ?? "").not.toMatch(/\d{3,}d/);
    // 时间真的算不出来（该会话没有内容缓存）时，不要编一个天数。
    expect(notice.textContent ?? "").not.toContain("20758");
    // 而且不能声称是「离线内容」：这个会话根本没有缓存条目，正文区是空的。
    expect(notice.textContent ?? "").not.toContain("离线内容");
  });
});

describe("App mobile reopen keeps the selection", () => {
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  const threads = () => [
    { thread_id: "t1", title: "one", permission_mode: "normal" as const },
    { thread_id: "t2", title: "two", permission_mode: "normal" as const },
  ];

  const resumedOn = (client: { requests: { method: string; params: unknown }[] }) =>
    client.requests
      .filter((r) => r.method === "thread/resume")
      .map((r) => (r.params as { threadId: string }).threadId);

  /** 远端冷开"打开了哪些会话"的证据：尾部读（`thread/readItems`）的 threadId。 */
  const openedOn = (client: { requests: { method: string; params: unknown }[] }) =>
    client.requests
      .filter((r) => r.method === "thread/readItems")
      .map((r) => (r.params as { threadId: string }).threadId);

  // 模拟一台「切后台后 socket 已被系统掐断」的手机：宿主先报 exited（App 据此清
  // 掉 warm，新进程的记忆确实是空的），用户仍在看 t2；随后 App 切回前台，前台
  // 唤醒立刻重建客户端并重放整趟握手。重放里 selectThread 是冷会话（warm 已清），
  // 于是真的会发 thread/resume —— 修复前它挑的是列表第一条 t1，修复后保持 t2。
  const foregroundAfterDeadSocket = () => {
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    act(() => document.dispatchEvent(new Event("visibilitychange")));
  };

  it("keeps the current thread across a foreground reconnect (remote)", async () => {
    asRemote();
    state.threads = threads();
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    fireEvent.click(screen.getByText("two"));
    // 第二阶段远端冷开读尾部，不再 resume：选中 t2 的证据是发出了一条 t2 的尾部读。
    await waitFor(() => expect(openedOn(clients[0])).toContain("t2"));
    clients[0].requests.length = 0;
    foregroundAfterDeadSocket();
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    await waitFor(() =>
      expect(clients[clients.length - 1].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );
    // 重连绝不能把选中的会话踢回第一条：并且保留的会话要被**真正**重新打开
    // （新进程记忆为空，冷会话 ⇒ 一条新的尾部读），否则视图留着而实时更新静默停摆。
    const last = clients[clients.length - 1];
    await waitFor(() => expect(openedOn(last)).toContain("t2"));
    expect(openedOn(last)).not.toContain("t1");
    expect(
      last.requests.some(
        (r) =>
          r.method === "thread/subscribe" &&
          ((r.params as { threadIds?: string[] }).threadIds ?? []).includes("t2"),
      ),
    ).toBe(true);
  });


  it("keeps the current thread across a foreground reconnect on the desktop too", async () => {
    state.threads = threads();
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(resumedOn(clients[0])).toContain("t2"));
    clients[0].requests.length = 0;
    foregroundAfterDeadSocket();
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    await waitFor(() =>
      expect(clients[clients.length - 1].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );
    // 桌面端同样保持：切到别的 app 再回来，看到的还是离开时那条会话。
    const last = clients[clients.length - 1];
    await waitFor(() => expect(resumedOn(last)).toContain("t2"));
    expect(resumedOn(last)).not.toContain("t1");
  });

  it("still falls back to the first thread when the current one is gone", async () => {
    state.threads = threads();
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(resumedOn(clients[0])).toContain("t2"));
    // 服务端列表里已经没有 t2：必须回落第一条，而不是抱着一个不存在的会话。
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    clients[0].requests.length = 0;
    foregroundAfterDeadSocket();
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    await waitFor(() => expect(resumedOn(clients[clients.length - 1])).toContain("t1"));
  });
});

describe("App cold start restores the last selected thread", () => {
  beforeEach(() => {
    localStorage.setItem("yi-agent.selectedThread", "t2");
  });
  afterEach(() => {
    localStorage.removeItem("yi-agent.selectedThread");
  });

  it("resumes the thread that was selected before the app quit", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(
        clients[0].requests
          .filter((r) => r.method === "thread/resume")
          .map((r) => (r.params as { threadId: string }).threadId),
      ).toContain("t2"),
    );
    const resumed = clients[0].requests
      .filter((r) => r.method === "thread/resume")
      .map((r) => (r.params as { threadId: string }).threadId);
    expect(resumed).not.toContain("t1");
  });

  it("falls back to the first thread when the remembered one is gone", async () => {
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    render(<App />);
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) =>
            r.method === "thread/resume" &&
            (r.params as { threadId: string }).threadId === "t1",
        ),
      ).toBe(true),
    );
  });

  it("records the selection so the next cold start can use it", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() => expect(screen.getByText("two")).toBeTruthy());
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(localStorage.getItem("yi-agent.selectedThread")).toBe("t2"),
    );
  });
});

describe("App reasoning effort wiring", () => {
  it("writes the session override and reflects the server-pushed effort", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    fireEvent.click(await screen.findByRole("button", { name: /推理档位/ }));
    fireEvent.click(screen.getByRole("menuitemradio", { name: "high" }));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/setReasoningEffort",
        params: { threadId: "t1", effort: "high" },
      }),
    );
    // 以回包为准更新控件。
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /推理档位/ }).textContent).toContain("high"),
    );

    // 另一客户端改了 effort：服务端广播，桌面控件回显。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "thread/reasoningEffortChanged", params: { thread_id: "t1", effort: "xhigh" } });
    });
    await waitFor(() =>
      expect(screen.getByRole("button", { name: /推理档位/ }).textContent).toContain("xhigh"),
    );
  });
});

describe("App reasoning rendering", () => {
  it("keeps each turn's CoT block before that turn's answer", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const notify = (n: unknown) =>
      act(() => {
        for (const cb of state.notifHandlers) cb(n);
      });

    // 真实顺序：开启项(user) → CoT 增量 → 开启项(agent) → 正文增量。
    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "userMessage", id: "user-1", text: "q1" } } });
    notify({ method: "thread/reasoningDelta", params: { thread_id: "t1", text: "T1", kind: "Content" } });
    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "agentMessage", id: "a1", text: "" } } });
    notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: "answer-one" } });

    // 第二轮。
    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "userMessage", id: "user-2", text: "q2" } } });
    notify({ method: "thread/reasoningDelta", params: { thread_id: "t1", text: "T2", kind: "Content" } });
    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "agentMessage", id: "a2", text: "" } } });
    notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a2", delta: "answer-two" } });

    // 主对话流默认折叠已完结回合的过程项：两轮的 CoT 块各自收进自己的折叠区，先点开。
    const toggles = Array.from(
      document.querySelectorAll("[data-turn-process-top-toggle]"),
    ) as HTMLButtonElement[];
    expect(toggles).toHaveLength(2);
    for (const t of toggles) fireEvent.click(t);

    // 两轮的 CoT 各自成块，不是尾部一个合并块。
    const blocks = await screen.findAllByTestId("reasoning-block");
    expect(blocks).toHaveLength(2);
    const q1 = screen.getByText("q1");
    const a1 = screen.getByText("answer-one");
    const q2 = screen.getByText("q2");
    const a2 = screen.getByText("answer-two");
    const before = (a: Element, b: Element) =>
      Boolean(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING);
    // q1 | 思考[T1] | A1 | q2 | 思考[T2] | A2
    expect(before(q1, blocks[0])).toBe(true);
    expect(before(blocks[0], a1)).toBe(true);
    expect(before(a1, q2)).toBe(true);
    expect(before(q2, blocks[1])).toBe(true);
    expect(before(blocks[1], a2)).toBe(true);
  });
});

describe("App keeps following a reply the CoT block displaced", () => {
  it("passes the visible-text counter down so the transcript follows a non-tail stream", async () => {
    // 这条用例守的是**接线**：`Session.textVersion` 必须真的传到 `ChatView`。
    // 单纯在 `ChatView` 里加依赖不够——宿主忘了传，行为就退回旧样子（回答被
    // CoT 块顶到非尾部后视口冻住），而组件级测试仍然全绿。
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const notify = (n: unknown) =>
      act(() => {
        for (const cb of state.notifHandlers) cb(n);
      });
    // 空会话首页改造后，空主会话渲染的是居中的 home 布局、没有转录滚动容器；
    // 先投递第一条用户消息把对话态建立起来，再取滚动容器。这与真实路径一致
    // （发出首条消息即离开首页）。
    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "userMessage", id: "user-0", text: "q0" } } });
    const scroller = await waitFor(() => {
      const el = document.querySelector<HTMLElement>("[data-thread-id].overflow-y-auto");
      expect(el).toBeTruthy();
      return el as HTMLElement;
    });
    const metrics = { scrollHeight: 1000, clientHeight: 400, scrollTop: 600 };
    Object.defineProperty(scroller, "scrollHeight", { configurable: true, get: () => metrics.scrollHeight });
    Object.defineProperty(scroller, "clientHeight", { configurable: true, get: () => metrics.clientHeight });
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => metrics.scrollTop,
      set: (v: number) => {
        metrics.scrollTop = v;
      },
    });

    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "userMessage", id: "user-1", text: "q1" } } });
    notify({ method: "item/started", params: { thread_id: "t1", item: { type: "agentMessage", id: "a1", text: "" } } });
    notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: "answer" } });
    fireEvent.scroll(scroller);

    // CoT resumes after the answer started: the block lands at the tail and the
    // still-streaming reply is displaced to `length - 2`.
    notify({ method: "thread/reasoningDelta", params: { thread_id: "t1", text: "thinking", kind: "Content" } });

    // Only the text grows now. Item count, tail text and error are all unchanged.
    metrics.scrollHeight = 1200;
    notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: " and more" } });

    expect(metrics.scrollTop).toBe(1200);
  });
});

describe("App 后台进程接线", () => {
  const runningProcess = {
    process_id: "proc_1",
    name: "dev",
    pid: 4242,
    command: "npm run dev",
    cwd: "/w",
    status: { state: "running" },
    ready: false,
    on_exit: "kill",
    exit_code: null,
    elapsed_sec: 1.5,
  };

  const readCount = () =>
    clients[0].requests.filter((r) => r.method === "process/read").length;

  /**
   * 状态栏那颗入口是栏收起时唯一能看出「后台还在跑」的地方。
   *
   * 它曾只反映子 agent：只有后台进程在跑时入口一片安静，用户以为没有东西在动。
   * 下面两条把「只有进程」与「进程 + 子 agent 并存」两种组合钉住。
   */
  it("状态栏入口没有子 agent 时也能看到后台进程在跑", async () => {
    state.processes = [runningProcess];
    render(<App />);
    const entry = await screen.findByLabelText("会话详情面板");

    // 面板仍收着：入口自己带着进程图标与活跃/总数。
    await waitFor(() => expect(entry.textContent).toContain("1/1"));
    const icon = entry.querySelector("[data-process-status-icon]");
    expect(icon).not.toBeNull();
    expect(icon!.getAttribute("data-variant")).toBe("ring");
    // 没有子 agent，就不该凭空多出一个子 agent 环。
    expect(entry.querySelector("[data-subagent-status-icon]")).toBeNull();
  });

  it("状态栏入口同时显示活跃子 agent 与活跃后台进程", async () => {
    state.processes = [runningProcess];
    state.dataSources["agent/children/list"] = () => ({
      children: [
        { taskId: "task-1", objective: "整理日志", state: "running", lastStep: null },
        { taskId: "task-2", objective: "已完成", state: "completed", lastStep: null },
      ],
    });
    render(<App />);
    const entry = await screen.findByLabelText("会话详情面板");

    await waitFor(() => expect(entry.textContent).toContain("1/2"));
    expect(entry.querySelector("[data-subagent-status-icon]")).not.toBeNull();
    // 进程那一段是独立的图标 + 活跃数，不并进子 agent 的分子分母（spec §4.2：
    // 子 agent 在跑时进程只报活跃条数，两个「分子/分母」并排会读成四个数字）。
    await waitFor(() =>
      expect(entry.querySelector("[data-process-status-icon]")).not.toBeNull(),
    );
    expect(entry.textContent).toContain("·1");
  });

  it("shows the process tab and lists a process reported by process/list", async () => {
    state.processes = [runningProcess];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await openDetailTab("processes");
    expect(await screen.findByText("dev")).toBeTruthy();
  });

  it("refetches the process list when process/updated arrives", async () => {
    state.processes = [runningProcess];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const before = clients[0].requests.filter((r) => r.method === "process/list").length;

    // 通知只是"该重拉了":服务端不把权威数据放在事件里。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "process/updated",
          params: { thread_id: "t1", process_id: "proc_1", state: "exited" },
        });
      }
    });

    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "process/list").length,
      ).toBeGreaterThan(before),
    );
  });

  it("opens a detail that polls process/read, and stops polling once closed", async () => {
    state.processes = [runningProcess];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await openDetailTab("processes");
    fireEvent.click(await screen.findByRole("button", { name: /查看进程 dev/ }));

    await waitFor(() => expect(readCount()).toBeGreaterThan(0));
    expect(await screen.findByText(/ready on 3000/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /返回进程列表/ }));
    const settled = readCount();
    // 轮询间隔 500ms:等 1.2s;若清理没生效,计数必然增长。
    await new Promise((r) => setTimeout(r, 1200));
    expect(readCount()).toBe(settled);
  });

  it("polls process/read as a snapshot so the pane shows history, not only the last tick", async () => {
    state.processes = [runningProcess];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await openDetailTab("processes");
    fireEvent.click(await screen.findByRole("button", { name: /查看进程 dev/ }));

    await waitFor(() => expect(readCount()).toBeGreaterThan(0));
    // 面板每次都用回包整体替换文本,因此回包必须是"至今为止的输出"。
    // 带 cursor 的增量读只返回新增切片,会把这些历史一帧帧丢弃。
    const reads = clients[0].requests.filter((r) => r.method === "process/read");
    for (const read of reads) {
      expect(read.params).not.toHaveProperty("cursor");
    }
  });

  it("kills via process/kill and refetches the list", async () => {
    state.processes = [runningProcess];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    await openDetailTab("processes");
    fireEvent.click(await screen.findByRole("button", { name: /查看进程 dev/ }));

    fireEvent.click(await screen.findByRole("button", { name: "终止进程" }));
    fireEvent.click(await screen.findByRole("button", { name: "确认终止" }));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "process/kill",
        params: { thread_id: "t1", process_id: "proc_1" },
      }),
    );
  });
});

describe("App lead entry reachability", () => {
  /// 组长由服务端 `thread/listAll` 懒建（不做客户端补建）。这一组用例钉的是
  /// 「侧栏直接展示服务端下发的组长」与「客户端一次 thread/lead 都不发」。
  it("shows the lead delivered by the server list, with no client-side backfill", async () => {
    // 服务端已经为 /w 种好了组长：listAll 直接把它下发。
    state.leadCwds = ["/w"];
    render(<App />);
    await waitFor(() => expect(screen.getByText("组长")).toBeTruthy());
    // 客户端不再补建：thread/lead 一次都不该出现。
    expect(clients[0].requests.map((r) => r.method)).not.toContain("thread/lead");
    expect(state.leadAttempts).toEqual([]);
    // 组长归位到本项目组的第一行。
    const row = document.querySelector<HTMLElement>("[data-lead-row]");
    expect(row).not.toBeNull();
    expect(row!.getAttribute("data-thread-row")).toBe("lead-/w");
  });

  it("does not invent a lead when the server sends none", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    expect(screen.queryByText("组长")).toBeNull();
    expect(clients[0].requests.map((r) => r.method)).not.toContain("thread/lead");
  });

  it("never asks for a lead when the flag is off", async () => {
    state.leadFlagEnabled = false;
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());
    expect(state.leadAttempts).toEqual([]);
    expect(clients[0].requests.map((r) => r.method)).not.toContain("thread/lead");
  });
});

describe("App lead avatar", () => {
  it("updates the lead avatar in place from thread/avatarChanged without re-listing", async () => {
    state.leadCwds = ["/w"];
    render(<App />);
    await waitFor(() => expect(screen.getByText("组长")).toBeTruthy());
    const trigger = screen.getByRole("button", { name: "更换组长头像" });
    expect(trigger.textContent).toContain("🧭");

    const listAllCount = () =>
      clients[0].requests.filter((r) => r.method === "thread/listAll").length;
    const before = listAllCount();

    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "thread/avatarChanged",
          params: { thread_id: "lead-/w", avatar: "🦊" },
        });
      }
    });

    await waitFor(() =>
      expect(screen.getByRole("button", { name: "更换组长头像" }).textContent).toContain("🦊"),
    );
    // 就地更新，不额外重拉整份列表。
    expect(listAllCount()).toBe(before);
  });

  it("rolls back the optimistic avatar when thread/setAvatar fails", async () => {
    state.leadCwds = ["/w"];
    state.rejectCode = { "thread/setAvatar": -32000 };
    render(<App />);
    await waitFor(() => expect(screen.getByText("组长")).toBeTruthy());

    fireEvent.click(screen.getByRole("button", { name: "更换组长头像" }));
    fireEvent.click(screen.getByRole("button", { name: "🦊" }));

    // 乐观更新应发出请求；失败后回滚到默认 🧭（不是停在 🦊）。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/setAvatar")).toBe(true),
    );
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "更换组长头像" }).textContent).toContain("🧭"),
    );
    expect(screen.getByRole("button", { name: "更换组长头像" }).textContent).not.toContain("🦊");
  });
});

describe("拖入路径", () => {
  it("drop 落在输入卡片上时把路径写进当前会话草稿", async () => {
    render(<App />);
    // 首屏自动 resume 第一条会话后，输入框才不是 disabled。
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({ payload: { type: "drop", paths: ["/Users/me/My Docs"], position: { x: 10, y: 10 } } });
    });
    const ta = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(ta.value).toBe('"/Users/me/My Docs"');
    // 光标必须落在插入块的末尾：App 把 `caretSeek` 交给 MessageInput，由它
    // `setSelectionRange`。含空格的路径带引号后长 19，故 19。
    expect(ta.selectionStart).toBe(19);
    expect(ta.selectionEnd).toBe(19);
  });

  it("连续两次 drop 都把光标放在新插入块的末尾", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    const ta = screen.getByRole("textbox") as HTMLTextAreaElement;
    // 第一次：空草稿 → 19 个字符，光标 19。
    await act(async () => {
      dragDrop.fn?.({ payload: { type: "drop", paths: ["/Users/me/My Docs"], position: { x: 10, y: 10 } } });
    });
    expect(ta.value).toBe('"/Users/me/My Docs"');
    expect(ta.selectionStart).toBe(19);
    // 第二次前把光标挪回行首（走组件自己的 onSelect 通路，与用户点一下行首同路）。
    // 这一步是这条用例能否证伪的关键：jsdom 在 `value` 被赋值时会把选区挪到**全文
    // 末尾**，所以「插在末尾」的第二次插入无论 caretSeek 在不在，选区都恰好等于
    // 插入块末尾（19 → 39），证伪不了任何东西。只有让第二次插入落在文本**中间**，
    // 「插入块末尾」(19) 与「全文末尾」(38) 才分开，而把光标放到 19 只能靠
    // caretSeek 这条 App→MessageInput 通路。
    ta.setSelectionRange(0, 0);
    fireEvent.select(ta);
    await act(async () => {
      dragDrop.fn?.({ payload: { type: "drop", paths: ["/Users/me/My Docs"], position: { x: 10, y: 10 } } });
    });
    // 行首插入不加前导空格（needsSpace 只在光标前有内容且不以空白结尾时成立）。
    expect(ta.value).toBe('"/Users/me/My Docs""/Users/me/My Docs"');
    expect(ta.selectionStart).toBe(19);
    expect(ta.selectionEnd).toBe(19);
  });

  it("drop 落在卡片之外时不改草稿", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({ payload: { type: "drop", paths: ["/a"], position: { x: 900, y: 900 } } });
    });
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("");
  });

  it("拖入白名单文档与图片时直接生成待发附件卡片而不改草稿", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });

    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/10_ES_2021.pdf", "/tmp/shot.png"],
          position: { x: 10, y: 10 },
        },
      });
    });

    const ta = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(ta.value).toBe("");
    const chips = screen.getByTestId("attachment-chips");
    expect(chips.textContent).toContain("10_ES_2021.pdf");
    expect(chips.textContent).toContain("shot.png");
  });

  it("混合拖入 PDF 与目录时：PDF 成附件卡片，目录路径插入草稿", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });

    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/report.pdf", "/Users/me/My Docs"],
          position: { x: 10, y: 10 },
        },
      });
    });

    const ta = screen.getByRole("textbox") as HTMLTextAreaElement;
    expect(ta.value).toBe('"/Users/me/My Docs"');
    const chips = screen.getByTestId("attachment-chips");
    expect(chips.textContent).toContain("report.pdf");
  });

  it("重复拖入同一文档时按 path 去重只保留一张卡片", async () => {
    render(<App />);
    await waitFor(() => expect(screen.getByRole("textbox")).toBeTruthy());
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });

    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/report.pdf"],
          position: { x: 10, y: 10 },
        },
      });
    });
    await act(async () => {
      dragDrop.fn?.({
        payload: {
          type: "drop",
          paths: ["/tmp/report.pdf"],
          position: { x: 10, y: 10 },
        },
      });
    });

    expect(screen.getAllByRole("button", { name: "移除 report.pdf" })).toHaveLength(1);
  });
});

describe("session search (Cmd+F)", () => {
  /** 推进到 initialize 之后（App 挂载即发 initialize）。 */
  async function settle() {
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    // 会话列表就绪（默认线程标题是 "one"），主区域才有转录可搜。
    await screen.findByText("one");
  }

  function pressCmdF() {
    const event = new KeyboardEvent("keydown", {
      key: "f",
      metaKey: true,
      bubbles: true,
      cancelable: true,
    });
    document.dispatchEvent(event);
    return event;
  }

  /**
   * 查找条。**不能**用 `getByRole("searchbox")`：侧栏本来就有一个
   * `aria-label="搜索会话"` 的搜索框，两者角色相同会撞车。这里按查找条自己的
   * 无障碍名收窄。
   */
  const findBar = () => screen.queryByRole("searchbox", { name: "查找文本" });

  // 搜索是常开功能，不再由 flag 门控：不 mock 任何 flag 也必须能打开。
  it("opens the search bar on Cmd+F", async () => {
    render(<App />);
    await settle();
    pressCmdF();
    expect(await screen.findByRole("searchbox", { name: "查找文本" })).toBeTruthy();
  });

  it("swallows the keypress so the webview does not run its own find", async () => {
    render(<App />);
    await settle();
    const event = pressCmdF();
    expect(event.defaultPrevented).toBe(true);
  });

  it("closes the search bar on Escape", async () => {
    render(<App />);
    await settle();
    pressCmdF();
    await screen.findByRole("searchbox", { name: "查找文本" });
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(findBar()).toBeNull());
  });

  it("does not open the search bar while a modal is up", async () => {
    render(<App />);
    await settle();
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    await screen.findByRole("tab", { name: "实验功能" });
    pressCmdF();
    expect(findBar()).toBeNull();
  });

  it("never asks the server whether search is allowed", async () => {
    // 搜索是常开功能：`flags/list` 里不该再出现 session_search，前端也不该为它
    // 多发一次请求。若有人把 flag 加回来，这条会失败。
    render(<App />);
    await settle();
    pressCmdF();
    await screen.findByRole("searchbox", { name: "查找文本" });
    const flagRows = clients[0].requests.filter((r) => r.method === "flags/list");
    expect(flagRows.length).toBeGreaterThan(0);
    expect(clients[0].requests.some((r) => r.method === "flags/set")).toBe(false);
  });

  it("does not open the search bar before a session is selected", async () => {
    state.threads = [];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "initialize")).toBe(true),
    );
    pressCmdF();
    expect(findBar()).toBeNull();
  });
});

describe("App non-active transcript reclamation", () => {
  /**
   * 桌面端内存治理（项 1）：非当前、空闲会话的正文超过 LRU 预算后会被脱水
   * （`Session.evictTranscript` + 重置分页 + 移出 `warm`），切回时按冷开重拉；
   * 元数据（草稿等）必须原样保留。正在运行的会话属于豁免集合，绝不回收。
   */
  const seedThreads = (ids: string[]) => {
    state.threads = ids.map((id) => ({ thread_id: id, title: id, permission_mode: "normal" as const }));
  };

  const notifyCompleted = (threadId: string, id: string, text: string) => {
    act(() => {
      for (const h of state.notifHandlers) {
        h({
          method: "item/completed",
          params: { thread_id: threadId, item: { type: "agentMessage", id, text } },
        });
      }
    });
  };

  const resumesFor = (threadId: string) =>
    clients[0].requests.filter(
      (r) => r.method === "thread/resume" && (r.params as { threadId?: string } | undefined)?.threadId === threadId,
    ).length;

  /** 点开侧栏里的第 i 条会话，等它冷开落定，再塞进一条服务端正文。 */
  async function openWithContent(id: string, text: string) {
    fireEvent.click(screen.getByText(id));
    await waitFor(() => expect(resumesFor(id)).toBe(1));
    notifyCompleted(id, `a-${id}`, text);
    await waitFor(() => expect(screen.getByText(text)).toBeTruthy());
  }

  it("evicts the oldest idle transcript past the budget and keeps its draft", async () => {
    const ids = Array.from({ length: 8 }, (_, i) => `t${i + 1}`);
    seedThreads(ids);
    render(<App />);
    await waitFor(() => expect(screen.getByText("t1")).toBeTruthy());
    // 挂载即自动冷开第一条。
    await waitFor(() => expect(resumesFor("t1")).toBe(1));
    notifyCompleted("t1", "a-t1", "t1 content");
    await waitFor(() => expect(screen.getByText("t1 content")).toBeTruthy());
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "t1 draft" } });

    // 依次打开 t2..t8，每条都留下一条正文：第 8 条时正文驻留数达 7，超过预算 6。
    for (let i = 2; i <= 8; i += 1) {
      await openWithContent(`t${i}`, `content t${i}`);
    }

    // 最旧的 t1 已被脱水：切回它必须重新走冷开（第二次 resume）。
    expect(resumesFor("t1")).toBe(1);
    fireEvent.click(screen.getByText("t1"));
    await waitFor(() => expect(resumesFor("t1")).toBe(2));

    // 元数据不受回收影响：草稿仍在输入框里。
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("t1 draft");

    // 对照：仍在预算内的 t7 是 warm 命中，切回不重发 resume。
    const t7Resumes = resumesFor("t7");
    fireEvent.click(screen.getByText("t7"));
    await new Promise((r) => setTimeout(r, 0));
    expect(resumesFor("t7")).toBe(t7Resumes);
  });

  // 这条用例的保护**来自正文断言**，不要把它简化成只看 `resumesFor(...)`：
  // 桌面端点开运行中会话走只读 `thread/readItems`，永远不发 `thread/resume`，
  // 所以「resume 次数不变」对受保护与受回收两种情况都成立，单看它是空的。
  it("never evicts a running thread's transcript", async () => {
    const ids = Array.from({ length: 8 }, (_, i) => `t${i + 1}`);
    seedThreads(ids);
    render(<App />);
    await waitFor(() => expect(screen.getByText("t1")).toBeTruthy());
    await waitFor(() => expect(resumesFor("t1")).toBe(1));
    notifyCompleted("t1", "a-t1", "t1 running content");
    await waitFor(() => expect(screen.getByText("t1 running content")).toBeTruthy());
    act(() => {
      for (const h of state.notifHandlers) {
        h({ method: "thread/status/updated", params: { thread_id: "t1", status: "running" } });
      }
    });

    // 打开 7 条更新的空闲会话，每次都留下正文；t1 始终是最旧的那条。
    for (let i = 2; i <= 8; i += 1) {
      await openWithContent(`t${i}`, `content t${i}`);
    }

    // t1 是运行中会话：即使它最旧也不会被回收，切回不触发 resume，正文仍在。
    const before = resumesFor("t1");
    fireEvent.click(screen.getByText("t1"));
    await new Promise((r) => setTimeout(r, 0));
    expect(resumesFor("t1")).toBe(before);
    expect(screen.getByText("t1 running content")).toBeTruthy();
  });

  it("restores an evicted thread's cached snapshot before the cold replay lands", async () => {
    // 回收只清内存、盘上快照仍在。切回时必须先由 `prefillFromCache` 把快照垫上
    // （用户零白屏），再走全量 `thread/resume` 补齐——与冷启动打开该会话一致。
    // 回收若仍让 `confirmedHistory` 声称「已对过账」，预填会被跳过，这里就会
    // 先白屏等一次完整回放。
    const ids = Array.from({ length: 8 }, (_, i) => `t${i + 1}`);
    seedThreads(ids);
    render(<App />);
    await waitFor(() => expect(screen.getByText("t1")).toBeTruthy());
    await waitFor(() => expect(resumesFor("t1")).toBe(1));
    notifyCompleted("t1", "a-t1", "cached t1 body");
    await waitFor(() => expect(screen.getByText("cached t1 body")).toBeTruthy());

    // 8 条都留下正文；打开第 8 条时正文驻留数达 8、超预算 2，t1 是最旧的。
    for (let i = 2; i <= 8; i += 1) {
      await openWithContent(`t${i}`, `content t${i}`);
    }

    // 把冷开的重放扣住：此刻若没有缓存预填，屏上就是空的。
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    fireEvent.click(screen.getByText("t1"));
    await waitFor(() => expect(resumesFor("t1")).toBe(2));
    // 「瞬显」：正文来自 IndexedDB 快照，不等重放落地。
    await waitFor(() => expect(screen.getByText("cached t1 body")).toBeTruthy());
    // 补齐必须是全量重放；桌面端的补齐读（运行中会话的只读快照）也不能锚定在
    // 一段已不在内存里的历史上。
    expect(
      clients[0].requests.some(
        (r) => r.method === "thread/readItems" &&
          typeof (r.params as { afterItemId?: unknown } | undefined)?.afterItemId === "string",
      ),
    ).toBe(false);
  });

  it("restores an evicted remote thread from cache with a tail read, not a stale delta", async () => {
    // 远端最坏情形：服务端 plan 判 `none`（缓存仍有效、锚点仍在），而客户端刚把
    // 正文回收掉。若照旧用缓存游标发差量读，锚点之前的历史已不在内存里，屏上
    // 只会剩「缓存之后的新帧」；缓存预填又因 `confirmedHistory` 未摘而跳过。
    // 这里把两条都钉住：先垫快照，再发完整尾部读。
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    state.platformUa =
      "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    // 尾部读回该会话的正文；差量读只回一条「新帧」——真走了差量就拿不到原文。
    state.dataSources["thread/readItems"] = (params) => {
      const p = params as { threadId: string; afterItemId?: string; beforeItemId?: string };
      if (p.beforeItemId) return { items: [], hasOlder: false };
      if (p.afterItemId) {
        return { items: [{ type: "agentMessage" as const, id: `late-${p.threadId}`, text: `late ${p.threadId}` }] };
      }
      return {
        items: [{ type: "agentMessage" as const, id: `body-${p.threadId}`, text: `body ${p.threadId}` }],
        hasOlder: false,
      };
    };
    const readsFor = (threadId: string) =>
      clients[0].requests
        .filter(
          (r) => r.method === "thread/readItems" &&
            (r.params as { threadId?: string } | undefined)?.threadId === threadId,
        )
        .map((r) => r.params as { afterItemId?: string; limit?: number });

    // 10 条：订阅窗口只装 8 条。选中第 9 条时窗口仍是 t1..t8（t1 在豁免集合里，
    // 这一步不会回收它），选中第 10 条时窗口已滑到 t2..t9，t1 才真正可回收。
    seedThreads(Array.from({ length: 10 }, (_, i) => `t${i + 1}`));
    render(<App />);
    await waitFor(() => expect(screen.getByText("body t1")).toBeTruthy());
    for (let i = 2; i <= 10; i += 1) {
      fireEvent.click(screen.getByText(`t${i}`));
      await waitFor(() => expect(screen.getByText(`body t${i}`)).toBeTruthy());
    }

    const beforeReads = readsFor("t1").length;
    fireEvent.click(screen.getByText("t1"));

    // 切回后必须能看到缓存原文（差量读只回 "late t1"，拿不到它）。
    await waitFor(() => expect(screen.getByText("body t1")).toBeTruthy());
    await waitFor(() => expect(readsFor("t1").length).toBeGreaterThan(beforeReads));
    const fresh = readsFor("t1").slice(beforeReads);
    // 每一条新读都是完整尾部窗口：没有 `afterItemId` 锚点。
    for (const params of fresh) {
      expect(params.afterItemId).toBeUndefined();
      expect(params.limit).toBe(10);
    }
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });
});

describe("App 同步状态机（手机端黑屏）", () => {
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  const resumeCount = () =>
    clients[0].requests.filter((r) => r.method === "thread/resume").length;

  /**
   * 第二阶段：手机端冷开的请求是 `thread/readItems`，不是 `thread/resume`。
   * 本套里凡「曾经用 resume 驱动失败/挂起/就绪」的用例，现在都改由这条尾部读驱动
   * ——它才是冷开真正发生的那一次 RPC（spec §3.3）。
   */
  const coldOpenCount = () =>
    clients[0].requests.filter((r) => r.method === "thread/readItems").length;

  /** 服务端的 resume 回包形状（`session.refreshThreads` 的兜底读会用到）。 */
  const resumeOk = (threadId: string) => ({
    thread_id: threadId,
    cwd: "/w",
    model: "m",
    permission_mode: "normal",
  });

  /**
   * 手机端 Enter 只换行，发送走 Send 按钮（`MessageInput` 的 `!isMobile` 分支）；
   * 桌面端则是 Enter 发送。两条路径都要能触发到 `App.send`，否则用例失败的原因
   * 会是「根本没点发送」而不是「没拦住」。
   */
  const typeAndSendOnMobile = (text: string) => {
    const box = document.querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: text } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
  };
  const typeAndSendOnDesktop = (text: string) => {
    const box = document.querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: text } });
    fireEvent.keyDown(box, { key: "Enter" });
  };

  it("desktop history becomes readable before runtime activation finishes, but send waits", async () => {
    let finish: (value: unknown) => void = () => {};
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyFirst?: boolean; historyToken?: string };
      expect(p.historyFirst).toBe(true);
      state.notifHandlers[0]({
        method: "items/completed",
        params: { thread_id: p.threadId, items: [{ type: "agentMessage", id: "h1", text: "历史已经完整到达" }] },
      });
      state.notifHandlers[0]({
        method: "thread/historyReady",
        params: { thread_id: p.threadId, request_token: p.historyToken },
      });
      return new Promise((resolve) => { finish = resolve; });
    };
    render(<App />);
    await waitFor(() => expect(document.body.textContent).toContain("历史已经完整到达"));
    await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    expect(document.body.textContent).not.toContain("正在同步");
    typeAndSendOnDesktop("after activation");
    await act(async () => { await Promise.resolve(); });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    await act(async () => { finish(resumeOk("t1")); });
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true));
  });

  it("desktop cancels a send waiting too long for activation without auto-sending later", async () => {
    vi.useFakeTimers();
    try {
      let finish: (value: unknown) => void = () => {};
      state.dataSources["thread/resume"] = (params) => {
        const p = params as { threadId: string; historyToken: string };
        state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: p.historyToken } });
        return new Promise((resolve) => { finish = resolve; });
      };
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      typeAndSendOnDesktop("keep timed out draft");
      await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
      expect(document.body.textContent).toContain("本次发送已取消");
      expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("keep timed out draft");
      await act(async () => { finish(resumeOk("t1")); });
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    } finally { vi.useRealTimers(); }
  });

  it("desktop activation failure after historyReady preserves the draft and never starts a turn", async () => {
    let fail: (error: unknown) => void = () => {};
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      state.notifHandlers[0]({
        method: "items/completed",
        params: { thread_id: p.threadId, items: [{ type: "agentMessage", id: "h1", text: "可阅读的历史" }] },
      });
      state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: p.historyToken } });
      return new Promise((_resolve, reject) => { fail = reject; });
    };
    render(<App />);
    await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    typeAndSendOnDesktop("保留我的草稿");
    await act(async () => { fail({ code: -1, message: "activation refused" }); });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("保留我的草稿");
    expect(document.body.textContent).toContain("可阅读的历史");
    expect(document.body.textContent).toContain("运行环境未就绪");
    expect(document.body.textContent).not.toContain("activation refused");
  });

  it("desktop ignores another replay's historyReady and keeps sync guarded", async () => {
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: "not-this-request" } });
      return new Promise(() => {});
    };
    render(<App />);
    await waitFor(() => expect(resumeCount()).toBe(1));
    expect(document.body.textContent).toContain("正在同步");
    // 握手改造后「连接态」与「内容就绪」是两件事：`initialize` 一回来状态栏就是
    // 「已连接」，而这条会话的历史还没到对账点。所以「已连接」不再是「可发送」的
    // 同义词——发送闸门看的是 syncState，本用例钉的正是这条闸门仍然有效。
    expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接");
    typeAndSendOnDesktop("not ready");
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    // 草稿必须留着：拦住发送是为了让人重试，不是把用户写的话吞掉。
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe(
      "not ready",
    );
  });

  it("desktop does not time out already-loaded history while the resume is still in flight", async () => {
    vi.useFakeTimers();
    try {
      state.dataSources["thread/resume"] = (params) => {
        const p = params as { threadId: string; historyToken?: string };
        state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: p.historyToken } });
        return new Promise(() => {});
      };
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接");
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
      expect(document.body.textContent).not.toContain("正在同步");
      expect(document.body.textContent).not.toContain("内容加载超时");
      expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
    } finally { vi.useRealTimers(); }
  });

  it("desktop reports a hung resume as a content timeout", async () => {
    // 上面那条只证明「准备期间不计时」。这一条补正半边：一旦 resume 真的发出去
    // 又永远不回落定，看门狗必须自己把失败说出来——否则一个从不触发的看门狗
    // 也能让上面那条通过，而用户看到的是永远停在「正在同步」且没有重试出口。
    vi.useFakeTimers();
    try {
      // 故意不发 `thread/historyReady`：这次 resume 就是「发出去之后再无音信」。
      state.dataSources["thread/resume"] = () => new Promise(() => {});
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true);
      // 预算之内不出结论。
      await act(async () => { await vi.advanceTimersByTimeAsync(5_000); });
      expect(document.body.textContent).not.toContain("内容加载超时");
      // 越过 15s 停滞窗口：看门狗必须点火。
      await act(async () => { await vi.advanceTimersByTimeAsync(16_000); });
      expect(document.body.textContent).toContain("内容加载超时");
      expect(document.querySelector('[data-testid="session-error-banner"]')).toBeTruthy();
    } finally { vi.useRealTimers(); }
  });

  it("desktop does not send a waiting draft after the user switches threads", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let finish: (value: unknown) => void = () => {};
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      if (p.threadId === "t2") return resumeOk("t2");
      state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: p.historyToken } });
      return new Promise((resolve) => { finish = resolve; });
    };
    render(<App />);
    await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    typeAndSendOnDesktop("不要切走后自动发送");
    fireEvent.click(screen.getByText("two"));
    await act(async () => { finish(resumeOk("t1")); });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    fireEvent.click(screen.getByText("one"));
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("不要切走后自动发送");
  });

  it("desktop history remains synced when only the post-historyReady phase fails", async () => {
    let fail: (error: unknown) => void = () => {};
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: p.historyToken } });
      return new Promise((_resolve, reject) => { fail = reject; });
    };
    render(<App />);
    await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    await act(async () => { fail({ code: -1, message: "runtime unavailable" }); });
    expect(document.body.textContent).not.toContain("内容加载失败");
    typeAndSendOnDesktop("keep this");
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    expect(document.body.textContent).toContain("运行环境未就绪");
  });

  it("desktop does not auto-send after navigating away and back during activation", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let finish: (value: unknown) => void = () => {};
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      if (p.threadId === "t2") return resumeOk("t2");
      state.notifHandlers[0]({ method: "thread/historyReady", params: { thread_id: p.threadId, request_token: p.historyToken } });
      return new Promise((resolve) => { finish = resolve; });
    };
    render(<App />);
    await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    typeAndSendOnDesktop("wait for explicit send again");
    // 提示延迟 400ms 上屏（spec §3.2）：先确认窗口内**没有**提示，越过窗口后
    // 才出现——这条既守住「不秒弹」，也保住本用例真正的断言（切走再切回不误发）。
    expect(document.body.textContent).not.toContain("运行环境正在准备");
    await waitFor(
      () => expect(document.body.textContent).toContain("运行环境正在准备"),
      { timeout: 1000 },
    );
    fireEvent.click(screen.getByText("two"));
    fireEvent.click(screen.getByText("one"));
    await act(async () => { finish(resumeOk("t1")); });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("wait for explicit send again");
  });

  it("desktop opens history even without crypto.randomUUID", async () => {
    const uuid = vi.spyOn(globalThis.crypto, "randomUUID").mockImplementation(() => { throw Error("uuid unavailable"); });
    try {
      state.dataSources["thread/resume"] = (params) => {
        const p = params as { threadId: string; historyToken?: string };
        expect(p.historyToken).toBeTruthy();
        return resumeOk(p.threadId);
      };
      render(<App />);
      await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    } finally { uuid.mockRestore(); }
  });

  it("a failing cold open is not reported as synced", async () => {
    asRemote();
    // 冷开的失败现在是尾部读的失败（不再 resume）。
    state.dataSources["thread/readItems"] = () => {
      throw { code: -32602, message: "unknown thread" };
    };
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() => expect(coldOpenCount()).toBeGreaterThan(0));
    // 失败必须落在 failed，而不是历史行为里的「谎报 synced」。
    // Task 6 之前也没有占位：先用状态直接断言（Task 6 之后同一状态会画成占位）。
    await waitFor(() =>
      expect(
        document.querySelector("textarea")?.value ?? "",
      ).toBe(""),
    );
    typeAndSendOnMobile("hello");
    expect(
      clients[0].requests.some((r) => r.method === "turn/start"),
    ).toBe(false);
    // 顶部提示说出了真正的原因，而不是「连接断开」。
    expect(document.body.textContent).not.toContain("内容未缓存 · 连接断开");
  });


  it("tapping a failed thread again retries instead of bailing", async () => {
    asRemote();
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let calls = 0;
    // 冷开的失败/成功都由尾部读决定；前两次（握手里的 t1、首次点 t2）拒绝，
    // 之后放行——模拟用户重试成功。
    state.dataSources["thread/readItems"] = (params) => {
      calls += 1;
      if (calls <= 2) throw { code: -32602, message: "unknown thread" };
      const id = (params as { threadId: string }).threadId;
      return { items: [{ type: "agentMessage", id: `i-${id}`, text: `tail ${id}` }], hasOlder: false };
    };
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() => expect(coldOpenCount()).toBeGreaterThan(0));

    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(coldOpenCount()).toBe(2));
    // 再点一次：修复前被 inWindow 早退挡掉，计数停在 2。失败路径必须 forget(id)，
    // 否则用户永远没有重试机会。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(coldOpenCount()).toBe(3));
  });


  it("a failed thread refuses to send and explains why", async () => {
    asRemote();
    // 冷开失败 ⇒ 尾部读失败（不再 resume）。
    state.dataSources["thread/readItems"] = () => {
      throw { code: -32602, message: "unknown thread" };
    };
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() => expect(coldOpenCount()).toBeGreaterThan(0));
    typeAndSendOnMobile("hello");
    // 失败态必须与 syncing 一样拦在 send 之外（spec §6 不变量 8）。
    await waitFor(() =>
      expect(document.body.textContent).toContain("内容尚未加载完成"),
    );
    expect(
      clients[0].requests.some((r) => r.method === "turn/start"),
    ).toBe(false);
  });

  it("keeps the transcript and shows no placeholder when content already arrived", async () => {
    asRemote();
    // 缓存命中 + plan 判 none 的路径才走只读 readItems 补齐；resume 直接失败，
    // 于是「内容已到」这一条完全由缓存预填保证——正是要测的「有内容不打扰」。
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1",
      savedAt: 1,
      lastServerItemId: "i1",
      items: [{ type: "agentMessage", id: "i1", text: "已经到达的正文" }],
      trimmed: false,
      bytes: 40,
    });
    state.dataSources["thread/resume"] = () => {
      throw { code: -32602, message: "unknown thread" };
    };
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() =>
      expect(document.body.textContent).toContain("已经到达的正文"),
    );
    expect(document.querySelector('[data-testid="sync-skeleton"]')).toBeNull();
    expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
  });

  it("shows a skeleton, not a blank pane, while a cold thread syncs", async () => {
    asRemote();
    // 冷开在途 = 尾部读挂起（不再 resume）。悬着的必须是那条读：返回数据会立刻
    // 填满转录，骨架就消失了。
    state.dataSources["thread/readItems"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() =>
      expect(document.querySelector('[data-testid="sync-skeleton"]')).toBeTruthy(),
    );
  });

  it("shows a retry affordance when the cold open fails", async () => {
    // 注意：第二阶段的冷开尾部读**没有**停滞看门狗（spec 只为 `ensureRuntimeActive`
    // 指定了 `SYNC_IDLE_TIMEOUT_MS`）。故「永远挂起 ⇒ 15s 后给重试」这条已不成立；
    // 用户可见的结果仍是「失败态 + 重试」——由一条失败的尾部读驱动，那正是冷开本身
    // 的失败。fake timers 只用来把异步收敛推完。
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => {
        throw { code: -32602, message: "unknown thread" };
      };
      render(<App />);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(15_000);
      });
      expect(document.querySelector('[data-testid="sync-failed"]')).toBeTruthy();
      expect(screen.getByRole("button", { name: "重试" })).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps a successful cold open synced while the sidebar refresh is stalled", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      // 第二阶段冷开读尾部；内容一到就是权威内容，附属的列表刷新挂起不得把它
      // 判成超时或失败。
      state.dataSources["thread/readItems"] = () => {
        // Only the post-open list refresh stalls; the startup list has arrived.
        state.dataSources["thread/listAll"] = () => new Promise(() => {});
        return { items: [{ type: "agentMessage", id: "history-1", text: "完整历史已加载" }], hasOlder: false };
      };
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(document.body.textContent).toContain("完整历史已加载");
      expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接");
      await act(async () => { await vi.advanceTimersByTimeAsync(60_000); });
      expect(document.body.textContent).not.toContain("内容加载超时");
      expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
      // Content is authoritative even if auxiliary metadata has not returned.
      expect(document.querySelector('[role="status"]')?.textContent ?? "").not.toContain("正在同步");
    } finally {
      vi.useRealTimers();
    }
  });


  it("keeps a long cold-open tail read alive while notification frames keep arriving", async () => {
    // 第二阶段远端冷开只有一条有界尾部读，没有「分块回放」可言——分块回放只存在于
    // 桌面端的 `historyFirst` + resume 路径（那由本文件其它用例覆盖）。这里保留本套
    // 真正要保护的性质：一条漫长的冷开不会因等待期间有通知帧到达而被误判超时，
    // 且内容到达后如实收敛。
    vi.useFakeTimers();
    try {
      asRemote();
      let settle!: (value: unknown) => void;
      state.dataSources["thread/readItems"] = () =>
        new Promise((resolve) => { settle = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      for (let i = 0; i < 6; i += 1) {
        await act(async () => {
          await vi.advanceTimersByTimeAsync(10_000);
          state.notifHandlers[0]({
            method: "items/completed",
            params: {
              thread_id: "t1",
              items: [{ type: "agentMessage", id: `history-${i}`, text: `历史分块 ${i}` }],
            },
          });
        });
        expect(document.body.textContent).not.toContain("内容加载超时");
      }
      // 尾部读落定：服务端内容（与等待期收到的 live 帧）都在，同步态收敛。
      await act(async () => {
        settle({
          items: [{ type: "agentMessage", id: "history-5", text: "历史分块 5" }],
          hasOlder: false,
        });
      });
      expect(document.body.textContent).toContain("历史分块 5");
      expect(document.body.textContent).not.toContain("正在同步");
    } finally {
      vi.useRealTimers();
    }
  });


  it("retrying from the failure pane re-issues the cold-open read", async () => {
    asRemote();
    // 冷开失败 ⇒ 尾部读失败。第二次（重试）成功：这样既能看到重试真的重发，
    // 也能看到失败态被清掉、权威内容落地——「重试路径清空并重驱」这条契约。
    let attempt = 0;
    state.dataSources["thread/readItems"] = () => {
      attempt += 1;
      if (attempt === 1) throw { code: -32602, message: "unknown thread" };
      return {
        items: [{ type: "agentMessage", id: "i-42", text: "重试后的正文" }],
        hasOlder: false,
      };
    };
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() =>
      expect(document.querySelector('[data-testid="sync-failed"]')).toBeTruthy(),
    );
    const before = coldOpenCount();
    // 重试走 `selectThread(forceResume)`，它在远端同样重新读一次尾部（spec §3.3 第 3 点）。
    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    await waitFor(() => expect(coldOpenCount()).toBe(before + 1));
    // 失败态被清掉、正文落地：重试不是「再失败一次然后永远停住」。
    await waitFor(() => expect(screen.getByText("重试后的正文")).toBeTruthy());
    expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
    expect(
      screen.queryByRole("button", { name: "重试" }),
    ).toBeNull();
  });


  it("a retry in flight shows the skeleton, not the stale failure reason", async () => {
    // 失败后点重试：syncState 回到 syncing，而 syncError 必须已经清掉。
    // `ChatView` 的判据是 `syncing || syncError !== null`，若旧值留着就会走进
    // `syncError !== null` 分支 —— 健康的在途重试被显示成「内容加载失败 / 重试」。
    //
    // 注意：这条用例钉的是**渲染契约**（重试中只有骨架、没有重试按钮）。
    // `ThreadView.syncError` 的清零本身在 UI 上不可直接观测（两处消费者都门控在
    // `failed` 之内），它由 `App.tsx` 的 `clearSyncError` 在全部六处离开 failed 的
    // 状态转移里保证——那是纵深防御，不是当前唯一的正确性来源。
    asRemote();
    let attempt = 0;
    // 冷开的成败由尾部读决定；第一次失败、第二次永不回包（在途）。
    state.dataSources["thread/readItems"] = () => {
      attempt += 1;
      if (attempt === 1) throw { code: -32602, message: "unknown thread" };
      return new Promise(() => {});
    };
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-testid="sync-failed"]')).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "重试" }));
    // 第二次尾部读永不回包：此刻是「正在同步」，不是「失败」。
    await waitFor(() =>
      expect(document.querySelector('[data-testid="sync-skeleton"]')).toBeTruthy(),
    );
    expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
    expect(
      screen.queryByRole("button", { name: "重试" }),
    ).toBeNull();
  });

  it("does not show a skeleton for a genuinely empty thread", async () => {
    asRemote();
    // resume 正常返回、readItems 也返回空 → 真·空会话
    state.dataSources["thread/readItems"] = () => ({ items: [] });
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await new Promise((r) => setTimeout(r, 50));
    expect(document.querySelector('[data-testid="sync-skeleton"]')).toBeNull();
    expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
  });

  it("a render throw inside the transcript leaves the sidebar and composer mounted", async () => {
    // **不要**在 App 层制造异常：实测 ChatItem / itemText 对坏数据有完整防御
    // （text:null / 未知 type / null item / 缺字段 五种形态都不抛），而
    // `vi.doMock` + 动态 import 会让异常越过 React 直接炸到测试层（已实测失败）。
    //
    // 这一条改为**组件层**验证：boundary 的收敛边界是它自己的契约，
    // 与"哪种坏数据"无关。App 层的真实接线由 Task 7 人工核对。
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      function Boom(): ReactElement {
        throw new Error("bad item");
      }
      render(
        <div>
          <aside data-testid="sidebar">sidebar</aside>
          <div className="relative flex min-h-0 flex-1 flex-col">
            <ErrorBoundary
              fallback={<TranscriptPlaceholder kind="crashed" reason="bad item" />}
            >
              <Boom />
            </ErrorBoundary>
          </div>
          <textarea data-testid="composer" />
          <div className="app-statusbar">stat</div>
        </div>,
      );
      // 转录区收敛成崩溃页……
      expect(document.querySelector('[data-testid="sync-crashed"]')).toBeTruthy();
      // ……而它之外的一切仍然活着：用户能切走、能重连、能报错。
      expect(screen.getByTestId("sidebar")).toBeTruthy();
      expect(screen.getByTestId("composer")).toBeTruthy();
      expect(document.querySelector(".app-statusbar")).toBeTruthy();
    } finally {
      spy.mockRestore();
    }
  });

  it("the cache notice names the real reason while syncing on a cold start", async () => {
    asRemote();
    // 冷开在途 = 尾部读挂起（不再 resume）。
    state.dataSources["thread/readItems"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() => {
      const status = document.querySelector('[role="status"]');
      expect(status).toBeTruthy();
      // 冷启动时 offline 为真（握手还没走完），但真正的原因是「正在同步」。
      expect(status?.textContent).not.toContain("断开");
    });
  });

  it("never shows a skeleton to a desktop client", async () => {
    // 不写 yi-agent.remote → 桌面端
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await new Promise((r) => setTimeout(r, 50));
    expect(document.querySelector('[data-testid="sync-skeleton"]')).toBeNull();
    expect(document.querySelector('[data-testid="sync-failed"]')).toBeNull();
  });

  it("desktop: a failed resume marks the thread failed and still blocks sending", async () => {
    // 设计 §6.1：resume 的收尾是两种客户端共享的，桌面端也会置 failed。
    state.dataSources["thread/resume"] = () => {
      throw { code: -32602, message: "unknown thread" };
    };
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    await waitFor(() => expect(resumeCount()).toBeGreaterThan(0));
    typeAndSendOnDesktop("hello");
    await waitFor(() =>
      expect(document.body.textContent).toContain("内容尚未加载完成"),
    );
    expect(
      clients[0].requests.some((r) => r.method === "turn/start"),
    ).toBe(false);
  });
});

// 只屏蔽按钮而不修正 Enter、命令分派或草稿归属时，这组集成回归会失败。
describe("App desktop mid-turn submissions", () => {
  async function ready() {
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some(r => r.method === "thread/resume")).toBe(true));
    act(() => {
      state.notifHandlers[0]({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
  }
  function submit(text: string, entry: string) {
    fireEvent.change(screen.getByRole("textbox"), { target: { value: text } });
    if (entry === "enter") fireEvent.keyDown(screen.getByRole("textbox"), { key: "Enter" });
    else fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
  }
  it.each(["enter", "button"])("interjects text via %s without stopping", async entry => {
    await ready();
    submit("补充细节", entry);
    await waitFor(() => expect(clients[0].requests).toContainEqual({
      method: "turn/interject", params: { threadId: "t1", input: [{ type: "text", text: "补充细节" }] },
    }));
    expect(clients[0].requests.some(r => r.method === "turn/start" || r.method === "turn/interrupt")).toBe(false);
    await waitFor(() => expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(""));
    expect(screen.getByRole("button", { name: /^stop$/i })).toBeTruthy();
  });
  it.each([
    ["clear", "enter"], ["compact", "enter"], ["fork", "enter"],
    ["clear", "button"], ["compact", "button"], ["fork", "button"],
  ])("refuses /%s mid-turn via %s with draft intact", async (name, entry) => {
    await ready();
    submit(`/${name}`, entry);
    await screen.findByText(`/${name} 需等待当前任务结束或先 Stop`);
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(`/${name}`);
    expect(clients[0].requests.some(r => r.method === `thread/${name}` || r.method.startsWith("turn/"))).toBe(false);
  });
  it.each([
    ["help", "enter"], ["usage", "enter"], ["config", "enter"],
    ["help", "button"], ["usage", "button"], ["config", "button"],
  ])("runs safe /%s mid-turn via %s", async (name, entry) => {
    await ready();
    submit(`/${name}`, entry);
    if (name === "help") await screen.findByTestId("help-card");
    else if (name === "config") await screen.findByTestId("config-card");
    else await screen.findByText("本会话还没有用量记录");
    await waitFor(() => expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(""));
    expect(clients[0].requests.some(r => r.method.startsWith("turn/"))).toBe(false);
  });
  it("reports an unknown command mid-turn and preserves its draft", async () => {
    await ready();
    submit("/nope", "enter");
    await screen.findByText("未知命令: /nope");
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("/nope");
    expect(clients[0].requests.some(r => r.method.startsWith("turn/"))).toBe(false);
  });
  it("keeps a rejected interjection in the composer", async () => {
    await ready();
    state.rejectCode["turn/interject"] = -32603;
    submit("retry me", "enter");
    await screen.findByText("forced -32603");
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("retry me");
  });
  it("does not clear another thread's draft when an interjection completes", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await ready();
    // Prepare the destination draft before the source request goes in flight.
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(clients[0].requests).toContainEqual({ method: "thread/resume", params: expect.objectContaining({ threadId: "t2", historyFirst: true, historyToken: expect.any(String) }) }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "other draft" } });
    fireEvent.click(screen.getByText("one"));
    let accept!: (value: object) => void;
    state.dataSources["turn/interject"] = () => new Promise(resolve => { accept = resolve; });
    submit("source message", "enter");
    await waitFor(() => expect(accept).toBeTypeOf("function"));
    fireEvent.click(screen.getByText("two"));
    await act(async () => { accept({}); });
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("other draft");
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(""));
    fireEvent.click(screen.getByText("two"));
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("other draft");
  });
  it("refuses a destructive completion without clearing the typed prefix", async () => {
    await ready();
    submit("/com", "enter");
    await screen.findByText("/compact 需等待当前任务结束或先 Stop");
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("/com");
    expect(clients[0].requests.some(r => r.method === "thread/compact" || r.method.startsWith("turn/"))).toBe(false);
  });
  it("interjects while approval is pending instead of starting another turn", async () => {
    await ready();
    act(() => state.notifHandlers[0]({ method: "thread/status/updated", params: { thread_id: "t1", status: "awaiting_approval" } }));
    submit("补充审批依据", "enter");
    await waitFor(() => expect(clients[0].requests.some(r => r.method === "turn/interject")).toBe(true));
    expect(clients[0].requests.some(r => r.method === "turn/start" || r.method === "turn/interrupt")).toBe(false);
  });
  it("keeps a failed config command available for retry", async () => {
    await ready();
    state.rejectCode["config/read"] = -32603;
    submit("/config", "enter");
    await screen.findByText(/forced -32603/);
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("/config");
  });
  it("keeps the destination draft when a readonly command finishes after a switch", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await ready();
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(clients[0].requests).toContainEqual({ method: "thread/resume", params: expect.objectContaining({ threadId: "t2", historyFirst: true, historyToken: expect.any(String) }) }));
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "destination draft" } });
    fireEvent.click(screen.getByText("one"));
    let accept!: (value: object) => void;
    state.dataSources["config/read"] = () => new Promise(resolve => { accept = resolve; });
    submit("/config", "enter");
    await waitFor(() => expect(accept).toBeTypeOf("function"));
    fireEvent.click(screen.getByText("two"));
    await act(async () => { accept({ model: "test" }); });
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("destination draft");
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe(""));
  });

});

/**
 * 旁支帧的路由（spec §5.2、§6.1）。
 *
 * 这一层的失败模式都很安静：把 `side/*` 当普通会话帧处理，不会报错，只会让
 * 父会话多亮一个未读点、多落一次盘、多发一次已读水位。新契约下还有一条更强
 * 的约束：旁支的帧由服务端**定向**发给 owner 连接，客户端既不该订阅父会话
 * （`thread/subscribe` 会覆写全局实时流），也不该对旁支正文轮询。
 *
 * 断言全部读真实的 `clients[0].requests` 与 `state.notifHandlers`，不 mock 掉
 * 路由本身——否则「帧被吞了」与「帧没来」两种错都测不出来。
 */
describe("App 旁支通知路由", () => {
  /** 一个父会话、已 resume 完成、输入框可用的基线。 */
  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  /** 服务端定向发来的 item 更新（新契约没有 generation / turn_id）。 */
  function itemUpdated(seq: number, text: string) {
    return {
      method: "side/itemUpdated",
      params: {
        side_id: "side-1",
        seq,
        item: { type: "agentMessage", id: "a1", text },
      },
    };
  }

  function turnCompleted(seq: number) {
    return {
      method: "side/turnCompleted",
      params: {
        side_id: "side-1",
        seq,
        turn_id: "side-turn-1",
        status: "idle",
        usage: {
          total: { input: 1, output: 1, cache_creation: 0, cache_read: 0, reasoning: 0 },
          complete: true,
        },
      },
    };
  }

  it("does not mark the parent read or relist when only the side finishes", async () => {
    await ready();
    const before = clients[0].requests.filter((r) => r.method === "thread/markRead").length;
    const listsBefore = clients[0].requests.filter(
      (r) => r.method === "thread/listAll",
    ).length;
    act(() => {
      for (const cb of state.notifHandlers) {
        cb(itemUpdated(1, "side only"));
        cb(turnCompleted(2));
      }
    });
    // 父会话一轮都没跑：旁支跑完不该替父推进已读水位，也不该让侧栏重拉。
    expect(clients[0].requests.filter((r) => r.method === "thread/markRead").length).toBe(
      before,
    );
    expect(
      clients[0].requests.filter((r) => r.method === "thread/listAll").length,
    ).toBe(listsBefore);
  });

  it("does not stop or interrupt the parent when a side frame arrives", async () => {
    await ready();
    act(() => {
      for (const cb of state.notifHandlers) cb(itemUpdated(1, "side only"));
    });
    const methods = clients[0].requests.map((r) => r.method);
    expect(methods).not.toContain("turn/interrupt");
    expect(methods).not.toContain("side/turnInterrupt");
  });

  it("never subscribes the parent for a side frame", async () => {
    await ready();
    const before = clients[0].requests.filter(
      (r) => r.method === "thread/subscribe",
    ).length;
    act(() => {
      for (const cb of state.notifHandlers) cb(itemUpdated(1, "side only"));
    });
    // D-P0-1：服务端已改为定向投递，客户端**不再**用父订阅来收旁支帧。
    // 多订一次父会话就会覆写全局实时流，把别的线程的流挤掉。
    expect(
      clients[0].requests.filter((r) => r.method === "thread/subscribe").length,
    ).toBe(before);
  });

  it("keeps applying ordinary parent frames after a side frame", async () => {
    await ready();
    act(() => {
      for (const cb of state.notifHandlers) {
        cb(itemUpdated(1, "side only"));
        cb({
          method: "item/started",
          params: {
            thread_id: "t1",
            item: { type: "agentMessage", id: "a1", text: "parent still streams" },
          },
        });
      }
    });
    // 父视图照常累积：旁支分支必须 return，不能把后续父帧一起吞掉。
    expect(await screen.findByText("parent still streams")).toBeTruthy();
  });
});


/**
 * 旁支视图的端到端接线（Task 6，单活 `useSideSession`）。
 *
 * 与上面「通知路由」一节的分工：那一节钉住**帧不进父管线**；这一节钉住
 * **入口可用、视图隔离、操作打对目标**。所有断言都读真实的 `clients[].requests`，
 * 不把操作藏成永远成功的 mock——否则「点了按钮但 RPC 打给了父会话」这类错误
 * 一条都测不出来。
 *
 * 新契约只有 4 个 RPC（`side/open`、`side/turnStart`、`side/turnInterrupt`、
 * `side/close`）与 3 条定向通知；`side/exit`、`side/list`、`side/prepare`、
 * `side/changed` 已全部删除，故这里**不得**再断言它们存在。
 */
describe("App 旁支视图", () => {
  /** 打开旁支能力并等父会话就绪。`Object.assign` 必须在 `render` 之前。 */
  async function readyWithSide(over: Record<string, unknown> = {}) {
    Object.assign(state, over);
    state.sideSupported = true;
    render(<App />);
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) => r.method === "thread/resume" || r.method === "thread/readItems",
        ),
      ).toBe(true),
    );
  }

  /** 这次渲染以来发出的方法名。 */
  function methods(): string[] {
    return clients[0].requests.map((r) => r.method);
  }

  /** 清掉已有记录，只留下后续调用，便于断言"这一步做了什么"。 */
  function reset() {
    clients[0].requests.length = 0;
  }

  /**
   * 主会话输入框。桌面端侧边聊天是右侧分栏，主输入框（`composer-card`）与侧边
   * 输入框（`side-chat-input`）同时存在，不能再靠 `getByRole("textbox")` 取唯一的。
   */
  const mainBox = () =>
    screen.getByTestId("composer-card").querySelector("textarea") as HTMLTextAreaElement;

  /** 右侧并排侧边聊天面板。 */
  const sidePanel = () => screen.getByTestId("side-chat-panel");
  const sideBox = () =>
    screen.getByTestId("side-chat-input") as HTMLTextAreaElement;
  const waitSidePanel = () =>
    waitFor(() => expect(screen.getByTestId("side-chat-panel")).toBeTruthy());
  const sideSend = () =>
    within(sidePanel()).getByRole("button", { name: /^send$/i });

  /**
   * 从主输入框发一条命令。
   *
   * 这是**唯一**的旁支入口（spec §4.1 删除常驻模块与按钮）：用户在既有的输入框
   * 里敲 `/side`、`/btw` 或 `/back`，没有任何额外的标题栏、横幅或快捷操作组。
   */
  async function command(text: string) {
    fireEvent.change(mainBox(), { target: { value: text } });
    fireEvent.keyDown(mainBox(), { key: "Enter" });
  }

  /**
   * 「没有常驻模块」的结构断言。
   *
   * 放在这里反复调用，是因为它比任何功能断言都更容易在后续改动里被悄悄破坏：
   * 有人想「给旁支加个头」时，这几条会立刻红。
   *
   * 桌面端侧边聊天面板是右侧分栏，不是常驻模块：入口仍是主输入框里的命令。
   */
  function expectNoSideChrome() {
    expect(screen.queryByTestId("side-header")).toBeNull();
    expect(screen.queryByTestId("side-conversation-header")).toBeNull();
    expect(screen.queryByRole("button", { name: "旁问" })).toBeNull();
    expect(screen.queryByRole("button", { name: "继续旁问" })).toBeNull();
    expect(screen.queryByRole("button", { name: "查看旁问" })).toBeNull();
    expect(screen.queryByRole("button", { name: "停止旁问" })).toBeNull();
    expect(screen.queryByRole("button", { name: "关闭旁问" })).toBeNull();
  }

  function usage(input: number, output: number) {
    return {
      total: {
        input,
        output,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
      },
      complete: true,
    };
  }

  /** 让下一次 `side/open` 带回指定用量（默认 0/0）。 */
  function openWithUsage(input: number, output: number) {
    state.dataSources["side/open"] = (params: unknown) => {
      const p = params as { parentThreadId: string };
      state.sideOpen = { sideId: "side-1", parentThreadId: p.parentThreadId };
      return {
        side_id: "side-1",
        parent_thread_id: p.parentThreadId,
        status: "idle",
        model: "m",
        usage: usage(input, output),
      };
    };
  }

  /**
   * 桌面端整页切换已取消：右侧分栏 `SideChatPanel` 与主输入框并存，`/side ·`
   * 状态栏标识与 `SideBackBar` 只在移动端整页视图里出现。这里单独铺一套移动端
   * fixture，覆盖整页切换原样保留（spec §2.5）。
   */
  async function readyMobileWithSide(over: Record<string, unknown> = {}) {
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    await readyWithSide(over);
  }

  /** 已配对的手机：Enter 是换行，旁支命令走主动作按钮「执行命令」。 */
  async function mobileCommand(text: string) {
    fireEvent.change(mainBox(), { target: { value: text } });
    fireEvent.click(screen.getByRole("button", { name: "执行命令" }));
  }

  /**
   * 对 `[data-item-id]` 里的正文模拟一次划词（返回移除监听用的还原函数）。
   * jsdom 没有真实布局/选区，按 ChatView.test 的模板桩掉 window.getSelection。
   */
  function selectInItem(itemId: string, start: number, end: number): () => void {
    const quotable = document.querySelector(
      `[data-item-id="${itemId}"] [data-quotable="true"]`,
    ) as HTMLElement;
    expect(quotable).not.toBeNull();
    // 找到第一个非空文本节点（AgentMessage 是 markdown 渲染出的文本）。
    const walker = document.createTreeWalker(quotable, NodeFilter.SHOW_TEXT);
    let textNode: Node | null = null;
    while (walker.nextNode()) {
      const n = walker.currentNode;
      if ((n.textContent ?? "").trim() !== "") {
        textNode = n;
        break;
      }
    }
    expect(textNode).not.toBeNull();
    const range = document.createRange();
    range.setStart(textNode as Node, start);
    range.setEnd(textNode as Node, end);
    const origGetSelection = window.getSelection;
    window.getSelection = (() =>
      ({
        rangeCount: 1,
        isCollapsed: false,
        getRangeAt: () => range,
        removeAllRanges: () => {},
      }) as unknown as Selection) as typeof window.getSelection;
    const scroller = document.querySelector(
      '[data-transcript-scroller]',
    ) as HTMLElement;
    fireEvent.mouseUp(scroller);
    return () => {
      window.getSelection = origGetSelection;
    };
  }

  /** 给主会话注入一条 agent 消息，等它真正渲染出来。 */
  async function injectAgentMessage(id: string, text: string) {
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "item/completed",
          params: {
            thread_id: "t1",
            item: { type: "agentMessage", id, text },
          },
        });
      }
    });
    await waitFor(() => expect(screen.getByText(text)).toBeTruthy());
  }

  it("opens an empty side from /side without a module or a model call", async () => {
    await readyWithSide();
    // 没有任何常驻入口：旁支只能从输入框里的命令进入。
    expectNoSideChrome();
    reset();
    await command("/side");

    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();
    // 空问题只开旁支，不替用户发一条空消息。
    expect(methods()).not.toContain("side/turnStart");
    // 打开旁支不需要也不允许对父会话做任何动作。
    expect(methods()).not.toContain("turn/interrupt");
    expect(methods()).not.toContain("turn/start");
    // 进入之后仍然没有模块；桌面端主会话仍在左侧，右侧是 `side_chat` 标签面板。
    expectNoSideChrome();
    // 面板已改为嵌入式（无内部顶栏）：标题与 `/side` 徽标不再出现在面板里，
    // 由右栏标签条承担标题。
    expect(within(sidePanel()).queryByText("侧边聊天")).toBeNull();
    expect(within(sidePanel()).queryByText("/side")).toBeNull();
    // 右栏已展开并激活 `side_chat` 标签（标签即会话）。
    expect(screen.getByLabelText("会话详情")).toBeTruthy();
    const sideTab = document.querySelector('[data-tab-kind="side_chat"]') as HTMLElement;
    expect(sideTab).toBeTruthy();
    expect(within(sideTab).getByRole("tab").getAttribute("aria-selected")).toBe("true");
    // 主输入框仍在（分栏而非整页切换）；桌面没有返回条，也没有移动端状态栏标记。
    expect(mainBox()).toBeTruthy();
    expect(screen.queryByRole("button", { name: "返回主会话" })).toBeNull();
    expect(screen.queryByText(/^\/side · /)).toBeNull();
  });

  /**
   * 草稿态（`sess.currentId === null`）没有可挂载 `side_chat` 面板的宿主：
   * `MainLayout` 不渲染 `ThreadDetailPanel`，`side/open` 会以 `noParent` 拒绝。
   * 桌面端必须把这条错误显示在输入区上方（`composerFeedback`），且不能留下一个
   * 无会话桶里的空 `side_chat` 标签把它压掉。
   */
  it("surfaces the blocked noParent error for /side in a draft thread", async () => {
    await readyWithSide();
    reset();
    await command("/side");
    await waitSidePanel();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();

    // 进草稿：导航收尾销毁旁问并收敛旧桶标签；`sess.currentId` 变成 null。
    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    await screen.findByTestId("workspace-bubble");
    await waitFor(() =>
      expect(screen.queryByTestId("side-chat-panel")).toBeNull(),
    );
    reset();

    // 草稿里 `/side`：`side/open` 以 noParent 拒绝，错误必须当场可见。
    const box = screen
      .getByTestId("composer-card")
      .querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "/side" } });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(await screen.findByText("先打开一条会话，再发起旁问")).toBeTruthy();
    // 没有留下无会话桶里的空 `side_chat` 标签，也不发 `side/open`。
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull();
    expect(methods()).not.toContain("side/open");
  });

  /**
   * 旁问已存在时再次敲裸 `/side`（无首问）：输入框里的 `/side` 必须被清掉，并把
   * 用户带回 `side_chat` 标签；不能再发一次 `side/open`（`open("")` 会返回 false，
   * 旧写法因此留着文本）。
   */
  it("re-activates the side_chat tab and clears the composer on a bare /side while a side is active", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    await waitFor(() => expect(methods()).toContain("side/open"));
    reset();

    // 右栏新开一个启动器标签：`side_chat` 标签还在，但不再是激活的。
    fireEvent.click(screen.getByLabelText("新建标签页"));
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-tab-kind="side_chat"]')!
          .querySelector('[role="tab"]')!
          .getAttribute("aria-selected"),
      ).toBe("false"),
    );

    await command("/side");
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-tab-kind="side_chat"]')!
          .querySelector('[role="tab"]')!
          .getAttribute("aria-selected"),
      ).toBe("true"),
    );
    // 输入框被清空，且不重复 `side/open`。
    await waitFor(() => expect(mainBox().value).toBe(""));
    expect(methods()).not.toContain("side/open");
  });

  it("opens with the question typed after /btw, and only once", async () => {
    await readyWithSide();
    await command("/btw why is it slow");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();
    expect(methods().filter((m) => m === "side/open")).toHaveLength(1);
    // 问题作为第一条旁支消息发出去，且带一个去重 id。
    await waitFor(() => expect(methods()).toContain("side/turnStart"));
    const start = clients[0].requests.filter((r) => r.method === "side/turnStart");
    expect(start).toHaveLength(1);
    expect((start[0].params as { text: string }).text).toBe("why is it slow");
    // `requestId` 是幂等键，必须带上。
    expect((start[0].params as { requestId: string }).requestId).toBeTruthy();
    // 桌面端父会话空闲：绝不能被"顺手"打断或让父收到这段文字。
    expect(methods()).not.toContain("turn/interrupt");
    expect(methods()).not.toContain("turn/start");
  });

  it("keeps each conversation's draft to itself", async () => {
    await readyWithSide();
    reset();
    await command("/side");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();

    // 旁支里是它自己的空草稿（父没写过东西，所以两边都空）；两边输入框互相独立。
    expect(sideBox().value).toBe("");
    fireEvent.change(sideBox(), { target: { value: "side draft" } });
    expect(sideBox().value).toBe("side draft");
    expect(mainBox().value).toBe("");
    fireEvent.change(mainBox(), { target: { value: "parent draft" } });
    expect(mainBox().value).toBe("parent draft");
    expect(sideBox().value).toBe("side draft");

    // 用**侧栏**切回父会话：桌面端侧边聊天是绑定在当前父会话上的分栏，换会话即
    // 关闭并销毁旁支（spec §6.1）。父的草稿不受影响。
    const sidebar = document.querySelector("aside") as HTMLElement;
    fireEvent.click(within(sidebar).getByText("one"));
    await waitFor(() => expect(methods()).toContain("side/close"));
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    expect(mainBox().value).toBe("parent draft");

    // 再进旁支：旧草稿已随退出丢弃，父的也没被带进来。
    await command("/side");
    await waitSidePanel();
    await waitFor(() => expect(sideBox().value).toBe(""));
    // 退出已销毁上一代，重进是**新的一代**：重新 open。
    await waitFor(() =>
      expect(methods().filter((m) => m === "side/open")).toHaveLength(2),
    );
  });

  it("keeps the parent's pending attachments out of the side", async () => {
    // 附件属于父会话。侧边聊天是右侧独立面板：父的待发附件留在左侧主输入框
    // （spec §4.2「父的已有附件保持原位」），侧边面板里没有附件/模式/模型入口。
    await readyWithSide();
    reset();
    await command("/side");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();
    // 侧边面板里没有任何父会话的控件。
    expect(
      within(sidePanel()).queryByRole("button", { name: "附加文件" }),
    ).toBeNull();
    expect(
      within(sidePanel()).queryByRole("button", {
        name: "Permission mode: Normal",
      }),
    ).toBeNull();
    expect(within(sidePanel()).queryByRole("button", { name: /model/i })).toBeNull();
    // 左侧主输入框仍可写，父草稿留在主列，不会被带进侧边面板。
    fireEvent.change(mainBox(), { target: { value: "parent text" } });
    expect(mainBox().value).toBe("parent text");
    expect(sideBox().value).toBe("");
    expect(
      screen.getByRole("button", { name: "Permission mode: Normal" }),
    ).toBeTruthy();
  });

  it("does not interrupt a running parent when opening a side", async () => {
    await readyWithSide();
    state.listStatus = "running";
    reset();
    await command("/btw side question");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();
    expect(methods()).not.toContain("turn/interrupt");
    expect(methods()).not.toContain("turn/start");
  });

  it("renders the side transcript without reading parent images", async () => {
    await readyWithSide();
    reset();
    await command("/side");
    await waitSidePanel();
    reset();

    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "side/itemUpdated",
          params: {
            side_id: "side-1",
            seq: 1,
            item: {
              // 父会话的图片引用：旁支**不得**拿它去 `image/read`。
              type: "userMessage",
              id: "u1",
              text: "side question",
              images: [{ path: "/tmp/parent.png", media_type: "image/png" }],
            },
          },
        });
        cb({
          method: "side/itemUpdated",
          params: {
            side_id: "side-1",
            seq: 2,
            item: { type: "agentMessage", id: "a1", text: "SIDE_ANSWER_CHUNK" },
          },
        });
      }
    });

    expect(await within(sidePanel()).findByText("SIDE_ANSWER_CHUNK")).toBeTruthy();
    // 旁支正文不走父的图片读取：`image/read` 一次都不该发。
    expect(methods()).not.toContain("image/read");
    // 整个周期也不订阅父会话、不轮询。
    expect(methods()).not.toContain("thread/subscribe");
    expectNoSideChrome();
  });

  it("returns to the parent and destroys the side on /back", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    // 标签即会话：`side_chat` 标签随旁问存在。
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();
    reset();

    await command("/back");
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    // 旁问被销毁时 `side_chat` 标签一并移除（不留一个空标签）。
    await waitFor(() =>
      expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull(),
    );
    // 新契约里返回 == 退出并销毁（spec §6.1）：发 `side/close`，不打断父会话。
    await waitFor(() => expect(methods()).toContain("side/close"));
    expect(methods()).not.toContain("turn/interrupt");
    // 也没有已删除的 `side/exit`。
    expect(methods()).not.toContain("side/exit");
  });

  /**
   * `side_chat` 标签的关闭按钮（✕）：标签即会话，关标签 = 退出并销毁，同样要发
   * `side/close`。返回条（`SideBackBar`）只在移动端整页视图里。
   */
  it("gets back to the parent from the side_chat tab close button", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    reset();

    const close = document.querySelector(
      '[data-tab-kind="side_chat"] [data-tab-close]',
    ) as HTMLElement;
    expect(close).not.toBeNull();
    fireEvent.click(close);

    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    await waitFor(() => expect(methods()).toContain("side/close"));
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull();
    expect(methods()).not.toContain("turn/interrupt");
  });

  /**
   * 启动器卡片是桌面端打开旁支的第二个入口：点 `side_chat` 卡片要打开（或激活）
   * `side_chat` 标签并按需发起一次 `side/open`；旁问已存在时不重复 open。
   */
  it("opens the side_chat tab from the launcher card and sends side/open once", async () => {
    await readyWithSide();
    fireEvent.click(await screen.findByLabelText("会话详情面板"));
    expect(await screen.findByLabelText("会话详情")).toBeTruthy();
    reset();

    const card = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-workspace-card="side_chat"]');
      expect(el).not.toBeNull();
      return el!;
    });
    fireEvent.click(card);

    await waitSidePanel();
    await waitFor(() => expect(methods()).toContain("side/open"));
    expect(methods().filter((m) => m === "side/open")).toHaveLength(1);
    const sideTab = document.querySelector('[data-tab-kind="side_chat"]') as HTMLElement;
    expect(sideTab).toBeTruthy();
    expect(within(sideTab).getByRole("tab").getAttribute("aria-selected")).toBe("true");
    expect(within(sidePanel()).queryByText("/side")).toBeNull();

    // 新开一个启动器标签，再点一次卡片：标签复用、旁问已有 → 不重复 `side/open`。
    reset();
    fireEvent.click(screen.getByLabelText("新建标签页"));
    fireEvent.click(
      await waitFor(() => {
        const el = document.querySelector<HTMLElement>('[data-workspace-card="side_chat"]');
        expect(el).not.toBeNull();
        return el!;
      }),
    );
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-tab-kind="side_chat"]')!
          .querySelector('[role="tab"]')!
          .getAttribute("aria-selected"),
      ).toBe("true"),
    );
    expect(screen.getByTestId("side-chat-panel")).toBeTruthy();
    expect(methods()).not.toContain("side/open");
  });

  /**
   * `side/open` 失败时标签保持打开（用户在标签内看到错误横幅），点标签 ✕ 清掉
   * 错误并移除标签，不发 `side/close`（没有 active 可关）。
   */
  it("keeps the side_chat tab open after a failed open and clears the error on tab close", async () => {
    await readyWithSide({ sideOpenError: { code: -32603, message: "open failed" } });
    await command("/side");
    await waitSidePanel();
    expect(await within(sidePanel()).findByText(/open failed/)).toBeTruthy();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();

    reset();
    fireEvent.click(
      document.querySelector('[data-tab-kind="side_chat"] [data-tab-close]') as HTMLElement,
    );
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull();
    expect(methods()).not.toContain("side/close");

    // 错误已被清掉：能力恢复后再 `/side` 会重新发起 `side/open`，旧的失败横幅不再。
    state.sideOpenError = null;
    reset();
    await command("/side");
    await waitSidePanel();
    await waitFor(() => expect(methods()).toContain("side/open"));
    expect(within(sidePanel()).queryByText(/open failed/)).toBeNull();
  });

  /**
   * 右侧面板里的输入必须走旁支作用域策略：`/usage` 读旁支自己的用量，
   * 既不发给模型，也不会溜回父会话的 slash 处理。
   */
  it("runs side-scoped /usage from the split panel without sending it to the model", async () => {
    await readyWithSide();
    openWithUsage(12, 34);
    await command("/side");
    await waitSidePanel();
    reset();

    fireEvent.change(sideBox(), { target: { value: "/usage" } });
    fireEvent.keyDown(sideBox(), { key: "Enter" });

    expect(await within(sidePanel()).findByText(/12/)).toBeTruthy();
    expect(sideBox().value).toBe("");
    expect(methods()).not.toContain("turn/start");
  });

  /** 桌面端任何时候都没有返回条：返回条只表达移动端整页视图的「从旁支回来」。 */
  it("shows no back bar in the desktop main view or split panel", async () => {
    await readyWithSide();
    expect(screen.queryByRole("button", { name: "返回主会话" })).toBeNull();
    await command("/side");
    await waitSidePanel();
    // 分栏时左侧仍是主会话，右侧面板也没有返回条。
    expect(screen.queryByRole("button", { name: "返回主会话" })).toBeNull();
    await command("/back");
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    expect(screen.queryByRole("button", { name: "返回主会话" })).toBeNull();
  });

  /**
   * 经中继发生 `-32010` 自愈重握手时，服务端换进程后 `side_conversation_v2`
   * 可能已经改变；自愈路径必须用新 `initialize` 回包刷新旁问能力位。
   */
  it("refreshes side capability from initialize during -32010 recovery", async () => {
    state.sideSupported = false;
    render(<App />);
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) => r.method === "thread/resume" || r.method === "thread/readItems",
        ),
      ).toBe(true),
    );
    reset();

    await command("/side");
    expect(await screen.findByText("当前宿主不支持旁问")).toBeTruthy();
    expect(methods()).not.toContain("side/open");

    // 模拟 app-server 重启且新进程开启了 `side_conversation_v2`，触发 `-32010` 自愈。
    await act(async () => {
      await clients[0].recover!(async (method) => {
        if (method === "initialize") {
          return {
            server: "yi-agent-app-server",
            version: "0.1.0",
            capabilities: { side_conversation_v2: true },
          };
        }
        return {};
      });
    });

    reset();
    await command("/side");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();
  });

  /**
   * `pagehide` 是「尽力通知」：真的离开页面时补一次关闭（spec §6.1）。
   * `visibilitychange` 不在此列——切后台不等于用户退出，另有断言守着。
   */
  it("makes a best-effort close when the page is actually left", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    reset();

    act(() => {
      window.dispatchEvent(new Event("pagehide"));
    });
    await waitFor(() => expect(methods()).toContain("side/close"));
  });

  /**
   * 应用 owner 真正卸载时才关闭。React StrictMode 的「清理 → 立即重新挂载」
   * 只是订阅生命周期，不该发出一次关闭（spec §6.1 保留延迟终结判断）。
   */
  it("closes on real unmount but not on a StrictMode remount", async () => {
    state.sideSupported = true;
    const { unmount } = render(
      <StrictMode>
        <App />
      </StrictMode>,
    );
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    await command("/side");
    await waitSidePanel();
    // StrictMode 挂载期（含双调用）已经过去：到现在为止没有关闭。
    expect(methods()).not.toContain("side/close");

    reset();
    unmount();
    // 终结检查是 0ms 后的一次性确认，等它跑完。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 5));
    });
    expect(methods()).toContain("side/close");
  });

  /** 临时隐藏/切后台**不是**退出：回来后还能接着问。 */
  it("does not close when the document is merely hidden", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    reset();

    act(() => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "hidden",
      });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    expect(methods()).not.toContain("side/close");
    expect(sidePanel()).toBeTruthy();
    // 复位，别污染后面的用例。
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
  });

  it("stops only the side's own turn", async () => {
    await readyWithSide();
    await command("/btw first question");
    await waitSidePanel();
    reset();

    // 旁支运行中面板里只有它自己的 Stop，没有 Send（不插话、不排队）。
    expect(
      within(sidePanel()).queryByRole("button", { name: /^send$/i }),
    ).toBeNull();
    fireEvent.click(within(sidePanel()).getByRole("button", { name: /^stop$/i }));
    await waitFor(() => expect(methods()).toContain("side/turnInterrupt"));
    expect(clients[0].requests).toContainEqual({
      method: "side/turnInterrupt",
      params: { sideId: "side-1", turnId: "side-turn-1" },
    });
    // 父会话的 Stop 一次都不能被触发。
    expect(methods()).not.toContain("turn/interrupt");
  });

  /**
   * `/side-close` 就是退出（spec §6.1）：没有二次确认，也没有「返回但保留」。
   * 新契约里退出**本来就会**停止那一轮并销毁本地状态。
   */
  it("exits on /side-close without a second confirmation", async () => {
    await readyWithSide();
    await command("/btw running question");
    await waitSidePanel();
    reset();

    await command("/side-close");
    // 不再有确认弹窗。
    expect(screen.queryByRole("dialog", { name: "关闭旁问" })).toBeNull();
    await waitFor(() => expect(methods()).toContain("side/close"));
    const close = clients[0].requests.find((r) => r.method === "side/close");
    expect(close?.params).toMatchObject({ sideId: "side-1" });
    // 退出后回到主视图，父会话没被顺带停掉；`side_chat` 标签一并移除。
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    await waitFor(() =>
      expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull(),
    );
    expect(methods()).not.toContain("turn/interrupt");
    expect(methods()).not.toContain("side/exit");
  });

  it("keeps the typed question when the side's first turn is refused", async () => {
    // 首问失败：旁支已经打开，但 `side/turnStart` 被拒。正文必须留在侧边输入框里
    // （用户能直接重发），失败原因要当场可见，且绝不能改道去父会话。
    state.rejectCode["side/turnStart"] = -32603;
    await readyWithSide();
    reset();
    await command("/btw why is it slow");
    await waitFor(() => expect(methods()).toContain("side/turnStart"));
    expect(
      await within(sidePanel()).findByText(/forced -32603/),
    ).toBeTruthy();
    await waitFor(() => expect(sideBox().value).toBe("why is it slow"));
    expect(methods()).not.toContain("turn/start");
    expect(methods()).not.toContain("turn/interject");
    // 失败不等于退出：面板仍然在。
    expect(sidePanel()).toBeTruthy();
  });

  it("dismisses the failed-turn error banner", async () => {
    // 侧边面板的 `SessionErrorBanner` 必须接通 `onDismiss`：用户要能清掉红条。
    state.rejectCode["side/turnStart"] = -32603;
    await readyWithSide();
    await command("/btw why is it slow");
    await waitSidePanel();
    expect(
      await within(sidePanel()).findByText(/forced -32603/),
    ).toBeTruthy();

    fireEvent.click(
      within(sidePanel()).getByRole("button", { name: "关闭错误提示" }),
    );
    await waitFor(() =>
      expect(within(sidePanel()).queryByText(/forced -32603/)).toBeNull(),
    );
  });

  it("says so instead of pretending when there is nothing to close", async () => {
    await readyWithSide();
    reset();
    await command("/side-close");
    // 幂等提示：不虚构一次退出，但用户必须看到「为什么什么都没发生」。
    expect(await screen.findByText(/没有打开的旁问/)).toBeTruthy();
    expect(methods()).not.toContain("side/close");
    expect(methods()).not.toContain("side/exit");
  });

  it("hides every side entry point when the host lacks the capability", async () => {
    state.sideSupported = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // 缺能力是终态：入口整个不出现，而不是点了弹一句"不支持"。
    expectNoSideChrome();
    // 启动器里也没有 `side_chat` 卡片（能力门控，与推理速度/实时演播台同款）。
    fireEvent.click(await screen.findByLabelText("会话详情面板"));
    expect(await screen.findByLabelText("会话详情")).toBeTruthy();
    expect(document.querySelector('[data-workspace-card="side_chat"]')).toBeNull();
    // 显式键入也不当普通消息发给模型：明确说明不支持。
    fireEvent.change(mainBox(), { target: { value: "/side" } });
    fireEvent.keyDown(mainBox(), { key: "Enter" });
    expect(await screen.findByText("当前宿主不支持旁问")).toBeTruthy();
    expect(methods()).not.toContain("side/open");
    expect(methods()).not.toContain("turn/start");
    // 没有 `side_chat` 标签被打开。
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull();
  });

  /**
   * 能力在运行中被翻成不支持（自愈重握手 / 服务端换进程）：`side_chat` 标签在
   * 所有会话桶里收敛掉（spec §4.2.5），防止留下一个永远空着的标签。
   */
  it("removes side_chat tabs when the host stops declaring the capability", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();

    // 模拟 app-server 重启后新进程不再声明 `side_conversation_v2`，触发自愈重握手。
    await act(async () => {
      await clients[0].recover!(async (method) => {
        if (method === "initialize") {
          return { server: "yi-agent-app-server", version: "0.1.0", capabilities: {} };
        }
        return {};
      });
    });

    await waitFor(() =>
      expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull(),
    );
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
  });

  /**
   * 切主会话（`navRev` 变化）时 `side_chat` 标签一并移除（spec §4.2.4），
   * 包括 `opening` 阶段切走（那时 `active` 一直是 null，`prevSideIdRef` 捕不到）。
   */
  it("removes the side_chat tab when navigating to another thread", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();

    // 侧栏切到另一条会话：旁问被关闭，`side_chat` 标签在所有桶里移除。
    reset();
    const sidebar = document.querySelector("aside") as HTMLElement;
    fireEvent.click(within(sidebar).getByText("two"));
    await waitFor(() => expect(methods()).toContain("side/close"));
    await waitFor(() =>
      expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull(),
    );
  });

  /**
   * 切槽位（本机 ↔ 远端，spec §4.2.4「切槽位」）：旁问属于旧槽位，必须先在
   * **旧连接**上 `side/close` 销毁，并把所有会话桶里的 `side_chat` 标签收敛掉。
   * 漏掉这一步的话切过去后旧旁问仍活着，之后再关会把 `side/close` 发给新槽位。
   */
  it("closes the side session on the old slot and removes the side_chat tab when switching slots", async () => {
    const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    await readyWithSide();
    /** 灵动岛跳转走隐式槽位路由：ensureSlotConnected → focusSlot → selectThread。 */
    const fireIsland = async (slot: string, threadId: string) => {
      await waitFor(() =>
        expect(tauriEvents.handlers.has("island://open-thread")).toBe(true),
      );
      act(() => {
        tauriEvents.handlers.get("island://open-thread")!({
          payload: { slot, threadId },
        });
      });
    };

    // 先把两个槽位都连上（本机已有连接，远端建一次），再切回本机。这样下面那次
    // 本机 → 远端走的是「目标槽位客户端已存在、不握手」的直达收尾路径——切向一个
    // 尚未建连的槽位会触发握手恢复 `selectThread → closeSide("session-switch")`，
    // 那是另一条路径，会掩盖本用例要测的「切槽位收尾」。
    await fireIsland("gpu-1", "t1");
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    const local = clients[0];
    const remote = clients[clients.length - 1];
    expect(remote).not.toBe(local);
    await fireIsland("local", "t1");
    await waitFor(() =>
      expect(document.querySelector("[data-remote-badge]")).toBeNull(),
    );

    // 在本机槽位开一条旁问。
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    await command("/side");
    await waitSidePanel();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();

    // 切到远端槽位：`side/close` 必须落在旧槽位（本机）的连接上，不能发给切过去后
    // 的远端连接；所有会话桶里的 `side_chat` 标签一并移除，旁问面板随之消失。
    local.requests.length = 0;
    remote.requests.length = 0;
    await fireIsland("gpu-1", "t1");
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(local.requests.some((r) => r.method === "side/close")).toBe(true),
    );
    expect(remote.requests.some((r) => r.method === "side/close")).toBe(false);
    await waitFor(() =>
      expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull(),
    );
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
  });

  it("lets a read-only device open nothing and refuses a question", async () => {
    // Observe：单活模型已删除旁观入口。只读设备连 `/side` 都不能开，
    // 带问题更必须当场拒绝并保留原文（spec §7「去掉 Observe 旁观入口」）。
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({
        url: "wss://relay.test/ws",
        token: "yia_tok",
        scope: "observe",
      }),
    );
    await readyWithSide();
    // 已配对的 iPhone：手机布局，Enter 是换行，命令走主动作按钮。
    expect(document.documentElement.dataset.mobile).toBe("true");

    reset();
    fireEvent.change(mainBox(), { target: { value: "/btw why" } });
    expect(await screen.findByText("只读设备不能发起旁问")).toBeTruthy();
    expect(mainBox().value).toBe("/btw why");
    // 点主动作也不发：被拦的命令不进任何 RPC。
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await act(async () => {});
    expect(methods()).not.toContain("side/open");
    expect(methods()).not.toContain("side/turnStart");

    // 无参 `/side` 同样拒绝：不再有「只查看已有的那条」这条路。策略把整条
    // 命令判成 `blocked`，所以连「执行命令」按钮都不会出现——原因直接显示
    // 在输入框上方。
    fireEvent.change(mainBox(), { target: { value: "/side" } });
    await waitFor(() =>
      expect(screen.getAllByText("只读设备不能发起旁问").length).toBeGreaterThan(0),
    );
    expect(screen.queryByRole("button", { name: "执行命令" })).toBeNull();
    expect(methods()).not.toContain("side/open");
    expect(methods()).not.toContain("side/list");
  });

  it("never routes side notifications into the parent's mark-read or resume", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    reset();
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "side/itemUpdated",
          params: {
            side_id: "side-1",
            seq: 1,
            item: { type: "agentMessage", id: "a1", text: "side only text" },
          },
        });
      }
    });
    expect(await within(sidePanel()).findByText("side only text")).toBeTruthy();
    expect(methods()).not.toContain("thread/markRead");
    expect(methods()).not.toContain("thread/resume");
    expect(methods()).not.toContain("thread/subscribe");
  });

  it("returns to the main view with a reason when the side is closed remotely", async () => {
    // 另一端关掉了这条旁支：界面必须回到主视图并说明原因，绝不能让用户以为
    // 自己还在旁支里继续问，而每条消息实际都进了父线程（spec §6.1 禁止 fallback）。
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    reset();

    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "side/closed",
          params: {
            side_id: "side-1",
            parent_thread_id: "t1",
            reason: "expired",
          },
        });
      }
    });

    // 回到主视图，并说明为什么。`side_chat` 标签随服务端关闭一并移除。
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    await waitFor(() =>
      expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeNull(),
    );
    expect(await screen.findByText(/长时间空闲已关闭/)).toBeTruthy();
    // 任何输入都不会被当作旁支消息再发出去。
    expect(methods()).not.toContain("side/turnStart");
  });

  it("keeps only the highest-seq item version", async () => {
    await readyWithSide();
    await command("/side");
    await waitSidePanel();
    reset();
    act(() => {
      for (const cb of state.notifHandlers) {
        // 同一 id 的更高版本：整体替换而非追加。
        cb({
          method: "side/itemUpdated",
          params: {
            side_id: "side-1",
            seq: 2,
            item: { type: "agentMessage", id: "a1", text: "second version" },
          },
        });
        // 迟到的低 seq：必须被丢弃，不能把正文覆盖回旧版本。
        cb({
          method: "side/itemUpdated",
          params: {
            side_id: "side-1",
            seq: 1,
            item: { type: "agentMessage", id: "a1", text: "first version" },
          },
        });
      }
    });
    expect(await within(sidePanel()).findByText("second version")).toBeTruthy();
    expect(within(sidePanel()).queryByText("first version")).toBeNull();
  });

  it("shows the side's own usage rather than the parent's on mobile", async () => {
    openWithUsage(7, 11);
    await readyMobileWithSide();
    await mobileCommand("/side");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitFor(() => expect(screen.getByText(/^\/side · /)).toBeTruthy());
    // 移动端整页切换：用量折叠态显示的是**旁支自己**的数字（7 in / 11 out），不是父的。
    const usageButton = screen.getByRole("button", { name: "Token usage details" });
    expect(usageButton.textContent).toContain("7");
    expect(usageButton.textContent).toContain("11");
  });

  it("keeps the parent's approval dialog out of the mobile side view", async () => {
    await readyMobileWithSide();
    await mobileCommand("/side");
    await waitFor(() => expect(screen.getByText(/^\/side · /)).toBeTruthy());

    act(() => {
      state.approvalHandlers[0]({
        id: "perm-1",
        params: {
          thread_id: "t1",
          turn_id: "u1",
          request_id: 1,
          tool_name: "bash",
          tool_input: { command: "rm -rf /tmp/x" },
          prefix_suggestion: null,
          kind: "Normal",
        },
      });
    });
    // 审批 id 属于父线程：在移动端旁支整页里点它会把一次批准落到错误的线程上。
    expect(screen.queryByRole("dialog")).toBeNull();
    // 但「父在等审批」必须可见——只提示，操作只能回父视图。
    expect(screen.getByText(/父会话等待审批/)).toBeTruthy();
  });

  /**
   * 桌面端右侧分栏的「标签即会话」（spec §4.2）：`/side` 不再收起详情栏或与
   * 详情标签互斥，而是打开右栏并激活 `side_chat` 标签；切到别的标签、或收起整个
   * 右栏都不销毁旁问；入口与 Tab 栏仍给出同一个活跃数。
   */
  it("keeps the side chat alive when switching tabs or collapsing the right panel", async () => {
    state.dataSources["agent/children/list"] = () => ({
      children: [
        { taskId: "task-1", objective: "整理日志", state: "running", lastStep: null },
        { taskId: "task-2", objective: "写报告", state: "waiting_for_permission", lastStep: null },
        { taskId: "task-3", objective: "已完成", state: "completed", lastStep: null },
      ],
    });
    await readyWithSide();

    const entry = await screen.findByLabelText("会话详情面板");
    await openDetailTab("subagents");
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: /子 agent/ }).textContent).toContain("2/3"),
    );

    // `/side`：右栏展开并激活 `side_chat` 标签，详情栏仍在（不再互斥）。
    const box = mainBox();
    fireEvent.change(box, { target: { value: "/side" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitSidePanel();
    expect(screen.getByLabelText("会话详情")).toBeTruthy();
    expect(
      document
        .querySelector('[data-tab-kind="side_chat"]')!
        .querySelector('[role="tab"]')!
        .getAttribute("aria-selected"),
    ).toBe("true");
    // 入口仍报同一句话：活跃/总数（2/3），而不是只剩总数「3」。
    expect(entry.textContent).toContain("2/3");

    // 旁问里已有消息：切标签与收起/展开右栏后它必须仍在。
    act(() => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "side/itemUpdated",
          params: {
            side_id: "side-1",
            seq: 1,
            item: { type: "agentMessage", id: "a1", text: "SIDE_KEEP_ALIVE_TEXT" },
          },
        });
      }
    });
    expect(await within(sidePanel()).findByText("SIDE_KEEP_ALIVE_TEXT")).toBeTruthy();

    // 切到「子 agent」标签：`side_chat` 保活（host 仍在 DOM 里，但 hidden），
    // 不发送 `side/close`。
    reset();
    fireEvent.click(screen.getByRole("tab", { name: /子 agent/ }));
    expect(within(screen.getByRole("tab", { name: /子 agent/ })).queryByText("2/3")).toBeTruthy();
    const host = document.querySelector("[data-side-chat-pane-host]") as HTMLElement;
    expect(host).toBeTruthy();
    expect(host.className).toContain("hidden");
    expect(screen.getByTestId("side-chat-panel")).toBeTruthy();
    expect(methods()).not.toContain("side/close");
    expect(entry.textContent).toContain("2/3");

    // 切回 `side_chat` 标签：同一面板重新可见（消息仍在）。
    fireEvent.click(
      within(document.querySelector('[data-tab-kind="side_chat"]') as HTMLElement).getByRole(
        "tab",
      ),
    );
    await waitFor(() =>
      expect(
        (document.querySelector("[data-side-chat-pane-host]") as HTMLElement).className,
      ).not.toContain("hidden"),
    );
    expect(within(sidePanel()).getByText("SIDE_KEEP_ALIVE_TEXT")).toBeTruthy();

    // 点顶部栏收起整个右栏：不发送 `side/close`，`side_chat` 标签保留；
    // 重新展开后标签、旁问面板与既有消息都还在。
    fireEvent.click(screen.getByLabelText("会话详情面板"));
    await waitFor(() => expect(screen.queryByLabelText("会话详情")).toBeNull());
    expect(methods()).not.toContain("side/close");
    fireEvent.click(screen.getByLabelText("会话详情面板"));
    expect(await screen.findByLabelText("会话详情")).toBeTruthy();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();
    expect(screen.getByTestId("side-chat-panel")).toBeTruthy();
    expect(within(sidePanel()).getByText("SIDE_KEEP_ALIVE_TEXT")).toBeTruthy();
    expect(methods()).not.toContain("side/close");

    // 父审批的 dialog 仍会出现在主列（桌面端侧边标签不会拿走父审批）。
    act(() => {
      state.approvalHandlers[0]({
        id: "perm-1",
        params: {
          thread_id: "t1",
          turn_id: "u1",
          request_id: 1,
          tool_name: "bash",
          tool_input: { command: "rm -rf /tmp/x" },
          prefix_suggestion: null,
          kind: "Normal",
        },
      });
    });
    expect(await screen.findByRole("dialog")).toBeTruthy();
  });

  /**
   * 划词「在侧边聊天中提问」的桌面端完整流程（spec §2.5）：隐藏气泡 → 写入
   * 待发引用 → 自动 `side/open("")` → 右侧面板展开并显示引用卡片 → 输入问题后
   * 把 `> 引用\n\n问题` 发给旁支模型 → 成功后清空引用卡片。
   */
  it("sends a selected quote through the right-hand side chat panel", async () => {
    await readyWithSide();
    await injectAgentMessage("a1", "hello world");
    reset();

    const restore = selectInItem("a1", 0, 5);
    try {
      expect(await screen.findByTestId("selection-popover")).toBeTruthy();
      fireEvent.click(screen.getByText("在侧边聊天中提问"));
    } finally {
      restore();
    }

    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitSidePanel();
    // 只开旁支，不自动发首轮。
    expect(methods()).not.toContain("side/turnStart");
    // 待发引用卡片展示摘录 + 取消按钮。
    const card = screen.getByTestId("side-quote-card");
    expect(card.textContent).toContain("hello");
    expect(within(card).getByRole("button", { name: "移除引用" })).toBeTruthy();

    fireEvent.change(sideBox(), { target: { value: "why?" } });
    fireEvent.click(sideSend());

    await waitFor(() => expect(methods()).toContain("side/turnStart"));
    const start = clients[0].requests.find(
      (r) => r.method === "side/turnStart",
    );
    expect((start?.params as { text: string }).text).toBe("> hello\n\nwhy?");
    await waitFor(() => expect(screen.queryByTestId("side-quote-card")).toBeNull());
  });

  it("does not leak a pending side quote into another thread after a failed side/open", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await readyWithSide({ sideOpenError: { code: -32603, message: "open failed" } });
    await injectAgentMessage("a1", "hello world");
    reset();

    const restore = selectInItem("a1", 0, 5);
    try {
      expect(await screen.findByTestId("selection-popover")).toBeTruthy();
      fireEvent.click(screen.getByText("在侧边聊天中提问"));
    } finally {
      restore();
    }
    // `side/open` 失败：active 保持 null，待发引用原地保留供重试；标签保持打开
    // 让用户在标签内看到错误横幅（标签即会话）。
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitFor(() => expect(screen.getByTestId("side-chat-panel")).toBeTruthy());
    expect(
      await within(screen.getByTestId("side-chat-panel")).findByText(/open failed/),
    ).toBeTruthy();
    expect(document.querySelector('[data-tab-kind="side_chat"]')).toBeTruthy();

    // 切到另一条会话后重新打开侧边聊天：旧线程的待发引用不能带过来。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) =>
            r.method === "thread/resume" &&
            (r.params as { threadId?: string }).threadId === "t2",
        ),
      ).toBe(true),
    );
    state.sideOpenError = null;
    await command("/side");
    await waitSidePanel();
    expect(screen.queryByTestId("side-quote-card")).toBeNull();
  });

  /**
   * 划词「添加到对话」→ 输入框引用芯片 → `turn/start` 携带 quote block（不带
   * textOffset）→ 成功后芯片清空。这是 App 层端到端接线（spec §2.2–2.3）。
   */
  it("attaches a selected quote to the main composer and sends it as a quote block", async () => {
    state.dataSources["turn/start"] = () => ({});
    await readyWithSide();
    await injectAgentMessage("a1", "hello world");
    reset();

    const restore = selectInItem("a1", 0, 5);
    try {
      fireEvent.click(await screen.findByText("添加到对话"));
    } finally {
      restore();
    }

    expect(await screen.findByTestId("quote-chip")).toBeTruthy();
    // 只带引用即可发送：空文本也激活 Send。
    const send = within(screen.getByTestId("composer-card")).getByRole("button", {
      name: /^send$/i,
    });
    expect((send as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(send);

    await waitFor(() => expect(methods()).toContain("turn/start"));
    const call = clients[0].requests.find((r) => r.method === "turn/start");
    const input = (call?.params as { input: Array<Record<string, unknown>> }).input;
    const quote = input.find((b) => b.type === "quote");
    expect(quote).toMatchObject({ itemId: "a1", text: "hello" });
    expect(quote).not.toHaveProperty("textOffset");
    await waitFor(() => expect(screen.queryByTestId("quote-chip")).toBeNull());
  });

  /**
   * 移动端整页切换原样保留（spec §2.5）：`/side` 后不渲染右侧面板，而是整页
   * 切到旁支 + `SideBackBar` + 状态栏 `/side ·` 标识；返回按钮发 `side/close`。
   */
  it("keeps the full-page side swap and back bar on mobile", async () => {
    await readyMobileWithSide();
    reset();
    await mobileCommand("/side");
    await waitFor(() => expect(methods()).toContain("side/open"));
    await waitFor(() => expect(screen.getByText(/^\/side · /)).toBeTruthy());
    // 移动端不渲染桌面右侧分栏面板。
    expect(screen.queryByTestId("side-chat-panel")).toBeNull();
    // 整页切换后显示返回条。
    const back = screen.getByRole("button", { name: "返回主会话" });
    fireEvent.click(back);
    await waitFor(() => expect(methods()).toContain("side/close"));
    await waitFor(() => expect(screen.queryByText(/^\/side · /)).toBeNull());
    expect(screen.queryByRole("button", { name: "返回主会话" })).toBeNull();
  });

  it("explains a /back taken from the main view", async () => {
    await readyWithSide();
    reset();
    await command("/back");
    // 主视图里的 `/back` 是空操作，但必须说一句，否则像没生效。
    expect(await screen.findByText("已经在主会话了")).toBeTruthy();
    expect(methods()).not.toContain("side/open");
    expect(methods()).not.toContain("turn/start");
  });
});

describe("App desktop history snapshot", () => {
  const seed = async () => {
    localStorage.setItem("yi-agent.desktop.threadListCache", JSON.stringify({
      version: 1, savedAt: 1, selectedId: "t1", pinned: [],
      groups: [{ workspace: "/w", exists: true, threads: [{
        thread_id: "t1", cwd: "/w", model: "m", created_at: 0, updated_at: 0,
        title: "desktop cached thread", permission_mode: "normal", status: "idle",
      }] }],
    }));
    contentStore.desktop = new MemoryContentStore();
    await contentStore.desktop.write({
      threadId: "t1", savedAt: 1, lastServerItemId: "ghost", trimmed: false, bytes: 100,
      items: [
        { type: "agentMessage", id: "A", text: "desktop cached text" },
        { type: "agentMessage", id: "ghost", text: "desktop stale tail" },
      ],
    });
  };

  it("keeps cached history and the draft while the resume is still in flight", async () => {
    // 嵌入式运行环境没有「准备阶段」可等；这条用例现在钉的是同一件事的另一半：
    // 续跑请求在途时，缓存历史与用户草稿都必须还在，且发送不会抢在同步之前。
    await seed();
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await screen.findByText("desktop cached text");
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "draft during resume" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await act(async () => { await Promise.resolve(); });
    expect(screen.getByText("desktop stale tail")).toBeTruthy();
    expect(box.value).toBe("draft during resume");
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("shows cached content even before initialize and listAll resolve", async () => {
    await seed();
    state.dataSources.initialize = () => new Promise(() => {});
    render(<App />);
    expect(screen.getByText("desktop cached thread")).toBeTruthy();
    await waitFor(() => expect(screen.getByText("desktop cached text")).toBeTruthy());
    expect(clients[0].requests.some((r) => r.method === "thread/listAll")).toBe(false);
    expect(contentStore.current).toBeNull();
  });

  it("never sends against a first-paint snapshot before the desktop handshake", async () => {
    await seed();
    state.dataSources.initialize = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(screen.getByText("desktop stale tail")).toBeTruthy());
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "keep before handshake" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await act(async () => { await Promise.resolve(); });
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
    expect(box.value).toBe("keep before handshake");
  });

  it("refreshes each replay batch while activation is pending and only reconciles at historyReady", async () => {
    await seed();
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(screen.getByText("desktop stale tail")).toBeTruthy());
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    const emit = (n: unknown) => act(() => state.notifHandlers.forEach((h) => h(n)));
    emit({ method: "items/completed", params: { thread_id: "t1", items: [{ type: "agentMessage", id: "A", text: "desktop fresh first batch" }] } });
    await waitFor(() => expect(screen.getByText("desktop fresh first batch")).toBeTruthy());
    expect(screen.queryByText("desktop cached text")).toBeNull();
    expect(screen.getByText("desktop stale tail")).toBeTruthy();
    emit({ method: "items/completed", params: { thread_id: "t1", items: [{ type: "agentMessage", id: "B", text: "desktop fresh second batch" }] } });
    await waitFor(() => expect(screen.getByText("desktop fresh second batch")).toBeTruthy());
    const params = clients[0].requests.find((r) => r.method === "thread/resume")!.params as { historyToken: string };
    emit({ method: "thread/historyReady", params: { thread_id: "t1", request_token: params.historyToken } });
    await waitFor(() => expect(screen.queryByText("desktop stale tail")).toBeNull());
    expect(screen.getByText("desktop fresh first batch")).toBeTruthy();
    await waitFor(async () => expect((await contentStore.desktop!.read("t1"))?.items.map((i) => i.id)).toEqual(["A", "B"]));
  });

  it("does not resurrect cached content when an empty authoritative history finishes before the cache read", async () => {
    await seed();
    const entry = (await contentStore.desktop!.read("t1"))!;
    const real = contentStore.desktop!;
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    contentStore.desktop = {
      read: async () => { await gate; return entry; },
      write: (e) => real.write(e), delete: (id) => real.delete(id), keys: () => real.keys(),
    };
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { historyToken: string };
      state.notifHandlers.forEach((h) => h({ method: "thread/historyReady", params: { thread_id: "t1", request_token: p.historyToken } }));
      return new Promise(() => {});
    };
    render(<App />);
    await waitFor(() => expect(document.querySelector(".app-statusbar")?.textContent).toContain("已连接"));
    await act(async () => { release(); await gate; });
    expect(screen.queryByText("desktop cached text")).toBeNull();
    expect(screen.queryByText("desktop stale tail")).toBeNull();
  });

  it("loads the missing head of a trimmed snapshot for a running desktop thread without resuming it", async () => {
    await seed();
    const entry = (await contentStore.desktop!.read("t1"))!;
    await contentStore.desktop!.write({ ...entry, trimmed: true });
    state.listStatus = "running";
    state.dataSources["thread/readItems"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(screen.getByText("desktop cached text")).toBeTruthy());
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true));
    expect(clients[0].requests.find((r) => r.method === "thread/readItems")?.params).toEqual({ threadId: "t1" });
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });

  it("never pages a desktop trimmed cache with the remote page size", async () => {
    // 回归（fix round 1）：`loadOlderItems` 的两个 limit 改成"按客户端分支"后，桌面端
    // 必须仍然落在 `DEFAULT_LIMITS`（100/60），绝不落到远端的 20/10。
    //
    // 桌面端的裁剪缓存也会置 `hasOlder`，于是「加载更早消息」入口在桌面端同样出现
    // （与远端同一套 UI）。这里端到端钉住它的代价：点击后**不发任何**
    // `thread/readItems`——`loadOlderItems` 开头的 `isRemoteClient()` 门把桌面挡在
    // 翻页之外。若有人删掉那道门（让桌面也走分页），本用例立刻会看到一条带 limit 的
    // 读，从而迫使改动者显式决定桌面端该用哪个页长（100，不是 20）。
    await seed();
    const entry = (await contentStore.desktop!.read("t1"))!;
    await contentStore.desktop!.write({ ...entry, trimmed: true });
    // resume 挂起：本次只关心分页入口，不掺入回放对内容的改写。
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    state.dataSources["thread/readItems"] = () => ({ items: [], hasOlder: false });
    render(<App />);
    await waitFor(() => expect(screen.getByText("desktop cached text")).toBeTruthy());
    const button = await screen.findByRole("button", { name: "加载更早消息" });
    const before = clients[0].requests.length;
    fireEvent.click(button);
    await act(async () => { await new Promise((r) => setTimeout(r, 0)); });
    const reads = clients[0].requests
      .slice(before)
      .filter((r) => r.method === "thread/readItems");
    // 桌面端不翻页：既没有远端页长（20）、也没有桌面页长（100）的读发出。
    expect(reads).toEqual([]);
    // 明确把「远端页长泄漏到桌面」这一具体失败形态也钉住。
    expect(
      clients[0].requests.some(
        (r) =>
          r.method === "thread/readItems" &&
          (r.params as { limit?: number }).limit === 20,
      ),
    ).toBe(false);
  });

  it("fetches the full running history even when cache metadata arrives late", async () => {
    await seed();
    const real = contentStore.desktop!;
    contentStore.desktop = {
      read: () => new Promise(() => {}),
      write: (e) => real.write(e), delete: (id) => real.delete(id), keys: async () => [],
    };
    let release!: () => void;
    state.dataSources.initialize = () => new Promise((resolve) => { release = () => resolve({}); });
    state.listStatus = "running";
    state.dataSources["thread/readItems"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(release).toBeTypeOf("function"));
    act(() => state.notifHandlers.forEach((h) => h({ method: "item/completed", params: {
      thread_id: "t1", item: { type: "agentMessage", id: "live-tail", text: "live tail before metadata" },
    } })));
    await act(async () => { release(); });
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(true));
    expect(clients[0].requests.find((r) => r.method === "thread/readItems")?.params).toEqual({ threadId: "t1" });
    expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(false);
  });

  it("does not start a competing full read while resume is collecting replay ids", async () => {
    await seed();
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    act(() => state.notifHandlers.forEach((h) => h({ method: "thread/status/updated", params: {
      thread_id: "t1", status: "running",
    } })));
    fireEvent.click(screen.getByText("one"));
    await act(async () => { await Promise.resolve(); });
    expect(clients[0].requests.some((r) => r.method === "thread/readItems")).toBe(false);
  });

  it("does not rewrite the sidebar snapshot on every transcript frame", async () => {
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    const writes = vi.spyOn(Storage.prototype, "setItem");
    act(() => state.notifHandlers.forEach((h) => h({ method: "item/completed", params: {
      thread_id: "t1", item: { type: "agentMessage", id: "live", text: "new frame" },
    } })));
    await waitFor(() => expect(screen.getByText("new frame")).toBeTruthy());
    expect(writes.mock.calls.filter(([key]) => key === "yi-agent.desktop.threadListCache")).toHaveLength(0);
    writes.mockRestore();
  });

  it("restores a persisted desktop transcript after remount without reading remote caches", async () => {
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    const app = render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    act(() => state.notifHandlers.forEach((h) => h({ method: "item/completed", params: {
      thread_id: "t1", item: { type: "agentMessage", id: "saved", text: "saved desktop reply" },
    } })));
    await waitFor(() => expect(screen.getByText("saved desktop reply")).toBeTruthy());
    Object.defineProperty(document, "visibilityState", { value: "hidden", configurable: true });
    act(() => document.dispatchEvent(new Event("visibilitychange")));
    Object.defineProperty(document, "visibilityState", { value: "visible", configurable: true });
    await waitFor(async () => expect((await contentStore.desktop?.read("t1"))?.items).toHaveLength(1));
    app.unmount();
    state.dataSources.initialize = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(screen.getByText("saved desktop reply")).toBeTruthy());
    expect(localStorage.getItem("yi-agent.threadListCache")).toBeNull();
    expect(contentStore.current).toBeNull();
  });
});

/**
 * The desktop runtime is embedded: there is no managed guardian to prepare or
 * lease any more, so every local path -- cold resume, create thread -- goes
 * straight to the RPC.
 *
 * What survives here is everything the preparation gate used to *wrap*: the
 * per-attempt navigation guards (a stale answer must not resume the wrong
 * thread, an exited client must not resume the old conversation, a deleted
 * thread must stay deleted) and the fact that a failed resume is still visible
 * as an error on the session (the inline transcript error) instead of an
 * invisible cold activation.
 */
describe("App local runtime wiring", () => {
  const clickNewThreadHere = async () => {
    // 「新建」直接进入草稿（预选上次工作区）；发送第一条消息才创建会话。
    const button = await screen.findByRole("button", { name: /新建会话/ });
    fireEvent.click(button);
    await screen.findByTestId("workspace-bubble");
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
  };

  it("resumes a cold local thread without a preparation step", async () => {
    // 嵌入式运行环境：冷开直接 `thread/resume`，没有 acquire，也没有
    // `managedReady` 那道许可——它们都不存在了。
    render(<App />);
    await waitFor(() => expect(clients[0].requests.filter(
      (r) => r.method === "thread/resume",
    )).toHaveLength(1));
  });

  /** 服务端的 resume 回包形状（`session.refreshThreads` 的兜底读会用到）。 */
  const resumeOk = (threadId: string) => ({
    thread_id: threadId,
    cwd: "/w",
    model: "m",
    permission_mode: "normal",
  });

  it("does not resume the old selection after the user moves on", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    // t1 的握手挂起：它是「上一次选择」，切走之后再落定也不得被续上。
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string };
      if (p.threadId === "t1") return new Promise(() => {});
      return resumeOk("t2");
    };
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some(
      (r) => r.method === "thread/resume" && (r.params as { threadId: string }).threadId === "t1",
    )).toBe(true));
    fireEvent.click(screen.getByText("two"));
    await waitFor(() => expect(clients[0].requests.some(
      (r) => r.method === "thread/resume" && (r.params as { threadId: string }).threadId === "t2",
    )).toBe(true));
    // t1 仍在途，但没有任何一趟把旧选择续成第二个 t1 请求。
    expect(clients[0].requests.filter(
      (r) => r.method === "thread/resume" && (r.params as { threadId: string }).threadId === "t1",
    )).toHaveLength(1);
  });

  it("shows a fixed activation failure on the session and keeps the draft", async () => {
    // 嵌入式的失败面仍然存在：`thread/resume` 自己可以失败（服务端没起来、会话
    // 已不在）。那时历史已经就绪（`reconciled`），于是失败被归给运行环境而不是
    // 转录区：界面给一句固定文案（绝不含后端的诊断文本），草稿留着，且因为
    // `activationError`/`syncing` 未被清掉，一次 turn 都不会发出去。
    let resumes = 0;
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      resumes += 1;
      state.notifHandlers[0]({
        method: "thread/historyReady",
        params: { thread_id: p.threadId, request_token: p.historyToken },
      });
      if (resumes === 1) throw { code: -1, message: "rootcap1:private-failure" };
      return resumeOk(p.threadId);
    };
    render(<App />);
    // 整句钉死：失败原因只描述事实，动作提示由包装处统一追加，且只出现一次。
    // 历史删除 `RuntimeActivationNotice` 后没有就地重试的控件，句子不能再让用户
    // 「重试准备」一个不存在的东西。
    await waitFor(() =>
      expect(document.body.textContent).toContain(
        "运行环境未就绪：激活失败；请重新选择此会话以重试",
      ),
    );
    expect(document.body.textContent).not.toContain("请重试准备");
    expect(document.body.textContent).not.toContain("rootcap1:private-failure");
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "keep this recovery draft" } });
    state.picks = [["/tmp/recovery.pdf"]];
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "附加文件" }));
    });
    expect(screen.getByText("recovery.pdf")).toBeTruthy();
    fireEvent.keyDown(box, { key: "Enter" });
    await act(async () => { await Promise.resolve(); });
    expect(box.value).toBe("keep this recovery draft");
    expect(screen.getByText("recovery.pdf")).toBeTruthy();
    expect(resumes).toBe(1);
    expect(
      clients[0].requests.some((r) => r.method === "turn/start" || r.method === "thread/start"),
    ).toBe(false);
  });

  it("shows an actionable thread_busy notice instead of runtimeNotReady on a local write-lock conflict", async () => {
    // 会话被另一渠道/窗口占用：服务端返回结构化 -32028 / data.code=thread_busy。
    // 历史已经回放完毕，用户可读；但提示必须点明「被占用」而不是「运行环境未就绪」。
    let resumes = 0;
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      resumes += 1;
      state.notifHandlers[0]({
        method: "thread/historyReady",
        params: { thread_id: p.threadId, request_token: p.historyToken },
      });
      throw {
        code: -32028,
        message: `会话 ${p.threadId} 正被另一个 yi-agent 实例使用`,
        data: { code: "thread_busy" },
      };
    };
    render(<App />);
    await waitFor(() =>
      expect(document.body.textContent).toContain(
        "此会话正在其他渠道或窗口中使用",
      ),
    );
    expect(document.body.textContent).not.toContain("运行环境未就绪");
    expect(document.body.textContent).not.toContain("激活失败");
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "keep this busy draft" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await act(async () => { await Promise.resolve(); });
    // 发送仍被拦住，提示仍是占用提示，草稿完整保留、不发 turn。
    await waitFor(() =>
      expect(document.body.textContent).toContain(
        "此会话正在其他渠道或窗口中使用",
      ),
    );
    expect(document.body.textContent).not.toContain("运行环境未就绪");
    expect(box.value).toBe("keep this busy draft");
    expect(resumes).toBe(1);
    expect(
      clients[0].requests.some((r) => r.method === "turn/start" || r.method === "thread/start"),
    ).toBe(false);
  });

  it("falls back to the legacy -32603 busy message and shows the thread_busy notice", async () => {
    // 客户端先升级、服务端仍是旧版：拒因是 -32603 + 中文 "正被另一个" 文案。
    // 兜底识别必须仍然给出占用提示（而不是运行环境未就绪）。
    state.dataSources["thread/resume"] = (params) => {
      const p = params as { threadId: string; historyToken?: string };
      state.notifHandlers[0]({
        method: "thread/historyReady",
        params: { thread_id: p.threadId, request_token: p.historyToken },
      });
      throw {
        code: -32603,
        message: `会话 ${p.threadId} 正被另一个 yi-agent 实例使用`,
      };
    };
    render(<App />);
    await waitFor(() =>
      expect(document.body.textContent).toContain(
        "此会话正在其他渠道或窗口中使用",
      ),
    );
    expect(document.body.textContent).not.toContain("运行环境未就绪");
    expect(document.body.textContent).not.toContain("激活失败");
  });

  it("keeps the transcript failed and the draft when a client exits mid-handshake", async () => {
    // 重连发生在握手途中：旧连接的在途 resume 被丢弃，新连接不会替它重发。
    // 界面必须留下可见的失败面（会话自己的错误行），且草稿不能因此被发出去。
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // 新连接的握手必须失败：否则它会自己重选这条会话、把失败面覆盖掉。
    // 这正是「换了一条连接、而下一轮握手又没成」的真实现场。
    state.failList = true;
    act(() => { for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 }); });
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    // 这条路径上会连着落下两句不同的提示：先 `连接已重建，请重新选择此会话以重试`
    // （换连接时写下），随后新连接的握手失败又调用 `failSync`，把可见失败面换成
    // 转录同步失败（`list failed`）。前一句是瞬时文本，钉它等于钉实现细节；要保证
    // 的是**失败面最终落在转录同步失败上**，且用户能看到它——而不是静默停在一个
    // 看起来正常的空转录上。
    await waitFor(() =>
      expect(screen.getByTestId("session-error-banner").textContent).toContain("list failed"),
    );
    const box = screen.getByRole("textbox") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "keep after disconnect" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await act(async () => { await Promise.resolve(); });
    // 失败是一次没成功的激活，不是一次发送：草稿留着，一个 turn 都没发。
    expect(box.value).toBe("keep after disconnect");
    expect(clients.some((c) => c.requests.some((r) => r.method === "turn/start"))).toBe(false);
  });

  it("resumes on the replacement client and never replays onto the disposed one", async () => {
    // 旧连接中途被换掉：那次在途 resume 属于一条已经死掉的连接，既不能落到
    // 新连接上被当成「已续」，也不能在旧连接上再发一次。断言两个方向：
    // 旧连接**一次** resume（就是被换掉的那次），新连接恰好一次。
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    const old = clients[0];
    act(() => { for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 }); });
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    // 旧连接的在途条目退役后，迟到的准备不得再落回旧连接。
    await act(async () => { await Promise.resolve(); });
    expect(old.requests.filter((r) => r.method === "thread/resume")).toHaveLength(1);
    // 权威的续跑只发生在新连接上——不是 0（那就等于没人接手），也不是 2。
    const replacement = clients[clients.length - 1];
    expect(
      replacement.requests.filter((r) => r.method === "thread/resume"),
    ).toHaveLength(1);
  });

  it("does not resume a thread deleted while its resume was in flight", async () => {
    state.dataSources["thread/resume"] = () => new Promise(() => {});
    render(<App />);
    await waitFor(() => expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true));
    const before = clients[0].requests.filter((r) => r.method === "thread/resume").length;
    state.dataSources["thread/delete"] = () => { state.threads = []; return {}; };
    const row = screen.getByText("one");
    fireEvent.mouseEnter(row.closest("[data-thread-row]") ?? row);
    fireEvent.click(screen.getByRole("button", { name: "Delete thread" }));
    await waitFor(() => expect(screen.queryByText("one")).toBeNull());
    await act(async () => { await Promise.resolve(); });
    // 被删的会话不再被续上：没有任何第二趟 resume，也没有复活它。
    expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(before);
    expect(screen.queryByText("one")).toBeNull();
  });

  it("creates a thread on a local project without a preparation step", async () => {
    state.groupWorkspaces = ["/w"];
    state.workspaceGroups = [];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/w", exists: true }],
    });
    render(<App />);
    await waitFor(() => expect(screen.getByText("one")).toBeTruthy());

    await clickNewThreadHere();
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
  });

});

/**
 * 主窗口 → 灵动岛的接线。
 *
 * 这里断言的是「接线真的通」而不是「代码能编译」：开关关着时一次 IPC 都不该发；
 * 开着时模型变了才发（去抖由 `islandModelsEqual` 承担）；拨开关必须调用
 * `island_set_enabled`，否则用户会看到「开关拨了，浮窗没反应」。
 *
 * 开关已从 `yi-agent-flags` 毕业：读写都走 `ui/settings/read|write` 的
 * `dynamic_island_enabled`，界面入口是设置里的「特色功能」Tab。
 */
describe("App 灵动岛接线", () => {
  /** 本用例以来发出的 `island_report` 的 model 载荷。 */
  const reports = () =>
    runtimeNative.calls
      .filter((c) => c.cmd === "island_report")
      .map((c) => (c.args as { model: unknown }).model);

  /** 本用例以来发出的 `island_set_enabled` 的 enabled 值。 */
  const shellToggles = () =>
    runtimeNative.calls
      .filter((c) => c.cmd === "island_set_enabled")
      .map((c) => (c.args as { enabled?: boolean }).enabled);

  /** 打开设置并进入「特色功能」页，取其中的灵动岛复选框。 */
  async function openIslandToggle() {
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "特色功能" }));
    return (await screen.findByRole("checkbox", {
      name: "灵动岛开关",
    })) as HTMLInputElement;
  }

  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  function notify(method: string, params: unknown) {
    act(() => {
      for (const cb of state.notifHandlers) cb({ method, params });
    });
  }

  it("sends nothing while the preference is off", async () => {
    state.islandEnabledPreference = false;
    await ready();
    // 跑一轮、完成一轮——都是本会改变模型的事件，但开关关着就不该上报。
    notify("thread/status/updated", { thread_id: "t1", status: "running" });
    notify("turn/completed", {
      thread_id: "t1",
      turn_id: "u1",
      status: "completed",
      completed_at: 500,
    });
    expect(reports()).toEqual([]);
  });

  it("reports a running thread once the preference is on", async () => {
    state.islandEnabledPreference = true;
    await ready();
    notify("thread/status/updated", { thread_id: "t1", status: "running" });
    await waitFor(() => expect(reports().length).toBeGreaterThan(0));
    const last = reports()[reports().length - 1];
    expect(last).toEqual({
      awaiting: [],
      // 每行都带 `slot`：浮窗按 (slot, threadId) 定位，缺了就一律当本机，
      // 远端机器上的同名会话会打不开或被记到错误的槽位下。
      running: [{ slot: "local", threadId: "t1", title: "one" }],
      finished: [],
      finishedOverflow: 0,
    });
  });

  it("reports a background completion (the store mutation React cannot see)", async () => {
    state.islandEnabledPreference = true;
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await ready();
    // t2 在后台跑完：只改 store，`groups`/`pinned` 引用不变。依赖数组版 effect
    // 会在这一步永远不触发——这正是「没有依赖数组」的理由。
    notify("turn/completed", {
      thread_id: "t2",
      turn_id: "u2",
      status: "completed",
      completed_at: 700,
    });
    await waitFor(() =>
      expect(
        reports().some((m) => {
          const model = m as { finished: Array<{ threadId: string; outcome: string }> };
          return model.finished.some((f) => f.threadId === "t2" && f.outcome === "completed");
        }),
      ).toBe(true),
    );
  });

  it("hides the sidebar unread blue dot while a background thread is running or awaiting approval", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await ready();
    // 先把后台会话 t2 标记为有未读（模拟旧版残留水位），此时 idle 状态应可见蓝点。
    notify("turn/completed", {
      thread_id: "t2",
      turn_id: "turn-old",
      status: "completed",
      completed_at: 1000,
    });
    await waitFor(() => {
      expect(screen.getByLabelText("Unread")).toBeTruthy();
    });

    // t2 变为 running（模拟重启 auto-resume 正在续跑）后，侧栏蓝点必须隐藏。
    notify("thread/status/updated", {
      thread_id: "t2",
      status: "running",
    });
    await waitFor(() => {
      expect(screen.queryByLabelText("Unread")).toBeNull();
    });

    // awaiting_approval 状态同样不显示未读完成蓝点。
    notify("thread/status/updated", {
      thread_id: "t2",
      status: "awaiting_approval",
    });
    await waitFor(() => {
      expect(screen.queryByLabelText("Unread")).toBeNull();
    });

    // 回合真正结束回到 idle 后，未读蓝点应正常显示。
    notify("turn/completed", {
      thread_id: "t2",
      turn_id: "turn-done",
      status: "completed",
      completed_at: 2000,
    });
    await waitFor(() => {
      expect(screen.getByLabelText("Unread")).toBeTruthy();
    });
  });

  /**
   * 闭环接线：后台会话跑完 → 上报 `finished` → 打开该会话 → 最新一次
   * `island_report` 就是完整空模型（spec §3.3 的 App 层闭环用例）。
   *
   * 钉的是主窗口 App 侧的接线：状态通知进来后模型确实带上 `finished`，
   * `selectThread` 之后模型整帧清空，且这帧没被 `islandModelsEqual` 去重吞掉。
   * 不满足于「没有 finished 行了」——那样旧实现也可能通过（模型没重算/没重发）。
   *
   * 根因不在这条用例的覆盖范围内，别指望它变红：jsdom 里 `island_report` 被
   * mock，Rust 侧根本没跑；两条会话同属 `local` 槽，且 `selectThread` 会清未读。
   * Rust 的空模型推送与 `island_resize` 守卫由 `island.rs` 的 `mod tests` 钉住，
   * 跨槽位键控由 `model.test.ts` / `stateMachine.test.ts` 钉住。
   */
  it("clears the finished thread from the island once it is opened", async () => {
    state.islandEnabledPreference = true;
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    await ready();

    // t2 在后台跑完（当前会话仍是 t1）：岛上应出现一条 local:t2 的已完成行。
    notify("turn/completed", {
      thread_id: "t2",
      turn_id: "u2",
      status: "completed",
      completed_at: 700,
    });
    await waitFor(() =>
      expect(
        reports().some((m) => {
          const model = m as {
            finished: Array<{ threadId: string; slot: string; outcome: string }>;
          };
          return model.finished.some(
            (f) => f.threadId === "t2" && f.slot === "local" && f.outcome === "completed",
          );
        }),
      ).toBe(true),
    );

    // 打开 t2（selectThread：setCurrentId + markRead + 清未读）。
    fireEvent.click(screen.getByText("two"));

    // 打开之后岛必须整帧变空，而不是继续挂着那条已完成行。
    await waitFor(() =>
      expect(reports()[reports().length - 1]).toEqual({
        awaiting: [],
        running: [],
        finished: [],
        finishedOverflow: 0,
      }),
    );
  });

  it("debounces repeated identical renders into one report", async () => {
    state.islandEnabledPreference = true;
    await ready();
    notify("thread/status/updated", { thread_id: "t1", status: "running" });
    await waitFor(() => expect(reports().length).toBeGreaterThan(0));
    const after = reports().length;
    // 再来几条「不改变模型」的通知：重渲染会发生，但模型没变，不该再发。
    notify("thread/status/updated", { thread_id: "t1", status: "running" });
    notify("thread/status/updated", { thread_id: "t1", status: "running" });
    await new Promise((r) => setTimeout(r, 20));
    expect(reports().length).toBe(after);
  });

  it("adopts the preference from ui/settings/read (default off)", async () => {
    // 缺省（宿主没这个键）必须当关，面板上也要如实显示关。
    await ready();
    const box = await openIslandToggle();
    expect(box.checked).toBe(false);

    // 宿主说有：界面要显示开（关掉设置再重开一份新的 App 实例）。
    cleanup();
    runtimeNative.calls.length = 0;
    state.islandEnabledPreference = true;
    await ready();
    const on = await openIslandToggle();
    expect(on.checked).toBe(true);
  });

  it("asks the shell to create the island window when the handshake reads the preference on", async () => {
    // 壳启动时会按 preferences.json 建窗，但它建不出来的两种情形（窗口曾被销毁、
    // 重连恢复）要靠握手自愈：读到开就调一次 `island_set_enabled`。
    state.islandEnabledPreference = true;
    await ready();
    await waitFor(() =>
      expect(shellToggles()).toContain(true),
    );
  });

  it("does not ask the shell for a window while the preference is off", async () => {
    state.islandEnabledPreference = false;
    await ready();
    // 关着时握手一次都不该发：给关着的开关建窗会让用户莫名其妙看到浮窗。
    expect(shellToggles()).toEqual([]);
  });

  it("persists the toggle and tells the shell to create or destroy the window", async () => {
    // 握手读到的是关；用户随后在「特色功能」里拨开。
    state.islandEnabledPreference = false;
    await ready();
    const box = await openIslandToggle();
    expect(box.checked).toBe(false);
    fireEvent.click(box);

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { dynamic_island_enabled: true },
      }),
    );
    await waitFor(() => expect(shellToggles()).toContain(true));
    // 开关本身也要跟着到开：否则界面与浮窗不同步。
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "灵动岛开关" }) as HTMLInputElement).checked,
      ).toBe(true),
    );

    // 再拨关：同样要落盘并让壳销毁窗口。
    fireEvent.click(screen.getByRole("checkbox", { name: "灵动岛开关" }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { dynamic_island_enabled: false },
      }),
    );
    await waitFor(() => expect(shellToggles()).toContain(false));
  });

  it("keeps the toggle off and surfaces the error when the write fails", async () => {
    // 不做乐观更新：写盘失败时界面必须停在关，并给出原因。
    state.islandEnabledPreference = false;
    // 用 internal 的 code：-32000 是「中继上没有电脑」，会被翻译成连接文案。
    state.dataSources["ui/settings/write"] = () =>
      Promise.reject({ code: -32603, message: "preferences.json is read-only" });
    await ready();
    const box = await openIslandToggle();
    fireEvent.click(box);
    expect(
      (await screen.findByRole("checkbox", { name: "灵动岛开关" }) as HTMLInputElement).checked,
    ).toBe(false);
    await waitFor(() =>
      expect(screen.getByText(/preferences\.json is read-only/)).toBeTruthy(),
    );
    // 浮窗也不能被建出来：开关并未真正打开。
    expect(shellToggles()).not.toContain(true);
  });
});

describe("App 灵动岛与手机端", () => {
  it("hides the island toggle on the phone but keeps the 特色功能 tab", async () => {
    // 已配对的手机客户端：设置走两级导航，分类列表里必须有「特色功能」，
    // 进去之后没有灵动岛开关（浮窗在桌面主机上）。
    state.platformUa = PHONE_UA;
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
    render(<App />);
    await waitFor(() => expect(clients.length).toBeGreaterThan(0));
    fireEvent.click(await screen.findByRole("button", { name: "设置" }));
    const row = document.querySelector(
      '[data-settings-category="features"]',
    ) as HTMLElement;
    expect(row).toBeTruthy();
    fireEvent.click(row);
    expect(screen.queryByRole("checkbox", { name: "灵动岛开关" })).toBeNull();
    expect(screen.getByText("当前没有适用于手机端的特色功能。")).toBeTruthy();
  });
});

describe("App 项目看板入口", () => {
  // 与 `App local runtime wiring` 里同名 helper 同形：本 describe 不共享
  // 那个作用域，故单独留一份最小版本。
  /** 打开某个目录分组的右键菜单。 */
  const openGroupMenu = (ws: string) => {
    fireEvent.contextMenu(
      document.querySelector<HTMLElement>(`[data-ws-header="${ws}"]`)!,
    );
  };

  it("未添加的项目右键只有「添加看板」，且没有常驻行", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: [] });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    expect(screen.getByText("添加看板")).toBeTruthy();
    expect(screen.queryByText("打开看板")).toBeNull();
    expect(document.querySelector('[data-kanban-row="/proj"]')).toBeNull();
  });

  it("已添加的项目右键有「打开看板」与「移除看板」，并出现常驻行", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    expect(screen.getByText("打开看板")).toBeTruthy();
    expect(screen.getByText("移除看板")).toBeTruthy();
  });

  it("点「添加看板」发 kanban/add 并点名项目", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: [] });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("添加看板"));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "kanban/add",
        params: { project: "/proj" },
      }),
    );
  });

  it("移除被拒时把宿主的说明展示出来", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/remove"] = () => {
      throw new Error("还有 1 张卡在运行：正在跑。请先让它们结束再移除看板。");
    };
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("移除看板"));

    expect(await screen.findByText(/还有 1 张卡在运行/)).toBeTruthy();
  });

  it("release 构建（宿主没有 flags/list）下看板入口照常可用", async () => {
    // 看板已从实验功能转正：入口不再由 `superpowers_kanban` 开关门控。release
    // 构建里根本没有「实验功能」Tab，老宿主也可能完全不应答 `flags/list`——
    // 这种宿主上若还按开关门控，看板入口就永远不出现。这一条把整条 release
    // 路径钉住：未添加的项目右键有「添加看板」，已添加的项目右键有「打开看板」
    // 与「移除看板」，且常驻行正常显示。用两个项目同屏覆盖「未添加/已添加」
    // 两种菜单，避免靠先关后开两段渲染去拼。
    state.buildKind = "release";
    // 「没有 flags/list 支持」：老宿主不认识这个方法，直接报 -32601。
    state.rejectCode["flags/list"] = -32601;
    state.groupWorkspaces = ["/plain", "/boarded"];
    state.dataSources["kanban/installed"] = () => ({
      installed: ["/boarded"],
    });

    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/plain"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/boarded"]')).not.toBeNull(),
    );

    // 确认真的处在 release：没有「实验功能」Tab，证明这不是靠 dev 夹具蒙对的。
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.queryByRole("tab", { name: "实验功能" })).toBeNull();
    fireEvent.keyDown(document.body, { key: "Escape" });

    // 未添加的项目：右键只有「添加看板」，没有常驻行。
    openGroupMenu("/plain");
    expect(screen.getByText("添加看板")).toBeTruthy();
    expect(screen.queryByText("打开看板")).toBeNull();
    expect(screen.queryByText("看板已暂停")).toBeNull();
    expect(document.querySelector('[data-kanban-row="/plain"]')).toBeNull();
    fireEvent.keyDown(document.body, { key: "Escape" });

    // 已添加的项目：右键有「打开看板」与「移除看板」，且常驻行显示。
    await waitFor(() =>
      expect(
        document.querySelector('[data-kanban-row="/boarded"]'),
      ).not.toBeNull(),
    );
    openGroupMenu("/boarded");
    expect(screen.getByText("打开看板")).toBeTruthy();
    expect(screen.getByText("移除看板")).toBeTruthy();
    // 转正后不存在「全局开关关着」这一态了：不该再有暂停字样。
    expect(screen.queryByText("看板已暂停")).toBeNull();
  });

  it("打开项目看板时 kanban/board 点名该项目", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
    expect(await screen.findByText("项目卡")).toBeTruthy();
    // 项目级看板必须点名项目；不点名就读到宿主自己的目录（永远 unavailable），
    // 这正是用户反馈「点了看板永远是空板」的成因。
    expect(clients[0].requests).toContainEqual({
      method: "kanban/board",
      params: { project: "/proj" },
    });
  });

  it("手机端打开项目看板时渲染移动端单列看板视图", async () => {
    // 手机端布局由 isIos()/窄视口决定；这里摆出「已配对的 iPhone」现场。
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({
        url: "wss://relay.test/ws",
        token: "yia_tok",
        projects: [{ profileId: "local", session: "s1" }],
      }),
    );
    state.platformUa =
      "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "手机端项目卡", state: "queued" }] },
    });
    const { container } = render(<App />);
    await waitFor(() => expect(screen.getByLabelText("会话列表")).toBeTruthy());
    fireEvent.click(screen.getByLabelText("会话列表"));
    expect(container.querySelector(".app-sidebar")!.className).toContain("sidebar-open");
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );
    fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
    expect(await screen.findByText("手机端项目卡")).toBeTruthy();
    expect(document.querySelector("[data-mobile-kanban]")).not.toBeNull();
    // 手机上从侧栏点进看板后，抽屉应自动收起（与选中会话一致），不挡住看板主视图。
    expect(container.querySelector(".app-sidebar")!.className).not.toContain("sidebar-open");
  });

  it("手机端命中缓存且 listAll 返回 unchanged 时，连接就绪后仍能露出看板入口", async () => {
    // 冷启动场景：手机先从 localStorage 画出缓存的项目列表，此时连接尚未就绪
    // （首次 `kanban/installed` 不会成功）；随后握手连上，服务端 `thread/listAll`
    // 命中 ETag 返回 `{ unchanged: true }`，`sess.groups` 引用不变。连接就绪后
    // 仍必须补查一次 `kanban/installed`，否则侧栏里的看板常驻行永远不出现。
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({
        url: "wss://relay.test/ws",
        token: "yia_tok",
        projects: [{ profileId: "local", session: "s1" }],
      }),
    );
    localStorage.setItem(
      "yi-agent.threadListCache",
      JSON.stringify({
        version: 1,
        savedAt: Date.now(),
        selectedId: null,
        etag: "v1:cached-etag",
        pinned: [],
        groups: [
          {
            workspace: "/proj",
            exists: true,
            threads: [
              {
                thread_id: "t1",
                cwd: "/proj",
                model: "m",
                created_at: 0,
                updated_at: 0,
                title: "cached-one",
                permission_mode: "normal",
                status: "idle",
              },
            ],
          },
        ],
      }),
    );
    state.dataSources["thread/listAll"] = () => ({
      unchanged: true,
      etag: "v1:cached-etag",
    });
    // 模拟握手尚未完成前的失败（或连接前无响应），握手后 `kanban/installed` 才可用。
    let connected = false;
    const origInit = state.dataSources["initialize"];
    state.dataSources["initialize"] = (params) => {
      connected = true;
      return origInit ? origInit(params) : { capabilities: {} };
    };
    state.dataSources["kanban/installed"] = () => {
      if (!connected) throw new Error("not connected");
      return { installed: ["/proj"] };
    };

    render(<App />);
    // 缓存项目已先画出来，随后握手完成、listAll 返回 unchanged。
    expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull();
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );
  });

  it("看板打开时只有一层顶栏：项目名与「关闭看板」都在统一顶栏内", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
    const section = await screen.findByRole("region", { name: "项目看板" });
    // 「关闭看板」只出现一次——旧的 App 外层顶栏已删除，若还在就会有两个。
    expect(within(section).getAllByRole("button", { name: "关闭看板" })).toHaveLength(1);
    // 项目名也在同一层顶栏里（顶栏是 section 的直接 header 子节点）。
    expect(
      within(section as HTMLElement).getAllByText("proj").length,
    ).toBeGreaterThan(0);
    // section 内只有一个 header：双层顶栏会渲染出两个 header。
    expect((section as HTMLElement).querySelectorAll("header")).toHaveLength(1);
  });

  it("看板打开时对应侧栏行标 aria-current，关闭后取消", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    const row = () =>
      document.querySelector<HTMLElement>('[data-kanban-row="/proj"]');
    await waitFor(() => expect(row()).not.toBeNull());
    expect(row()!.getAttribute("aria-current")).toBeNull();

    fireEvent.click(row()!);
    await waitFor(() => expect(row()!.getAttribute("aria-current")).toBe("page"));

    fireEvent.click(screen.getByText("关闭看板"));
    await waitFor(() => expect(row()!.getAttribute("aria-current")).toBeNull());
  });

  it("打开项目看板后点另一条会话，直接看到会话内容", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    // 打开看板
    fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
    expect(await screen.findByText("项目卡")).toBeTruthy();

    // 点另一条会话（夹具里默认有 "one"）
    fireEvent.click(screen.getByText("one"));

    // 看板必须消失，会话内容可见。
    await waitFor(() => expect(screen.queryByText("项目卡")).toBeNull());
    expect(screen.queryByText("关闭看板")).toBeNull();
  });

  it("打开项目看板后新建会话，也直接看到新会话", async () => {
    // `newThread` 不经过 `selectThread`，清看板必须在那条路径里也做一次；
    // 漏掉的话用户新建完还在看板上，会以为按钮没生效。
    state.groupWorkspaces = ["/proj"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/proj", exists: true }],
    });
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
    expect(await screen.findByText("项目卡")).toBeTruthy();

    // 新建会话直接进入草稿并退出看板；发送第一条消息后才真的 thread/start。
    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    expect(await screen.findByTestId("workspace-bubble")).toBeTruthy();
    await waitFor(() => expect(screen.queryByText("项目卡")).toBeNull());
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );

    await waitFor(() => expect(screen.queryByText("项目卡")).toBeNull());
    expect(screen.queryByText("关闭看板")).toBeNull();
  });

  it("删除当前会话后不留在看板上", async () => {
    // 与 `newThread` 同理：`deleteThread` 也不经过 `selectThread`。这里删的正是
    // 当前会话，主区域若不退出看板，用户会以为删除没生效。
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    // 先选中会话（让它成为当前会话），再看板。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
    expect(await screen.findByText("项目卡")).toBeTruthy();

    // 删掉当前会话。
    const row = screen.getByText("one");
    fireEvent.mouseEnter(row.closest("[data-thread-id]") ?? row);
    fireEvent.click(screen.getByRole("button", { name: /delete thread/i }));

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/delete")).toBe(true),
    );
    await waitFor(() => expect(screen.queryByText("项目卡")).toBeNull());
    expect(screen.queryByText("关闭看板")).toBeNull();
  });

  it("打开项目看板时隐藏后台会话的委派警告与激活失败提示，切回会话后恢复", async () => {
    // 用户报的现象：看板页底部出现 `this conversation has no delegation root`。
    // 那不是看板的错——它属于**当前选中**的后台会话，只是横幅渲染在了看板页上。
    // 会话级提示必须在切到看板时随会话分支整体卸载，切回时恢复（不清状态）。
    state.groupWorkspaces = ["/proj"];
    state.threads = [{ thread_id: "t-degraded", title: "降级会话", permission_mode: "normal" }];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });

    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
    );

    // 选中该会话，并注入委派降级通知。
    fireEvent.click(screen.getByText("降级会话"));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "thread/delegationStatus/updated",
          params: {
            thread_id: "t-degraded",
            turn_id: "",
            ready: false,
            failure: {
              code: "unavailable",
              reason: "this conversation has no delegation root",
            },
          },
        });
    });

    // 会话页上可见（`unavailable` 的中文主文案）。
    await waitFor(() =>
      expect(screen.getByText("当前会话暂无法委派子 agent")).toBeTruthy(),
    );

    // 切到项目看板：会话级委派警告不应再渲染。
    fireEvent.click(document.querySelector<HTMLElement>('[data-kanban-row="/proj"]')!);
    await waitFor(() =>
      expect(screen.queryByText("当前会话暂无法委派子 agent")).toBeNull(),
    );

    // 切回该会话：警告恢复可见（状态没被清掉）。
    fireEvent.click(screen.getByText("降级会话"));
    await waitFor(() =>
      expect(screen.getByText("当前会话暂无法委派子 agent")).toBeTruthy(),
    );
  });

  it("首次点「添加看板」成功后自动打开项目看板并弹出新手引导", async () => {
    // 首次装配看板是引导最自然的触发点：板子刚建好，用户下一步就要看四列。
    // 全局 beforeEach 已经清过 localStorage，所以这里天然是「未看过」。
    state.groupWorkspaces = ["/proj"];
    // `kanban/installed` 必须是**有状态**的：添加前为空、添加后才有这一项。
    // 写死空数组的话 `refreshKanbanAdded()` 读完仍是「未添加」，常驻行永远不会
    // 出现——与真实宿主行为不符，也让「关掉引导后再点一次」无从断言。
    const installed: string[] = [];
    state.dataSources["kanban/installed"] = () => ({ installed: [...installed] });
    state.dataSources["kanban/add"] = () => {
      installed.push("/proj");
    };
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("添加看板"));

    // 成功之后：看板打开 + 引导弹出。
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(screen.getByText("认识项目看板")).toBeTruthy();

    // 关掉引导即记已读；再点常驻行不再自动弹（否则每次进看板都被打断）。
    fireEvent.click(screen.getByRole("button", { name: "关闭" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(localStorage.getItem("yi-agent.kanban.guide.seen")).toBe("v1");

    const row = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-kanban-row="/proj"]');
      expect(el).not.toBeNull();
      return el!;
    });
    fireEvent.click(row);
    await waitFor(() => expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull());
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("首次打开已添加项目的看板时自动弹出新手引导，关闭后可从顶栏「使用说明」重看", async () => {
    // 第二条触发路径：项目早就是「已添加」状态（升级上来的用户，或添加后没当场看），
    // 引导不能只挂在「添加」那一次点击上。
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });
    render(<App />);
    const row = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-kanban-row="/proj"]');
      expect(el).not.toBeNull();
      return el!;
    });

    fireEvent.click(row);
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(screen.getByText("认识项目看板")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "关闭" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // 已读之后自动弹窗不再出现，但顶栏入口必须还在：否则用户看漏了就没法再看。
    const guide = screen.getByRole("button", { name: "使用说明" });
    fireEvent.click(guide);
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(localStorage.getItem("yi-agent.kanban.guide.seen")).toBe("v1");
  });

  it("添加看板失败时不弹出新手引导", async () => {
    // 失败时用户该先看错误。引导叠在错误上会让人以为「添加成功了但界面坏了」。
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: [] });
    state.dataSources["kanban/add"] = () => {
      throw new Error("落盘失败");
    };
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    openGroupMenu("/proj");
    fireEvent.click(screen.getByText("添加看板"));

    await waitFor(() => expect(screen.getByText(/添加看板失败/)).toBeTruthy());
    expect(screen.queryByRole("dialog")).toBeNull();
    // 失败不能记已读，否则用户修好之后再添加就再也看不到引导了。
    expect(localStorage.getItem("yi-agent.kanban.guide.seen")).toBeNull();
  });

  it("一键安装时建会话失败不记已读，引导仍可重试", async () => {
    // 与上一条同一取向：只有**真的建出会话**才算「用户走过这条路」。否则会话建
    // 失败、引导又被标记已读，用户既没装成，下次也不会再被提示——入口只剩顶栏
    // 那个「使用说明」，等于把一次网络抖动变成永久静默。
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });
    state.dataSources["skill/list"] = () => ({
      groups: [],
      roots: { project: "", user: "", system: "" },
    });
    state.dataSources["thread/start"] = () => {
      throw new Error("连接已断开");
    };
    render(<App />);
    const row = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-kanban-row="/proj"]');
      expect(el).not.toBeNull();
      return el!;
    });

    fireEvent.click(row);
    expect(await screen.findByRole("dialog")).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    fireEvent.click(
      await screen.findByRole("button", { name: "一键安装 Superpowers" }),
    );

    // 弹窗内联报错、保持打开，且**不**写已读。
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(localStorage.getItem("yi-agent.kanban.guide.seen")).toBeNull();
    // 按钮恢复可点，用户能重试或改用手动命令。
    expect(
      screen.getByRole("button", { name: "一键安装 Superpowers" }),
    ).toHaveProperty("disabled", false);
  });


  it("在引导第 3 步点「一键安装 Superpowers」会新建会话并发送安装指令", async () => {
    // 安装走正常会话而不是后台 shell（spec 非目标第二条），所以这里断言的正是
    // 「先 thread/start、再往那条新会话里 turn/start」这条链路。
    state.groupWorkspaces = ["/proj"];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } });
    // 空列表 ⇒ 弹窗走「尚未安装」分支，才有一键安装按钮。
    state.dataSources["skill/list"] = () => ({
      groups: [],
      roots: { project: "", user: "", system: "" },
    });
    // 固定 id，好断言安装指令落进的正是这一条新会话。
    // `threadStartParams` 只在本地槽位下带 `cwd`，这里顺带把 cwd 回显出来。
    state.dataSources["thread/start"] = (params: unknown) => ({
      thread_id: "install-thread",
      cwd: (params as { cwd?: string }).cwd ?? "/w",
      model: "m",
      permission_mode: "normal",
    });
    render(<App />);
    const row = await waitFor(() => {
      const el = document.querySelector<HTMLElement>('[data-kanban-row="/proj"]');
      expect(el).not.toBeNull();
      return el!;
    });

    fireEvent.click(row);
    expect(await screen.findByRole("dialog")).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    fireEvent.click(
      await screen.findByRole("button", { name: "一键安装 Superpowers" }),
    );

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
    const start = clients[0].requests.find((r) => r.method === "thread/start")!;
    // 会话要落在看板所属项目里：安装本身与项目无关，但会话要有 cwd，落在用户
    // 当下正在看的项目里最符合预期。
    expect(start.params).toMatchObject({ cwd: "/proj" });

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const turn = clients[0].requests.find((r) => r.method === "turn/start")!;
    const turnParams = turn.params as {
      threadId?: string;
      input?: { type: string; text?: string }[];
    };
    // 必须发进**新建的那一条**，不能落到发起安装前选中的旧会话。
    expect(turnParams.threadId).toBe("install-thread");
    const text = turnParams.input?.find((b) => b.type === "text")?.text ?? "";
    expect(text).toContain("https://github.com/obra/superpowers.git");
    expect(text).toContain("~/.yi-agent/skills");
    expect(text).toContain("brainstorming");

    // 安装已交出去：弹窗关闭、看板退出（`newThread` 会切到新会话视图）。
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(screen.queryByText("关闭看板")).toBeNull());
    expect(localStorage.getItem("yi-agent.kanban.guide.seen")).toBe("v1");
  });


});

/**
 * 远程工作区看板支持（spec 2026-12-31-remote-workspace-kanban-design）的端到端接线。
 *
 * 断言全部落在可观察行为：远端 client 实际收到的 RPC（而不是本机 client）、
 * 侧栏/看板/设置页的 DOM 锚点，以及断开服务器后的清理。夹具沿用本文件既有的
 * 远端假宿主：`remote_list`/`remote_status` 由壳命令 mock 回答，状态推进由
 * `app-server://status/gpu-1` 事件驱动。
 */
describe("App 远程工作区看板支持", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
  const REMOTE_PATH = "/srv/app";
  const REMOTE_KEY = `remote:gpu-1:${REMOTE_PATH}`;
  const REMOTE_KANBAN_ROW = `[data-kanban-row="${REMOTE_KEY}"]`;

  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  const remoteRow = () =>
    document.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`) as HTMLElement | null;

  /**
   * 远端槽位的假宿主：
   * - `workspace/list` 给出该槽位的 live 工作区（`refreshKanbanAddedForSlot` 的
   *   projects 来源之一；不设的话 mock 默认回空数组，远端槽位就没有项目可问）；
   * - `kanban/installed` 按 `projects` 是否含远端路径分流：远端槽位回 `installed`，
   *   本机槽位恒为空（`dataSource` 只拿 params，拿不到 client，故按项目名分流）。
   *
   * `installed` 由用例持有，可被 `kanban/add` 的 dataSource 就地修改。
   */
  function stubRemoteHost(installed: string[]) {
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: REMOTE_PATH, exists: true }],
    });
    state.dataSources["kanban/installed"] = (params) => {
      const projects = (params as { projects?: string[] } | undefined)?.projects ?? [];
      return { installed: projects.includes(REMOTE_PATH) ? [...installed] : [] };
    };
  }

  /** 展开远程工作区、等建连并推一条 `connected` 状态事件。 */
  async function connectRemote() {
    const row = await waitFor(() => {
      const el = remoteRow();
      expect(el).not.toBeNull();
      return el!;
    });
    fireEvent.click(row.querySelector("button")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    await waitFor(() =>
      expect(tauriEvents.handlers.has("app-server://status/gpu-1")).toBe(true),
    );
    act(() => {
      tauriEvents.handlers.get("app-server://status/gpu-1")!({ payload: { state: "connected" } });
    });
    await waitFor(() =>
      expect(
        remoteRow()?.querySelector("[data-remote-status-dot]")?.getAttribute("data-status"),
      ).toBe("connected"),
    );
  }

  /** 远端 client：本机是 `clients[0]`，建连后最后一条连接就是 `gpu-1` 的。 */
  const remoteClient = () => clients[clients.length - 1];

  const mentionsRemoteKanbanInstalled = (requests: { method: string; params: unknown }[]) =>
    requests.some(
      (r) =>
        r.method === "kanban/installed" &&
        ((r.params as { projects?: string[] } | undefined)?.projects ?? []).includes(REMOTE_PATH),
    );

  it("连接远程服务器后自动发现已装看板并渲染常驻行", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    stubRemoteHost([REMOTE_PATH]);
    await ready();
    await connectRemote();

    // 自动发现：`kanban/installed` 问的是远端槽位（本机 client 不该被问到这条路
    // 径——本机项目来自 listAll 的分组，只有 `/w`）。
    await waitFor(() => expect(mentionsRemoteKanbanInstalled(remoteClient().requests)).toBe(true));
    expect(mentionsRemoteKanbanInstalled(clients[0].requests)).toBe(false);

    // 远端回 `{ installed: ["/srv/app"] }` 之后，展开的远程工作区下方出现常驻行。
    await waitFor(() => expect(document.querySelector(REMOTE_KANBAN_ROW)).not.toBeNull());
  });

  it("远程工作区右键「添加看板」只发给远端 client 并刷新该槽位的已装列表", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    const installed: string[] = [];
    stubRemoteHost(installed);
    state.dataSources["kanban/add"] = (params) => {
      installed.push((params as { project: string }).project);
    };
    // 引导已读：否则添加成功后会自动弹新手引导并打开看板，与本条断言无关。
    localStorage.setItem("yi-agent.kanban.guide.seen", "v1");
    await ready();
    await connectRemote();

    // 未装看板：没有常驻行，右键给「添加看板」。
    expect(document.querySelector(REMOTE_KANBAN_ROW)).toBeNull();
    fireEvent.contextMenu(remoteRow()!);
    await waitFor(() =>
      expect(document.querySelector("[data-remote-menu-add-kanban]")).not.toBeNull(),
    );
    const before = remoteClient().requests.filter((r) => r.method === "kanban/installed").length;
    fireEvent.click(document.querySelector("[data-remote-menu-add-kanban]")!);

    await waitFor(() =>
      expect(remoteClient().requests).toContainEqual({
        method: "kanban/add",
        params: { project: REMOTE_PATH },
      }),
    );
    // 本机 client 不该收到这条远端项目的装配请求。
    expect(clients[0].requests).not.toContainEqual({
      method: "kanban/add",
      params: { project: REMOTE_PATH },
    });
    // 装配成功后刷新该槽位的已装列表（远端 client 上多出一次 `kanban/installed`），
    // 常驻行随之出现。
    await waitFor(() =>
      expect(
        remoteClient().requests.filter((r) => r.method === "kanban/installed").length,
      ).toBeGreaterThan(before),
    );
    await waitFor(() => expect(document.querySelector(REMOTE_KANBAN_ROW)).not.toBeNull());
  });

  /** 打开远端看板的前置：展开建连、点常驻行、等远端板面渲染出一张卡片。 */
  async function openRemoteBoard() {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    stubRemoteHost([REMOTE_PATH]);
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: {
        cards: [{ id: "p1", title: "远程卡", state: "queued", thread_id: "t-remote" }],
      },
    });
    // 引导已读：引导弹窗是模态，会挡住后面的顶栏与卡片按钮。
    localStorage.setItem("yi-agent.kanban.guide.seen", "v1");
    await ready();
    await connectRemote();

    const row = await waitFor(() => {
      const el = document.querySelector<HTMLElement>(REMOTE_KANBAN_ROW);
      expect(el).not.toBeNull();
      return el!;
    });
    fireEvent.click(row);
    expect(await screen.findByText("远程卡")).toBeTruthy();
  }

  it("打开远端看板：走远端 RPC、带服务器徽标，「并发设置」预选该服务器", async () => {
    await openRemoteBoard();

    // 板面来自远端：`kanban/board` 点名该项目，且只发给远端 client。
    await waitFor(() =>
      expect(remoteClient().requests).toContainEqual({
        method: "kanban/board",
        params: { project: REMOTE_PATH },
      }),
    );
    expect(clients[0].requests).not.toContainEqual({
      method: "kanban/board",
      params: { project: REMOTE_PATH },
    });
    // 顶栏徽标标出这是哪台机器的板。
    expect(
      document.querySelector("[data-kanban-server-badge]")?.textContent,
    ).toBe("构建机");

    // 顶栏「并发设置」：一次性跳到 设置 → 看板，并预选该服务器。
    fireEvent.click(screen.getByRole("button", { name: "并发设置" }));
    await waitFor(() =>
      expect(document.querySelector("#settings-tab-kanban")?.getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    const selector = await waitFor(() => {
      const el = document.querySelector<HTMLElement>("[data-kanban-settings-target]");
      expect(el).not.toBeNull();
      return el!;
    });
    expect(
      within(selector).getByRole("button", { name: "构建机" }).getAttribute("aria-pressed"),
    ).toBe("true");
    expect(
      within(selector).getByRole("button", { name: "本机" }).getAttribute("aria-pressed"),
    ).toBe("false");
    await waitFor(() =>
      expect(document.querySelector("[data-kanban-target-banner]")).not.toBeNull(),
    );
    // 设置的读写走远端目标：`kanban/settingsRead` 落在远端 client，本机 client 没有。
    await waitFor(() =>
      expect(remoteClient().requests.some((r) => r.method === "kanban/settingsRead")).toBe(true),
    );
    expect(clients[0].requests.some((r) => r.method === "kanban/settingsRead")).toBe(false);
  });

  it("远端看板卡片「打开会话」关闭看板、切到远端槽位并从远端 resume", async () => {
    await openRemoteBoard();
    const board = screen.queryByRole("region", { name: "项目看板" });

    fireEvent.click(await screen.findByRole("button", { name: "打开会话" }));
    await waitFor(() =>
      expect(screen.queryByRole("region", { name: "项目看板" })).toBeNull(),
    );
    expect(board).not.toBeNull();
    expect(document.querySelector("[data-kanban-server-badge]")).toBeNull();
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(
        remoteClient().requests.some(
          (r) =>
            r.method === "thread/resume" &&
            (r.params as { threadId?: string } | undefined)?.threadId === "t-remote",
        ),
      ).toBe(true),
    );
    expect(
      clients[0].requests.some(
        (r) =>
          r.method === "thread/resume" &&
          (r.params as { threadId?: string } | undefined)?.threadId === "t-remote",
      ),
    ).toBe(false);
  });

  it("查看远端看板时点「断开服务器」会关闭看板并清掉该槽位的看板常驻行", async () => {
    await openRemoteBoard();
    expect(document.querySelector("[data-kanban-server-badge]")).not.toBeNull();

    // 远程工作区右键「断开服务器」：摘连接 + 清该槽位的看板状态。
    fireEvent.contextMenu(remoteRow()!);
    await waitFor(() =>
      expect(document.querySelector("[data-remote-menu-disconnect]")).not.toBeNull(),
    );
    fireEvent.click(document.querySelector("[data-remote-menu-disconnect]")!);

    await waitFor(() =>
      expect(screen.queryByRole("region", { name: "项目看板" })).toBeNull(),
    );
    expect(document.querySelector("[data-kanban-server-badge]")).toBeNull();
    // 常驻行随之消失：断开后不该还留着指向死连接的看板入口。
    await waitFor(() => expect(document.querySelector(REMOTE_KANBAN_ROW)).toBeNull());
    expect(runtimeNative.calls).toContainEqual({
      cmd: "remote_disconnect",
      args: { serverId: "gpu-1" },
    });
  });
});

describe("App 模块收集", () => {
  it("App 模块可导入", async () => {
    const module = await import("./App");
    expect(typeof module.default).toBe("function");
  });
});

describe("App 侧栏揭示接线", () => {
  /** 手动触发灵动岛发来的跳转事件。 */
  async function fireIslandOpen(threadId: string) {
    await waitFor(() => expect(tauriEvents.handlers.has("island://open-thread")).toBe(true));
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({ payload: threadId });
    });
  }

  it("灵动岛点击后展开所在目录并标出该行", async () => {
    state.islandEnabledPreference = true;
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 收起第一个目录，让目标行从 DOM 消失。
    fireEvent.click(document.querySelector('[aria-label="Collapse"]')!);
    expect(document.querySelector('[data-thread-row="t2"]')).toBeNull();

    await fireIslandOpen("t2");

    await waitFor(() =>
      expect(document.querySelector('[data-thread-row="t2"]')?.getAttribute("aria-current")).toBe(
        "true",
      ),
    );
    expect(document.querySelector('[data-thread-row="t1"]')!.getAttribute("aria-current")).toBeNull();
  });

  it("断线重连重选同一会话不触发展开（折叠布局保留）", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 用户手动收起一个目录。
    fireEvent.click(document.querySelector('[aria-label="Collapse"]')!);
    expect(document.querySelector('[aria-label="Expand"]')).not.toBeNull();

    // 连接断开 → 新客户端建连 → 完成握手重放（含 thread/listAll 与重选同一会话，不带 reveal）。
    await waitFor(() => expect(state.statusHandlers.length).toBeGreaterThan(0));
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));
    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "thread/listAll")).toBe(true),
    );

    // 折叠状态必须原样保留：系统行为不该打散用户的布局。
    expect(document.querySelector('[aria-label="Expand"]')).not.toBeNull();
  });
});

// 第二阶段（spec §3.3-§3.5）：手机端冷开只读尾部、向上翻页、懒激活运行环境。
// 全部只在 `isRemoteClient()` 为真时生效；桌面端（stdio 本地模式）仍走
// `historyFirst` + `thread/resume`，本套断言与桌面端无关。
describe("App remote stage2 paged history + lazy activation", () => {
  /** 持久化 relay 绑定 —— 这正是 `isRemoteClient()` 为真的信号。 */
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );
  const requests = (method: string) =>
    clients[0].requests.filter((r) => r.method === method);

  const resumes = () => requests("thread/resume");

  /** `thread/readItems` 的入参，按调用顺序。 */
  const reads = () =>
    requests("thread/readItems").map((r) => r.params as {
      threadId: string;
      limit?: number;
      beforeItemId?: string;
      afterItemId?: string;
    });

  const typeMobile = (text: string) => {
    const box = document.querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: text } });
  };
  const clickSend = () => fireEvent.click(screen.getByRole("button", { name: "Send" }));

  /** 服务端的 resume 回包形状。 */
  const resumeOk = (threadId: string) => ({
    thread_id: threadId,
    cwd: "/w",
    model: "m",
    permission_mode: "normal",
  });

  const item = (id: string, text: string) => ({ type: "agentMessage" as const, id, text });

  it("cold-opens a remote thread with a bounded readItems and never resumes", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")],
      hasOlder: true,
      oldestItemId: "i-41",
    });
    render(<App />);

    await waitFor(() => expect(reads().length).toBeGreaterThan(0));
    // 只发一条有界尾部读：limit 就是 REMOTE_HISTORY_LIMITS.initialSize（10）。
    // 远端不复用桌面端的 DEFAULT_LIMITS（60）——手机端只要最新一屏。
    expect(reads()).toEqual([{ threadId: "t1", limit: 10, compactToolCalls: true }]);
    // 冷开**绝不**建运行环境。
    expect(resumes()).toHaveLength(0);
    // 服务端说还有更早的 → 顶部入口出现。
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "加载更早消息" })).toBeTruthy(),
    );
    expect(screen.getByText("tail message")).toBeTruthy();
  });

  it("lazy-loads a truncated toolCall's full body on expand, and only then", async () => {
    asRemote();
    // 首屏回的是**摘要版**：`truncated` 为真、`result` 只有一小段。
    state.dataSources["thread/readItems"] = () => ({
      items: [
        {
          type: "toolCall",
          id: "i-tool",
          call_id: "c-tool",
          name: "Write",
          input: { path: "a.txt" },
          status: "completed",
          result: "SUMMARY-RESULT",
          truncated: true,
        },
      ],
      hasOlder: false,
    });
    const fullLoads: unknown[] = [];
    state.dataSources["thread/readItem"] = (params) => {
      fullLoads.push(params);
      return {
        item: {
          type: "toolCall",
          id: "i-tool",
          call_id: "c-tool",
          name: "Write",
          input: { path: "a.txt", content: "FULL-BODY" },
          status: "completed",
          result: "FULL-RESULT",
        },
      };
    };
    render(<App />);

    await waitFor(() => expect(screen.getByText("Write")).toBeTruthy());
    // 只读尾部读的是一条 requests，且带摘要开关（首屏省流量）。
    expect(reads()).toEqual([{ threadId: "t1", limit: 10, compactToolCalls: true }]);
    // 收起状态**不**取全文：摘要是首屏的既定形态，不是缺内容。
    expect(fullLoads).toHaveLength(0);

    // 展开 → 恰好一次按 id 取全文。
    fireEvent.click(screen.getByRole("button", { name: /Write/ }));
    await waitFor(() =>
      expect(fullLoads).toEqual([{ threadId: "t1", itemId: "i-tool" }]),
    );
    // 全文回包经 `upsertItems` 换了条目，卡片退回到普通渲染。
    await waitFor(() => expect(screen.getByText(/FULL-RESULT/)).toBeTruthy());
    expect(screen.queryByText("内容已截断")).toBeNull();
    // 全程只发一次：展开/收起再展开不该重复打（父层已换掉 `truncated`）。
    expect(fullLoads).toHaveLength(1);
  });

  it("fires the cold-open readItems in parallel with listAll and reuses it", async () => {
    asRemote();
    // 扣住 `thread/listAll`：预取读必须**在它回来之前**就发出，否则这条用例
    // 与「列表回来再读」的老实现分不出来。
    let releaseList!: (v: unknown) => void;
    const listGate = new Promise((resolve) => {
      releaseList = resolve;
    });
    state.dataSources["thread/listAll"] = () => listGate;
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-1", "prefetched tail")],
      hasOlder: false,
    });
    // 真机冷启一定带着上次的列表快照与选中项：预取目标就是它，`store.select`
    // 也由预填 effect 完成（否则 `listAll` 扣着时界面上没有「当前会话」可画）。
    localStorage.setItem("yi-agent.selectedThread", "t1");
    localStorage.setItem(
      "yi-agent.threadListCache",
      JSON.stringify({
        version: 1,
        savedAt: Date.now(),
        selectedId: "t1",
        pinned: [],
        groups: [
          {
            workspace: "/w",
            exists: true,
            threads: [
              {
                thread_id: "t1", cwd: "/w", model: "m", created_at: 0, updated_at: 0,
                title: "t1", permission_mode: "normal", status: "idle",
              },
            ],
          },
        ],
      }),
    );
    render(<App />);

    // 列表仍扣着，但尾部读已经发出并落地。
    await waitFor(() => expect(reads().length).toBe(1));
    expect(reads()).toEqual([{ threadId: "t1", limit: 10, compactToolCalls: true }]);
    await waitFor(() => expect(screen.getByText("prefetched tail")).toBeTruthy());
    // 提前订阅实时流：读回包之后能立刻续上线上的增量。
    expect(
      clients[0].requests.some((r) => r.method === "thread/subscribe"),
    ).toBe(true);

    // 放行列表：`selectThread` 必须复用那次读，不重发。
    await act(async () => {
      releaseList({
        groups: [{ workspace: "/w", exists: true, threads: [{ thread_id: "t1" }] }],
        pinned: [],
      });
    });
    await waitFor(() => expect(screen.getByText("prefetched tail")).toBeTruthy());
    expect(reads()).toEqual([{ threadId: "t1", limit: 10, compactToolCalls: true }]);
    // 且全程没建运行环境。
    expect(resumes()).toHaveLength(0);
  });

  it("reuses a trimmed cache without resuming and keeps hasOlder", async () => {
    asRemote();
    // 服务端正确判 none（同世代、锚点仍在）：第二阶段不再因 trimmed 强升 full。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = (params) => {
      const p = params as { afterItemId?: string };
      return p.afterItemId
        ? { items: [item("i-tail", "fresh tail")], hasOlder: false }
        : { items: [], hasOlder: false };
    };
    // 同步元数据索引与内容缓存必须**都**预置：冷启首帧的 hints 只读
    // `localStorage` 那份同步镜像（cacheMetaRef 的 IDB 遍历是异步的）。只写 IDB
    // 会让裁决无从播种缓存世代，用例退化成「什么都没验」。
    const savedAt = Date.now();
    localStorage.setItem(
      "yi-agent.contentMetaIndex",
      JSON.stringify({
        version: 1,
        entries: [{
          threadId: "t1", savedAt, lastServerItemId: "i-head",
          trimmed: true, contentEpoch: 3,
        }],
      }),
    );
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt, lastServerItemId: "i-head", contentEpoch: 3,
      items: [item("i-head", "cached head")], trimmed: true, bytes: 1,
    });

    render(<App />);
    await waitFor(() => expect(screen.getByText("cached head")).toBeTruthy());
    // 裁剪缓存直接渲染，且**不** resume。
    expect(resumes()).toHaveLength(0);
    // 头部缺口以分页承载：入口必须出现（来自 trimmed，不依赖服务端 hasOlder）。
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "加载更早消息" })).toBeTruthy(),
    );
    // 尾部仍静默补齐（afterItemId 指向缓存锚点）。
    await waitFor(() => expect(reads().some((r) => r.afterItemId === "i-head")).toBe(true));
  });

  it("pages upward with beforeItemId and hides the entry when hasOlder is false", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = (params) => {
      const p = params as { beforeItemId?: string; afterItemId?: string };
      if (p.beforeItemId === "i-41") {
        return { items: [item("i-1", "older message")], hasOlder: false, oldestItemId: "i-1" };
      }
      if (p.afterItemId) return { items: [], hasOlder: false };
      return {
        items: [item("i-42", "tail message")],
        hasOlder: true,
        oldestItemId: "i-41",
      };
    };
    render(<App />);
    const button = await screen.findByRole("button", { name: "加载更早消息" });
    fireEvent.click(button);

    await waitFor(() =>
      expect(reads().some((r) => r.beforeItemId === "i-41")).toBe(true),
    );
    const page = reads().find((r) => r.beforeItemId === "i-41")!;
    expect(page.threadId).toBe("t1");
    // 远端向上翻页是 REMOTE_HISTORY_LIMITS.pageSize（20），不是桌面的 100。
    expect(page.limit).toBe(20);
    // 旧条目拼在头部、新条目仍在。
    await waitFor(() => expect(screen.getByText("older message")).toBeTruthy());
    expect(screen.getByText("tail message")).toBeTruthy();
    // hasOlder=false → 入口消失。
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "加载更早消息" })).toBeNull(),
    );
    // 翻页绝不发 resume。
    expect(resumes()).toHaveLength(0);
  });

  it("resets pagination and re-reads the tail when the page anchor is missing", async () => {
    asRemote();
    let tailReads = 0;
    state.dataSources["thread/readItems"] = (params) => {
      const p = params as { beforeItemId?: string; afterItemId?: string; limit?: number };
      if (p.beforeItemId === "i-41") return { items: [], hasOlder: false, anchorMissing: true };
      if (p.afterItemId) return { items: [], hasOlder: false };
      if (p.limit === 10) {
        tailReads += 1;
        // 首次冷开给出分页元数据；anchorMissing 之后的那次重拉给新的尾部。
        return tailReads === 1
          ? { items: [item("i-42", "tail message")], hasOlder: true, oldestItemId: "i-41" }
          : { items: [item("i-99", "rewritten tail")], hasOlder: false, oldestItemId: "i-99" };
      }
      return { items: [], hasOlder: false };
    };
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: "加载更早消息" }));

    await waitFor(() => expect(tailReads).toBe(2));
    await waitFor(() => expect(screen.getByText("rewritten tail")).toBeTruthy());
    // 重置后 hasOlder=false：入口不再出现。
    expect(screen.queryByRole("button", { name: "加载更早消息" })).toBeNull();
    expect(resumes()).toHaveLength(0);
  });

  it("activates the runtime lazily on the first send, then reuses it", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    state.dataSources["thread/resume"] = (params) => resumeOk((params as { threadId: string }).threadId);
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());
    expect(resumes()).toHaveLength(0);

    typeMobile("hello there");
    clickSend();
    await waitFor(() => expect(requests("turn/start").length).toBe(1));
    // 恰好一次轻量激活：skipHistory，不带 historyFirst。
    expect(resumes()).toHaveLength(1);
    const resume = resumes()[0].params as { threadId: string; skipHistory?: boolean; historyFirst?: boolean };
    expect(resume.threadId).toBe("t1");
    expect(resume.skipHistory).toBe(true);
    expect(resume.historyFirst).toBeUndefined();
    // resume 必须先于 turn/start。
    const methods = clients[0].requests.map((r) => r.method);
    expect(methods.indexOf("thread/resume")).toBeLessThan(methods.indexOf("turn/start"));

    // 第二次发送不再激活（runtimeState 已是 active）。
    typeMobile("second message");
    clickSend();
    await waitFor(() => expect(requests("turn/start").length).toBe(2));
    expect(resumes()).toHaveLength(1);
  });

  it("keeps the draft when activation fails and retries with another skipHistory resume", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    let attempt = 0;
    state.dataSources["thread/resume"] = (params) => {
      attempt += 1;
      if (attempt === 1) throw { code: -32602, message: "unknown thread" };
      return resumeOk((params as { threadId: string }).threadId);
    };
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());

    // 生命周期变了：首个**非空**击键先发起一次后台静默预热（attempt 1），
    // 点击发送之前 resume 就已经在途。这次预热失败必须对用户静默——不弹
    // 「运行环境未就绪」横幅、草稿原样保留、一条 turn 都不发。
    typeMobile("keep my draft");
    await waitFor(() => expect(resumes()).toHaveLength(1));
    // 等预热失败的 catch 落地（它只写 activationError，不写 lastError）。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await waitFor(() =>
      expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("keep my draft"),
    );
    expect(document.body.textContent).not.toContain("运行环境未就绪");
    expect(requests("turn/start")).toHaveLength(0);

    // 点击发送：send() 清掉上次预热的失败记录并重试（attempt 2），成功后发出。
    clickSend();
    await waitFor(() => expect(resumes()).toHaveLength(2));
    expect((resumes()[1].params as { skipHistory?: boolean }).skipHistory).toBe(true);
    await waitFor(() => expect(requests("turn/start").length).toBe(1));
    expect(attempt).toBe(2);
  });

  it("shows the thread_busy notice and keeps the draft when a remote cold activation hits the writer lock", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    state.dataSources["thread/resume"] = (params) => {
      throw {
        code: -32028,
        message: `会话 ${(params as { threadId: string }).threadId} 正被另一个 yi-agent 实例使用`,
        data: { code: "thread_busy" },
      };
    };
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());

    typeMobile("keep my busy draft");
    await waitFor(() => expect(resumes()).toHaveLength(1));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    // 预热失败保持静默：不弹「运行环境未就绪」。
    expect(document.body.textContent).not.toContain("运行环境未就绪");

    clickSend();
    await waitFor(() =>
      expect(document.body.textContent).toContain(
        "此会话正在其他渠道或窗口中使用",
      ),
    );
    expect(document.body.textContent).not.toContain("运行环境未就绪");
    expect(resumes().length).toBeGreaterThanOrEqual(2);
    expect((resumes()[resumes().length - 1].params as { skipHistory?: boolean }).skipHistory).toBe(
      true,
    );
    expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe(
      "keep my busy draft",
    );
    expect(requests("turn/start")).toHaveLength(0);
  });

  it("silently pre-warms a cold remote thread on first non-empty draft without repeating on further keystrokes", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    state.dataSources["thread/resume"] = (params) => resumeOk((params as { threadId: string }).threadId);
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());
    expect(resumes()).toHaveLength(0);

    // 仅输入空白字符不触发预热。
    typeMobile("   ");
    expect(resumes()).toHaveLength(0);

    // 输入首个非空字符：后台发起一次轻量激活，不发 turn/start。
    typeMobile("h");
    await waitFor(() => expect(resumes()).toHaveLength(1));
    expect((resumes()[0].params as { skipHistory?: boolean }).skipHistory).toBe(true);
    expect(requests("turn/start")).toHaveLength(0);

    // 继续打字不重复触发。
    typeMobile("hello there");
    expect(resumes()).toHaveLength(1);

    // 发送直接走 turn/start，不再额外 resume。
    clickSend();
    await waitFor(() => expect(requests("turn/start").length).toBe(1));
    expect(resumes()).toHaveLength(1);
  });

  it("suppresses pre-warm error banner and retry storm while typing, then retries on send and after reconnect", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    let attempt = 0;
    state.dataSources["thread/resume"] = (params) => {
      attempt += 1;
      if (attempt === 1) throw { code: -32602, message: "prewarm boom" };
      return resumeOk((params as { threadId: string }).threadId);
    };
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());

    // 首次打字触发预热并失败：静默不弹错误，继续打字不再重发。
    typeMobile("h");
    await waitFor(() => expect(resumes()).toHaveLength(1));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(document.body.textContent).not.toContain("prewarm boom");
    expect(document.body.textContent).not.toContain("运行环境未就绪");

    typeMobile("hello");
    typeMobile("hello world");
    expect(resumes()).toHaveLength(1);

    // 点发送会清掉旧错并重试激活，成功后发出。
    clickSend();
    await waitFor(() => expect(resumes()).toHaveLength(2));
    await waitFor(() => expect(requests("turn/start").length).toBe(1));

    // 断线重连清掉旧连接的失败记录：新连接上再次打字可重新触发预热
    // （若 `activationError` 没被清，预热护栏会一直早退，下面那条断言就永远等不到）。
    attempt = 0;
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));
    // 新连接要先把会话冷开回来（正文出现、对账收敛），否则输入框还不可用。
    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());
    // 预热护栏在 `syncState === "syncing"` 时早退：必须等「正在同步」真的消失再打字，
    // 否则这一次击键会被正确拦下，末尾的 waitFor 就只能超时。
    await waitFor(() => expect(screen.queryByText(/正在同步/)).toBeNull());

    typeMobile("x");
    await waitFor(() =>
      expect(clients[1].requests.filter((r) => r.method === "thread/resume")).toHaveLength(1),
    );
  });

  // ---- 「运行环境正在准备」延迟 400ms 提示（spec §3.2） ----
  //
  // 冷态远端首次发送要先唤醒运行环境。唤醒通常只要几十到一两百毫秒，原来的实现
  // 却在 `send()` 里同步把长提示写进横幅、唤醒完又立刻清掉，视觉上闪一下。现在
  // 延迟 `PREPARING_NOTICE_DELAY_MS` 才提示：窗口内就绪则完全不弹；窗口内失败
  // 必须给出失败提示（否则用户觉得点发送毫无反应）；窗口内切会话/改草稿则什么
  // 都不弹、也不误发。
  it("does not flash the preparing notice when activation finishes within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((resolve) => { finishResume = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(screen.getByText("tail message")).toBeTruthy();

      typeMobile("quick send");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(399); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        (finishResume as ((v: unknown) => void) | null)?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(document.body.textContent).not.toContain("运行环境正在准备");
      expect(requests("turn/start")).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows the preparing notice after 400ms and clears it once activation completes", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((resolve) => { finishResume = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      typeMobile("slow send");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(399); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => { await vi.advanceTimersByTimeAsync(1); });
      expect(document.body.textContent).toContain(
        "运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送",
      );

      await act(async () => {
        (finishResume as ((v: unknown) => void) | null)?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(document.body.textContent).not.toContain("运行环境正在准备");
      expect(requests("turn/start")).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never shows the preparing notice if the user edits the draft within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((resolve) => { finishResume = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      typeMobile("first draft");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(200); });
      typeMobile("edited draft");
      await act(async () => { await vi.advanceTimersByTimeAsync(300); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        (finishResume as ((v: unknown) => void) | null)?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(requests("turn/start")).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never shows the preparing notice if the user switches thread within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.threads = [
        { thread_id: "t1", title: "one", permission_mode: "normal" },
        { thread_id: "t2", title: "two", permission_mode: "normal" },
      ];
      state.dataSources["thread/readItems"] = (params) => {
        const id = (params as { threadId: string }).threadId;
        return { items: [item(`i-${id}`, `body ${id}`)], hasOlder: false, oldestItemId: `i-${id}` };
      };
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = (params) =>
        (params as { threadId: string }).threadId === "t1"
          ? new Promise((resolve) => { finishResume = resolve; })
          : resumeOk("t2");
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(screen.getByText("body t1")).toBeTruthy();

      typeMobile("first draft");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(200); });

      // 切走再切回同一会话：`selectionRevision` 已经变了，`isStillWaiting()` 为假。
      // 必须回到 t1 再断言——否则横幅留在别的会话上，断言会空过。
      await act(async () => {
        fireEvent.click(screen.getByText("two"));
        await vi.advanceTimersByTimeAsync(0);
      });
      await act(async () => {
        fireEvent.click(screen.getByText("one"));
        await vi.advanceTimersByTimeAsync(0);
      });

      // 越过 400ms 窗口：这次发送已被取消，横幅不该再冒出来。
      await act(async () => { await vi.advanceTimersByTimeAsync(300); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        (finishResume as ((v: unknown) => void) | null)?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      // 切走后即便激活完成也绝不发 turn/start，草稿留在原会话上。
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
      expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("first draft");
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows activation error instead of staying silent if activation fails within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let rejectResume: ((e: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((_resolve, reject) => { rejectResume = reject; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      typeMobile("will fail");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(100); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        (rejectResume as ((e: unknown) => void) | null)?.({ code: -1, message: "agent crashed" });
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(document.body.textContent).not.toContain("运行环境正在准备");
      expect(document.body.textContent).toContain("运行环境未就绪：agent crashed");
      expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("will fail");
      expect(requests("turn/start")).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("resets runtimeState on reconnect so the next send activates again", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    state.dataSources["thread/resume"] = (params) => resumeOk((params as { threadId: string }).threadId);
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());
    expect(resumes()).toHaveLength(0);

    // 冷态首次发送：先轻量激活（skipHistory），再发。
    typeMobile("hello there");
    clickSend();
    await waitFor(() => expect(resumes()).toHaveLength(1));
    expect((resumes()[0].params as { skipHistory?: boolean }).skipHistory).toBe(true);

    // 断线重连：新客户端把 runtimeState 保守重置为 cold，
    // 于是下一次发送又要激活一次。
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));
    await waitFor(() =>
      expect(clients[1].requests.some((r) => r.method === "thread/readItems")).toBe(true),
    );
    typeMobile("after reconnect");
    clickSend();
    await waitFor(() =>
      expect(
        clients[1].requests.filter((r) => r.method === "thread/resume").length,
      ).toBe(1),
    );
    expect(
      (clients[1].requests.find((r) => r.method === "thread/resume")?.params as
        { skipHistory?: boolean }).skipHistory,
    ).toBe(true);
  });

  it("lazily activates on first send even when cold open hit a cache_none entry", async () => {
    asRemote();
    // 命中本地缓存且服务端判 none：不走 readonly_tail，而是 cache_none 早退。
    // 远端视图必须默认 runtimeState="cold"，不能因为跳过 readonly_tail 而保持
    // "active" 导致首次发送直接跳过 thread/resume({ skipHistory: true })。
    state.dataSources["initialize"] = () =>
      Promise.resolve({
        serverInfo: {}, protocolVersion: 1, capabilities: {},
        syncPlan: [{ threadId: "t1", action: "none", epoch: 3, reason: "match" }],
      });
    state.dataSources["thread/readItems"] = () => ({ items: [], hasOlder: false });
    state.dataSources["thread/resume"] = (params) => resumeOk((params as { threadId: string }).threadId);
    contentStore.current = new MemoryContentStore();
    await contentStore.current.write({
      threadId: "t1", savedAt: Date.now(), lastServerItemId: "i-1", contentEpoch: 3,
      items: [item("i-1", "cached only")], trimmed: false, bytes: 1,
    });
    render(<App />);
    await waitFor(() => expect(screen.getByText("cached only")).toBeTruthy());
    expect(resumes()).toHaveLength(0);

    typeMobile("hello from cached");
    clickSend();
    await waitFor(() => expect(resumes()).toHaveLength(1));
    expect((resumes()[0].params as { skipHistory?: boolean }).skipHistory).toBe(true);
    await waitFor(() => expect(requests("turn/start").length).toBeGreaterThan(0));
  });

  it("times out a stalled cold-open tail read and shows retry affordance", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      // 尾部读永不 settle：15s 后看门狗必须把骨架屏收敛到失败态并允许重试。
      state.dataSources["thread/readItems"] = () => new Promise(() => {});
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(document.querySelector('[data-testid="sync-skeleton"]')).toBeTruthy();

      await act(async () => { await vi.advanceTimersByTimeAsync(15_000); });
      expect(document.querySelector('[data-testid="sync-failed"]')).toBeTruthy();
      expect(screen.getByRole("button", { name: "重试" })).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("activates before /clear and clears pagination banner afterwards", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-60", "tail item")], hasOlder: true, oldestItemId: "i-60",
    });
    state.dataSources["thread/resume"] = (params) => resumeOk((params as { threadId: string }).threadId);
    state.dataSources["thread/clear"] = () => ({});
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail item")).toBeTruthy());
    expect(screen.getByRole("button", { name: "加载更早消息" })).toBeTruthy();

    typeMobile("/clear");
    clickSend();
    await waitFor(() => expect(requests("thread/clear").length).toBe(1));
    expect(resumes()).toHaveLength(1);
    expect((resumes()[0].params as { skipHistory?: boolean }).skipHistory).toBe(true);
    const methods = clients[0].requests.map((r) => r.method);
    expect(methods.indexOf("thread/resume")).toBeLessThan(methods.indexOf("thread/clear"));
    // 清空后分页状态一并重置，顶部不能残留「加载更早消息」按钮。
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "加载更早消息" })).toBeNull(),
    );
  });

  it("轻量激活落在已被回收的会话上，不会把它标成 warm 而卡住下次补齐", async () => {
    // 轻量激活只建运行环境、不回放历史（`skipHistory`）。若这次激活期间该会话的
    // 正文被 LRU 回收掉，激活回包落地时正文仍是空的：此时若置 warm，下次切回就会
    // 在 warm 早退处直接返回——既不预填缓存也不补读，屏上一直空着。
    asRemote();
    const ids = Array.from({ length: 10 }, (_, i) => `t${i + 1}`);
    state.threads = ids.map((id) => ({
      thread_id: id,
      title: id,
      permission_mode: "normal" as const,
    }));
    // 每条会话的尾部读都给自己的正文：切回时能凭正文指认补的是谁。
    state.dataSources["thread/readItems"] = (params) => {
      const id = (params as { threadId: string }).threadId;
      return { items: [item(`body-${id}`, `body ${id}`)], hasOlder: false };
    };
    // 把 t1 的激活扣住：它必须在 t1 被回收**之后**才落地。
    let releaseActivation: (() => void) | null = null;
    state.dataSources["thread/resume"] = async (params) => {
      const threadId = (params as { threadId: string }).threadId;
      if (threadId !== "t1") return resumeOk(threadId);
      await new Promise<void>((resolve) => { releaseActivation = resolve; });
      return resumeOk(threadId);
    };
    render(<App />);
    await waitFor(() => expect(screen.getByText("body t1")).toBeTruthy());

    // 在 t1 上发一条消息：`send()` 会先发 skipHistory 激活，然后把草稿等在那条
    // resume 上（这里被扣住）。
    typeMobile("pending activation");
    clickSend();
    await waitFor(() => expect(requests("thread/resume").length).toBe(1));

    // 打开 t2..t10：每条都留下正文。订阅窗口只装 8 条，t1 被挤出窗口；
    // 驻留正文超过预算 6，最旧的 t1 随之被回收（此刻它的激活仍在途）。
    for (const id of ids.slice(1)) {
      fireEvent.click(screen.getByText(id));
      await waitFor(() => expect(screen.getByText(`body ${id}`)).toBeTruthy());
    }

    // 激活这时才落地。记下 t1 已有的读次数，之后必须看到新的一条补齐读。
    if (!releaseActivation) throw new Error("t1 的激活没有被扣住");
    (releaseActivation as () => void)();
    // 激活的 await 链跨越多次微任务（假 request 也是 async），用一拍宏任务把
    // 整条异步链排空，确保 `ensureRuntimeActive` 的收尾分支确实已经执行完再切回。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });

    const readsForT1 = () =>
      requests("thread/readItems")
        .map((r) => r.params as { threadId: string; afterItemId?: string })
        .filter((p) => p.threadId === "t1");
    const before = readsForT1().length;

    fireEvent.click(screen.getByText("t1"));

    // 正文必须回来：缓存预填 + 一次完整尾部读（不带差量锚点）。
    await waitFor(() => expect(screen.getByText("body t1")).toBeTruthy());
    await waitFor(() => expect(readsForT1().length).toBeGreaterThan(before));
    for (const p of readsForT1().slice(before)) {
      expect(p.afterItemId).toBeUndefined();
    }
  });
});

/**
 * 前台切回探活（stage 3 spec §3.1）：连上后用户切去别的 App 几秒再回来。
 *
 * 旧行为是一律销毁重连——白等一轮建连与握手、界面闪一下。新语义先发一次
 * `FOREGROUND_PROBE_TIMEOUT_MS` 超时的 `"ping"`：通了就什么都不重建，只静默
 * 刷新列表与当前会话尾部。
 */
describe("App foreground wake probe", () => {
  const asRemote = () =>
    localStorage.setItem(
      "yi-agent.remote",
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  const goForeground = () => {
    Object.defineProperty(document, "visibilityState", {
      value: "visible",
      configurable: true,
    });
    act(() => document.dispatchEvent(new Event("visibilitychange")));
  };

  /**
   * 冲掉在途的微任务与 0ms 定时器。
   *
   * 本套用假定时器，`waitFor` 的轮询不会自己推进时间，故不能靠它等异步落地
   * ——必须显式 `advanceTimersByTimeAsync(0)`（与本文件其它假定时器套同一手法）。
   */
  const settle = async () => {
    for (let i = 0; i < 6; i++) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(0);
      });
    }
  };

  const count = (client: (typeof clients)[number], method: string) =>
    client.requests.filter((r) => r.method === method).length;

  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("probes and silently refreshes instead of reconnecting when the connection is alive", async () => {
    asRemote();
    // 连接活着：第一条连接上的 ping 回 ok。
    state.pingAnswers = ["ok"];
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    render(<App />);

    await settle();
    expect(clients.length).toBe(1);
    expect(count(clients[0], "thread/listAll")).toBeGreaterThan(0);
    // 二阶段远端冷开走 `thread/readItems({ limit })` 只读尾部；再推进一条
    // `item/completed` 建立尾部游标（`lastServerItemId`），验证前台静默补齐走差量。
    expect(count(clients[0], "thread/readItems")).toBe(1);
    await act(async () => {
      for (const cb of state.notifHandlers) {
        cb({
          method: "item/completed",
          params: {
            thread_id: "t1",
            item: { type: "agentMessage", id: "i-1", text: "hello" },
          },
        });
      }
    });
    await settle();

    const listBefore = count(clients[0], "thread/listAll");
    const readsBefore = count(clients[0], "thread/readItems");
    const initsBefore = count(clients[0], "initialize");

    goForeground();
    await settle();

    // 探活成功：静默拉一次列表，并按尾部游标补一次差量。
    expect(count(clients[0], "ping")).toBe(1);
    expect(count(clients[0], "thread/listAll")).toBe(listBefore + 1);
    expect(count(clients[0], "thread/readItems")).toBe(readsBefore + 1);
    const tailReads = clients[0].requests.filter((r) => r.method === "thread/readItems");
    // 有 afterItemId 时仍带 limit：远端任何补齐都不得无界。
    // 手机端同时要摘要（`compactToolCalls`），桌面端不发该字段。
    expect(tailReads[tailReads.length - 1]!.params).toEqual({
      threadId: "t1",
      afterItemId: "i-1",
      limit: 10,
      compactToolCalls: true,
    });

    // 全程没有新建客户端、没有再握手。
    expect(clients.length).toBe(1);
    expect(count(clients[0], "initialize")).toBe(initsBefore);
  });

  it("reconnects when the probe times out on a half-open socket", async () => {
    asRemote();
    // 半开连接：不回包。探活超时（`FOREGROUND_PROBE_TIMEOUT_MS`）后判失效。
    state.pingAnswers = ["hang"];
    render(<App />);
    await settle();
    expect(clients.length).toBe(1);
    expect(count(clients[0], "thread/listAll")).toBeGreaterThan(0);

    goForeground();
    // 探活窗口内不重连。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(FOREGROUND_PROBE_TIMEOUT_MS - 1);
    });
    expect(clients.length).toBe(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await settle();
    expect(clients.length).toBe(2);
    expect(count(clients[1], "initialize")).toBe(1);
  });

  it("keeps an old desktop alive when ping answers method-not-found", async () => {
    asRemote();
    // 老电脑端：没有 `"ping"`，回 -32601。帧能往返就说明连接活着。
    state.pingAnswers = ["method_not_found"];
    render(<App />);
    await settle();
    expect(clients.length).toBe(1);
    const listBefore = count(clients[0], "thread/listAll");
    expect(listBefore).toBeGreaterThan(0);

    goForeground();
    await settle();

    // 判为存活：列表照常刷新，但绝不重连。
    expect(count(clients[0], "ping")).toBe(1);
    expect(count(clients[0], "thread/listAll")).toBe(listBefore + 1);
    expect(clients.length).toBe(1);
  });

  it("silently reads an empty thread without afterItemId when foreground probe succeeds", async () => {
    asRemote();
    state.pingAnswers = ["ok"];
    state.threads = [{ thread_id: "t-empty", title: "empty", permission_mode: "normal" }];
    render(<App />);
    await settle();
    expect(clients.length).toBe(1);
    // 空会话此时 lastServerItemId 为 null。切去后台期间另一端发了消息，切回前台
    // 探活存活后应发不带 afterItemId 的 `thread/readItems` 把新内容补出来。
    const readsBefore = count(clients[0], "thread/readItems");

    goForeground();
    await settle();

    expect(count(clients[0], "ping")).toBe(1);
    expect(count(clients[0], "thread/readItems")).toBe(readsBefore + 1);
    const tailReads = clients[0].requests.filter((r) => r.method === "thread/readItems");
    // 无 afterItemId（空会话/游标丢失）时必须退化成有界尾部窗口，而不是全量。
    expect(tailReads[tailReads.length - 1]!.params).toEqual({
      threadId: "t-empty",
      limit: 10,
      compactToolCalls: true,
    });
    expect(clients.length).toBe(1);
  });

  it("adopts turnTimings from the silent foreground readItems refresh", async () => {
    asRemote();
    state.pingAnswers = ["ok"];
    let reads = 0;
    state.dataSources["thread/readItems"] = () => {
      reads += 1;
      if (reads === 1) {
        // 首屏尾部读：一轮带过程项的已完结回合，但还没带耗时（折叠栏只有步数文案）。
        return {
          items: [
            { type: "userMessage", id: "user-t1", text: "重构这个模块" },
            { type: "thinking", id: "th1", text: "先看看依赖关系", redacted: false },
            { type: "agentMessage", id: "final1", text: "最终报告：全部完成" },
          ],
        };
      }
      // 切回前台的静默补齐读：只带回每回合耗时。
      return {
        items: [],
        turnTimings: [
          { turn_id: "t1", started_at: 1_000, completed_at: 93_000, duration_ms: 92_000 },
        ],
      };
    };
    render(<App />);
    await settle();
    const fold = () => document.querySelector('[data-turn-process-fold="user-t1"]');
    expect(fold()!.textContent).toContain("查看执行过程");

    goForeground();
    await settle();

    expect(fold()!.textContent).toContain("已完成开发工作 · 耗时 1 分 32 秒");
  });
});


/**
 * 远端槽位的隐式路由接线（EnvironmentSwitcher 已移除，spec §5.1 / §5.3）：
 *
 * 1. 闸门关着时连 `remote_list` 都不发，侧栏没有全局切换器入口；
 * 2. 闸门开着时挂载只拉清单，不替用户开 ssh；直到用户请求某台服务器的会话
 *    （灵动岛跳转走 ensureSlotConnected → focusSlot → selectThread）才按需建连；
 * 3. 远端槽位上状态栏常驻 `SSH: <label>`，否则用户不知道自己在哪台机器上；
 * 4. 远端连接的建连失败/迟到不会把用户从当前会话拽走。
 */
describe("App 远端槽位隐式路由接线", () => {
  /** 首屏握手完成即可操作；断言都落在壳命令调用与 DOM 锚点上。 */
  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };

  /** 摸拟灵动岛请求打开远端槽位的会话：走隐式槽位路由并按需建连。 */
  async function openRemoteThread(threadId = "t1") {
    await waitFor(() =>
      expect(tauriEvents.handlers.has("island://open-thread")).toBe(true),
    );
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({
        payload: { slot: "gpu-1", threadId },
      });
    });
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
  }

  it("renders no switcher while the remote gate is off", async () => {
    state.remote.enabled = false;
    await ready();
    // 闸门关着连 `remote_list` 都不该发。
    expect(runtimeNative.calls.filter((c) => c.cmd === "remote_list")).toEqual([]);
    expect(screen.queryByRole("button", { name: "切换环境" })).toBeNull();
  });

  it("lists configured servers on mount but does not open ssh until a remote thread is requested", async () => {
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    await ready();
    // 挂载时只拉清单。连上就意味着开 ssh 子进程，用户没点之前不该付这个代价。
    expect(runtimeNative.calls.some((c) => c.cmd === "remote_list")).toBe(true);
    expect(state.remote.connectCalls).toEqual([]);
    expect(screen.queryByRole("button", { name: "切换环境" })).toBeNull();
    await openRemoteThread();
    // 请求远端会话后才真的拉起通道；否则新槽位的 client 发什么都会落空。
    expect(state.remote.connectCalls).toEqual(["gpu-1"]);
  });

  it("shows the SSH badge in the status bar only on a remote slot", async () => {
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    await ready();
    const badge = () => document.querySelector('[data-remote-badge="构建机"]');
    expect(badge()).toBeNull();
    await openRemoteThread();
    // 没有这枚徽章，用户会把发给远端的命令当成在本机跑。
    await waitFor(() => expect(badge()).not.toBeNull());
  });

  it("a late remote connect does not yank the user away from a thread they picked meanwhile", async () => {
    // 建连/握手都要 await（远端可能要等安装上传），期间用户可能在本机选了
    // 另一条会话。那次迟到的跳转回来后不得把用户切到远端——否则在一台机器上
    // 看到的是另一台机器的对话。
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let release!: () => void;
    state.remote.connectGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await ready();
    // 投递一条消息把 t1 对话态建起来，好让下面按 `data-thread-id` 断言。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "item/completed",
          params: { thread_id: "t1", item: { type: "agentMessage", id: "env-1", text: "hi" } },
        });
    });
    await waitFor(() =>
      expect(document.querySelector('[data-thread-id="t1"]')).not.toBeNull(),
    );

    // 灵动岛请求远端会话：建连被挂住。
    await waitFor(() =>
      expect(tauriEvents.handlers.has("island://open-thread")).toBe(true),
    );
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({
        payload: { slot: "gpu-1", threadId: "t1" },
      });
    });
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));

    // 建连还没回来，用户已经在本机点了另一条会话。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-thread-row="t2"]')
          ?.getAttribute("aria-current"),
      ).toBe("true"),
    );

    const listCalls = () =>
      clients[0].requests.filter((r) => r.method === "thread/listAll").length;
    const before = listCalls();

    // 放行那次迟到的建连并让微任务队列跑空。
    await act(async () => {
      release();
      await new Promise((resolve) => setTimeout(resolve, 50));
    });

    // 过时的那一次**只**完成它自己的连接，不碰本机视图。
    expect(listCalls()).toBe(before);
    expect(document.querySelector("[data-remote-badge]")).toBeNull();
    // t2 是空会话（无消息 → 首页），所以按侧栏选中态断言「仍是用户刚点的那条」。
    const selectedRows = () =>
      [...document.querySelectorAll("[data-thread-row]")]
        .filter((e) => e.getAttribute("aria-current") === "true")
        .map((e) => e.getAttribute("data-thread-row"));
    expect(selectedRows()).toEqual(["t2"]);
  });

  it("keeps local workspaces in the unified view while the active slot is remote", async () => {
    const REMOTE_WORKSPACE = "/srv/remote";
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_WORKSPACE] }];
    state.picks = ["/local-proj"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [
        {
          path:
            state.remote.connectCalls.length > 0
              ? REMOTE_WORKSPACE
              : "/local-proj",
          exists: true,
        },
      ],
    });
    await ready();

    // Populate the local slot's workspaces first (native picker → workspace/add →
    // refreshWorkspaces), then focus the remote slot so it owns the active view.
    fireEvent.click(document.querySelector("[data-sidebar-add-workspace]")!);
    await waitFor(() =>
      expect(
        unifiedWorkspaceCalls.some((c) => c.localPaths.includes("/local-proj")),
      ).toBe(true),
    );
    await openRemoteThread();
    await waitFor(() =>
      expect(document.querySelector("[data-remote-badge]")).not.toBeNull(),
    );

    await waitFor(() => {
      const last = unifiedWorkspaceCalls[unifiedWorkspaceCalls.length - 1];
      expect(last.localPaths).toEqual(["/local-proj"]);
      expect(last.result).toContainEqual({
        kind: "remote",
        key: `remote:gpu-1:${REMOTE_WORKSPACE}`,
        path: REMOTE_WORKSPACE,
        slot: "gpu-1",
      });
    });
    const last = unifiedWorkspaceCalls[unifiedWorkspaceCalls.length - 1];
    // The remote workspace is emitted only as remote; never misclassified local.
    expect(last.result.filter((w) => w.kind === "local")).toEqual([
      { kind: "local", key: "/local-proj", path: "/local-proj", slot: "local" },
    ]);
    expect(last.result.filter((w) => w.path === REMOTE_WORKSPACE)).toEqual([
      {
        kind: "remote",
        key: `remote:gpu-1:${REMOTE_WORKSPACE}`,
        path: REMOTE_WORKSPACE,
        slot: "gpu-1",
      },
    ]);
  });

  it("drops a stale cross-slot selectThread when the user navigates while connecting", async () => {
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    let release!: () => void;
    state.remote.connectGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await ready();
    await waitFor(() => expect(selectionCapture.selectThread).not.toBeNull());

    // 槽位感知的 selectThread：远端建连被挂住时用户又在本机选了 t2。
    let pending!: Promise<unknown>;
    act(() => {
      pending = selectionCapture.selectThread!("t1", { slot: "gpu-1" });
    });
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));

    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(
        document
          .querySelector('[data-thread-row="t2"]')
          ?.getAttribute("aria-current"),
      ).toBe("true"),
    );

    let outcome: unknown;
    await act(async () => {
      release();
      outcome = await pending;
    });

    // 迟到的建连不得把用户拽回远端槽位或选中旧目标。
    expect(outcome).toBe("unknown");
    expect(document.querySelector("[data-remote-badge]")).toBeNull();
    const selectedRows = () =>
      [...document.querySelectorAll("[data-thread-row]")]
        .filter((e) => e.getAttribute("aria-current") === "true")
        .map((e) => e.getAttribute("data-thread-row"));
    expect(selectedRows()).toEqual(["t2"]);
    const remote = clients[clients.length - 1];
    expect(remote.requests.some((r) => r.method === "thread/resume")).toBe(false);
  });

  it("lets the latest overlapping cross-slot selectThread win on the same connecting slot", async () => {
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    state.threads = [
      { thread_id: "r1", title: "remote one", permission_mode: "normal" },
      { thread_id: "r2", title: "remote two", permission_mode: "normal" },
    ];
    let release!: () => void;
    state.remote.connectGate = new Promise<void>((resolve) => {
      release = resolve;
    });
    await ready();
    await waitFor(() => expect(selectionCapture.selectThread).not.toBeNull());

    // 两次点击落在同一台正在建连的服务器上：它们共享同一个去重后的建连
    // promise。先发起的旧请求不能在后点的那次之前落地。
    let first!: Promise<unknown>;
    let second!: Promise<unknown>;
    act(() => {
      first = selectionCapture.selectThread!("r1", { slot: "gpu-1" });
      second = selectionCapture.selectThread!("r2", { slot: "gpu-1" });
    });
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));

    let firstOutcome: unknown;
    let secondOutcome: unknown;
    await act(async () => {
      release();
      [firstOutcome, secondOutcome] = await Promise.all([first, second]);
    });

    expect(firstOutcome).toBe("unknown");
    expect(secondOutcome).not.toBe("unknown");
    expect(document.querySelector("[data-remote-badge]")).not.toBeNull();
    const selectedRows = () =>
      [...document.querySelectorAll("[data-thread-row]")]
        .filter((e) => e.getAttribute("aria-current") === "true")
        .map((e) => e.getAttribute("data-thread-row"));
    expect(selectedRows()).toEqual(["r2"]);
  });

  it("writes a global preference to the local sidecar even on a remote slot", async () => {
    // 主题/字号属于**这台电脑**。切到远端之后若用活动槽位的连接去写，写进去的
    // 就是构建机的 preferences.json——用户在本机调主题，结果改的是别人机器。
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    await ready();
    await openRemoteThread();
    await waitFor(() =>
      expect(document.querySelector("[data-remote-badge]")).not.toBeNull(),
    );
    // 远端槽位自己那条连接（`clients[0]` 是本机）。
    expect(clients.length).toBeGreaterThan(1);
    const remote = clients[clients.length - 1];

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("button", { name: "浅色" }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { theme: "light" },
      }),
    );
    expect(
      remote.requests.filter((r) => r.method === "ui/settings/write"),
    ).toEqual([]);
  });
});

/**
 * 多选右键菜单的批量动作：宿主 `App` 负责把它们收口成**一次**列表刷新。
 *
 * 这组用例断言的都是可观察行为（发出的 RPC、错误提示、侧栏行），不关心宿主
 * 里叫什么函数——单条路径的既有用例已经钉住了单条行为，这里只补批量。
 */
describe("multi-select context menu batch actions", () => {
  /** 打开 t1 的右键菜单；多选后点已选行才拿到整批目标。 */
  async function openBatchMenu(container: HTMLElement) {
    await waitFor(() => expect(screen.getByText("two")).toBeTruthy());
    const listBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;
    fireEvent.click(screen.getByText("one"), { ctrlKey: true });
    fireEvent.click(screen.getByText("two"), { ctrlKey: true });
    fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
    return listBefore;
  }

  it("batches thread/setTag and refreshes thread list once", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    // 两条写回错开完成：逐条回落（每条自己刷一次列表）会因此发出两次
    // `thread/listAll`，批量路径必须仍只刷一次。用真实延迟而不是同一 tick，
    // 否则在飞的刷新会被合并，看起来两边「都只刷一次」。
    state.dataSources["thread/setTag"] = (params) => {
      const delay = (params as { threadId: string }).threadId === "t1" ? 20 : 60;
      return new Promise((resolve) => setTimeout(() => resolve({}), delay));
    };
    const { container } = render(<App />);
    const listBefore = await openBatchMenu(container);

    fireEvent.click(screen.getByRole("menuitemradio", { name: "红" }));

    await waitFor(() => {
      const tagCalls = clients[0].requests.filter((r) => r.method === "thread/setTag");
      expect(tagCalls).toHaveLength(2);
    });
    const tagParams = clients[0].requests
      .filter((r) => r.method === "thread/setTag")
      .map((r) => r.params);
    expect(tagParams).toContainEqual({ threadId: "t1", tag: "red" });
    expect(tagParams).toContainEqual({ threadId: "t2", tag: "red" });
    // 等两条写回都落定（最迟 60ms）再数：此刻的精确值才算「刷了几次」。
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    // 批量动作只在全部落定后刷一次列表，不能逐条刷。
    expect(clients[0].requests.filter((r) => r.method === "thread/listAll").length).toBe(
      listBefore + 1,
    );
  });

  it("pins only the unpinned threads in the batch and refreshes once", async () => {
    // 多选时「置顶」只对未置顶的条目发请求：对已置顶项重发是多余的写。
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.pinnedIds = ["t1"];
    const { container } = render(<App />);
    const listBefore = await openBatchMenu(container);

    fireEvent.click(screen.getByRole("menuitem", { name: "置顶（2）" }));

    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/setPinned"),
      ).toEqual([{ method: "thread/setPinned", params: { threadId: "t2", pinned: true } }]),
    );
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBe(listBefore + 1),
    );
  });

  it("unpins every selected thread and refreshes once when they finish apart", async () => {
    // 上面那条只动一个条目，无法区分「批量」与「逐条回落」。两条都已置顶时
    // 批量取消置顶会同时发两个写；错开完成仍须只刷一次列表。
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.pinnedIds = ["t1", "t2"];
    state.dataSources["thread/setPinned"] = (params) => {
      const delay = (params as { threadId: string }).threadId === "t1" ? 20 : 60;
      return new Promise((resolve) => setTimeout(() => resolve({}), delay));
    };
    const { container } = render(<App />);
    const listBefore = await openBatchMenu(container);

    fireEvent.click(screen.getByRole("menuitem", { name: "取消置顶（2）" }));

    await waitFor(() => {
      const pinParams = clients[0].requests
        .filter((r) => r.method === "thread/setPinned")
        .map((r) => r.params);
      expect(pinParams).toContainEqual({ threadId: "t1", pinned: false });
      expect(pinParams).toContainEqual({ threadId: "t2", pinned: false });
      expect(pinParams).toHaveLength(2);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 200));
    });
    expect(clients[0].requests.filter((r) => r.method === "thread/listAll").length).toBe(
      listBefore + 1,
    );
  });

  it("summarizes partial failure on batch fork and still refreshes once", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.dataSources["thread/fork"] = (params) => {
      const { threadId } = params as { threadId: string };
      if (threadId === "t2") {
        return Promise.reject(Object.assign(new Error("turn_in_progress"), { code: -32001 }));
      }
      return { thread: { thread_id: "t1-fork", title: "one (fork)" } };
    };
    const { container } = render(<App />);
    const listBefore = await openBatchMenu(container);

    fireEvent.click(screen.getByRole("menuitem", { name: "创建副本（2）" }));

    await waitFor(() => expect(screen.getByText(/1\/2 项操作失败/)).toBeTruthy());
    // 失败也要把成功那一半显示出来：一条刷新、且两条 fork 都发过。
    await waitFor(() =>
      expect(
        clients[0].requests.filter((r) => r.method === "thread/listAll").length,
      ).toBe(listBefore + 1),
    );
    expect(
      clients[0].requests.filter((r) => r.method === "thread/fork"),
    ).toHaveLength(2);
  });

  it("runs batch delete serially, respects per-thread confirmation, and refreshes once", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.dataSources["thread/delete"] = (params) => {
      const { threadId, force } = params as { threadId: string; force?: boolean };
      if (threadId === "t1" && !force) {
        return { status: "needs_confirmation", active_children: 1 };
      }
      return { status: "deleted" };
    };
    const confirmSpy = vi
      .spyOn(window, "confirm")
      .mockReturnValueOnce(true) // batch confirmation
      .mockReturnValueOnce(false); // cancel t1's needs_confirmation

    try {
      const { container } = render(<App />);
      const listBefore = await openBatchMenu(container);

      fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));

      await waitFor(() =>
        expect(
          clients[0].requests.filter((r) => r.method === "thread/listAll").length,
        ).toBe(listBefore + 1),
      );
      // 串行：t1 先发（要确认、被取消），t2 随后正常删除。并行发的话 t1 的
      // 阻塞确认会与 t2 交错，顺序也就无从断言了。
      expect(
        clients[0].requests
          .filter((r) => r.method === "thread/delete")
          .map((r) => r.params),
      ).toEqual([{ threadId: "t1" }, { threadId: "t2" }]);
      // 取消 t1 的确认后绝不能再带 force 重发它。
      expect(clients[0].requests).not.toContainEqual({
        method: "thread/delete",
        params: { threadId: "t1", force: true },
      });
    } finally {
      confirmSpy.mockRestore();
    }
  });

  it("resets the current thread and leaves the kanban when the current thread is deleted in a batch", async () => {
    // 删掉的正是当前会话：主区域必须退出，且 localStorage 的复位记忆被清掉。
    // 用看板占住主区域，删完若它还留在屏幕上，说明 `currentId` 没被重置。
    state.groupWorkspaces = ["/proj"];
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    state.dataSources["thread/delete"] = () => ({ status: "deleted" });
    const confirmSpy = vi.spyOn(window, "confirm").mockReturnValue(true);

    try {
      const { container } = render(<App />);
      // 选中 t1（当前会话），再打开看板占住主区域。
      await waitFor(() => expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull());
      fireEvent.click(screen.getByText("one"));
      await waitFor(() =>
        expect(document.querySelector('[data-thread-row="t1"]')?.getAttribute("aria-current")).toBe(
          "true",
        ),
      );
      fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
      expect(await screen.findByText("项目卡")).toBeTruthy();

      const listBefore = clients[0].requests.filter((r) => r.method === "thread/listAll").length;
      fireEvent.click(screen.getByText("one"), { ctrlKey: true });
      fireEvent.click(screen.getByText("two"), { ctrlKey: true });
      fireEvent.contextMenu(container.querySelector('[data-thread-row="t1"]')!);
      fireEvent.click(screen.getByRole("menuitem", { name: "删除（2）" }));

      // 当前会话被删 => 看板退场（与单条删除的 `setKanbanProject(null)` 同一条
      // 清理路径）。批量删除必须复用它，不能只清 t1 而不动主区域。
      await waitFor(() => expect(screen.queryByText("项目卡")).toBeNull());
      expect(screen.queryByText("关闭看板")).toBeNull();
      expect(localStorage.getItem("yi-agent.selectedThread")).toBeNull();
      // 两条都在同一次刷新里落定。
      await waitFor(() =>
        expect(
          clients[0].requests.filter((r) => r.method === "thread/listAll").length,
        ).toBe(listBefore + 1),
      );
    } finally {
      confirmSpy.mockRestore();
    }
  });
});

// 首页改造（Task 5）：通顶壳层、主区顶部拖拽条上的详情开关、空会话居中首页。
//
// 三条用例分别钉住三处结构性事实：
// 1. 空主会话走居中首页（`home-hero` + home 形态输入卡），不渲染转录容器。
// 2. 会话一旦有正文就回到对话态（hero 卸载、输入卡切回 chat 形态）。
// 3. 详情面板开关从状态栏搬到主区顶部拖拽条（`[data-main-topbar]`），
//    开合语义不变。
describe("App home-page redesign", () => {
  /** 让默认夹具里的 t1 真的有一条正文：resume 替身不回放任何帧，只能自己投递。 */
  const deliverOneMessage = async () => {
    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "item/completed",
          params: {
            thread_id: "t1",
            item: { type: "agentMessage", id: "home-1", text: "hello home" },
          },
        });
    });
    await waitFor(() => expect(screen.getByText("hello home")).toBeTruthy());
  };

  it("renders the centered home layout for an empty main session", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    expect(await screen.findByTestId("home-hero")).toBeTruthy();
    expect(screen.getByText("开始构建你的想法")).toBeTruthy();
    // 输入卡是 home 形态（同一条卡片的 chat 形态在下面第 2 条用例里断言）。
    expect(document.querySelector('[data-composer-variant="home"]')).not.toBeNull();
    expect(document.querySelector('[data-composer-variant="chat"]')).toBeNull();
  });

  it("returns to the transcript layout once the session has messages", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(await screen.findByTestId("home-hero")).toBeTruthy();

    await deliverOneMessage();

    // 有正文即离开首页：hero 卸载，输入卡回到 chat 形态。
    await waitFor(() => expect(screen.queryByTestId("home-hero")).toBeNull());
    expect(document.querySelector('[data-composer-variant="chat"]')).not.toBeNull();
    expect(document.querySelector('[data-composer-variant="home"]')).toBeNull();

    // 对话态输入区采用与 ChatView 完全镜像的两层盒模型：
    // 外层全宽承接 px-4（不限 max-w-3xl），内层 mx-auto w-full max-w-3xl 居中，
    // 保证输入卡与上方 [data-transcript-content] 同为 768px 且左右边缘齐平。
    const chatComposer = document.querySelector<HTMLElement>('[data-composer-variant="chat"]');
    expect(chatComposer).not.toBeNull();
    expect(document.querySelector('[data-composer-variant="home"]')).toBeNull();
    const innerWrap = chatComposer!.parentElement;
    expect(innerWrap).not.toBeNull();
    expect(innerWrap!.hasAttribute("data-composer-inner")).toBe(true);
    expect(innerWrap!.className).toContain("mx-auto");
    expect(innerWrap!.className).toContain("w-full");
    expect(innerWrap!.className).toContain("max-w-3xl");
    expect(innerWrap!.className).not.toMatch(/(^|\s)px-/);

    const outerWrap = innerWrap!.parentElement;
    expect(outerWrap).not.toBeNull();
    expect(outerWrap!.className).toContain("w-full");
    expect(outerWrap!.className).toContain("px-4");
    expect(outerWrap!.className).not.toContain("max-w-3xl");
  });

  it("moves the detail panel toggle into the main top bar and keeps it toggling", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await screen.findByLabelText("会话详情面板");
    const topbar = document.querySelector("[data-main-topbar]");
    expect(topbar).not.toBeNull();
    // 开关属于主区顶部拖拽条，不再是状态栏里的一项。
    expect(topbar!.contains(toggle)).toBe(true);
    expect(toggle.closest(".app-statusbar")).toBeNull();

    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.getAttribute("aria-expanded")).toBe("true"));
    expect(await screen.findByLabelText("会话详情")).toBeTruthy();
    fireEvent.click(toggle);
    await waitFor(() => expect(screen.queryByLabelText("会话详情")).toBeNull());
  });

  it("keeps the main top bar controls visible on Windows (no app-titlebar class)", async () => {
    // Windows 由 CSS 隐藏 `.app-titlebar`；主顶栏托管着侧栏展开与详情开关，
    // 挂上该类会把按钮一起藏没。Windows 下它不能带 app-titlebar / 拖拽区。
    const spy = vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    try {
      render(<App />);
      await waitFor(() =>
        expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
      );
      const topbar = await waitFor(() => {
        const el = document.querySelector<HTMLElement>("[data-main-topbar]");
        expect(el).not.toBeNull();
        return el!;
      });
      expect(topbar.classList.contains("app-titlebar")).toBe(false);
      expect(topbar.hasAttribute("data-tauri-drag-region")).toBe(false);
      // 交互控件仍在（且不落在任何 .app-titlebar 元素里）。
      const toggle = await screen.findByLabelText("会话详情面板");
      expect(topbar.contains(toggle)).toBe(true);
      expect(toggle.closest(".app-titlebar")).toBeNull();
      fireEvent.click(toggle);
      await waitFor(() => expect(toggle.getAttribute("aria-expanded")).toBe("true"));
    } finally {
      spy.mockRestore();
    }
  });

  // 零条消息时「正在重试」横幅只活在转录分支里，首页分支会把它整个吞掉——
  // 用户会看到一张干净的首页，而实际上服务端正在重试上一轮。
  it("keeps the transcript layout while a zero-message session is retrying", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(await screen.findByTestId("home-hero")).toBeTruthy();

    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "turn/retry",
          params: { thread_id: "t1", attempt: 1, max: 3, cause: "request_timeout" },
        });
    });

    await waitFor(() => expect(screen.queryByTestId("home-hero")).toBeNull());
    expect(document.querySelector('[data-composer-variant="chat"]')).not.toBeNull();
  });
});

describe("App 新建会话自动展开所在工作区", () => {
  it("expands and persists the workspace of a newly created thread", async () => {
    // 侧栏工作区默认收起：本用例要观察的正是这条冷启动默认，故先清掉
    // 全局 `beforeEach` 预置的展开集合。
    localStorage.removeItem(EXPANDED_WORKSPACES_STORAGE_KEY);
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    // 「+ 新建会话」的目录菜单来自最近目录索引（`workspace/list`），默认是空表。
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/w", exists: true }],
    });
    // `newThread` 之后 App 会 `refreshThreads()`；桩的 `thread/listAll` 只回
    // `state.threads`。新会话必须出现在里面，侧栏才能在最新 groups 中定位到它
    // 所属的工作区，进而展开并落盘。
    state.dataSources["thread/start"] = () => {
      const started: ThreadSeed = {
        thread_id: "new-w",
        title: "new thread",
        permission_mode: "normal",
      };
      state.threads = [...(state.threads ?? []), started];
      return { thread_id: started.thread_id, cwd: "/w", model: "m", permission_mode: "normal" };
    };

    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 冷启动：/w 收起，因此它下面的会话行一条都不可见。
    expect(document.querySelector('[data-thread-row="t1"]')).toBeNull();
    expect(document.querySelector('[data-thread-row="new-w"]')).toBeNull();
    expect(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)).toBeNull();

    // 侧栏「+ 新建会话」直接进入草稿；发送第一条消息才创建会话。
    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    expect(await screen.findByTestId("workspace-bubble")).toBeTruthy();
    const textarea = screen.getByRole("textbox");
    fireEvent.change(textarea, { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );

    // 工作区被自动展开：新会话行与同目录的旧会话行同时出现在 DOM 里。
    await waitFor(() =>
      expect(document.querySelector('[data-thread-row="new-w"]')).not.toBeNull(),
    );
    expect(document.querySelector('[data-thread-row="t1"]')).not.toBeNull();
    // 并且展开态已落盘，重启后仍然是展开的。
    expect(JSON.parse(localStorage.getItem(EXPANDED_WORKSPACES_STORAGE_KEY)!)).toEqual(["/w"]);
  });
});

/*
 * 推理速度可视化（特色功能 `inference_telemetry_enabled`）的整条链路：握手门控 →
 * 状态栏徽章 / 右侧栏 Tab → 通知路由进 `InferenceTelemetryStore` → 设置页关掉
 * 开关后立刻清空并可再次打开。
 *
 * 开关已从实验开关毕业成 preferences.json 里的普通偏好：读写都走
 * `ui/settings/read|write`，界面入口是设置里的「特色功能」Tab（release 可见）。
 *
 * 断言只落在真实可见的东西上（徽章、Tab、面板里的读数），不读 store 内部状态：
 * 用户能看到的与测试能断言的必须是同一件事。
 */
describe("App 推理速度可视化开关", () => {
  /** 打开设置并进入「特色功能」页，返回推理速度可视化那个开关。 */
  async function openInferenceToggle() {
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "特色功能" }));
    return (await screen.findByRole("checkbox", {
      name: "推理速度可视化开关",
    })) as HTMLInputElement;
  }

  const notify = (method: string, params: unknown) => {
    act(() => {
      for (const cb of state.notifHandlers) cb({ method, params });
    });
  };

  it("开关关闭时不出现 tok/s 徽章与「推理速度」Tab", async () => {
    state.inferenceTelemetryPreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // 状态栏没有任何推理读数。
    expect(screen.queryByTestId("inference-badge")).toBeNull();
    // 详情栏里也没有那个 Tab。
    await ensureDetailPanelOpen();
    expect(screen.queryByRole("tab", { name: "推理速度" })).toBeNull();
    expect(document.querySelector('[data-workspace-card="inference"]')).toBeNull();
  });

  /** 打开详情栏并切到「推理速度」Tab（无徽章可点时唯一的入口）。 */
  async function openInferencePanel() {
    await openDetailTab("inference");
    await screen.findByTestId("inference-panel");
  }

  it("开关打开后先不显示徽章；测出速度后出现徽章、点击打开「推理速度」Tab，新回合保留读数", async () => {
    state.inferenceTelemetryPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 还没有任何遥测：状态栏不渲染徽章，绝不出现 `-- tok/s`。
    expect(screen.queryByTestId("inference-badge")).toBeNull();
    expect(screen.queryByText("tok/s")).toBeNull();

    // 没有徽章时详情栏也没被打开。
    expect(screen.queryByLabelText("会话详情")).toBeNull();

    // 跑一轮推理，结算出 300 / 1.5s = 200 tok/s。
    notify("turn/started", { thread_id: "t1", turn_id: "u1" });
    notify("thread/inference/started", {
      thread_id: "t1",
      call_seq: 1,
      model: "claude-x",
      prefill_est: 1200,
    });
    notify("thread/inference/completed", {
      thread_id: "t1",
      call_seq: 1,
      model: "claude-x",
      input_tokens: 900,
      output_tokens: 300,
      ttft_ms: 320,
      decode_ms: 1500,
      total_ms: 1820,
      aborted: false,
    });

    // 测出有效速率后徽章出现，读数是数值而不是 `--`。
    const badge = await screen.findByTestId("inference-badge");
    expect(badge.getAttribute("aria-label")).toBe("200 tok/s");

    // 点击徽章打开详情栏并落在「推理速度」Tab。
    fireEvent.click(badge);
    await screen.findByLabelText("会话详情");
    expect(screen.getByRole("tab", { name: "推理速度" }).getAttribute("aria-selected")).toBe(
      "true",
    );
    expect(screen.getByTestId("inference-panel")).toBeTruthy();

    // 收起详情栏，让徽章重新成为状态栏上的入口。
    fireEvent.click(screen.getByLabelText("会话详情面板"));
    await waitFor(() => expect(screen.queryByLabelText("会话详情")).toBeNull());

    // 新回合开始：徽章继续显示上一次测出的速度，不消失、不回退成 `-- tok/s`。
    notify("turn/started", { thread_id: "t1", turn_id: "u2" });
    const retained = await screen.findByTestId("inference-badge");
    expect(retained.getAttribute("aria-label")).toBe("200 tok/s");
  });

  it("开关打开后 thread/inference/* 通知实时更新面板与徽章", async () => {
    state.inferenceTelemetryPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 先让面板停在「推理速度」Tab。
    await openInferencePanel();

    notify("turn/started", { thread_id: "t1", turn_id: "u1" });
    notify("thread/inference/started", {
      thread_id: "t1",
      call_seq: 1,
      model: "claude-x",
      prefill_est: 1200,
    });

    // 调用开始：模型名立刻反映到面板上。
    await waitFor(() =>
      expect(screen.getByTestId("inference-model").textContent).toBe("claude-x"),
    );

    // 解码流：工具参数 JSON 分片经解码通道进入瀑布。
    // 分片总量必须与结算的 300 output tokens 同量级：结算守卫会拒绝「流式估算
    // token 远小于 output_tokens」（差额 > 2.5x）的样本，因为那种差额通常来自
    // 不进瀑布的隐藏推理。这里按真实工具参数发 ~148 估算 token（ASCII 按 0.25
    // token/char 计），每帧都低于单帧上限 128 token，窗口累计也低于 256 token。
    const content = "a".repeat(560);
    const decodeFrames = [
      `{"path":"a.ts",\\n"content":"${content.slice(0, 160)}`,
      content.slice(160, 400),
      `${content.slice(400)}"\n}`,
    ];
    for (const text of decodeFrames) {
      notify("thread/inference/decodeDelta", {
        thread_id: "t1",
        call_seq: 1,
        text,
      });
    }

    // 结算：300 tokens / 1.5s = 200 tok/s，面板与状态栏徽章同源。
    notify("thread/inference/completed", {
      thread_id: "t1",
      call_seq: 1,
      model: "claude-x",
      input_tokens: 900,
      output_tokens: 300,
      ttft_ms: 320,
      decode_ms: 1500,
      total_ms: 1820,
      aborted: false,
    });

    await waitFor(() =>
      expect(screen.getByTestId("inference-output-tokens").textContent).toBe("300"),
    );
    // 瀑布行已经按通道落进面板。
    const waterfall = screen.getByTestId("inference-waterfall");
    await waitFor(() => expect(waterfall.textContent).toContain("a.ts"));

    // 徽章出现且带的是结算速率，而不是 `-- tok/s`。
    await waitFor(() =>
      expect(screen.getByTestId("inference-badge").getAttribute("aria-label")).toBe(
        "200 tok/s",
      ),
    );
  });

  it("忽略别的会话的推理帧（按 thread_id 隔离）", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.inferenceTelemetryPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // t1 从未测出速率，所以没有徽章可点；从详情栏进「推理速度」。
    expect(screen.queryByTestId("inference-badge")).toBeNull();
    await openInferencePanel();

    notify("thread/inference/started", {
      thread_id: "t2",
      call_seq: 1,
      model: "other-model",
      prefill_est: 10,
    });

    // 面板看的是当前会话 t1：t2 的帧不该出现在这里。t1 从未测出数据，
    // 所以顶层模型名不渲染（而不是渲染一个 `--` 占位）。
    await waitFor(() => expect(screen.queryByTestId("inference-model")).toBeNull());
    expect(screen.getByTestId("inference-panel").textContent).not.toContain("--");
  });

  it("在设置里关掉开关：清空遥测并自动切回「子 agent」Tab", async () => {
    state.inferenceTelemetryPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 先制造一份遥测并停在「推理速度」Tab。
    await openInferencePanel();
    notify("thread/inference/started", {
      thread_id: "t1",
      call_seq: 1,
      model: "claude-x",
      prefill_est: 1200,
    });
    await waitFor(() =>
      expect(screen.getByTestId("inference-model").textContent).toBe("claude-x"),
    );

    // 设置页里关掉。
    const toggle = await openInferenceToggle();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { inference_telemetry_enabled: false },
      }),
    );

    // Tab 消失、当前落在「子 agent」；状态栏徽章同样消失。
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "推理速度" })).toBeNull(),
    );
    expect(
      screen.getByRole("tab", { name: "子 agent" }).getAttribute("aria-selected"),
    ).toBe("true");
    expect(screen.queryByTestId("inference-badge")).toBeNull();

    // 重新打开开关：面板必须是干净的（旧遥测已被 clearAll 清掉），
    // 而不是上一轮留下的 claude-x。没有模型名就不渲染模型行，也不留 `--`。
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { inference_telemetry_enabled: true },
      }),
    );
    await openDetailTab("inference");
    await screen.findByTestId("inference-panel");
    expect(screen.queryByTestId("inference-model")).toBeNull();
    expect(screen.getByTestId("inference-empty-hint")).toBeTruthy();
  });

  it("release 构建（宿主没有 flags/list）下开关照常可拨，走 ui/settings/*", async () => {
    // 开关已毕业成 preferences 里的普通偏好：release 构建没有「实验功能」
    // Tab，老宿主也可能完全不应答 `flags/list`（-32601）——这种宿主上开关
    // 必须照常可用，入口在「特色功能」页。
    state.buildKind = "release";
    state.rejectCode["flags/list"] = -32601;
    state.inferenceTelemetryPreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 确认真的处在 release：没有「实验功能」Tab，证明这不是靠 dev 夹具蒙对的。
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.queryByRole("tab", { name: "实验功能" })).toBeNull();
    fireEvent.click(await screen.findByRole("tab", { name: "特色功能" }));
    const toggle = (await screen.findByRole("checkbox", {
      name: "推理速度可视化开关",
    })) as HTMLInputElement;
    expect(toggle.checked).toBe(false);

    // 拨开：ui/settings/write 落盘，入口（状态栏徽章 / 右侧栏 Tab）随之可用。
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { inference_telemetry_enabled: true },
      }),
    );
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "推理速度可视化开关" }) as HTMLInputElement)
          .checked,
      ).toBe(true),
    );
    fireEvent.keyDown(document.body, { key: "Escape" });

    // 开关真的生效：详情栏里可从启动器打开「推理速度」Tab。
    await openDetailTab("inference");
    expect(screen.getByRole("tab", { name: "推理速度" })).toBeTruthy();

    // 再拨关：同样落盘，Tab 消失。
    const again = await openInferenceToggle();
    fireEvent.click(again);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { inference_telemetry_enabled: false },
      }),
    );
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "推理速度" })).toBeNull(),
    );
  });

  it("在别的会话关掉开关：各会话的「推理速度」标签都被清掉，切回去落在「子 agent」", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.inferenceTelemetryPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 在 t1 上打开「推理速度」标签（并留在那里）。
    await openInferencePanel();
    expect(screen.getByRole("tab", { name: "推理速度" }).getAttribute("aria-selected")).toBe(
      "true",
    );

    // 切到 t2：换会话会收起详情栏，但 t1 的标签记忆仍在。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );

    // 在 t2 上关掉开关：只清当前会话的旧实现会留下 t1 的那张空白标签。
    const toggle = await openInferenceToggle();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { inference_telemetry_enabled: false },
      }),
    );
    fireEvent.keyDown(document.body, { key: "Escape" });

    // 切回 t1：标签与启动器卡片都必须不存在，活跃标签是「子 agent」。
    fireEvent.click(screen.getByText("one"));
    await ensureDetailPanelOpen();
    expect(screen.queryByRole("tab", { name: "推理速度" })).toBeNull();
    expect(document.querySelector('[data-workspace-card="inference"]')).toBeNull();
    const subagentsTab = screen.getByRole("tab", { name: /子 agent/ });
    expect(subagentsTab.getAttribute("aria-selected")).toBe("true");
  });
});

/*
 * 实时演播台（特色功能 `live_stage_enabled`）的整条链路：握手门控 →
 * 右侧栏「实时演播台」Tab → 设置页关掉后还原 LIVE 并切走 Tab。
 *
 * 开关已从实验开关毕业成 preferences.json 里的普通偏好：读写都走
 * `ui/settings/read|write`，界面入口是设置里的「特色功能」Tab（release 可见）。
 */
describe("App 实时演播台开关", () => {
  /** 打开设置并进入「特色功能」页，返回实时演播台那个开关。 */
  async function openLiveStageToggle() {
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "特色功能" }));
    return (await screen.findByRole("checkbox", {
      name: "实时演播台开关",
    })) as HTMLInputElement;
  }

  it("开关关闭时不出现「实时演播台」Tab", async () => {
    state.liveStagePreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    await ensureDetailPanelOpen();
    expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull();
    expect(document.querySelector('[data-workspace-card="preview"]')).toBeNull();
  });

  it("在设置里打开开关：落盘 live_stage_enabled 并长出「实时演播台」Tab", async () => {
    state.liveStagePreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await openLiveStageToggle();
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { live_stage_enabled: true },
      }),
    );
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "实时演播台开关" }) as HTMLInputElement)
          .checked,
      ).toBe(true),
    );
    fireEvent.keyDown(document.body, { key: "Escape" });

    await openDetailTab("preview");
    expect(screen.getByRole("tab", { name: "实时演播台" })).toBeTruthy();
  });

  it("在设置里关掉开关：落盘 live_stage_enabled=false、还原 LIVE 并切回「子 agent」Tab", async () => {
    state.liveStagePreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 先停在「实时演播台」Tab。
    await openDetailTab("preview");
    await screen.findByTestId("preview-panel");

    // 设置页里关掉。
    const toggle = await openLiveStageToggle();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { live_stage_enabled: false },
      }),
    );

    // 工作区从历史快照还原回 LIVE。
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "preview/checkout",
        params: { thread_id: "t1", step: null },
      }),
    );
    // Tab 消失、当前落在「子 agent」。
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull(),
    );
    expect(
      screen.getByRole("tab", { name: "子 agent" }).getAttribute("aria-selected"),
    ).toBe("true");
  });

  it("release 构建（宿主没有 flags/list）下开关照常可拨，走 ui/settings/*", async () => {
    // 开关已毕业成 preferences 里的普通偏好：release 构建没有「实验功能」
    // Tab，老宿主也可能完全不应答 `flags/list`（-32601）——这种宿主上开关
    // 必须照常可用，入口在「特色功能」页。
    state.buildKind = "release";
    state.rejectCode["flags/list"] = -32601;
    state.liveStagePreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 确认真的处在 release：没有「实验功能」Tab，证明这不是靠 dev 夹具蒙对的。
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.queryByRole("tab", { name: "实验功能" })).toBeNull();
    fireEvent.click(await screen.findByRole("tab", { name: "特色功能" }));
    const toggle = (await screen.findByRole("checkbox", {
      name: "实时演播台开关",
    })) as HTMLInputElement;
    expect(toggle.checked).toBe(false);

    // 拨开：ui/settings/write 落盘，右侧栏出现「实时演播台」Tab。
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { live_stage_enabled: true },
      }),
    );
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "实时演播台开关" }) as HTMLInputElement)
          .checked,
      ).toBe(true),
    );
    fireEvent.keyDown(document.body, { key: "Escape" });

    await openDetailTab("preview");
    expect(screen.getByRole("tab", { name: "实时演播台" })).toBeTruthy();

    // 再拨关：同样落盘，Tab 消失。
    const again = await openLiveStageToggle();
    fireEvent.click(again);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { live_stage_enabled: false },
      }),
    );
    await waitFor(() =>
      expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull(),
    );
  });

  it("在别的会话关掉开关：各会话的「实时演播台」标签都被清掉，切回去落在「子 agent」", async () => {
    state.threads = [
      { thread_id: "t1", title: "one", permission_mode: "normal" },
      { thread_id: "t2", title: "two", permission_mode: "normal" },
    ];
    state.liveStagePreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 在 t1 上打开「实时演播台」标签（并留在那里）。
    await openDetailTab("preview");
    expect(screen.getByRole("tab", { name: "实时演播台" }).getAttribute("aria-selected")).toBe(
      "true",
    );

    // 切到 t2：换会话会收起详情栏，但 t1 的标签记忆仍在。
    fireEvent.click(screen.getByText("two"));
    await waitFor(() =>
      expect(clients[0].requests.filter((r) => r.method === "thread/resume")).toHaveLength(2),
    );

    // 在 t2 上关掉开关：只清当前会话的旧实现会留下 t1 的那张空白标签。
    const toggle = await openLiveStageToggle();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { live_stage_enabled: false },
      }),
    );
    fireEvent.keyDown(document.body, { key: "Escape" });

    // 切回 t1：标签与启动器卡片都必须不存在，活跃标签是「子 agent」。
    fireEvent.click(screen.getByText("one"));
    await ensureDetailPanelOpen();
    expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull();
    expect(document.querySelector('[data-workspace-card="preview"]')).toBeNull();
    const subagentsTab = screen.getByRole("tab", { name: /子 agent/ });
    expect(subagentsTab.getAttribute("aria-selected")).toBe("true");
  });

  it("在远端槽位关掉开关：本地会话记住的「实时演播台」标签也被清掉", async () => {
    // 远端槽位上 `effectiveLivePreviewEnabled` 早已为假（预览只对本地槽位有效），
    // 关开关时它不会再「变假」一次。若跨会话清理挂在早退之后，本地会话记住的
    // preview 标签就会漏清——切回本地会露出一张没有入口的「实时演播台」标签。
    const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    state.liveStagePreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 在本地会话 t1 上打开并停在「实时演播台」标签。
    await openDetailTab("preview");
    expect(screen.getByRole("tab", { name: "实时演播台" }).getAttribute("aria-selected")).toBe(
      "true",
    );

    // 切到远端槽位：预览随槽位失效，但开关仍开着，t1 的标签记忆该留着。
    // 全局切换器已移除，改由灵动岛跳转走隐式槽位路由（ensure → focus → select）。
    await waitFor(() =>
      expect(tauriEvents.handlers.has("island://open-thread")).toBe(true),
    );
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({
        payload: { slot: "gpu-1", threadId: "t1" },
      });
    });
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );

    // 在远端槽位上关掉开关：写的是活动槽位（远端连接），跨会话清理必须照样跑。
    const toggle = await openLiveStageToggle();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[clients.length - 1].requests).toContainEqual({
        method: "ui/settings/write",
        params: { live_stage_enabled: false },
      }),
    );
    fireEvent.keyDown(document.body, { key: "Escape" });

    // 切回本地：t1 的 preview 标签必须已被清掉，活跃落在「子 agent」。
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({
        payload: { slot: "local", threadId: "t1" },
      });
    });
    await waitFor(() =>
      expect(document.querySelector("[data-remote-badge]")).toBeNull(),
    );
    await ensureDetailPanelOpen();
    expect(screen.queryByRole("tab", { name: "实时演播台" })).toBeNull();
    const subagentsTab = screen.getByRole("tab", { name: /子 agent/ });
    expect(subagentsTab.getAttribute("aria-selected")).toBe("true");
  });
});

/*
 * CES Demo 模式（特色功能 `ces_demo_enabled`）的整条链路：握手门控 →
 * 设置「特色功能」页的开关 → 切换触发 `ui/settings/write`。
 *
 * 开关是 `preferences.json` 里的普通偏好：读写都走 `ui/settings/read|write`，
 * 界面入口是设置里的「特色功能」Tab（release 可见）。
 */
describe("App CES Demo 模式开关", () => {
  /** 打开设置并进入「特色功能」页，返回 CES Demo 那个开关。 */
  async function openCesDemoToggle() {
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "特色功能" }));
    return (await screen.findByRole("checkbox", {
      name: "CES Demo 模式开关",
    })) as HTMLInputElement;
  }

  it("握手 ui/settings/read 带回 ces_demo_enabled=true 时开关默认打勾", async () => {
    state.cesDemoPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await openCesDemoToggle();
    expect(toggle.checked).toBe(true);
  });

  it("缺省（ces_demo_enabled 未给出）时开关默认不勾", async () => {
    state.cesDemoPreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await openCesDemoToggle();
    expect(toggle.checked).toBe(false);
  });

  it("在设置里打开开关：落盘 ces_demo_enabled=true 并回填勾选态", async () => {
    state.cesDemoPreference = false;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await openCesDemoToggle();
    expect(toggle.checked).toBe(false);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { ces_demo_enabled: true },
      }),
    );
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "CES Demo 模式开关" }) as HTMLInputElement)
          .checked,
      ).toBe(true),
    );
  });

  it("在设置里关掉开关：落盘 ces_demo_enabled=false 并回填取消勾选态", async () => {
    state.cesDemoPreference = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await openCesDemoToggle();
    expect(toggle.checked).toBe(true);
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "ui/settings/write",
        params: { ces_demo_enabled: false },
      }),
    );
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "CES Demo 模式开关" }) as HTMLInputElement)
          .checked,
      ).toBe(false),
    );
  });

  it("写盘失败时不做乐观更新（开关保持原值）", async () => {
    state.cesDemoPreference = false;
    let rejectWrite!: (e: unknown) => void;
    state.dataSources["ui/settings/write"] = () =>
      new Promise((_resolve, reject) => {
        rejectWrite = reject;
      });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    const toggle = await openCesDemoToggle();
    fireEvent.click(toggle);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "ui/settings/write")).toBe(true),
    );
    // 写盘还在途：不做乐观更新，开关仍是 false。
    expect(
      (screen.getByRole("checkbox", { name: "CES Demo 模式开关" }) as HTMLInputElement)
        .checked,
    ).toBe(false);
    await act(async () =>
      rejectWrite({ code: -32000, message: "disk full" }),
    );
    await waitFor(() =>
      expect(
        (screen.getByRole("checkbox", { name: "CES Demo 模式开关" }) as HTMLInputElement)
          .checked,
      ).toBe(false),
    );
  });
});

describe("App 可折叠执行过程默认开启", () => {
  async function settle() {
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  const notify = (n: unknown) =>
    act(() => {
      for (const cb of state.notifHandlers) cb(n);
    });

  function seedProcessTurn() {
    notify({
      method: "items/completed",
      params: {
        thread_id: "t1",
        items: [
          { type: "userMessage", id: "user-t9", text: "重构这个模块" },
          { type: "thinking", id: "th1", text: "先看看依赖关系", redacted: false },
          {
            type: "toolCall",
            id: "tc1",
            call_id: "c1",
            name: "bash",
            input: { cmd: "ls" },
            status: "completed",
            result: "ok",
          },
          { type: "agentMessage", id: "final1", text: "最终报告：全部完成" },
        ],
      },
    });
  }

  const foldCount = () => document.querySelectorAll("[data-turn-process-fold]").length;

  it("无需实验开关：主对话流默认折叠已完成回合的过程项，点击可展开，设置实验功能页不再展示该开关", async () => {
    render(<App />);
    await settle();
    seedProcessTurn();
    await waitFor(() => expect(screen.getByText("最终报告：全部完成")).toBeTruthy());
    // 默认折叠：存在折叠区，过程项未挂载，最终报告可见。
    expect(foldCount()).toBe(1);
    expect(document.querySelector('[data-item-id="th1"]')).toBeNull();
    expect(document.querySelector('[data-item-id="tc1"]')).toBeNull();
    expect(document.querySelector('[data-item-id="final1"]')).not.toBeNull();

    // 点击折叠条展开：过程项出现。
    const toggle = document.querySelector(
      "[data-turn-process-top-toggle]",
    ) as HTMLButtonElement;
    fireEvent.click(toggle);
    await waitFor(() => {
      expect(document.querySelector('[data-item-id="th1"]')).not.toBeNull();
      expect(document.querySelector('[data-item-id="tc1"]')).not.toBeNull();
    });

    // 设置 -> 实验功能中不再出现 collapsible_turn_process 开关。
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    fireEvent.click(await screen.findByRole("tab", { name: "实验功能" }));
    expect(
      screen.queryByRole("checkbox", { name: "collapsible_turn_process 开关" }),
    ).toBeNull();
  });
});

describe("App macOS Command shortcuts", () => {
  /** 推进到默认线程 t1 已被选中并 resume（与文件里其它用例同一判据）。 */
  async function settle() {
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    // 当前会话已就绪（详情面板开关只在有 currentId 时渲染）。
    await screen.findByLabelText("会话详情面板");
  }

  /** 在 document 上派发一次按键（useAppShortcuts 监听 document）。 */
  function pressKey(init: KeyboardEventInit) {
    const event = new KeyboardEvent("keydown", {
      bubbles: true,
      cancelable: true,
      ...init,
    });
    act(() => {
      document.dispatchEvent(event);
    });
    return event;
  }

  /** 触发原生菜单发来的 `menu://action` 事件。 */
  function emitMenuAction(action: string) {
    act(() => {
      tauriEvents.handlers.get("menu://action")?.({ payload: action });
    });
  }

  it("opens Settings with Cmd+,", async () => {
    render(<App />);
    await settle();
    expect(document.querySelector("[data-settings-backdrop]")).toBeNull();

    const event = pressKey({ key: ",", metaKey: true });

    expect(await screen.findByRole("dialog", { name: "设置" })).toBeTruthy();
    expect(document.querySelector("[data-settings-backdrop]")).not.toBeNull();
    // 认领了这次按键，webview 不再做默认行为。
    expect(event.defaultPrevented).toBe(true);
  });

  it("opens Settings from a menu://action event", async () => {
    render(<App />);
    await settle();
    // 菜单桥接是异步动态 import，等它注册好再发事件。
    await waitFor(() => expect(tauriEvents.handlers.has("menu://action")).toBe(true));
    expect(document.querySelector("[data-settings-backdrop]")).toBeNull();

    emitMenuAction("open-settings");

    expect(await screen.findByRole("dialog", { name: "设置" })).toBeTruthy();
    expect(document.querySelector("[data-settings-backdrop]")).not.toBeNull();
  });

  it("hides the desktop sidebar with Cmd+B and restores it from the expand button", async () => {
    render(<App />);
    await settle();
    expect(document.querySelector("[data-sidebar-top]")).not.toBeNull();
    expect(document.querySelector("[data-sidebar-expand]")).toBeNull();

    pressKey({ key: "b", metaKey: true });

    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
    );
    expect(document.querySelector("[data-sidebar-top]")).toBeNull();
    expect(localStorage.getItem("app.sidebarCollapsed")).toBe("1");

    // 顶栏的展开按钮是收起的回程路。
    fireEvent.click(document.querySelector("[data-sidebar-expand]")!);

    await waitFor(() => expect(document.querySelector("[data-sidebar-top]")).not.toBeNull());
    expect(document.querySelector("[data-sidebar-expand]")).toBeNull();
    expect(localStorage.getItem("app.sidebarCollapsed")).toBe("0");

    // Cmd+B 再按两次：收起、恢复。
    pressKey({ key: "b", metaKey: true });
    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
    );
    pressKey({ key: "b", metaKey: true });
    await waitFor(() => expect(document.querySelector("[data-sidebar-top]")).not.toBeNull());
  });

  it("collapses the desktop sidebar from the sidebar collapse button and restores it from the expand button", async () => {
    render(<App />);
    await settle();

    const collapseBtn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
    expect(collapseBtn).not.toBeNull();
    expect(document.querySelector("[data-sidebar-expand]")).toBeNull();

    fireEvent.click(collapseBtn!);

    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
    );
    expect(document.querySelector("[data-sidebar-top]")).toBeNull();
    expect(localStorage.getItem("app.sidebarCollapsed")).toBe("1");

    fireEvent.click(document.querySelector("[data-sidebar-expand]")!);

    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-collapse]")).not.toBeNull(),
    );
    expect(document.querySelector("[data-sidebar-expand]")).toBeNull();
    expect(localStorage.getItem("app.sidebarCollapsed")).toBe("0");
  });

  it("keeps the sidebar collapse button visible outside .app-titlebar on Windows", async () => {
    const spy = vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
    );
    try {
      render(<App />);
      await settle();

      const collapseBtn = document.querySelector<HTMLButtonElement>("[data-sidebar-collapse]");
      expect(collapseBtn).not.toBeNull();
      expect(collapseBtn!.closest(".app-titlebar")).toBeNull();

      fireEvent.click(collapseBtn!);
      await waitFor(() =>
        expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
      );
    } finally {
      spy.mockRestore();
    }
  });

  it("steps the desktop font scale with Cmd+=, Cmd+-, and Cmd+0", async () => {
    render(<App />);
    await settle();
    await waitFor(() =>
      expect(document.documentElement.dataset.fontScale).toBe("standard"),
    );
    const scaleWrites = () =>
      clients[0].requests
        .filter((r) => r.method === "ui/settings/write")
        .map((r) => r.params);

    // standard → large，真的写出去。
    pressKey({ key: "=", metaKey: true });
    await waitFor(() => expect(scaleWrites()).toContainEqual({ font_scale_desktop: "large" }));
    await waitFor(() => expect(document.documentElement.dataset.fontScale).toBe("large"));
    expect(scaleWrites()).toHaveLength(1);

    // large 已是最高档：再按一次是 no-op，不重复写。
    pressKey({ key: "=", metaKey: true });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    expect(scaleWrites()).toHaveLength(1);

    // large → standard。
    pressKey({ key: "-", metaKey: true });
    await waitFor(() => expect(scaleWrites()).toHaveLength(2));
    await waitFor(() =>
      expect(document.documentElement.dataset.fontScale).toBe("standard"),
    );
    expect(scaleWrites()).toContainEqual({ font_scale_desktop: "standard" });

    // standard → small，写出去。
    pressKey({ key: "-", metaKey: true });
    await waitFor(() => expect(scaleWrites()).toHaveLength(3));
    await waitFor(() => expect(document.documentElement.dataset.fontScale).toBe("small"));
    expect(scaleWrites()).toContainEqual({ font_scale_desktop: "small" });

    // Cmd+0 回到桌面默认档。
    pressKey({ key: "0", metaKey: true });
    await waitFor(() => expect(scaleWrites()).toHaveLength(4));
    await waitFor(() =>
      expect(document.documentElement.dataset.fontScale).toBe("standard"),
    );
  });

  it("opens the detail panel on the Processes tab with Cmd+2", async () => {
    render(<App />);
    await settle();
    expect(screen.queryByLabelText("会话详情")).toBeNull();

    pressKey({ key: "2", metaKey: true });

    expect(await screen.findByLabelText("会话详情")).toBeTruthy();
    expect(
      screen.getByRole("tab", { name: /后台进程/ }).getAttribute("aria-selected"),
    ).toBe("true");
  });

  it("leaves Cmd+3 unbound (no detail panel opens)", async () => {
    render(<App />);
    await settle();
    expect(screen.queryByLabelText("会话详情")).toBeNull();

    pressKey({ key: "3", metaKey: true });
    // 让可能的 setState 落地，再断言面板仍关着。
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    expect(screen.queryByLabelText("会话详情")).toBeNull();
  });

  it("interrupts the active turn with Cmd+.", async () => {
    render(<App />);
    await settle();

    // 没有在跑的 turn 时不发中断。
    pressKey({ key: ".", metaKey: true });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    expect(clients[0].requests.some((r) => r.method === "turn/interrupt")).toBe(false);

    act(() => {
      for (const cb of state.notifHandlers)
        cb({ method: "turn/started", params: { thread_id: "t1", turn_id: "u1" } });
    });
    await waitFor(() => expect(screen.getByRole("button", { name: /stop/i })).toBeTruthy());

    pressKey({ key: ".", metaKey: true });

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "turn/interrupt",
        params: { threadId: "t1" },
      }),
    );
  });

  it("dedups the same action arriving from menu within 120ms of the keyboard", async () => {
    render(<App />);
    await settle();
    await waitFor(() => expect(tauriEvents.handlers.has("menu://action")).toBe(true));

    // 键盘先收起侧栏，菜单同动作紧接着到：不能再切回展开。
    pressKey({ key: "b", metaKey: true });
    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull(),
    );
    emitMenuAction("toggle-sidebar");
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
    expect(document.querySelector("[data-sidebar-expand]")).not.toBeNull();

    // 过了去重窗口后，菜单通道本身仍然有效：再发一次会恢复侧栏。
    await act(async () => {
      await new Promise((r) => setTimeout(r, 150));
    });
    emitMenuAction("toggle-sidebar");
    await waitFor(() => expect(document.querySelector("[data-sidebar-top]")).not.toBeNull());
  });
});

describe("App 新建会话草稿态", () => {
  const DEFAULTS_KEY = "yi-agent.newThreadDefaults:local";

  const seedThread = (thread_id = "t1", title = "one") => {
    state.threads = [{ thread_id, title, permission_mode: "normal" }];
  };

  const defaultWorkspaces = () => {
    state.groupWorkspaces = ["/w"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/w", exists: true }],
    });
  };

  const catalog = {
    models: [
      {
        name: "A",
        provider: "anthropic",
        api_url: "u1",
        model: "model-a",
        has_key: true,
        api_key_masked: "••••",
        reasoning_effort: "medium",
      },
      {
        name: "B",
        provider: "openai",
        api_url: "u2",
        model: "model-b",
        has_key: true,
        api_key_masked: "••••",
        reasoning_capabilities: {
          responses: { supported: ["low", "high"], probed_at: 1 },
        },
      },
    ],
    default_model: "A",
    subagent_model: null,
    effort: null,
  };

  const clickNewThread = async () => {
    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    await screen.findByTestId("workspace-bubble");
  };

  const draftTextBox = () => screen.getByRole("textbox") as HTMLTextAreaElement;

  const submitDraft = async (text = "hello draft") => {
    fireEvent.change(draftTextBox(), { target: { value: text } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
  };

  it("closes an active side conversation when entering the draft from the sidebar", async () => {
    seedThread();
    state.sideSupported = true;
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 先进入活动旁支（/side 是唯一入口）。桌面端右侧分栏面板展开。
    const box = screen
      .getByTestId("composer-card")
      .querySelector("textarea") as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "/side" } });
    fireEvent.keyDown(box, { key: "Enter" });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "side/open")).toBe(true),
    );
    await waitFor(() => expect(screen.getByTestId("side-chat-panel")).toBeTruthy());

    clients[0].requests.length = 0;
    await clickNewThread();

    // 旁支必须被关闭并收起侧边面板（草稿首页在左侧主列出现）。
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "side/close")).toBe(true),
    );
    await waitFor(() => expect(screen.queryByTestId("side-chat-panel")).toBeNull());
    expect(screen.getByTestId("workspace-bubble")).toBeTruthy();
    expect(await screen.findByText("开始构建你的想法")).toBeTruthy();
    // 草稿不因这次导航建会话。
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
  });

  it("enters draft home without calling thread/start and without adding a thread row", async () => {
    seedThread();
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await clickNewThread();

    expect(await screen.findByText("开始构建你的想法")).toBeTruthy();
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
    // 草稿不占侧栏会话行：仍只有 t1 一条。
    expect(document.querySelectorAll("[data-thread-row]").length).toBe(1);
  });

  it("renders the workspace bubble above the composer inside the same centered home composer wrapper", async () => {
    seedThread();
    defaultWorkspaces();
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await clickNewThread();

    const bubble = screen.getByTestId("workspace-bubble");
    // 位于 home 输入卡所在的居中限宽容器内、输入卡之前。
    const inner = document.querySelector("[data-composer-inner]")!;
    expect(inner.contains(bubble)).toBe(true);
    const card = screen.getByTestId("composer-card");
    expect(
      inner.compareDocumentPosition(bubble) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);
    expect(
      bubble.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).not.toBe(0);
    // 左对齐、与输入卡之间留 mb-2 间距。
    expect(bubble.parentElement?.className).toContain("mb-2");
    expect(bubble.parentElement?.className).toContain("justify-start");
    // 预选当前会话的工作区。
    expect(screen.getByRole("button", { name: "选择工作区" }).textContent).toContain("w");
  });

  it("remembers mode, model and effort changes in an existing thread and seeds the next draft with them", async () => {
    seedThread();
    state.dataSources["model/list"] = () => catalog;
    state.dataSources["thread/setModel"] = (params) => ({
      ok: true,
      model: (params as { name: string | null }).name === "B" ? "model-b" : "model-a",
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 已有会话改权限模式
    fireEvent.click(modeTrigger());
    fireEvent.click(screen.getByRole("menuitemradio", { name: /yolo/i }));
    fireEvent.click(screen.getByRole("button", { name: /confirm/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/setPermissionMode")).toBe(true),
    );

    // 已有会话改模型
    fireEvent.click(await screen.findByRole("button", { name: /模型/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /^B$/ }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/setModel")).toBe(true),
    );

    // 已有会话改推理档位
    fireEvent.click(await screen.findByRole("button", { name: /推理档位/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /^high$/ }));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "thread/setReasoningEffort",
        params: { threadId: "t1", effort: "high" },
      }),
    );

    await waitFor(() => {
      const raw = localStorage.getItem(DEFAULTS_KEY);
      expect(raw).not.toBeNull();
      const parsed = JSON.parse(raw!) as Record<string, unknown>;
      expect(parsed.mode).toBe("yolo");
      expect(parsed.modelRef).toBe("B");
      expect(parsed.reasoningEffort).toBe("high");
    });

    // 再新建：草稿继承刚改的值（不立刻建会话）。
    await clickNewThread();
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
    // ModeChip 显示 YOLO；ModelPicker 显示 B；effort 显示 high。
    expect(modeTrigger().textContent).toContain("YOLO");
    const modelBtn = await screen.findByRole("button", { name: /模型/ });
    await waitFor(() => expect(modelBtn.textContent).toContain("B"));
    const effortBtn = await screen.findByRole("button", { name: /推理档位/ });
    await waitFor(() => expect(effortBtn.textContent).toContain("high"));
  });

  it("updates the draft workspace via the bubble and sends thread/start with all draft options then turn/start", async () => {
    const permissionModeTrigger = () =>
      screen.getByRole("button", { name: /Permission mode/ });
    state.groupWorkspaces = ["/w", "/proj"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [
        { path: "/w", exists: true },
        { path: "/proj", exists: true },
      ],
    });
    state.picks = ["/picked"];
    state.dataSources["model/list"] = () => catalog;
    seedThread();
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await clickNewThread();
    // 在草稿里改模式 + 模型 + effort
    fireEvent.click(permissionModeTrigger());
    fireEvent.click(screen.getByRole("menuitemradio", { name: /yolo/i }));
    fireEvent.click(screen.getByRole("button", { name: /confirm/i }));
    fireEvent.click(screen.getByRole("button", { name: /模型/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /^B$/ }));
    fireEvent.click(screen.getByRole("button", { name: /推理档位/ }));
    fireEvent.click(await screen.findByRole("menuitemradio", { name: /^low$/ }));

    // 通过 WorkspaceBubble 切到 /proj
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    const target = await screen.findByRole("menuitemradio", { name: /proj/ });
    fireEvent.click(target);
    // 记住新 cwd
    await waitFor(() =>
      expect(JSON.parse(localStorage.getItem(DEFAULTS_KEY) ?? "{}").cwd).toBe("/proj"),
    );
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);

    await submitDraft("first message");

    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
    const startReq = clients[0].requests.find((r) => r.method === "thread/start")!;
    expect(startReq.params).toMatchObject({
      cwd: "/proj",
      permissionMode: "yolo",
      modelRef: "B",
      reasoningEffort: "low",
    });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const turnReq = clients[0].requests.find((r) => r.method === "turn/start")!;
    expect(turnReq.params).toMatchObject({
      input: [{ type: "text", text: "first message" }],
    });
    // 草稿态已退出：气泡消失。
    await waitFor(() => expect(screen.queryByTestId("workspace-bubble")).toBeNull());
  });

  it("right-clicking a workspace folder and choosing New thread here enters draft pre-selected to that workspace", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/proj", exists: true }],
    });
    state.threads = [{ thread_id: "t1", title: "one", permission_mode: "normal" }];
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    fireEvent.contextMenu(document.querySelector<HTMLElement>('[data-ws-header="/proj"]')!);
    fireEvent.click(screen.getByText("New thread here"));

    await screen.findByTestId("workspace-bubble");
    const trigger = screen.getByRole("button", { name: "选择工作区" });
    expect(trigger.getAttribute("title")).toBe("/proj");
    expect(trigger.textContent).toContain("proj");
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
  });

  it("exits draft when selecting an existing thread, without leaving an empty thread row", async () => {
    seedThread();
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await clickNewThread();
    fireEvent.click(screen.getByText("one"));

    await waitFor(() => expect(screen.queryByTestId("workspace-bubble")).toBeNull());
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
    expect(document.querySelectorAll("[data-thread-row]").length).toBe(1);
  });

  it("keeps the draft, text and attachments intact and shows the error banner when thread/start fails", async () => {
    seedThread();
    defaultWorkspaces();
    state.dataSources["thread/start"] = () => {
      throw { code: -32011, message: "start failed boom" };
    };
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    await clickNewThread();
    await submitDraft("keep me");

    const banner = await screen.findByTestId("session-error-banner");
    await waitFor(() => expect(banner.textContent).toContain("start failed boom"));
    // 仍在草稿态，文本保留。
    expect(screen.getByTestId("workspace-bubble")).toBeTruthy();
    expect(draftTextBox().value).toBe("keep me");
    expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(false);
  });

  it("Cmd+N enters draft using the §2.2 cwd priority instead of a precomputed fallback", async () => {
    // 记忆的 cwd（/remembered）必须优先于 workspaces[0]（/first）。修复前
    // useAppShortcuts 把 fallbackWorkspaceCwd=/first 当 preferredCwd 传进来，会跳过记忆值。
    state.groupWorkspaces = ["/first", "/remembered"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [
        { path: "/first", exists: true },
        { path: "/remembered", exists: true },
      ],
    });
    state.threads = [];
    localStorage.setItem(
      DEFAULTS_KEY,
      JSON.stringify({ cwd: "/remembered" }),
    );
    render(<App />);
    await waitFor(() => expect(document.querySelector("[data-sidebar-top]")).not.toBeNull());
    // 记忆 cwd 的优先级要对照 `workspace/list`（spec §2.2）：必须先等工作区列表
    // 落到侧栏再按快捷键，否则草稿在 workspaces 尚空时解析，记忆值被当作
    // 「不在列表中」丢弃，结果取决于该 RPC 回包与按键谁先到。
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/remembered"]')).not.toBeNull(),
    );

    act(() => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", { key: "n", metaKey: true, bubbles: true, cancelable: true }),
      );
    });

    await screen.findByTestId("workspace-bubble");
    expect(
      screen.getByRole("button", { name: "选择工作区" }).getAttribute("title"),
    ).toBe("/remembered");
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
  });

  it("opening kanban exits draft and clears draft-only state", async () => {
    seedThread();
    defaultWorkspaces();
    state.dataSources["kanban/installed"] = () => ({ installed: ["/w"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-kanban-row="/w"]')).not.toBeNull(),
    );

    await clickNewThread();
    expect(screen.getByTestId("workspace-bubble")).toBeTruthy();

    fireEvent.click(document.querySelector('[data-kanban-row="/w"]')!);

    await waitFor(() => expect(screen.queryByTestId("workspace-bubble")).toBeNull());
    expect(await screen.findByText("项目卡")).toBeTruthy();
    // 退出草稿且没有建出会话行。
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
    expect(document.querySelectorAll("[data-thread-row]").length).toBe(1);
  });

  it("re-entering draft (workspace right-click New thread here) clears previous draft attachments", async () => {
    state.groupWorkspaces = ["/proj"];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: "/proj", exists: true }],
    });
    seedThread();
    render(<App />);
    await waitFor(() =>
      expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
    );

    await clickNewThread();
    // 在草稿态拖入一份白名单文档 → 进 __draft__ 待发附件。
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({
        payload: { type: "drop", paths: ["/tmp/10_ES_2021.pdf"], position: { x: 10, y: 10 } },
      });
    });
    expect(screen.getByTestId("attachment-chips").textContent).toContain("10_ES_2021.pdf");

    // 从工作区右键「新建会话」重进草稿：旧草稿的附件必须被清掉。
    fireEvent.contextMenu(document.querySelector<HTMLElement>('[data-ws-header="/proj"]')!);
    fireEvent.click(screen.getByText("New thread here"));

    await waitFor(() => expect(screen.queryByTestId("attachment-chips")).toBeNull());
  });

  it("preserves draft text and attachments across switching to existing threads and kanban, then clears after send", async () => {
    seedThread();
    defaultWorkspaces();
    state.dataSources["kanban/installed"] = () => ({ installed: ["/w"] });
    state.dataSources["kanban/board"] = () => ({
      state: "ok",
      board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
    });
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );

    // 1. 进入新建会话草稿页，输入多句话并拖入附件。
    await clickNewThread();
    fireEvent.change(draftTextBox(), { target: { value: "第一句\n第二句" } });
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({
        payload: { type: "drop", paths: ["/tmp/spec.pdf"], position: { x: 10, y: 10 } },
      });
    });
    expect(draftTextBox().value).toBe("第一句\n第二句");
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 2. 切到已有会话查阅信息。
    fireEvent.click(screen.getByText("one"));
    await waitFor(() => expect(screen.queryByTestId("workspace-bubble")).toBeNull());

    // 3. 再切去项目看板（连续跳转不得冲掉暂存草稿）。
    fireEvent.click(document.querySelector('[data-kanban-row="/w"]')!);
    expect(await screen.findByText("项目卡")).toBeTruthy();

    // 4. 点回「+ 新建会话」：此前输入与附件原样恢复。
    await clickNewThread();
    expect(screen.getByTestId("workspace-bubble")).toBeTruthy();
    expect(draftTextBox().value).toBe("第一句\n第二句");
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 5. 真正发送首条消息后，再点「+ 新建会话」应为空白。
    await submitDraft("第一句\n第二句");
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
    await clickNewThread();
    expect(draftTextBox().value).toBe("");
    expect(screen.queryByTestId("attachment-chips")).toBeNull();
  });

  it("preserves draft text and attachments when picking a first workspace via sidebar Add workspace or Open Workspace shortcut", async () => {
    state.threads = [];
    state.groupWorkspaces = [];
    state.dataSources["workspace/list"] = () => ({ workspaces: [] });
    state.picks = ["/first-proj", "/second-proj"];
    render(<App />);
    await waitFor(() => expect(document.querySelector("[data-sidebar-top]")).not.toBeNull());

    // 1. 首次使用无工作区：点「+ 新建会话」进入草稿态，输入长指令并拖入附件。
    await clickNewThread();
    expect(screen.getByRole("button", { name: "选择工作区" }).textContent).toContain("选择工作区");
    const longPrompt = "这是一段很长的首次使用指令\n包含多行要求与上下文";
    fireEvent.change(draftTextBox(), { target: { value: longPrompt } });
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({
        payload: { type: "drop", paths: ["/tmp/spec.pdf"], position: { x: 10, y: 10 } },
      });
    });
    expect(draftTextBox().value).toBe(longPrompt);
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 2. 点击侧栏「添加工作区」选择 /first-proj：正文与附件必须原样保留，工作区气泡更新。
    fireEvent.click(document.querySelector<HTMLElement>("[data-sidebar-add-workspace]")!);
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "选择工作区" }).getAttribute("title")).toBe(
        "/first-proj",
      ),
    );
    expect(draftTextBox().value).toBe(longPrompt);
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);

    // 3. 再按打开工作区快捷键（Cmd+Shift+N）改选 /second-proj：正文与附件仍然保留。
    act(() => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "n",
          metaKey: true,
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "选择工作区" }).getAttribute("title")).toBe(
        "/second-proj",
      ),
    );
    expect(draftTextBox().value).toBe(longPrompt);
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 4. 点击发送：使用选中的 /second-proj 建会话并发送原指令。
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
    const startReq = clients[0].requests.find((r) => r.method === "thread/start")!;
    expect(startReq.params).toMatchObject({ cwd: "/second-proj" });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const turnReq = clients[0].requests.find((r) => r.method === "turn/start")!;
    expect(turnReq.params).toMatchObject({
      input: expect.arrayContaining([{ type: "text", text: longPrompt }]),
    });
  });
});

/**
 * 主会话「意外中断」提示条接线。
 *
 * `Session` 只记原因码（`lastInterruptedReason`），文案映射在 `MainLayout` 里做：
 * - 服务端重启导致的 crashed 回放 → 本地化 `chat.interrupted.serverRestarted` + warning 色调；
 * - 审批等待断连等带非空 error 的中断 → 原样展示服务端错误 + warning 色调；
 * - 用户主动 Stop（interrupted + 无 error）→ 不弹横幅。
 */
describe("App unexpected interruption banner", () => {
  const ready = async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  };

  const notify = (method: string, params: unknown) => {
    act(() => {
      for (const cb of state.notifHandlers) cb({ method, params });
    });
  };

  const banner = () => screen.queryByTestId("session-error-banner");
  const requireBanner = () => screen.getByTestId("session-error-banner");

  it("shows a localized warning banner for a crashed resume replay", async () => {
    await ready();
    notify("turn/completed", {
      thread_id: "t1",
      turn_id: "crashed",
      status: "interrupted",
      error: "Turn interrupted: server restarted before completion",
    });
    await waitFor(() => expect(requireBanner()).toBeTruthy());
    expect(requireBanner().getAttribute("data-tone")).toBe("warning");
    expect(requireBanner().textContent).toContain("本轮任务因服务重启而意外中断，未全部完成。");
    // 服务端原始错误串不直接展示给用户（走本地化文案）。
    expect(requireBanner().textContent).not.toContain("server restarted before completion");
  });

  it("shows the raw error with warning tone when an interrupted turn carries an error", async () => {
    await ready();
    notify("turn/completed", {
      thread_id: "t1",
      turn_id: "u1",
      status: "interrupted",
      error: "Turn interrupted: client disconnected while awaiting approval",
    });
    await waitFor(() => expect(requireBanner()).toBeTruthy());
    expect(requireBanner().getAttribute("data-tone")).toBe("warning");
    expect(requireBanner().textContent).toContain(
      "Turn interrupted: client disconnected while awaiting approval",
    );
  });

  it("shows no banner for a user-initiated stop (interrupted without error)", async () => {
    await ready();
    notify("turn/started", { thread_id: "t1", turn_id: "u1" });
    notify("turn/completed", {
      thread_id: "t1",
      turn_id: "u1",
      status: "interrupted",
    });
    await waitFor(() => expect(banner()).toBeNull());
  });

  it("dismissing the crashed banner clears the interruption reason so it does not come back", async () => {
    await ready();
    notify("turn/completed", {
      thread_id: "t1",
      turn_id: "crashed",
      status: "interrupted",
      error: "Turn interrupted: server restarted before completion",
    });
    await waitFor(() => expect(banner()).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "关闭错误提示" }));
    await waitFor(() => expect(screen.queryByTestId("session-error-banner")).toBeNull());
  });

  it("uses the error tone for a regular turn failure", async () => {
    await ready();
    notify("turn/completed", {
      thread_id: "t1",
      turn_id: "u1",
      status: "failed",
      error: "boom",
    });
    await waitFor(() => expect(requireBanner()).toBeTruthy());
    expect(requireBanner().getAttribute("data-tone")).toBe("error");
  });
});

// Task 1（2026-12-28 desktop render/switch perf）：App 只订阅摘要频道。
//
// 这两条用例守的是**架构边界**而不是某个 UI 细节：流式 delta 与输入草稿属于
// 各自会话的细粒度频道，绝不能把整棵 `App → MainLayout` 重渲染一遍（曾经
// 每个 delta / 每次击键都这样做）。反过来，摘要类变更（`thread/status/updated`）
// 必须仍能让 App 刷新侧栏徽标。
//
// `resolveAppVersion` 在 App 渲染体末尾调用一次且无缓存，故它的调用次数就是
// App 的渲染次数：比包一层 Profiler 轻，也不会改变组件树。
describe("App render isolation (summary vs content/draft channels)", () => {
  it("does not re-render App for streaming deltas or draft keystrokes, but still re-renders on summary changes", async () => {
    const appRenders = vi.spyOn(appVersionModule, "resolveAppVersion");
    try {
      render(<App />);
      await waitFor(() =>
        expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
      );
      const notify = (n: unknown) =>
        act(() => {
          for (const cb of state.notifHandlers) cb(n);
        });

      // 先建立对话态：开启项走摘要频道（App 必须为它重渲染一次）。
      notify({
        method: "item/started",
        params: { thread_id: "t1", item: { type: "userMessage", id: "u1", text: "question" } },
      });
      notify({
        method: "item/started",
        params: { thread_id: "t1", item: { type: "agentMessage", id: "a1", text: "" } },
      });
      await waitFor(() => expect(screen.getByText("question")).toBeTruthy());

      const settled = appRenders.mock.calls.length;

      // 流式正文：三条 delta 必须出现在 DOM 里，但 App 一次都不该重渲染。
      notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: "hel" } });
      notify({ method: "item/delta", params: { thread_id: "t1", item_id: "a1", delta: "lo" } });
      notify({
        method: "thread/reasoningDelta",
        params: { thread_id: "t1", text: "thinking", kind: "Content" },
      });
      await waitFor(() => expect(screen.getByText("hello")).toBeTruthy());
      expect(appRenders.mock.calls.length).toBe(settled);

      // 击键：草稿频道驱动输入框自己更新，App 同样不重渲染。
      const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
      fireEvent.change(textarea, { target: { value: "drafting" } });
      expect(textarea.value).toBe("drafting");
      expect(appRenders.mock.calls.length).toBe(settled);

      // 摘要类变更（侧栏状态徽标）必须仍能让 App 刷新。
      notify({ method: "thread/status/updated", params: { thread_id: "t1", status: "running" } });
      await waitFor(() =>
        expect(appRenders.mock.calls.length).toBeGreaterThan(settled),
      );
    } finally {
      appRenders.mockRestore();
    }
  });

  it("leaves the empty-session home layout once the first content item arrives", async () => {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    expect(await screen.findByTestId("home-hero")).toBeTruthy();

    // `item/started` 是结构事件（摘要频道），但首页判定读的是按会话内容频道的
    // 布尔快照（`useThreadHasContent`）——空会话收到第一条内容后首页必须退场。
    act(() => {
      for (const cb of state.notifHandlers)
        cb({
          method: "item/started",
          params: { thread_id: "t1", item: { type: "userMessage", id: "u1", text: "first" } },
        });
    });
    await waitFor(() => expect(screen.queryByTestId("home-hero")).toBeNull());
    expect(screen.getByText("first")).toBeTruthy();
  });
});

/**
 * Task 6：侧栏统一工作区与草稿 `WorkspaceBubble` 的 App 级接线。
 *
 * 断言全部落在可观察行为（DOM 锚点、壳命令留痕、已发 RPC）：远端工作区与
 * 本机工作区同列渲染、展开按需建连、内联状态/重试/信任主机、右键菜单动作、
 * `+` 菜单选远端目录后的 workspace/add + remote_workspace_add + 自动展开 +
 * 草稿槽位对齐。
 */
describe("App 统一工作区与远程草稿（Task 6）", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
  const REMOTE_PATH = "/srv/app";
  const REMOTE_KEY = `remote:gpu-1:${REMOTE_PATH}`;

  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  const remoteRow = (key = REMOTE_KEY) =>
    document.querySelector(`[data-remote-workspace="${key}"]`) as HTMLElement | null;

  async function waitRow(key = REMOTE_KEY) {
    await waitFor(() => expect(remoteRow(key)).not.toBeNull());
    return remoteRow(key)!;
  }

  async function sendRemoteStatus(payload: Record<string, unknown>) {
    await waitFor(() =>
      expect(tauriEvents.handlers.has("app-server://status/gpu-1")).toBe(true),
    );
    act(() => {
      tauriEvents.handlers.get("app-server://status/gpu-1")!({ payload });
    });
  }

  it("renders remote workspaces with badge/status dot and connects on expand with inline states", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    await ready();

    const row = await waitRow();
    expect(row.querySelector("[data-remote-server-badge]")!.textContent).toBe("构建机");
    expect(row.querySelector("[data-remote-status-dot]")!.getAttribute("data-status")).toBe(
      "disconnected",
    );
    // 挂载只拉清单，不替用户开 ssh。
    expect(state.remote.connectCalls).toEqual([]);

    fireEvent.click(row.querySelector("button")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() =>
      expect(document.querySelector('[data-remote-status-row="connecting"]')).not.toBeNull(),
    );

    await sendRemoteStatus({ state: "installing", stage: "uploading" });
    await waitFor(() => {
      const el = document.querySelector('[data-remote-status-row="installing"]');
      expect(el?.textContent).toContain("正在上传到远端…");
      expect(el?.textContent).not.toContain("uploading");
    });

    await sendRemoteStatus({
      state: "disconnected",
      errorCode: "host_key_untrusted",
      lastError: "Host key verification failed",
    });
    await waitFor(() =>
      expect(document.querySelector('[data-remote-status-row="error"]')).not.toBeNull(),
    );
    expect(document.querySelector("[data-remote-trust-host]")).not.toBeNull();

    // 信任主机：带 host/port 调壳命令，然后摘掉死连接重连。
    fireEvent.click(document.querySelector("[data-remote-trust-host]")!);
    await waitFor(() =>
      expect(runtimeNative.calls).toContainEqual({
        cmd: "remote_trust_host",
        args: { host: "dev@build-box", port: null },
      }),
    );
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1", "gpu-1"]));

    // 重试同样摘掉失败留下的连接再建。
    fireEvent.click(document.querySelector("[data-remote-retry]")!);
    await waitFor(() =>
      expect(state.remote.connectCalls).toEqual(["gpu-1", "gpu-1", "gpu-1"]),
    );
  });

  it("remote workspace context menu: disconnect, new thread here, remove from list", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    await ready();

    const row = await waitRow();
    fireEvent.click(row.querySelector("button")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    await sendRemoteStatus({ state: "connected" });
    await waitFor(() =>
      expect(
        remoteRow()!.querySelector("[data-remote-status-dot]")!.getAttribute("data-status"),
      ).toBe("connected"),
    );

    fireEvent.contextMenu(remoteRow()!);
    await waitFor(() =>
      expect(document.querySelector("[data-remote-menu-disconnect]")).not.toBeNull(),
    );
    fireEvent.click(document.querySelector("[data-remote-menu-disconnect]")!);
    await waitFor(() =>
      expect(runtimeNative.calls).toContainEqual({
        cmd: "remote_disconnect",
        args: { serverId: "gpu-1" },
      }),
    );

    // New thread here：进入该服务器上的草稿（状态栏亮起远端徽标）。
    fireEvent.contextMenu(remoteRow()!);
    await waitFor(() => expect(document.querySelector("[data-remote-menu-new]")).not.toBeNull());
    fireEvent.click(document.querySelector("[data-remote-menu-new]")!);
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(state.remote.connectCalls).toEqual(["gpu-1", "gpu-1"]),
    );

    // Remove from list：持久化移除 + 已连接时 best-effort workspace/remove。
    fireEvent.contextMenu(remoteRow()!);
    await waitFor(() =>
      expect(document.querySelector("[data-remote-menu-remove]")).not.toBeNull(),
    );
    fireEvent.click(document.querySelector("[data-remote-menu-remove]")!);
    await waitFor(() =>
      expect(runtimeNative.calls).toContainEqual({
        cmd: "remote_workspace_remove",
        args: { serverId: "gpu-1", path: REMOTE_PATH },
      }),
    );
    await waitFor(() => expect(remoteRow()).toBeNull());
    expect(
      clients.some((c) =>
        c.requests.some(
          (r) =>
            r.method === "workspace/remove" &&
            JSON.stringify(r.params) === JSON.stringify({ path: REMOTE_PATH }),
        ),
      ),
    ).toBe(true);
  });

  it("sidebar + menu browses a remote server, adds/expands the workspace and drafts on that slot", async () => {
    const PATH = "/srv/project";
    const KEY = `remote:gpu-1:${PATH}`;
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    state.dataSources["fs/listDir"] = () => ({
      path: "/srv",
      parent: "/",
      entries: [{ name: "project", path: PATH, isDir: true }],
    });
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: PATH, exists: true }],
    });
    await ready();

    const addBtn = document.querySelector("[data-sidebar-add-workspace]")!;
    await waitFor(() => expect(addBtn.getAttribute("aria-haspopup")).toBe("menu"));
    fireEvent.click(addBtn);
    await waitFor(() =>
      expect(document.querySelector('[data-sidebar-add-remote="gpu-1"]')).not.toBeNull(),
    );
    fireEvent.click(document.querySelector('[data-sidebar-add-remote="gpu-1"]')!);

    // 选择器打开前已绑定该槽位并建连；标题下显示服务器名。
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    const treeItem = await screen.findByRole("treeitem", { name: "project" });
    fireEvent.click(treeItem);
    fireEvent.click(screen.getByRole("button", { name: "选择此目录" }));

    await waitFor(() => {
      const remote = clients[clients.length - 1];
      expect(remote.requests).toContainEqual({
        method: "workspace/add",
        params: { path: PATH },
      });
    });
    expect(clients[0].requests).not.toContainEqual({
      method: "workspace/add",
      params: { path: PATH },
    });
    await waitFor(() =>
      expect(runtimeNative.calls).toContainEqual({
        cmd: "remote_workspace_add",
        args: { serverId: "gpu-1", path: PATH },
      }),
    );

    // 新工作区出现在侧栏且已自动展开。
    const row = await waitRow(KEY);
    expect(row.querySelector("button")!.textContent).toBe("▾");
    // 草稿落在该服务器：状态栏远端徽标 + 该槽位的默认值记录。
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(
        JSON.parse(localStorage.getItem("yi-agent.newThreadDefaults:gpu-1") ?? "{}").cwd,
      ).toBe(PATH),
    );
  });

  it("WorkspaceBubble selecting a remote workspace aligns the draft slot and sends there", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    await ready();
    await waitRow();

    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    await screen.findByTestId("workspace-bubble");
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    const remoteItem = await screen.findByRole("menuitemradio", { name: /app/ });
    expect(within(remoteItem).getByText("构建机")).toBeTruthy();
    fireEvent.click(remoteItem);

    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    await waitFor(() =>
      expect(
        JSON.parse(localStorage.getItem("yi-agent.newThreadDefaults:gpu-1") ?? "{}").cwd,
      ).toBe(REMOTE_PATH),
    );
    expect(state.remote.connectCalls).toEqual(["gpu-1"]);
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() => {
      const remote = clients[clients.length - 1];
      expect(remote.requests).toContainEqual({
        method: "thread/start",
        params: expect.objectContaining({ cwd: REMOTE_PATH }),
      });
    });
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);
  });

  it("sidebar + manage-remote entry opens Settings on the remote tab", async () => {
    state.remote.enabled = true;
    state.remote.servers = [GPU];
    await ready();

    const addBtn = document.querySelector("[data-sidebar-add-workspace]")!;
    await waitFor(() => expect(addBtn.getAttribute("aria-haspopup")).toBe("menu"));
    fireEvent.click(addBtn);
    fireEvent.click(document.querySelector("[data-sidebar-manage-remote]")!);
    await waitFor(() =>
      expect(
        document.querySelector("#settings-tab-remote")?.getAttribute("aria-selected"),
      ).toBe("true"),
    );
  });

  it("renders no remote UI and keeps direct local browse while remote is disabled", async () => {
    state.remote.enabled = false;
    state.picks = ["/local-proj"];
    await ready();
    await waitFor(() =>
      expect(
        document.querySelector("[data-sidebar-add-workspace]")?.getAttribute("aria-haspopup"),
      ).toBeNull(),
    );
    expect(document.querySelector("[data-remote-workspace]")).toBeNull();
    expect(document.querySelector("[data-sidebar-add-menu]")).toBeNull();
    fireEvent.click(document.querySelector("[data-sidebar-add-workspace]")!);
    await waitFor(() =>
      expect(
        clients[0].requests.some(
          (r) =>
            r.method === "workspace/add" &&
            JSON.stringify(r.params) === JSON.stringify({ path: "/local-proj" }),
        ),
      ).toBe(true),
    );
  });
});

describe("App unified sidebar review fixes", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
  const REMOTE_PATH = "/srv/app";
  const REMOTE_KEY = `remote:gpu-1:${REMOTE_PATH}`;
  const LOCAL_PATH = "/local-proj";

  function threadSummary(id: string, cwd: string, title: string) {
    return {
      thread_id: id,
      cwd,
      model: "m",
      created_at: 0,
      updated_at: 0,
      title,
      status: "idle",
      pinned: false,
      permission_mode: "normal",
    };
  }

  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  const remoteRow = () =>
    document.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`) as HTMLElement | null;

  async function waitRow() {
    await waitFor(() => expect(remoteRow()).not.toBeNull());
    return remoteRow()!;
  }

  it("keeps local sidebar groups while a remote slot is active and marks remote pending approvals", async () => {
    const localThread = threadSummary("tl", LOCAL_PATH, "local-thread");
    const remoteThread = threadSummary("tr", REMOTE_PATH, "remote-thread");
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    state.dataSources["thread/listAll"] = () => {
      const remote = state.remote.connectCalls.length > 0;
      const workspace = remote ? REMOTE_PATH : LOCAL_PATH;
      return {
        groups: [
          {
            workspace,
            exists: true,
            threads: [remote ? remoteThread : localThread],
          },
        ],
        pinned: [],
      };
    };
    await ready();
    await waitFor(() =>
      expect(document.querySelector(`[data-ws-header="${LOCAL_PATH}"]`)).not.toBeNull(),
    );

    const row = await waitRow();
    fireEvent.click(row.querySelector("button")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    await waitFor(() =>
      expect(tauriEvents.handlers.has("app-server://status/gpu-1")).toBe(true),
    );
    act(() => {
      tauriEvents.handlers.get("app-server://status/gpu-1")!({ payload: { state: "connected" } });
    });
    await waitFor(() =>
      expect(document.querySelector(`[data-thread-row="${remoteThread.thread_id}"]`)).not.toBeNull(),
    );

    // 正在看远端草稿：本地侧栏分组不能被远端槽位的 groups 顶掉。
    fireEvent.contextMenu(row);
    fireEvent.click(document.querySelector("[data-remote-menu-new]")!);
    await waitFor(() => expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull());
    expect(document.querySelector(`[data-ws-header="${LOCAL_PATH}"]`)).not.toBeNull();
    expect(document.querySelectorAll(`[data-remote-workspace="${REMOTE_KEY}"]`).length).toBe(1);

    // 回到本地草稿（本地工作区右键 New thread here），让远端槽位变成后台；
    // 远端审批到达时在远程工作区和会话行亮红点。
    fireEvent.contextMenu(
      document.querySelector(`[data-ws-header="${LOCAL_PATH}"]`) as HTMLElement,
    );
    fireEvent.click(screen.getByText("New thread here"));
    await waitFor(() => expect(document.querySelector("[data-remote-badge]")).toBeNull());
    const remoteApproval = state.approvalHandlers[state.approvalHandlers.length - 1];
    act(() => {
      remoteApproval({
        id: "perm-remote-1",
        params: {
          thread_id: remoteThread.thread_id,
          turn_id: "turn-r",
          request_id: 1,
          tool_name: "bash",
          tool_input: { command: "ls" },
          prefix_suggestion: null,
          kind: "Normal",
        },
      });
    });
    await waitFor(() =>
      expect(document.querySelector("[data-remote-approval-dot]")).not.toBeNull(),
    );
    expect(document.querySelector("[data-approval-dot]")).not.toBeNull();
  });

  it("resets the draft slot when a remote draft picks a local workspace", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    state.dataSources["workspace/list"] = () => ({
      workspaces: [{ path: LOCAL_PATH, exists: true }],
    });
    await ready();
    const row = await waitRow();

    fireEvent.contextMenu(row);
    fireEvent.click(document.querySelector("[data-remote-menu-new]")!);
    await waitFor(() => expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull());

    const bubble = await screen.findByTestId("workspace-bubble");
    expect(within(bubble).getByRole("button").getAttribute("title")).toBe(REMOTE_PATH);
    fireEvent.click(within(bubble).getByRole("button"));
    const matching = await screen.findAllByRole("menuitemradio", { name: /local-proj/ });
    const localItem = matching.find((el) => el.querySelector("[data-remote-server-badge]") === null);
    expect(localItem).toBeTruthy();
    fireEvent.click(localItem!);

    await waitFor(() => expect(document.querySelector("[data-remote-badge]")).toBeNull());
    await waitFor(() =>
      expect(
        JSON.parse(localStorage.getItem("yi-agent.newThreadDefaults:local") ?? "{}").cwd,
      ).toBe(LOCAL_PATH),
    );
    expect(within(bubble).getByRole("button").getAttribute("title")).toBe(LOCAL_PATH);
  });

  it("routes WorkspaceBubble local browse to the local slot from a remote draft", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    await ready();
    const row = await waitRow();

    fireEvent.contextMenu(row);
    fireEvent.click(document.querySelector("[data-remote-menu-new]")!);
    await waitFor(() => expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull());

    const bubble = await screen.findByTestId("workspace-bubble");
    fireEvent.click(within(bubble).getByRole("button"));
    state.picks = ["/local-browse"];
    fireEvent.click(await screen.findByRole("menuitem", { name: "浏览其他文件夹…" }));

    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "workspace/add",
        params: { path: "/local-browse" },
      }),
    );
    await waitFor(() => expect(document.querySelector("[data-remote-badge]")).toBeNull());
    await waitFor(() =>
      expect(
        JSON.parse(localStorage.getItem("yi-agent.newThreadDefaults:local") ?? "{}").cwd,
      ).toBe("/local-browse"),
    );
    expect(
      clients.slice(1).every((c) => !c.requests.some((r) => r.method === "workspace/add")),
    ).toBe(true);
  });

  it("routes local sidebar new/remove/browse to the local slot while a remote slot is active", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    await ready();
    await waitFor(() => expect(document.querySelector('[data-ws-header="/w"]')).not.toBeNull());
    const row = await waitRow();

    async function enterRemoteDraft() {
      fireEvent.contextMenu(row);
      await waitFor(() =>
        expect(document.querySelector("[data-remote-menu-new]")).not.toBeNull(),
      );
      fireEvent.click(document.querySelector("[data-remote-menu-new]")!);
      await waitFor(() =>
        expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
      );
    }

    await enterRemoteDraft();

    // 本地工作区右键 New thread here：应切回本地草稿，而不是落在活动远端槽位。
    const localHeader = () => document.querySelector('[data-ws-header="/w"]') as HTMLElement;
    fireEvent.contextMenu(localHeader());
    fireEvent.click(screen.getByText("New thread here"));
    await waitFor(() => expect(document.querySelector("[data-remote-badge]")).toBeNull());

    // 再次回到远端草稿，测试本地工作区 Remove from list 仍发给本机。
    await enterRemoteDraft();
    const remoteClient = clients[clients.length - 1];
    fireEvent.contextMenu(localHeader());
    fireEvent.click(screen.getByText("Remove from list"));
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "workspace/remove",
        params: { path: "/w" },
      }),
    );
    expect(remoteClient.requests).not.toContainEqual({
      method: "workspace/remove",
      params: { path: "/w" },
    });

    // 侧栏 + 的「添加本地文件夹…」在远端草稿激活时仍选本机目录、发给本机。
    await enterRemoteDraft();
    state.picks = ["/local-new"];
    fireEvent.click(document.querySelector("[data-sidebar-add-workspace]")!);
    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-add-local]")).not.toBeNull(),
    );
    fireEvent.click(document.querySelector("[data-sidebar-add-local]")!);
    await waitFor(() =>
      expect(clients[0].requests).toContainEqual({
        method: "workspace/add",
        params: { path: "/local-new" },
      }),
    );
    expect(remoteClient.requests).not.toContainEqual({
      method: "workspace/add",
      params: { path: "/local-new" },
    });
    await waitFor(() =>
      expect(
        JSON.parse(localStorage.getItem("yi-agent.newThreadDefaults:local") ?? "{}").cwd,
      ).toBe("/local-new"),
    );
  });
});

/**
 * Task 7：设置页联动（RemoteSettings 自动展开新增表单 / 配置模型跳转到指定
 * 服务器目标）。断言落在可观察行为：DOM 锚点、壳命令留痕与远端 client 收到的
 * `model/list`。
 */
describe("App 设置页联动（Task 7）", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
  const REMOTE_PATH = "/srv/app";

  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  it("adding a remote workspace with no servers opens Settings remote tab with the add form", async () => {
    state.remote.enabled = true;
    state.remote.servers = [];
    await ready();

    fireEvent.click(await screen.findByRole("button", { name: /新建会话/ }));
    await screen.findByTestId("workspace-bubble");
    fireEvent.click(screen.getByRole("button", { name: "选择工作区" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "添加远程工作区…" }));

    await waitFor(() =>
      expect(document.querySelector("#settings-tab-remote")?.getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    // autoOpenAddForm：直接展开新增表单，不必再点「新增」。
    expect(await screen.findByLabelText(/显示名/)).toBeTruthy();

    // 关闭设置会清掉跳转状态：再次正常打开时表单不再自动展开。
    fireEvent.click(screen.getByRole("button", { name: "关闭设置" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "设置" })).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    await screen.findByRole("dialog", { name: "设置" });
    await waitFor(() =>
      expect(document.querySelector("#settings-tab-remote")?.getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    expect(screen.queryByLabelText(/显示名/)).toBeNull();
  });

  it("Configure models jumps to the models tab targeted at that remote server", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    state.dataSources["model/list"] = () => ({
      models: [
        {
          name: "m",
          provider: "anthropic",
          api_url: "u",
          model: "m",
          has_key: true,
          api_key_masked: "••••",
        },
      ],
      default_model: "m",
      subagent_model: null,
      subagent_role_models: {},
      effective: null,
    });
    await ready();

    let row: HTMLElement | null = null;
    await waitFor(() => {
      row = document.querySelector(
        `[data-remote-workspace="remote:gpu-1:${REMOTE_PATH}"]`,
      ) as HTMLElement | null;
      expect(row).not.toBeNull();
    });
    fireEvent.click(row!.querySelector("button")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));
    const remoteClient = clients[clients.length - 1];
    const localModelCalls = clients[0].requests.filter((r) => r.method === "model/list").length;

    const addBtn = document.querySelector("[data-sidebar-add-workspace]")!;
    await waitFor(() => expect(addBtn.getAttribute("aria-haspopup")).toBe("menu"));
    fireEvent.click(addBtn);
    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-manage-remote]")).not.toBeNull(),
    );
    fireEvent.click(document.querySelector("[data-sidebar-manage-remote]")!);

    fireEvent.click(await screen.findByRole("button", { name: "配置模型" }));
    await waitFor(() =>
      expect(document.querySelector("#settings-tab-models")?.getAttribute("aria-selected")).toBe(
        "true",
      ),
    );
    await waitFor(() =>
      expect(remoteClient.requests.some((r) => r.method === "model/list")).toBe(true),
    );
    expect(await screen.findByText(/正在为服务器 构建机 \(dev@build-box\) 配置/)).toBeTruthy();
    // 本机 client 没有被误用来读远端目标。
    expect(clients[0].requests.filter((r) => r.method === "model/list").length).toBe(
      localModelCalls,
    );
  });

  it("Add folder in RemoteSettings closes settings and opens the remote dir picker", async () => {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH] }];
    state.dataSources["fs/listDir"] = () => ({
      path: "/srv",
      parent: "/",
      entries: [],
    });
    await ready();

    let row: HTMLElement | null = null;
    await waitFor(() => {
      row = document.querySelector(
        `[data-remote-workspace="remote:gpu-1:${REMOTE_PATH}"]`,
      ) as HTMLElement | null;
      expect(row).not.toBeNull();
    });
    // 先展开远程工作区完成建连，之后「添加文件夹」才会直接弹选择器。
    fireEvent.click(row!.querySelector("button")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() => expect(clients.length).toBeGreaterThan(1));

    const addBtn = document.querySelector("[data-sidebar-add-workspace]")!;
    await waitFor(() => expect(addBtn.getAttribute("aria-haspopup")).toBe("menu"));
    fireEvent.click(addBtn);
    await waitFor(() =>
      expect(document.querySelector("[data-sidebar-manage-remote]")).not.toBeNull(),
    );
    fireEvent.click(document.querySelector("[data-sidebar-manage-remote]")!);
    await waitFor(() => expect(screen.getByRole("dialog", { name: "设置" })).toBeTruthy());

    fireEvent.click(await screen.findByRole("button", { name: "添加文件夹" }));
    // 设置先关闭；否则同 z-50 且先渲染的 RemoteDirPicker 会被设置弹窗完全遮住。
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "设置" })).toBeNull());
    expect(await screen.findByRole("dialog", { name: "选择远端目录" })).toBeTruthy();
  });
});

/**
 * 远端版本管理加固 Task 6：握手期主动感知版本偏斜。
 *
 * 本机 `build/info` 报 0.1.31、远端槽位 `initialize` 的 `serverInfo.version`
 * 报 0.1.29：主内容区顶部出现非阻塞横幅（带两个版本号）；点「升级到本机版本」
 * 先经 `remote_upsert` 把手动版本锁清成 `binary_version: null`（其余字段原样
 * 保留），再 `remote_connect` 重连；「稍后」按 `(slot, remoteVersion)` 记在内
 * 存里，同一个偏斜不再反复打扰。
 */
describe("App remote version skew（Task 6）", () => {
  const GPU = { id: "gpu-1", label: "构建机", host: "dev@build-box" };
  const REMOTE_PATH = "/srv/app";
  const REMOTE_KEY = `remote:gpu-1:${REMOTE_PATH}`;

  async function ready() {
    render(<App />);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
  }

  /** 进远端槽位 `gpu-1` 的草稿：`focusSlot` + `ensureSlotConnected` → 一次握手。 */
  async function enterRemoteSlot() {
    await waitFor(() =>
      expect(document.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)).not.toBeNull(),
    );
    fireEvent.contextMenu(document.querySelector(`[data-remote-workspace="${REMOTE_KEY}"]`)!);
    await waitFor(() => expect(document.querySelector("[data-remote-menu-new]")).not.toBeNull());
    fireEvent.click(document.querySelector("[data-remote-menu-new]")!);
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1"]));
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
  }

  /** 版本偏斜横幅（主内容区顶部，非阻塞、可关闭）。 */
  const skewBanner = () =>
    document.querySelector("[data-remote-version-skew]") as HTMLElement | null;

  function seedSkew() {
    state.remote.enabled = true;
    state.remote.servers = [{ ...GPU, workspaces: [REMOTE_PATH], binary_version: "0.1.29" }];
    state.buildVersion = "0.1.31";
    state.remote.initializeServerInfo = "0.1.29";
  }

  it("shows a non-blocking banner and upgrades by clearing the version lock", async () => {
    seedSkew();
    await ready();
    // 本机槽位没有版本偏斜横幅。
    expect(skewBanner()).toBeNull();

    await enterRemoteSlot();

    await waitFor(() => expect(skewBanner()).not.toBeNull());
    // 文案同时给出远端旧版本与本机版本。
    expect(skewBanner()!.textContent).toContain("0.1.29");
    expect(skewBanner()!.textContent).toContain("0.1.31");
    // 非阻塞：不是模态框，主界面照常可交互。
    expect(screen.queryByRole("dialog")).toBeNull();

    // 「升级到本机版本」：先清手动版本锁，再重连该槽位。用 invoke 的留痕断言顺序
    // （`runtimeNative.calls` 按调用先后记录）。
    fireEvent.click(document.querySelector("[data-remote-version-skew-upgrade]")!);

    await waitFor(() => expect(state.remote.upsertCalls).toHaveLength(1));
    expect(state.remote.upsertCalls[0]).toEqual({
      id: "gpu-1",
      label: "构建机",
      host: "dev@build-box",
      port: null,
      binary_version: null,
    });
    await waitFor(() => expect(state.remote.connectCalls).toEqual(["gpu-1", "gpu-1"]));
    const cmds = runtimeNative.calls.map((c) => c.cmd);
    expect(cmds.lastIndexOf("remote_upsert")).toBeGreaterThanOrEqual(0);
    expect(cmds.lastIndexOf("remote_connect")).toBeGreaterThan(
      cmds.lastIndexOf("remote_upsert"),
    );
  });

  it("remembers the dismissal per (slot, remote version) so the same skew stops nagging", async () => {
    seedSkew();
    await ready();
    await enterRemoteSlot();
    await waitFor(() => expect(skewBanner()).not.toBeNull());

    fireEvent.click(document.querySelector("[data-remote-version-skew-dismiss]")!);
    await waitFor(() => expect(skewBanner()).toBeNull());

    // 切回本机再切回来：同一个 (槽位, 远端版本) 已被记住，横幅不再出现。
    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({
        payload: { slot: "local", threadId: "t1" },
      });
    });
    await waitFor(() => expect(document.querySelector("[data-remote-badge]")).toBeNull());
    expect(skewBanner()).toBeNull();

    act(() => {
      tauriEvents.handlers.get("island://open-thread")!({
        payload: { slot: "gpu-1", threadId: "t1" },
      });
    });
    await waitFor(() =>
      expect(document.querySelector('[data-remote-badge="构建机"]')).not.toBeNull(),
    );
    expect(skewBanner()).toBeNull();
  });
});
