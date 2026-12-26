/**
 * The desktop slash-command catalog — the single source of truth for the popup,
 * the `/help` output, and `App`'s dispatch.
 *
 * Mirrors the "local" subset of the TUI's catalog
 * (`yi-agent-rs/crates/yi-agent/src/tui/slash.rs`). The TUI's 21 daemon-backed
 * commands (`/agents`, `/pause`, …) are deliberately absent: they reach the
 * daemon over a Unix socket, which the frontend never touches.
 */

import { t } from "./i18n";

export interface SlashCommandSpec {
  name: string;
  description: string;
  usage: string | null;
  needsArg: boolean;
  /** Explicit allowlist: new commands are not safe during a turn by default. */
  availableDuringTurn: boolean;
}

/**
 * `/persistent` 的实验开关门控（`persistent_mode`）。
 *
 * 只在开关开启（宿主 state 为 `true`）时，`/persistent` 才出现在补全弹窗与
 * `/help` 目录里；关着时与其它命令逻辑无关，只影响这两处**展示**。命令本身
 * 是否受理由 `useComposerActions` 的 `case "persistent"` 判定（会给出明确提示）。
 *
 * 默认 `true`：模块加载时的兼容导出 {@link SLASH_COMMANDS} / {@link HELP_GROUPS}
 * 与既有单测期望的是**完整目录**；真正运行时由 `App` 在拿到 `flags/list` 后
 * 调 {@link setSlashPersistentEnabled} 按权威值对齐（`null` = 未读到 → 关）。
 */
let persistentEnabled = true;
const persistentListeners = new Set<() => void>();

/** 设置 `/persistent` 是否可见（供 `App` 在 flag 变化时调用）。值没变不通知。 */
export function setSlashPersistentEnabled(enabled: boolean): void {
  if (persistentEnabled === enabled) return;
  persistentEnabled = enabled;
  for (const fn of [...persistentListeners]) fn();
}

/** 当前门控值，供 `useSyncExternalStore` 读快照。 */
export function getSlashPersistentEnabled(): boolean {
  return persistentEnabled;
}

/** 订阅门控变化，供组件在开关翻转后重渲染（`MessageInput` / `HelpCard`）。 */
export function subscribeSlashPersistentEnabled(fn: () => void): () => void {
  persistentListeners.add(fn);
  return () => {
    persistentListeners.delete(fn);
  };
}

/** 受实验开关 `persistent_mode` 门控的命令名。 */
const PERSISTENT_COMMAND = "persistent";

/** 完整命令目录（含受门控的 `/persistent`），按当前 locale 取描述。 */
function fullCatalog(): SlashCommandSpec[] {
  return [
    { name: "clear", description: t("common.slash.clear"), usage: null, needsArg: false, availableDuringTurn: false },
    { name: "compact", description: t("common.slash.compact"), usage: null, needsArg: false, availableDuringTurn: false },
    { name: "fork", description: t("common.slash.fork"), usage: "[message]", needsArg: false, availableDuringTurn: false },
    // 长跑持久模式：按会话临时开关，不写全局默认、不跨会话继承（spec §3.5.1）。
    // 回合中允许切换，所以 `availableDuringTurn: true`。
    { name: PERSISTENT_COMMAND, description: t("common.slash.persistent"), usage: t("common.slash.persistentUsage"), needsArg: false, availableDuringTurn: true },
    { name: "config", description: t("common.slash.config"), usage: null, needsArg: false, availableDuringTurn: true },
    { name: "usage", description: t("common.slash.usage"), usage: null, needsArg: false, availableDuringTurn: true },
    // `/context` 是纯只读快照：turn 运行中也能立刻查看（spec §5.1 / §7）。
    { name: "context", description: t("common.slash.context"), usage: null, needsArg: false, availableDuringTurn: true },
    { name: "help", description: t("common.slash.help"), usage: "[command]", needsArg: false, availableDuringTurn: true },
    // 旁支命令。`side` 是规范名，`btw` 是别名（见 `SLASH_ALIASES`）：两者语义完全
    // 相同，但**只有规范名进目录**——别名也进目录的话，帮助与补全里会出现两条
    // 一模一样的「打开旁问」，用户没法判断该记哪个。
    { name: "side", description: t("common.slash.side"), usage: t("common.slash.sideUsage"), needsArg: false, availableDuringTurn: true },
    { name: "back", description: t("common.slash.back"), usage: null, needsArg: false, availableDuringTurn: true },
    { name: "side-close", description: t("common.slash.sideClose"), usage: null, needsArg: false, availableDuringTurn: true },
  ];
}

/**
 * 命令目录，每次调用按**当前 locale** 取描述（`name` / `usage` 是协议，不翻译）。
 *
 * 组件在 render 里调用它即可随语言切换即时更新；{@link SLASH_COMMANDS} 是兼容
 * 导出，只在模块加载时求值。`persistent_mode` 开关关闭时 `/persistent` 被滤掉。
 */
export function getSlashCommands(): SlashCommandSpec[] {
  const all = fullCatalog();
  if (persistentEnabled) return all;
  return all.filter((c) => c.name !== PERSISTENT_COMMAND);
}

/** 兼容导出：模块加载时的目录。渲染路径请改用 {@link getSlashCommands}。 */
export const SLASH_COMMANDS: SlashCommandSpec[] = getSlashCommands();

/**
 * 命令别名 → 规范名。
 *
 * `btw`（by the way）是用户更自然的说法，也是最容易在别处被抄进文档的一个。
 * 搜索与补全都通过这张表把别名映射回规范名，于是「键入 /btw」能命中，
 * 「/help 的列表」里却只有 `/side` 一条。
 */
export const SLASH_ALIASES: Record<string, string> = { btw: "side" };

/** 把别名折回规范名；不是别名则原样返回。 */
export function canonicalCommandName(name: string): string {
  return SLASH_ALIASES[name] ?? name;
}

/**
 * `/help` 卡片的分组——纯呈现层，不改变 `SLASH_COMMANDS` 的顺序（Popup 的顺序
 * 由它自己钉死）。
 *
 * 一致性由测试保证：拍平后必须恰好等于命令目录（不重、不漏、同序）。新增命令
 * 却忘了分组时，`slash.test.ts` 直接红。
 */
export function getHelpGroups(): { title: string; commands: string[] }[] {
  const session = ["clear", "compact", "fork"];
  if (persistentEnabled) session.push(PERSISTENT_COMMAND);
  return [
    { title: t("common.slash.group.session"), commands: session },
    { title: t("common.slash.group.side"), commands: ["side", "back", "side-close"] },
    { title: t("common.slash.group.status"), commands: ["config", "usage", "context"] },
    { title: t("common.slash.group.help"), commands: ["help"] },
  ];
}

/** 兼容导出：模块加载时的分组标题。渲染路径请改用 {@link getHelpGroups}。 */
export const HELP_GROUPS: { title: string; commands: string[] }[] = getHelpGroups();

/**
 * Prefix filter, matching the TUI's `CommandPopup::filter` (not fuzzy).
 *
 * 别名也参与前缀匹配，但命中的是**规范名那一条**：`/btw` 在候选里显示
 * `side`，执行时也走 `side`。候选集里因此不会出现同一功能的两行。
 */
export function filterCommands(prefix: string): SlashCommandSpec[] {
  const p = prefix.trim();
  const commands = getSlashCommands();
  if (p === "") return commands;
  const canonical = canonicalCommandName(p);
  return commands.filter(
    (c) => c.name.startsWith(canonical) || c.name.startsWith(p),
  );
}

export type ParsedSlashInput =
  | { kind: "command"; name: string; args: string | null }
  | { kind: "path" }
  | { kind: "none" };

/**
 * Classify input that starts with `/`.
 *
 * A first token containing two or more slashes is an absolute path and belongs
 * to the agent, not the command popup — the same rule the TUI applies (see its
 * `submit_` / `unknown_slash_command_shows_error` tests): `/tmp` is a command
 * attempt, `/Users/me/src` is a path.
 */
export function parseSlashInput(text: string): ParsedSlashInput {
  const trimmed = text.trim();
  if (!trimmed.startsWith("/")) return { kind: "none" };
  const firstSpace = trimmed.search(/\s/);
  const firstToken = firstSpace === -1 ? trimmed : trimmed.slice(0, firstSpace);
  const slashes = [...firstToken].filter((ch) => ch === "/").length;
  if (slashes >= 2) return { kind: "path" };
  const name = firstToken.slice(1);
  if (name === "") return { kind: "none" };
  const rest = firstSpace === -1 ? "" : trimmed.slice(firstSpace).trim();
  return { kind: "command", name, args: rest === "" ? null : rest };
}

/** Unknown commands are never implicitly allowed to mutate an active turn. */
export function canRunSlashDuringTurn(name: string): boolean {
  const canonical = canonicalCommandName(name);
  // 用**完整**目录判策略，不用被实验开关过滤后的视图：`/persistent` 的
  // 「回合中可切换」是命令自身的属性，与当前开关是否开启无关。否则开关关着时
  // 运行中输入 `/persistent` 会先撞上「请等待当前任务结束」，而不是「需先在设置
  // 中开启」这条真正该给的提示。
  return fullCatalog().some((c) => c.name === canonical && c.availableDuringTurn);
}
