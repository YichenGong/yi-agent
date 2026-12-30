/**
 * 看板并发设置的纯数据层：星期解析 / 渲染与表单校验。
 *
 * 这份模块是 `kanban/settingsRead` / `kanban/settingsWrite` 的前端薄壳，只做形状
 * 收敛与前置校验，不碰网络也不碰 React。把规则集中在这里，是因为设置页有两处
 * 入口（桌面端弹窗、移动端表单），两边必须对「什么算合法」给出完全一致的回答。
 *
 * 语义刻意与后端 `calendar.rs` 对齐：
 * - 星期只认 `Mon..Sun` 三字母缩写（大小写不敏感），区间左闭右闭；
 * - {@link renderDays} 把长度 `>= 3` 的连续段压成 `X-Y`；长度 2 的**故意**
 *   写成逗号分隔（`Sat,Sun`），而后端对任意长度 `>= 2` 的连续段都写成 `Sat-Sun`。
 *   两种写法解析结果完全相同，因此可以互换，线上传输谁都用得上；
 * - 时间只认 `HH:MM` 与当日末尾的 `24:00`（按 1440 分钟处理）。
 */

import { t, type MessageKey } from "./i18n";

/**
 * 一周七天，顺序固定 `Mon..Sun`，与后端 `Weekday` 顺序一致。
 *
 * `en` 是三字母缩写（线上传输格式，永远不翻译）；展示用的单字标签不在这里硬编码，
 * 由 `weekdayLabel(index)` 按当前语言取字典。
 */
export const WEEKDAYS = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] as const;

/** 展示用的星期单字：中文 `一`…`日`，英文 `Mon`…`Sun`。 */
export function weekdayLabel(index: number): string {
  return t(`settings.kanban.weekday.${index}` as MessageKey);
}

/** 单个并发时段：在 `days` 这些天的 `[start, end)` 内把并发限制为 `max_tasks`。 */
export interface KanbanConcurrencyWindow {
  days: string;
  start: string;
  end: string;
  all_day: boolean;
  max_tasks: number;
}

/** 读到的完整设置：除用户可编辑字段外，还带后端算出的只读观测值。 */
export interface KanbanConcurrencySettings {
  default_max_tasks: number;
  windows: KanbanConcurrencyWindow[];
  auto_merge: boolean;
  effective_limit: number;
  running_sessions: number;
}

/** 可写回后端的部分：只含用户能编辑的字段。 */
export interface KanbanSettingsDraft {
  default_max_tasks: number;
  windows: KanbanConcurrencyWindow[];
  auto_merge: boolean;
}

/** 局部补丁：只传本次改动的区块，未传字段由后端保留现值。 */
export type KanbanSettingsPatch = Partial<KanbanSettingsDraft>;

/** 设置页注入的 RPC 调用签名；默认实现由外层把 `request` 包一层即可。 */
export type KanbanSettingsCall = (
  method: "kanban/settingsRead" | "kanban/settingsWrite",
  params?: Record<string, unknown>,
) => Promise<unknown>;

/** 合法的时间串：`00:00`..`23:59`。 */
const START_TIME_RE = /^([01]\d|2[0-3]):[0-5]\d$/;
/** 结束时间额外允许 `24:00`（当日末尾）。 */
const END_TIME_RE = /^(([01]\d|2[0-3]):[0-5]\d|24:00)$/;

/** 上限与后端 `u16` 对齐：`0..=65535`。 */
const MAX_TASKS_LIMIT = 65535;

/** 时间串 → 当日分钟数；`24:00` 归一为 1440。 */
function minutesOf(time: string): number {
  if (time === "24:00") return 24 * 60;
  const [hour, minute] = time.split(":");
  return Number(hour) * 60 + Number(minute);
}

/** 三字母缩写（大小写不敏感）→ 下标；认不出返回 `-1`。 */
function weekdayIndex(name: string): number {
  const needle = name.trim().toLowerCase();
  return WEEKDAYS.findIndex((day) => day.toLowerCase() === needle);
}

/**
 * 把 `"Mon-Fri,Sun"` 形式的星期串解析成 7 个布尔标记。
 *
 * 支持逗号列表、`X-Y` 连续段与大小写不敏感的缩写；忽略空段。遇到无法识别的
 * 名字或反向区间（`Fri-Mon`）时**整串作废**返回全 `false`——半对半错的星期
 * 比明确失败更危险，宁可让校验把这一行拦下。
 */
export function parseDays(spec: string): boolean[] {
  const flags = new Array<boolean>(WEEKDAYS.length).fill(false);
  for (const rawPart of spec.split(",")) {
    const part = rawPart.trim();
    if (part === "") continue;
    const dash = part.indexOf("-");
    if (dash === -1) {
      const index = weekdayIndex(part);
      if (index === -1) return new Array<boolean>(WEEKDAYS.length).fill(false);
      flags[index] = true;
      continue;
    }
    const from = weekdayIndex(part.slice(0, dash));
    const to = weekdayIndex(part.slice(dash + 1));
    if (from === -1 || to === -1 || from > to) {
      return new Array<boolean>(WEEKDAYS.length).fill(false);
    }
    for (let index = from; index <= to; index += 1) flags[index] = true;
  }
  return flags;
}

/**
 * 把 7 个布尔标记渲染回星期串。
 *
 * 连续段长度 `>= 3` 才压成 `X-Y`；长度 2 **故意**写成 `Sat,Sun` 逗号分隔。
 * 后端对任意长度 `>= 2` 的连续段都写成 `Sat-Sun`；两者解析结果相同，故可互换，
 * 不要求逐字节一致。
 */
export function renderDays(flags: readonly boolean[]): string {
  const parts: string[] = [];
  let index = 0;
  while (index < WEEKDAYS.length) {
    if (!flags[index]) {
      index += 1;
      continue;
    }
    const start = index;
    while (index + 1 < WEEKDAYS.length && flags[index + 1]) index += 1;
    const end = index;
    if (end - start + 1 >= 3) {
      parts.push(`${WEEKDAYS[start]}-${WEEKDAYS[end]}`);
    } else {
      for (let day = start; day <= end; day += 1) {
        parts.push(WEEKDAYS[day]);
      }
    }
    index += 1;
  }
  return parts.join(",");
}

/** `0..=65535` 的整数才算合法并发数；接受 `unknown` 便于直接窄化原始载荷。 */
function isTaskLimit(value: unknown): value is number {
  return (
    typeof value === "number" &&
    Number.isInteger(value) &&
    value >= 0 &&
    value <= MAX_TASKS_LIMIT
  );
}

/** 校验默认并发数（0..=65535 整数）。 */
export function validateDefaultMaxTasks(value: number): string | null {
  if (!isTaskLimit(value)) {
    return t("settings.kanban.invalid.default");
  }
  return null;
}

/** 校验时段并发规则列表。 */
export function validateKanbanWindows(
  windows: readonly KanbanConcurrencyWindow[],
): string | null {
  for (const [index, window] of windows.entries()) {
    const n = index + 1;
    if (parseDays(window.days).every((day) => !day)) {
      return t("settings.kanban.invalid.days", { n });
    }
    if (!isTaskLimit(window.max_tasks)) {
      return t("settings.kanban.invalid.maxTasks", { n });
    }
    if (window.all_day) continue;
    if (!START_TIME_RE.test(window.start)) {
      return t("settings.kanban.invalid.startFormat", { n });
    }
    if (!END_TIME_RE.test(window.end)) {
      return t("settings.kanban.invalid.endFormat", { n });
    }
    if (minutesOf(window.start) >= minutesOf(window.end)) {
      return t("settings.kanban.invalid.order", { n });
    }
  }
  return null;
}

/**
 * 校验一份待写入设置。合法返回 `null`，否则返回一条可直接展示给用户的中文原因。
 *
 * 只做**结构性**校验（范围、格式、空星期、`start < end`）；业务上是否冲突
 * （窗口重叠、覆盖不全）交给用户判断，不在这里代替他们做决定。
 */
export function validateKanbanSettings(draft: KanbanSettingsDraft): string | null {
  return validateDefaultMaxTasks(draft.default_max_tasks) ?? validateKanbanWindows(draft.windows);
}

/** 对象且非数组才可能是窗口条目。 */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** 单个窗口收敛；形状不对返回 `null`，由调用方过滤掉。 */
function parseWindow(raw: unknown): KanbanConcurrencyWindow | null {
  if (!isRecord(raw)) return null;
  const days = typeof raw.days === "string" ? raw.days : "";
  const allDay = raw.all_day === true;
  let start = typeof raw.start === "string" ? raw.start : "00:00";
  let end = typeof raw.end === "string" ? raw.end : "24:00";
  const maxTasks =
    typeof raw.max_tasks === "number" && isTaskLimit(raw.max_tasks)
      ? raw.max_tasks
      : 0;
  // 星期解析不出任何一天（`Foo`、反向区间 `Fri-Mon`）时整行丢弃：留给界面展示
  // 一个没按下任何星期的坏行，用户既改不动也存不回。
  const flags = parseDays(days);
  if (flags.every((day) => !day)) return null;
  // 午夜开始时间既可能被序列化成 "00:00"，也可能因旧数据 / 另一种表示写成 "24:00"，
  // 所以对**每个**窗口都先归一成 "00:00" 再套格式检查；否则非全天窗口会整行消失，
  // 下一次保存就把它从服务端删掉。
  if (start === "24:00") start = "00:00";
  if (allDay) {
    // 全天窗口不依赖具体时刻，这里只做安全归一，绝不因此丢行（否则一次保存就会
    // 把这些窗口从配置里抹掉）。
    if (!START_TIME_RE.test(start)) start = "00:00";
    if (!END_TIME_RE.test(end)) end = "24:00";
  } else if (!START_TIME_RE.test(start) || !END_TIME_RE.test(end)) {
    // 非全天窗口的时间格式非法才整行丢弃。
    return null;
  }
  return { days, start, end, all_day: allDay, max_tasks: maxTasks };
}

/**
 * 把 `kanban/settingsRead` 的原始应答收敛成 {@link KanbanConcurrencySettings}。
 *
 * 缺失字段补安全默认值（默认并发 3、运行中会话 0），坏窗口整行过滤。这样旧版
 * daemon 少返回字段时界面仍能渲染，而不是崩在 `.map` 上。
 */
export function parseKanbanSettings(raw: unknown): KanbanConcurrencySettings {
  const record = isRecord(raw) ? raw : {};
  const windows = Array.isArray(record.windows)
    ? record.windows
        .map(parseWindow)
        .filter((window): window is KanbanConcurrencyWindow => window !== null)
    : [];
  return {
    default_max_tasks: isTaskLimit(record.default_max_tasks)
      ? record.default_max_tasks
      : 3,
    windows,
    auto_merge: record.auto_merge === true,
    effective_limit:
      typeof record.effective_limit === "number" &&
      Number.isFinite(record.effective_limit)
        ? record.effective_limit
        : 0,
    running_sessions:
      typeof record.running_sessions === "number" &&
      Number.isFinite(record.running_sessions)
        ? record.running_sessions
        : 0,
  };
}

/** 读取当前设置。 */
export async function readKanbanSettings(
  call: KanbanSettingsCall,
): Promise<KanbanConcurrencySettings> {
  const raw = await call("kanban/settingsRead", {});
  return parseKanbanSettings(raw);
}

/** 按局部补丁写回设置并用后端回执刷新对应字段与实时负载。 */
export async function writeKanbanSettingsPatch(
  call: KanbanSettingsCall,
  patch: KanbanSettingsPatch,
): Promise<KanbanConcurrencySettings> {
  const params: Record<string, unknown> = {};
  if (patch.default_max_tasks !== undefined) params.default_max_tasks = patch.default_max_tasks;
  if (patch.windows !== undefined) params.windows = patch.windows;
  if (patch.auto_merge !== undefined) params.auto_merge = patch.auto_merge;
  const raw = await call("kanban/settingsWrite", params);
  return parseKanbanSettings(raw);
}

/** 写回全量设置并用后端回执刷新界面（以服务端为准，避免乐观更新掩盖校验差异）。 */
export async function writeKanbanSettings(
  call: KanbanSettingsCall,
  draft: KanbanSettingsDraft,
): Promise<KanbanConcurrencySettings> {
  return writeKanbanSettingsPatch(call, {
    default_max_tasks: draft.default_max_tasks,
    windows: draft.windows,
    auto_merge: draft.auto_merge,
  });
}
