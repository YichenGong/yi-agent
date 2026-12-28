/**
 * 旁支命令的解析与「这条输入该做什么」的唯一判定（spec §4.1、§9.3）。
 *
 * 为什么要把判定收成一个纯函数：运行中能不能发、发去哪，是一条**行为约束**，
 * 不是一种显示习惯。手机主会话运行中现在允许带内容的插话（走 `turn/interject`），
 * 但空输入仍只给 Stop；旁支运行中则始终只给 Stop。这些规则一旦散落在「输入框的
 * disabled」「handleSendClick 的早退」「runSlash 的守卫」三处，就会长出第四个
 * 入口把某一条绕过去——而这恰恰是旁支引入时最容易犯的错（旁支需要一个例外，
 * 最省事的做法是在每个检查点各开一个口子）。所以：所有入口都问同一个
 * `sideInputPolicy`。
 *
 * 三个视图维度的含义：
 * - `view`：当前在看主会话还是旁支。旁支里输入的文字属于旁支。
 * - `running`：**当前视图**的轮次是否在跑（旁支里就是旁支自己）。
 * - `canControl`：本设备是 `Control` 及以上。`Observe` 只能看。
 */

import { parseSlashInput } from "./slash";
import { t } from "./i18n";

/**
 * 一条要执行的命令。
 *
 * 前四种是旁支自己的命令；`command` 是旁支里仍然允许的**状态类**普通命令
 * （`/help`、`/config`、`/usage`）。后者不是旁支专有的，但它必须在旁支作用域
 * 里执行（`/config` 读旁支固定的脱敏配置、`/usage` 只统计旁支），所以同样
 * 由这里分类、而不是溜回父会话的 runSlash。
 *
 * `invalid` 只带给人看的一句话，不带动作。
 */
export type SideCommand =
  | { kind: "open"; question: string }
  | { kind: "back" }
  | { kind: "close" }
  | { kind: "command"; name: string; args: string | null }
  | { kind: "invalid"; message: string };

/**
 * 一条输入的最终动作。
 *
 * - `sendMain`：作为普通消息发给父会话。
 * - `sendSide`：发给旁支。
 * - `executeSideCommand`：执行 `side`/`btw`/`back`/`side-close`。
 * - `stop`：显示 Stop（旁支跑着的时候；主视图跑着且无有效输入，或手机主视图跑着
 *   但带待发附件——运行中不允许带附件插话，不能把唯一的 Stop 换成必失败的 Send）。
 * - `blocked`：不执行、不清稿，只给出 `reason`。
 */
export type SideInputAction =
  | "sendMain"
  | "sendSide"
  | "executeSideCommand"
  | "stop"
  | "blocked";

export interface SideInputPolicyInput {
  platform: "desktop" | "mobile";
  view: "main" | "side";
  running: boolean;
  attachmentCount: number;
  text: string;
  /** 该宿主是否声明了 `side_conversation_v2`（4 RPC + 3 定向通知）。 */
  supported: boolean;
  /** 本设备能不能下发 Control 类操作（Observe 不能）。 */
  canControl: boolean;
}

export interface SideInputDecision {
  action: SideInputAction;
  reason?: string;
  /** 仅 `executeSideCommand` 有值。 */
  command?: SideCommand;
}

/**
 * 解析以 `/side`、`/btw` 打头的输入。
 *
 * 三个细节都是刻意的：
 *
 * 1. **首个 token 必须精确相等**。`/sidebar` 不是 `/side`，别名也不做前缀匹配
 *    ——它会被当成未知命令（或一条发给模型的普通文本），绝不会悄悄打开旁支。
 * 2. **问题正文只 trim 命令边界**。`/btw   why?  ` 的正文是 `why?`，但如果用户
 *    在问题里写了 `  a  b  ` 这种内部空白，原样保留：那是他要发给模型的内容，
 *    不是命令的一部分。
 * 3. 不带问题也是合法的（打开一个空旁支）。`/side` 与 `/side ` 等价。
 */
export function parseSideCommand(input: string): SideCommand | null {
  const trimmed = input.trimStart();
  if (!trimmed.startsWith("/")) return null;
  // 首 token 里出现两个以上斜杠 = 绝对路径，交给模型。与 `parseSlashInput`
  // 同一条规则：`/side/foo` 是路径，不是「打开旁问并问 foo」。
  const firstSpace = trimmed.search(/\s/);
  const firstToken = firstSpace === -1 ? trimmed : trimmed.slice(0, firstSpace);
  if ([...firstToken].filter((ch) => ch === "/").length >= 2) return null;
  const match = /^\/([^\s/]+)([\s\S]*)$/.exec(trimmed);
  if (!match) return null;
  const name = match[1];
  const rest = match[2];
  switch (name) {
    case "side":
    case "btw":
      return { kind: "open", question: rest.trim() };
    case "back":
      // `/back` 带参数是笔误，不是「回主会话并说点什么」：明确拒绝比静默忽略
      // 更安全——静默忽略会让用户以为自己的话发出去了。
      return rest.trim() === ""
        ? { kind: "back" }
        : { kind: "invalid", message: t("common.slash.noArgs", { command: "/back" }) };
    case "side-close":
      return rest.trim() === ""
        ? { kind: "close" }
        : { kind: "invalid", message: t("common.slash.noArgs", { command: "/side-close" }) };
    default:
      return null;
  }
}

/** 旁支里允许执行的非旁支命令（其余一律保留输入并拒绝）。 */
const SIDE_SAFE_COMMANDS = new Set(["help", "config", "usage", "context"]);

/**
 * 判定这条输入该做什么。**所有入口都必须走这里**。
 */
export function sideInputPolicy(input: SideInputPolicyInput): SideInputDecision {
  const sideCommand = parseSideCommand(input.text);
  const slash = sideCommand === null ? parseSlashInput(input.text) : null;
  const isCommand = sideCommand !== null || (slash !== null && slash.kind === "command");

  if (isCommand && input.attachmentCount > 0) {
    // 命令带附件没有意义，而「静默把附件丢掉」会让用户以为发出去了。
    return { action: "blocked", reason: t("common.side.blocked.attachments") };
  }

  if (sideCommand !== null) return validateSideCommand(sideCommand, input);

  if (slash !== null && slash.kind === "command" && input.view === "side") {
    // 旁支里只留状态类命令。clear/compact/fork/模型切换这些会改父会话或
    // 重建上下文，静默执行是最糟的结果；保留输入、明确拒绝。
    if (!SIDE_SAFE_COMMANDS.has(slash.name)) {
      return {
        action: "blocked",
        reason: t("common.side.blocked.commandInSide", { command: slash.name }),
      };
    }
    return {
      action: "executeSideCommand",
      command: { kind: "command", name: slash.name, args: slash.args },
    };
  }

  if (input.view === "side") {
    // 旁支运行中可编辑，但按钮是它自己的 Stop。
    return { action: input.running ? "stop" : "sendSide" };
  }
  if (input.running) {
    if (input.platform === "mobile") {
      // 手机主视图运行中：无有效文字或存在待发附件时保留 Stop。
      // 运行中不允许带附件插话（插话只支持纯文本），若把唯一的 Stop 换成 Send，
      // 点击只会被上层拒绝并保留附件——用户反而失去停止入口。
      if (input.attachmentCount > 0 || input.text.trim() === "") {
        return { action: "stop" };
      }
    } else if (input.text.trim() === "" && input.attachmentCount === 0) {
      // 桌面主视图运行中：没有有效输入（空或纯空格且无附件）时显示 Stop；
      // 一旦有文字或附件就切换为发送——上层按既有 `turn/interject` 投递。
      return { action: "stop" };
    }
  }
  return { action: "sendMain" };
}

/**
 * 旁支命令本身的校验。
 *
 * 与普通命令的区别：`open` 在宿主不支持 / Observe 时是**明确不可用**，不是
 * 「静默不执行」——用户点了没反应会以为程序坏了，而这里应当回一句为什么。
 */
function validateSideCommand(
  command: SideCommand,
  input: SideInputPolicyInput,
): SideInputDecision {
  switch (command.kind) {
    case "invalid":
      return { action: "blocked", reason: command.message };
    case "command":
      // 已在调用方按白名单筛过；这里只把它原样交给作用域内执行。
      return { action: "executeSideCommand", command };
    case "back":
      // 返回永远可用：它不改变任何服务端状态，所以能力、权限、连接态、同步态
      // 都不该拦住它。Creating 中也要能撤销「完成后进入」的意图（spec §4.2）。
      // 主视图里执行它等于空操作，由调用方给一句「已在主会话」。
      return { action: "executeSideCommand", command };
    case "close":
      // 关闭需要 Control：它改变服务端状态。但**不**要求当前就在旁支视图里
      // ——主视图也应能关掉后台旁问（spec §4.2「不能因未在旁问视图而简单拒绝」）。
      if (!input.canControl) {
        return { action: "blocked", reason: t("common.side.blocked.readonlyClose") };
      }
      return { action: "executeSideCommand", command };
    case "open":
      if (!input.supported) {
        return { action: "blocked", reason: t("common.side.blocked.unsupported") };
      }
      if (input.view === "side") {
        // 不嵌套：转成主输入会把用户的话发到父会话上，那是更糟的误解。
        return { action: "blocked", reason: t("common.side.blocked.nested") };
      }
      if (!input.canControl) {
        // 单活模型删掉了 Observe 旁观入口：只读设备不能发起旁问，连「查看已有」
        // 也没有了（服务端定向通知只发给 owner 连接，旁支不再有多端旁观）。
        return { action: "blocked", reason: t("common.side.blocked.readonlyOpen") };
      }
      // 父会话跑着也能开旁支——这正是它存在的理由。手机运行中的 Stop 会在
      // 「空文本或带待发附件」时占位，所以显式命令在这里仍先被识别为命令并直接执行，
      // 而不是被当成普通文字发出去（spec §9.3「精确例外」）。
      return { action: "executeSideCommand", command };
  }
}

/**
 * 把 `side/closed` 的稳定原因串翻成一句人能读的说明（spec §6.1）。
 *
 * 原因串由运行时 `CloseReason::as_str()` 产生，是契约的一部分；这里只做展示。
 * 未知串按原文回显——比编一句「旁问已关闭」更接近事实，也让新增原因在升级
 * 前端之前仍可读。
 */
export function describeCloseReason(reason: string): string {
  switch (reason) {
    case "user_closed":
      return t("common.side.closed.userClosed");
    case "expired":
      return t("common.side.closed.expired");
    case "parent_cleared":
      return t("common.side.closed.parentCleared");
    case "parent_deleted":
      return t("common.side.closed.parentDeleted");
    case "host_shutdown":
      return t("common.side.closed.hostShutdown");
    case "client_disconnected":
      return t("common.side.closed.clientDisconnected");
    case "feature_disabled":
      return t("common.side.closed.featureDisabled");
    case "resource_lost":
      return t("common.side.closed.resourceLost");
    default:
      return t("common.side.closed.unknown", { reason });
  }
}
