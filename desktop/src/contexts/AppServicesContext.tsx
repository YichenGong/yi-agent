import {
  createContext,
  useContext,
  type ReactElement,
  type ReactNode,
} from "react";

import type { ClientRegistry } from "../lib/clientRegistry";
import type { KanbanSettingsCall } from "../lib/kanbanSettings";
import type { McpCall } from "../lib/mcp";
import type { RpcClient } from "../lib/rpc";
import type { RuntimeSettingsCall } from "../lib/runtimeSettings";
import type { SkillsCall } from "../lib/skills";
import type { SubagentRailStore } from "../lib/subagents";
import type { ThreadStore } from "../lib/threadStore";
import type { ImageReadCall } from "../lib/useImageData";
import type { WebSearchCall } from "../lib/websearch";
import type { FlagsCall } from "../components/SettingsFlagsTab";
// 规格里叫 `ModelCall`，仓库里同形状的类型定义在「模型」Tab 旁（`SettingsModelsTab`
// 的 `ModelsCall`）。按「从实际定义文件导入精确类型」的要求别名过来，字段名仍沿用
// 规格里的 `modelCall`。
import type { ModelsCall as ModelCall } from "../components/SettingsModelsTab";
import type { RemoteCall } from "../components/SettingsRemoteTab";
import type { RemoteInvoke } from "../RemoteSettings";

/**
 * 「运行参数」面板的失效订阅接缝。
 *
 * 规格点名了 `RuntimeSettingsSubscribe` 却没有任何文件定义它：此前的唯一出处是
 * `SettingsDialog` 的 props 内联签名。第一次被多个模块共用（Context 与面板都要
 * 说同一个形状）就是它该有名字的时候，故类型落在这里。
 */
export type RuntimeSettingsSubscribe = (listener: () => void) => () => void;

/**
 * 全应用共享的「能力句柄」集合：RPC 接缝、宿主调用、核心 store 与注册表。
 *
 * **只放稳定引用**——函数、可变 store、注册表。高频变化的渲染数据一律不进这里：
 * Context value 一换身份，全部消费方都会级联重渲染，那正是这份上下文要避免的。
 * 也正因如此，`App.tsx` 用一个 `useMemo(..., [])` 的对象提供它，代理函数各自
 * 通过 ref 转发到最新实现，value 身份恒定。
 */
export interface AppServices {
  /** 按会话隔离的客户端状态机（会话内容、审批、草稿、同步态）。 */
  store: ThreadStore;
  /** 子 agent 暂留区（`agent/children/updated` 折叠后的每会话一份）。 */
  railStore: SubagentRailStore;
  /** 按环境槽位持有 RPC 客户端；远端项目让「单客户端」不再成立。 */
  registry: ClientRegistry<RpcClient>;
  /** 取当前活动槽位的客户端；未连接即 null。 */
  rpc: () => RpcClient | null;
  /** 取**本机**槽位的客户端：全局偏好只写本机。 */
  localRpc: () => RpcClient | null;
  /** 「远程访问」Tab 的 RPC 接缝。 */
  remoteCall: RemoteCall;
  /** 宿主 IPC 接缝（走 Tauri 命令而非 RPC）。 */
  hostInvoke: RemoteInvoke;
  /** 「模型」Tab 的 RPC 接缝。 */
  modelCall: ModelCall;
  /** 「技能」Tab 的 RPC 接缝。 */
  skillsCall: SkillsCall;
  /** 「MCP」Tab 的 RPC 接缝。 */
  mcpCall: McpCall;
  /** 「网页搜索」Tab 的 RPC 接缝。 */
  websearchCall: WebSearchCall;
  /** 「运行参数」Tab 的 RPC 接缝。 */
  runtimeSettingsCall: RuntimeSettingsCall;
  /** 「运行参数」Tab 的失效订阅接缝。 */
  runtimeSettingsSubscribe: RuntimeSettingsSubscribe;
  /** 「看板」设置页的 RPC 接缝。 */
  kanbanSettingsCall: KanbanSettingsCall;
  /** 「实验功能」Tab 的 RPC 接缝。 */
  flagsCall: FlagsCall;
  /** 图片分片读取接缝（`image/read`）。 */
  imageCall: ImageReadCall;
  /**
   * 按需取回一条被截断的 toolCall 的全文（`thread/readItem`）。
   *
   * 规格写作 `(threadId, callId) => Promise<TranscriptItem | null>`，但仓库里既
   * 没有 `TranscriptItem`，真实实现也以「当前会话 + item id」为参数、原地替换该
   * 条目（`ChatView` 的 `onLoadFullItem` 正是 `(itemId) => Promise<void>`）。
   * 以真实签名落地：写成规格的形状会逼出一个仓库不存在的类型和一层无意义的适配。
   */
  loadFullToolItem: (itemId: string) => Promise<void>;
}

/**
 * `null` 是「没有 Provider」，而不是「服务什么都没提供」——两者对消费方的含义
 * 截然不同，故用一个可判别的默认值，而不是一份空实现。
 */
const AppServicesContext = createContext<AppServices | null>(null);

export function AppServicesProvider({
  value,
  children,
}: {
  value: AppServices;
  children: ReactNode;
}): ReactElement {
  return (
    <AppServicesContext.Provider value={value}>{children}</AppServicesContext.Provider>
  );
}

/**
 * 取共享服务。**缺 Provider 即抛错**：漏装 Provider 是一处接线错误，静默降级成
 * 一份空实现只会让用户看到「点了没反应」，排查要横跨整个组件树。
 */
export function useAppServices(): AppServices {
  const services = useContext(AppServicesContext);
  if (services === null) {
    throw new Error(
      "useAppServices must be used inside an <AppServicesProvider>; " +
        "wrap the tree (or use useOptionalAppServices when a provider is optional).",
    );
  }
  return services;
}

/**
 * 取共享服务，**没有 Provider 时返回 `null`**。
 *
 * 供那些既要能在正式树里用 Context、又要能脱离 App 单独渲染的组件（面板的单元
 * 测试就是这种）：它们可以把显式 prop 当作覆盖，缺省再回落到这里。
 */
export function useOptionalAppServices(): AppServices | null {
  return useContext(AppServicesContext);
}
