/**
 * 远端环境清单与连接状态的订阅（原 `App.tsx` 内联的一段逻辑）。
 *
 * 三件事：
 * 1. 挂载时拉一次 `remote_list` + `remote_status`（切换器要有初始数据）；
 * 2. 订阅每台服务器的 `app-server://status/<id>`，把真实状态（含安装阶段、
 *    SSH 报错）写进 `statuses`——不订阅就只能显示「上次拉取时」的快照，用户
 *    点「连接」之后状态永远停在旧值；
 * 3. 运行环境开关变化时把两者清零/重拉。
 *
 * 抽出来的原因只有行数：这 100 来行只服务 `EnvironmentSwitcher` 这一个消费者，
 * 与 `App` 其余部分没有任何共享状态。行为逐字保留，包括两处「保住引用稳定」
 * 的比较——那样写是为了打断 effect 的自激循环，换实现就会复发。
 */
import { useCallback, useEffect, useState } from "react";

import type {
  EnvironmentServer,
  StatusEventPayload,
} from "../components/EnvironmentSwitcher";

/**
 * 状态点分档的唯一判据：宿主报告的 `errorCode` 存在时就按「连接失败」画。
 *
 * 为什么不能只看 `status`：主机指纹变更、ssh 认证失败这类错误，宿主会先发
 * `disconnected` 再带一个 `errorCode`（见 `bridge.rs` 的 `status_payload`）。
 * 只读 `status` 的话，一台**连不上**的服务器会被画成「已断开」的灰点，用户
 * 看不出必须去点「信任主机」——这正是验收标准里「不谎报绿灯」的另一面：
 * 也不能把失败画得像正常离线。
 */
function toneOfStatusRow(row: { status: string; errorCode?: string }): string {
  return row.errorCode ? "error" : row.status;
}

/**
 * 清单/状态的「内容相同」判定：为的是**保住引用稳定**。
 *
 * 两者都是 `useEffect` 的依赖（订阅 effect 依赖 `servers`），而且刷新由挂载时
 * 触发。如果每次刷新都无条件换新对象，effect 会自己把自己重新触发一遍，形成
 * 无限刷新——单看界面还正常，代价是测试里任何「等一个 promise 落定」的断言
 * 永远等不到。比较用业务字段而非 `===`：服务端返回的是新对象。
 */
function sameServers(a: EnvironmentServer[], b: EnvironmentServer[]): boolean {
  if (a.length !== b.length) return false;
  return a.every(
    (x, i) => x.id === b[i].id && x.label === b[i].label && x.host === b[i].host,
  );
}

function sameStatuses(
  a: Record<string, string>,
  b: Record<string, string>,
): boolean {
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((k) => a[k] === b[k]);
}

/**
 * 一台服务器的状态行：`remote_status` 与 `app-server://status/<id>` 事件共同
 * 描述的形状（`status` 是连接档，`stage` 仅安装中有意义，`errorCode` 是可机读
 * 的失败分类）。
 *
 * 导出给 `unifiedWorkspace` 等消费方共用；`useRemoteEnvironments` 当前仍以
 * 状态串保存（统一工作区落地时再改为本结构）。
 */
export interface StatusRow {
  status: string;
  stage?: string | null;
  lastError?: string | null;
  errorCode?: string | null;
}

export interface RemoteEnvironmentsState {
  /** 运行环境总闸；`null` = 还没读到。 */
  enabled: boolean | null;
  servers: EnvironmentServer[];
  /** 服务器 id → 状态档（`connected` / `disconnected` / `error` / 安装阶段…）。 */
  statuses: Record<string, string>;
  /** 手动重拉一次清单与状态（设置页开关变化后调用）。 */
  refresh: () => Promise<void>;
}

export function useRemoteEnvironments(): RemoteEnvironmentsState {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [servers, setServers] = useState<EnvironmentServer[]>([]);
  const [statuses, setStatuses] = useState<Record<string, string>>({});

  /**
   * 重新拉一次环境清单与各槽位状态。
   *
   * 两个来源：`remote_list`（配置里的服务器）与 `remote_status`（内存里的真实
   * 连接状态）。**失败一律保留旧值**：设置页短暂读不到不该把切换器清空，那会
   * 让用户正在看的服务器凭空消失一次。闸门关着时两者都归零——切换器整块消失
   * 才是「远端没开」的正确表达。
   */
  const refresh = useCallback(async () => {
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const on = await invoke<boolean>("remote_enabled");
      setEnabled(on);
      if (!on) {
        // 同样要保引用：`[]` / `{}` 每次都是新对象，而这个函数会被下面那个以
        // `servers` 为依赖的订阅 effect 调用——无条件换新引用就是
        // 「刷新 → 依赖变 → 再刷新」的自激循环。
        setServers((prev) => (prev.length === 0 ? prev : []));
        setStatuses((prev) => (Object.keys(prev).length === 0 ? prev : {}));
        return;
      }
      const listed = await invoke<{
        enabled: boolean;
        servers: EnvironmentServer[];
      }>("remote_list");
      // **只在内容真的变了才换新数组**。这份清单是下面订阅 effect 的依赖：
      // 每次刷新都 `set([...])` 一个新引用，effect 就会「重跑 → 再刷新 → 再换
      // 引用」无限循环（表现为某个等 promise 的用例永不落定、整个文件超时）。
      // 按 id+label+host 比较，语义上「服务器配置没变」就保持引用稳定。
      const nextServers = listed.servers ?? [];
      setServers((prev) =>
        sameServers(prev, nextServers) ? prev : nextServers,
      );
      const state = await invoke<{
        slots: Record<string, { status: string; errorCode?: string }>;
      }>("remote_status");
      const next: Record<string, string> = {};
      for (const [id, row] of Object.entries(state.slots ?? {})) {
        next[id] = toneOfStatusRow(row);
      }
      setStatuses((prev) => (sameStatuses(prev, next) ? prev : next));
    } catch {
      // `remote_list` 在闸门关时也返回 `{enabled:false}`，走到这里说明是宿主
      // 层面的失败（IPC 断了）。保留旧值。
    }
  }, []);

  /**
   * 环境清单与连接状态的订阅。
   *
   * 监听器只为**当前已配置的服务器**注册：不按 id 建通配监听（Tauri 的事件名
   * 必须逐条 listen），也不为不存在的服务器留监听。
   */
  useEffect(() => {
    let disposed = false;
    let stops: Array<() => void> = [];
    void (async () => {
      await refresh();
      if (disposed) return;
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const registered: Array<() => void> = [];
        for (const server of servers) {
          const stop = await listen<StatusEventPayload>(
            `app-server://status/${server.id}`,
            (event: { payload?: StatusEventPayload }) => {
              const payload = event.payload;
              const state = payload?.state;
              if (typeof state !== "string") return;
              setStatuses((prev) => ({
                ...prev,
                [server.id]: toneOfStatusRow({
                  status: state,
                  errorCode: payload?.errorCode,
                }),
              }));
            },
          );
          if (disposed) {
            stop();
            return;
          }
          registered.push(stop);
        }
        stops = registered;
      } catch {
        // 纯 web / vitest 环境没有 Tauri 事件：状态保持上次拉取的快照即可。
      }
    })();
    return () => {
      disposed = true;
      for (const stop of stops) stop();
    };
  }, [refresh, servers]);

  return { enabled, servers, statuses, refresh };
}
