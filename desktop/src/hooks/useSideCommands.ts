/**
 * 旁问（side conversation）的命令与开关动作（原 `App.tsx` 内联的四个函数）。
 *
 * 四个函数只共享 `sideSessionRef` 与 `setSideNotice`，与主会话逻辑没有其它交集；
 * 抽成 hook 后 `App` 只剩一次调用。行为逐字搬移，包括「主视图里 `/back` 必须
 * 说一句」这类容易被误删的反馈。
 */
import { useRef } from "react";

import type { TranslateFn } from "../lib/i18n";
import type { SideCommand } from "../lib/sideCommands";
import type { UseSideSession } from "./useSideSession";

export interface UseSideCommandsDeps {
  /** 旁问会话（`App` 里每帧刷新 `.current` 的那个 ref）。 */
  sideSessionRef: { current: UseSideSession };
  setSideNotice: (text: string | null) => void;
  setCurrentError: (message: string) => void;
  tr: TranslateFn;
  /**
   * 打开/聚焦右侧工作区的 `side_chat` 标签（并展开右侧栏）。
   *
   * 桌面端侧边聊天不再与详情栏互斥（标签即会话）：`/side`、划词提问与启动器
   * 卡片都把右栏拨到 `side_chat` 标签上，已有旁问时再次 `/side` 也走这里。
   */
  openSideTab?: () => void;
}

export interface SideCommandApi {
  runSideCommand: (command: SideCommand) => Promise<boolean>;
}

export function useSideCommands({
  sideSessionRef,
  setSideNotice,
  setCurrentError,
  tr,
  openSideTab,
}: UseSideCommandsDeps): SideCommandApi {
  // 每帧取最新实现，避免下面的闭包冻结在首帧（与 `App` 原写法同构：它们每次
  // 渲染都重建，被调用时读到的就是当帧的 ref）。
  const depsRef = useRef({ setSideNotice, setCurrentError, tr, openSideTab });
  depsRef.current = { setSideNotice, setCurrentError, tr, openSideTab };

  /**
   * 旁支作用域内的状态命令。
   *
   * 两条都不读父会话：`/usage` 只算旁支自己那一份；`/config` 在新契约里没有
   * 独立读取入口（旁问固定用创建时的配置），只给一句说明。读父的实现会让用户
   * 以为父的模型/费用就是旁支的。
   */
  const runSideScopedSlash = (name: string, args: string | null): void => {
    const { setSideNotice: notice, tr: translate } = depsRef.current;
    const a = sideSessionRef.current.active;
    if (a === null) return;
    if (name === "help") {
      // 文案必须把**后果**写在前面：`/back` 与 `/side-close` 都会停止回答并
      // 丢弃本次旁问（spec §6.1），没有「返回但保留」这条路。
      notice(
        translate("app.side.help") +
          (args ? translate("app.side.helpArgSuffix", { command: args }) : ""),
      );
      return;
    }
    if (name === "config") {
      notice(translate("app.side.config"));
      return;
    }
    if (name === "usage") {
      const totals = a.usage.total;
      notice(
        translate("app.side.usage", {
          input: totals.input,
          output: totals.output,
          cacheCreation: totals.cache_creation,
          cacheRead: totals.cache_read,
          reasoning: totals.reasoning,
        }) +
          (a.usage.complete
            ? translate("app.side.usageComplete")
            : translate("app.side.usageInProgress")),
      );
    }
  };

  /**
   * 关闭旁问（`/side-close` 与返回按钮共用）。
   *
   * 单活模型里关闭就是退出即销毁：`closeSide()` 立刻退回主视图并异步发
   * `side/close`，不设重入屏障。主视图也能关后台旁问。
   */
  const beginSideClose = (): void => {
    const { setSideNotice: notice, tr: translate } = depsRef.current;
    if (sideSessionRef.current.active === null) {
      notice(translate("app.side.noneOpen"));
      return;
    }
    sideSessionRef.current.closeSide("command");
  };

  /**
   * 打开当前连接上的旁问（可带首问）。
   *
   * `parentId` 由 hook 自己按「发起那一刻」捕获，迟到回包由 `navRev` 比对丢弃，
   * 所以这里不需要再定格一次。
   */
  const openSide = async (question: string): Promise<boolean> => {
    // 展开右侧栏并把标签拨到 `side_chat`（标签即会话）——侧边聊天不再与
    // 详情栏互斥，这里只负责让用户看到它。
    depsRef.current.openSideTab?.();
    // open 阶段失败时 hook 把原因记在自己的 `error` 上，它在渲染期即被读到；
    // 无需额外的全局 tick。
    return await sideSessionRef.current.open(question);
  };

  /**
   * 执行一条旁支命令。
   *
   * 返回 `false` 表示「没执行」（能力不足、没有连接等），输入框据此保留草稿。
   * **所有分支都在这里落地**，`MessageInput` 只管把决定交过来——它不该知道
   * 旁支怎么开、怎么关。
   */
  const runSideCommand = async (command: SideCommand): Promise<boolean> => {
    const { setSideNotice: notice, setCurrentError: fail, tr: translate } =
      depsRef.current;
    switch (command.kind) {
      case "invalid":
        fail(command.message);
        return false;
      case "command":
        // help/config/usage：走旁支作用域的实现，绝不溜回父会话的
        // `onSlashCommand`（那会读到父的配置与父的用量）。
        runSideScopedSlash(command.name, command.args);
        return true;
      case "back":
        // 主视图里 `/back` 是空操作，但**必须说一句**：否则用户敲了之后既没
        // 换视图也没有反馈，会以为没生效。
        if (sideSessionRef.current.active === null) {
          notice(translate("app.side.alreadyMain"));
        } else {
          sideSessionRef.current.closeSide("back");
        }
        return true;
      case "close":
        beginSideClose();
        return true;
      case "open":
        // 旁问已存在时再次 `/side`（无首问）：`open` 本身是幂等空操作，但右栏
        // 可能被收着或停在别的标签上——把用户带回 `side_chat` 标签。此时直接
        // 返回 `true`（命令已受理）：`open("")` 只会返回 `false`（已有 `active`），
        // 留着的话输入框里的 `/side` 文本不会被清掉，还会重复调用 `openSideTab`。
        if (sideSessionRef.current.active !== null && command.question === "") {
          depsRef.current.openSideTab?.();
          return true;
        }
        return await openSide(command.question);
    }
  };

  return { runSideCommand };
}
