/**
 * The desktop slash-command catalog — the single source of truth for the popup,
 * the `/help` output, and `App`'s dispatch.
 *
 * Mirrors the "local" subset of the TUI's catalog
 * (`yi-agent-rs/crates/yi-agent/src/tui/slash.rs`). The TUI's 21 daemon-backed
 * commands (`/agents`, `/pause`, …) are deliberately absent: they reach the
 * daemon over a Unix socket, which the frontend never touches.
 */

export interface SlashCommandSpec {
  name: string;
  description: string;
  usage: string | null;
  needsArg: boolean;
  /** Explicit allowlist: new commands are not safe during a turn by default. */
  availableDuringTurn: boolean;
}

export const SLASH_COMMANDS: SlashCommandSpec[] = [
  { name: "clear", description: "清空对话上下文", usage: null, needsArg: false, availableDuringTurn: false },
  { name: "compact", description: "压缩对话历史", usage: null, needsArg: false, availableDuringTurn: false },
  { name: "fork", description: "从当前会话分叉出一个新副本（需会话空闲）", usage: "[message]", needsArg: false, availableDuringTurn: false },
  { name: "config", description: "显示当前配置", usage: null, needsArg: false, availableDuringTurn: true },
  { name: "usage", description: "查看 token 用量与上下文占用", usage: null, needsArg: false, availableDuringTurn: true },
  // `/context` 是纯只读快照：turn 运行中也能立刻查看（spec §5.1 / §7）。
  { name: "context", description: "查看当前上下文占用与组成", usage: null, needsArg: false, availableDuringTurn: true },
  { name: "help", description: "显示帮助信息", usage: "[command]", needsArg: false, availableDuringTurn: true },
  // 旁支命令。`side` 是规范名，`btw` 是别名（见 `SLASH_ALIASES`）：两者语义完全
  // 相同，但**只有规范名进目录**——别名也进目录的话，帮助与补全里会出现两条
  // 一模一样的「打开旁问」，用户没法判断该记哪个。
  { name: "side", description: "打开临时旁问（基于创建时上下文，只读）", usage: "[问题]", needsArg: false, availableDuringTurn: true },
  { name: "back", description: "从旁问返回主会话", usage: null, needsArg: false, availableDuringTurn: true },
  { name: "side-close", description: "关闭当前旁问", usage: null, needsArg: false, availableDuringTurn: true },
];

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
export const HELP_GROUPS: { title: string; commands: string[] }[] = [
  { title: "会话", commands: ["clear", "compact", "fork"] },
  { title: "旁问", commands: ["side", "back", "side-close"] },
  { title: "状态", commands: ["config", "usage", "context"] },
  { title: "帮助", commands: ["help"] },
];

/**
 * Prefix filter, matching the TUI's `CommandPopup::filter` (not fuzzy).
 *
 * 别名也参与前缀匹配，但命中的是**规范名那一条**：`/btw` 在候选里显示
 * `side`，执行时也走 `side`。候选集里因此不会出现同一功能的两行。
 */
export function filterCommands(prefix: string): SlashCommandSpec[] {
  const p = prefix.trim();
  if (p === "") return SLASH_COMMANDS;
  const canonical = canonicalCommandName(p);
  return SLASH_COMMANDS.filter(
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
  return SLASH_COMMANDS.some((c) => c.name === canonical && c.availableDuringTurn);
}
