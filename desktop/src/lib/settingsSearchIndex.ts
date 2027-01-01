/**
 * 设置搜索索引 —— 声明式数据表 + 纯函数，供设置对话框的「下拉式搜索」使用。
 *
 * 设计约束：
 * - **纯**：`buildSettingsSearchIndex` 是 locale 的纯函数（同输入同输出），
 *   `searchSettingsEntries` 只读入参，不改动条目、不读模块级状态。
 * - **不碰 React**：不 import React、不 import 任何组件模块（值导入）。Tab id 的
 *   `SettingsTabId` 是 `import type`——编译后被擦除，运行时零耦合。文案统一走
 *   `lib/i18n` 的 `t(key, undefined, locale)`（该模块头注释明确把 `t()` 作为
 *   非 React 纯函数读文案的入口），因此中英两套字典天然同步：漏翻会被 `tsc`
 *   在字典层拦下，不会出现「中文改了、英文忘改」的搜索死链。
 * - **声明式**：下面几张表是唯一事实来源；加一个 Tab / 设置项只需往表里加一行。
 *   Runtime 的分组与字段表**故意**与 `components/SettingsRuntimeTab.tsx` 里的
 *   `GROUP_LABEL_KEYS` / `fieldLabel` 重复一份——那是个 React 组件，导入它会把
 *   React 拖进这个纯模块。两张表的 key 命名约定一致（`settings.runtime.group.*`
 *   与 `settings.runtime.field.<key>.label`），字段清单由单测钉住（19 项齐全）。
 *
 * 条目分三类，`id` 前缀即类别：
 * - `tab.<tabId>`：顶层分类（11 个）。
 * - `<settingKey>`：Tab 内的具体设置项（如 `general.theme`、`kanban.autoMerge`）。
 * - `runtime.group.<group>`：Runtime 分组（6 个，`settingKey` 留空——分组不是
 *   可持久化的字段，跳转锚点由 `runtimeGroup` 决定）。
 * Runtime 字段的 `id` 就是它的点分原始 key（如 `agent.max_turns`），与
 * `settingKey` 一致：搜索命中后调用方拿 `settingKey` 去 `settings/write` 或定位
 * 行，拿 `runtimeGroup` 决定展开哪个分组。
 *
 * 可搜索字段是 `[title, breadcrumb, ...keywords]`：**描述文本不进索引**——描述
 * 是成段的长句，进了索引会让「终端通知」这类词命中一堆只是提过一嘴的无关条目，
 * 排序也就失去意义。需要在描述里才找得到的词，用 `keywords` 里显式登记的别名补。
 */
import { t } from "./i18n";
import type { Locale, MessageKey } from "./i18n";
import type { SettingsTabId } from "../components/SettingsDialog";

export interface SettingsSearchEntry {
  id: string;
  tabId: SettingsTabId;
  runtimeGroup?: string;
  settingKey?: string;
  title: string;
  breadcrumb: string;
  keywords: string[];
  desktopOnly?: boolean;
  devOnly?: boolean;
}

/** Tab id → 标题文案 key 表。类型是 `Record<SettingsTabId, …>`：新增 Tab 时此处编译报错。 */
const TAB_LABEL_KEYS: Record<SettingsTabId, MessageKey> = {
  general: "settings.tabs.general",
  features: "settings.tabs.features",
  runtime: "settings.tabs.runtime",
  remote: "settings.tabs.remote",
  models: "settings.tabs.models",
  skills: "settings.tabs.skills",
  mcp: "settings.tabs.mcp",
  websearch: "settings.tabs.webSearch",
  kanban: "settings.tabs.kanban",
  tags: "settings.tabs.tags",
  flags: "settings.tabs.flags",
};

/** Runtime 分组 → 标题文案 key（镜像 `SettingsRuntimeTab.tsx` 的同名表）。 */
const RUNTIME_GROUP_LABEL_KEYS: Record<string, MessageKey> = {
  agent: "settings.runtime.group.agent",
  compact: "settings.runtime.group.compact",
  vision: "settings.runtime.group.vision",
  tui: "settings.runtime.group.tui",
  startup: "settings.runtime.group.startup",
  power: "settings.runtime.group.power",
};

/**
 * 只在桌面有意义的 Runtime 分组（镜像 `SettingsRuntimeTab.tsx` 的
 * `DESKTOP_ONLY_GROUPS`）：`tui` 管的是桌面主机的命令行界面，手机端看不到。
 * 隐藏只发生在搜索过滤层——分组内的字段仍可被保存，与渲染层口径一致。
 */
const DESKTOP_ONLY_RUNTIME_GROUPS: ReadonlySet<string> = new Set(["tui"]);

interface TabSpec {
  id: SettingsTabId;
  devOnly?: boolean;
  keywords?: readonly string[];
}

/**
 * 顶层分类，顺序即默认展示顺序（与 `SettingsDialog` 的 `TABS` 一致）。
 * `keywords` 只放「分类级」的同义词；具体设置项的词（如「自动合并」）不要往
 * 这里塞——那会让分类在细粒度查询上与真正的设置项抢排序。
 */
const TAB_SPECS: readonly TabSpec[] = [
  { id: "general", keywords: ["偏好设置", "preferences", "主题", "字体", "语言", "版本"] },
  { id: "features", keywords: ["特色", "features", "灵动岛", "遥测", "演播台"] },
  { id: "runtime", keywords: ["运行参数", "runtime settings", "后端参数", "参数"] },
  { id: "remote", keywords: ["远程", "配对", "中继", "remote access", "手机"] },
  { id: "models", keywords: ["模型", "api key", "模型清单"] },
  { id: "skills", keywords: ["技能", "skill"] },
  { id: "mcp", keywords: ["mcp server", "mcp.json"] },
  { id: "websearch", keywords: ["网页搜索", "web search", "搜索"] },
  { id: "kanban", keywords: ["并发", "concurrency", "并发设置"] },
  { id: "tags", keywords: ["标签", "tag", "颜色"] },
  { id: "flags", devOnly: true, keywords: ["feature flags", "实验", "开关", "开发"] },
];

interface ItemSpec {
  settingKey: string;
  tabId: SettingsTabId;
  titleKey: MessageKey;
  keywords?: readonly string[];
  desktopOnly?: boolean;
  devOnly?: boolean;
}

/**
 * Tab 内的具体设置项。`settingKey` 是稳定锚点（点分、Tab 前缀），标题一律取
 * 字典 key——**不硬编码成品文案**，否则中英两套字典一分叉，搜索就指向了界面上
 * 不存在的字串。`keywords` 里补的是界面上没有、但用户会用来找它的说法。
 */
const ITEM_SPECS: readonly ItemSpec[] = [
  // ─── 通用 ────────────────────────────────────────────────────────────────
  {
    settingKey: "general.theme",
    tabId: "general",
    titleKey: "settings.general.theme",
    keywords: ["appearance", "外观", "主题模式", "theme", "dark", "light", "深色", "浅色", "跟随系统"],
  },
  {
    settingKey: "general.fontScale",
    tabId: "general",
    titleKey: "settings.general.fontSize",
    keywords: ["fontSize", "fontScale", "字号", "字体", "缩放", "font size"],
  },
  {
    settingKey: "general.language",
    tabId: "general",
    titleKey: "settings.general.language",
    keywords: ["language", "locale", "i18n", "界面语言", "简体中文", "english"],
  },
  {
    settingKey: "general.version",
    tabId: "general",
    titleKey: "settings.general.version",
    keywords: ["version", "appVersion", "关于", "about", "版本号", "更新"],
  },

  // ─── 特色功能 ────────────────────────────────────────────────────────────
  {
    settingKey: "features.dynamicIsland",
    tabId: "features",
    titleKey: "settings.features.dynamicIsland",
    keywords: ["dynamicIsland", "dynamic island", "灵动岛", "浮窗", "island"],
  },
  {
    settingKey: "features.inferenceTelemetry",
    tabId: "features",
    titleKey: "settings.features.inferenceTelemetry",
    keywords: ["inferenceTelemetry", "telemetry", "tok/s", "ttft", "推理速度", "遥测"],
  },
  {
    settingKey: "features.liveStage",
    tabId: "features",
    titleKey: "settings.features.liveStage",
    keywords: ["liveStage", "live stage", "演播台", "热重载", "预览", "dev server", "快照"],
  },
  {
    settingKey: "features.cesDemo",
    tabId: "features",
    titleKey: "settings.features.cesDemo",
    keywords: ["cesDemo", "ces", "demo", "演示"],
  },

  // ─── 远程访问 ────────────────────────────────────────────────────────────
  {
    settingKey: "remote.pairing",
    tabId: "remote",
    titleKey: "settings.remote.pairCodeLabel",
    keywords: ["pairing", "pair", "配对", "配对码", "二维码", "qr", "手机", "phone"],
  },
  {
    settingKey: "remote.relay",
    tabId: "remote",
    titleKey: "settings.remote.relayLabel",
    keywords: ["relay", "relayUrl", "中继", "中继地址", "endpoint"],
  },
  {
    settingKey: "remote.devices",
    tabId: "remote",
    titleKey: "settings.remote.devicesTitle",
    keywords: ["devices", "device", "设备", "撤销", "revoke"],
  },

  // ─── 模型 ────────────────────────────────────────────────────────────────
  {
    settingKey: "models.default",
    tabId: "models",
    titleKey: "settings.models.defaultModel",
    keywords: ["default model", "defaultModel", "默认模型", "全局默认"],
  },
  {
    settingKey: "models.subagent",
    tabId: "models",
    titleKey: "settings.models.subagentModel",
    keywords: ["subagent", "subagentModel", "子 agent", "子代理"],
  },
  {
    settingKey: "models.roles",
    tabId: "models",
    titleKey: "settings.models.rolesToggle",
    keywords: ["roles", "role", "角色", "按角色分配", "高级"],
  },
  {
    settingKey: "models.list",
    tabId: "models",
    titleKey: "settings.models.listTitle",
    keywords: ["models", "model", "清单", "添加模型", "addModel", "apiKey", "apiUrl", "推理档位", "context length"],
  },

  // ─── 技能 ────────────────────────────────────────────────────────────────
  {
    settingKey: "skills.add",
    tabId: "skills",
    titleKey: "settings.skills.addTitle",
    keywords: ["skill", "skills", "SKILL.md", "安装技能", "添加技能", "技能目录"],
  },
  {
    settingKey: "skills.dir.project",
    tabId: "skills",
    titleKey: "settings.skills.dir.project",
    keywords: ["project", "项目级目录", "目录", "路径", "path"],
  },
  {
    settingKey: "skills.dir.user",
    tabId: "skills",
    titleKey: "settings.skills.dir.user",
    keywords: ["user", "用户级目录", "目录", "路径", "path"],
  },
  {
    settingKey: "skills.dir.system",
    tabId: "skills",
    titleKey: "settings.skills.dir.system",
    keywords: ["system", "系统内置目录", "内置", "目录", "路径", "path"],
  },

  // ─── MCP ─────────────────────────────────────────────────────────────────
  {
    settingKey: "mcp.master",
    tabId: "mcp",
    titleKey: "settings.mcp.masterSwitch",
    keywords: ["mcp", "全局", "开关", "master", "server", "mcp.json"],
  },
  {
    settingKey: "mcp.add",
    tabId: "mcp",
    titleKey: "settings.mcp.addTitle",
    keywords: ["mcp", "add", "添加", "server", "mcp_reload"],
  },

  // ─── 网页搜索 ────────────────────────────────────────────────────────────
  {
    settingKey: "websearch.enable",
    tabId: "websearch",
    titleKey: "settings.webSearch.enable",
    keywords: ["websearch", "web search", "搜索", "search", "启用"],
  },
  {
    settingKey: "websearch.engine",
    tabId: "websearch",
    titleKey: "settings.webSearch.engineTitle",
    keywords: ["engine", "搜索引擎", "provider"],
  },
  {
    settingKey: "websearch.apiKey",
    tabId: "websearch",
    titleKey: "settings.webSearch.apiKey",
    keywords: ["apiKey", "api key", "密钥", "key"],
  },
  {
    settingKey: "websearch.baseUrl",
    tabId: "websearch",
    titleKey: "settings.webSearch.baseUrl",
    keywords: ["baseUrl", "base url", "url", "端点"],
  },
  {
    settingKey: "websearch.count",
    tabId: "websearch",
    titleKey: "settings.webSearch.count",
    keywords: ["count", "条数", "结果数量", "results"],
  },
  {
    settingKey: "websearch.freshness",
    tabId: "websearch",
    titleKey: "settings.webSearch.freshness",
    keywords: ["freshness", "时效", "时间范围", "时效范围"],
  },

  // ─── 看板 ────────────────────────────────────────────────────────────────
  {
    settingKey: "kanban.live",
    tabId: "kanban",
    titleKey: "settings.kanban.live.title",
    keywords: ["live", "负载", "load", "并发", "活跃会话", "running"],
  },
  {
    settingKey: "kanban.default",
    tabId: "kanban",
    titleKey: "settings.kanban.default.title",
    keywords: ["default", "concurrency", "并发数", "默认并发", "并发"],
  },
  {
    settingKey: "kanban.windows",
    tabId: "kanban",
    titleKey: "settings.kanban.windows.title",
    keywords: ["windows", "schedule", "时段", "时间规则", "并发", "规则"],
  },
  {
    settingKey: "kanban.autoMerge",
    tabId: "kanban",
    titleKey: "settings.kanban.autoMerge.title",
    keywords: ["autoMerge", "auto merge", "合并", "合并队列", "merge"],
  },

  // ─── 标签 ────────────────────────────────────────────────────────────────
  {
    settingKey: "tags.names",
    tabId: "tags",
    titleKey: "settings.tags.title",
    keywords: ["tags", "标签名", "名称", "颜色", "color", "tag names", "names"],
  },

  // ─── 实验功能（仅 dev 构建可见）────────────────────────────────────────
  {
    settingKey: "flags.leadLimit",
    tabId: "flags",
    titleKey: "settings.flags.leadLimitLabel",
    devOnly: true,
    keywords: ["leadLimit", "lead limit", "双向自动交互", "双向自动交互上限", "上限", "组长"],
  },
];

interface RuntimeGroupSpec {
  group: string;
  keywords?: readonly string[];
}

/** Runtime 分组，顺序与 `SettingsRuntimeTab.tsx` 的 `GROUP_ORDER` 一致。 */
const RUNTIME_GROUP_SPECS: readonly RuntimeGroupSpec[] = [
  { group: "agent", keywords: ["agent", "执行上限", "轮次", "提示词"] },
  { group: "compact", keywords: ["compact", "compaction", "上下文压缩", "压缩"] },
  { group: "vision", keywords: ["vision", "视觉图片", "图片", "images"] },
  { group: "tui", keywords: ["tui", "终端", "通知", "terminal", "notifications"] },
  { group: "startup", keywords: ["startup", "启动", "默认档位"] },
  { group: "power", keywords: ["power", "电源", "休眠", "sleep"] },
];

interface RuntimeFieldSpec {
  /** 点分原始 key，前缀即分组（`agent.max_turns` → 分组 `agent`）。 */
  key: string;
  labelKey: MessageKey;
  keywords?: readonly string[];
}

/**
 * 已知的后端 Runtime 字段（19 项）。标题 key 约定
 * `settings.runtime.field.<key>.label`，与 `SettingsRuntimeTab.fieldLabel` 对应。
 */
const RUNTIME_FIELDS: readonly RuntimeFieldSpec[] = [
  {
    key: "agent.max_turns",
    labelKey: "settings.runtime.field.agent.max_turns.label",
    keywords: ["轮次", "turns", "max turns"],
  },
  {
    key: "agent.max_direct_children",
    labelKey: "settings.runtime.field.agent.max_direct_children.label",
    keywords: ["直接子 agent", "children", "direct children", "上限"],
  },
  {
    key: "agent.max_resident_subagents",
    labelKey: "settings.runtime.field.agent.max_resident_subagents.label",
    keywords: ["常驻", "子 agent", "resident", "subagents", "容量"],
  },
  {
    key: "agent.system_prompt",
    labelKey: "settings.runtime.field.agent.system_prompt.label",
    keywords: ["system prompt", "提示词", "prompt", "覆盖"],
  },
  {
    key: "agent.skills_catalog_budget",
    labelKey: "settings.runtime.field.agent.skills_catalog_budget.label",
    keywords: ["技能目录", "预算", "budget", "字节", "bytes", "skills catalog"],
  },
  {
    key: "compact.ratio",
    labelKey: "settings.runtime.field.compact.ratio.label",
    keywords: ["压缩比例", "压缩触发占比", "压缩", "ratio", "compaction", "百分比"],
  },
  {
    key: "compact.max_context_length",
    labelKey: "settings.runtime.field.compact.max_context_length.label",
    keywords: ["上下文长度", "context length", "上下文", "窗口", "window"],
  },
  {
    key: "compact.user_budget_tokens",
    labelKey: "settings.runtime.field.compact.user_budget_tokens.label",
    keywords: ["用户预算", "budget", "user budget", "tokens", "保留"],
  },
  {
    key: "compact.tool_budget_tokens",
    labelKey: "settings.runtime.field.compact.tool_budget_tokens.label",
    keywords: ["工具预算", "budget", "tool budget", "tokens", "保留"],
  },
  {
    key: "vision.max_history_images",
    labelKey: "settings.runtime.field.vision.max_history_images.label",
    keywords: ["历史图片", "images", "history images", "张数"],
  },
  {
    key: "vision.max_image_dimension",
    labelKey: "settings.runtime.field.vision.max_image_dimension.label",
    keywords: ["图片尺寸", "分辨率", "长边", "dimension", "像素", "pixels"],
  },
  {
    key: "tui.notifications",
    labelKey: "settings.runtime.field.tui.notifications.label",
    keywords: ["notifications", "通知", "terminal"],
  },
  {
    key: "tui.terminal_title",
    labelKey: "settings.runtime.field.tui.terminal_title.label",
    keywords: ["terminal title", "标题", "tab title"],
  },
  {
    key: "tui.notification_method",
    labelKey: "settings.runtime.field.tui.notification_method.label",
    keywords: ["通知协议", "协议", "notification method", "osc9", "bel"],
  },
  {
    key: "tui.notification_condition",
    labelKey: "settings.runtime.field.tui.notification_condition.label",
    keywords: ["通知触发条件", "触发条件", "notification condition", "unfocused", "always"],
  },
  {
    key: "startup.sandbox",
    labelKey: "settings.runtime.field.startup.sandbox.label",
    keywords: ["沙箱", "sandbox", "只读", "read-only", "工作区可写", "完全访问"],
  },
  {
    key: "power.prevent_idle_sleep",
    labelKey: "settings.runtime.field.power.prevent_idle_sleep.label",
    keywords: ["休眠", "sleep", "idle", "阻止休眠"],
  },
  {
    key: "power.idle_grace_minutes",
    labelKey: "settings.runtime.field.power.idle_grace_minutes.label",
    keywords: ["保活", "保活窗口", "grace", "minutes", "分钟"],
  },
  {
    key: "power.remote_touch_minutes",
    labelKey: "settings.runtime.field.power.remote_touch_minutes.label",
    keywords: ["远端交互", "远端", "remote touch", "minutes", "分钟"],
  },
];

/** 另一套字典的语言：中英互为补充，双语都能搜到同一条目。 */
function otherLocale(locale: Locale): Locale {
  return locale === "en" ? "zh-CN" : "en";
}

/** 去重（按小写比）+ 丢掉空白项，保持登记顺序。 */
function dedupeKeywords(values: readonly (string | undefined)[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const value of values) {
    const trimmed = value?.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(trimmed);
  }
  return out;
}

/**
 * 点分 key 的派生串：原始 key、末段、末段的下划线换空格。
 *
 * 用户找后端参数时会直接敲 key（`max_turns`）或界面上的说法（`max turns`），
 * 两个都得能命中，所以三层都进 keywords。
 */
function keyParts(settingKey: string): string[] {
  const dot = settingKey.indexOf(".");
  if (dot < 0) return [settingKey];
  const leaf = settingKey.slice(dot + 1);
  return [settingKey, leaf, leaf.replace(/_/g, " ")];
}

/**
 * 构建给定语言的搜索索引。
 *
 * 顺序即并列时的展示顺序：顶层 Tab → 具体设置项 → Runtime 分组 → Runtime 字段。
 * 标题与面包屑用 `locale` 的字典，**另一套语言的标题进 `keywords`**——英文界面
 * 下搜「压缩」、中文界面下搜 "compaction" 都能命中同一条目。
 */
export function buildSettingsSearchIndex(locale: Locale): SettingsSearchEntry[] {
  const dialogTitle = t("settings.dialog.title", undefined, locale);
  const other = otherLocale(locale);
  const tabTitle = (id: SettingsTabId) => t(TAB_LABEL_KEYS[id], undefined, locale);
  const otherTabTitle = (id: SettingsTabId) => t(TAB_LABEL_KEYS[id], undefined, other);
  const entries: SettingsSearchEntry[] = [];

  for (const spec of TAB_SPECS) {
    entries.push({
      id: `tab.${spec.id}`,
      tabId: spec.id,
      title: tabTitle(spec.id),
      breadcrumb: dialogTitle,
      keywords: dedupeKeywords([spec.id, otherTabTitle(spec.id), ...(spec.keywords ?? [])]),
      ...(spec.devOnly === true ? { devOnly: true } : {}),
    });
  }

  for (const spec of ITEM_SPECS) {
    entries.push({
      id: spec.settingKey,
      tabId: spec.tabId,
      settingKey: spec.settingKey,
      title: t(spec.titleKey, undefined, locale),
      breadcrumb: tabTitle(spec.tabId),
      keywords: dedupeKeywords([
        ...keyParts(spec.settingKey),
        spec.tabId,
        otherTabTitle(spec.tabId),
        t(spec.titleKey, undefined, other),
        ...(spec.keywords ?? []),
      ]),
      ...(spec.devOnly === true ? { devOnly: true } : {}),
      ...(spec.desktopOnly === true ? { desktopOnly: true } : {}),
    });
  }

  for (const spec of RUNTIME_GROUP_SPECS) {
    const labelKey = RUNTIME_GROUP_LABEL_KEYS[spec.group];
    // 未知分组（后端将来新增）回落到原始 group 名，不造空话——与渲染层同口径。
    const title = labelKey === undefined ? spec.group : t(labelKey, undefined, locale);
    const otherTitle = labelKey === undefined ? spec.group : t(labelKey, undefined, other);
    entries.push({
      id: `runtime.group.${spec.group}`,
      tabId: "runtime",
      runtimeGroup: spec.group,
      title,
      breadcrumb: tabTitle("runtime"),
      keywords: dedupeKeywords([spec.group, otherTitle, `runtime.group.${spec.group}`, ...(spec.keywords ?? [])]),
      ...(DESKTOP_ONLY_RUNTIME_GROUPS.has(spec.group) ? { desktopOnly: true } : {}),
    });
  }

  for (const spec of RUNTIME_FIELDS) {
    // 前缀即分组；万一出现无点号的 key，就把它自己也当成分组名（不产出空分组）。
    const dot = spec.key.indexOf(".");
    const group = dot > 0 ? spec.key.slice(0, dot) : spec.key;
    const groupLabelKey = RUNTIME_GROUP_LABEL_KEYS[group];
    const groupTitle = groupLabelKey === undefined ? group : t(groupLabelKey, undefined, locale);
    const otherGroupTitle = groupLabelKey === undefined ? group : t(groupLabelKey, undefined, other);
    entries.push({
      id: spec.key,
      tabId: "runtime",
      runtimeGroup: group,
      settingKey: spec.key,
      title: t(spec.labelKey, undefined, locale),
      // 面包屑带分组名，结果列表里能一眼看出是哪一组；搜索也据此命中分组名。
      breadcrumb: `${tabTitle("runtime")} › ${groupTitle}`,
      keywords: dedupeKeywords([
        ...keyParts(spec.key),
        group,
        groupTitle,
        otherGroupTitle,
        t(spec.labelKey, undefined, other),
        ...(spec.keywords ?? []),
      ]),
      ...(DESKTOP_ONLY_RUNTIME_GROUPS.has(group) ? { desktopOnly: true } : {}),
    });
  }

  return entries;
}

/** 匹配分数：越小越好。 */
const SCORE_TITLE_EXACT = 0;
const SCORE_TITLE_PREFIX = 1;
const SCORE_TITLE_SUBSTRING = 2;
const SCORE_SECONDARY = 3;

/** 单个 token 对单条目的最优分数；`null` 表示这条目不算命中。 */
function scoreToken(entry: SettingsSearchEntry, token: string): number | null {
  const title = entry.title.toLowerCase();
  if (title === token) return SCORE_TITLE_EXACT;
  if (title.startsWith(token)) return SCORE_TITLE_PREFIX;
  if (title.includes(token)) return SCORE_TITLE_SUBSTRING;
  if (entry.breadcrumb.toLowerCase().includes(token)) return SCORE_SECONDARY;
  for (const keyword of entry.keywords) {
    if (keyword.toLowerCase().includes(token)) return SCORE_SECONDARY;
  }
  return null;
}

/**
 * 在索引里搜条目。
 *
 * 规则：
 * - 查询按空白切词、转小写；**每个 token 都要命中** `[title, breadcrumb, ...keywords]`
 *   之一（AND 语义），空白查询返回空数组。
 * - 过滤：`visibleTabIds`（Tab 是否可见）、`isMobile` 去掉 `desktopOnly`、
 *   非 dev 构建去掉 `devOnly`。
 * - 排序：分数 = 各 token 最优分数之和（0 标题精确 < 1 标题前缀 < 2 标题子串
 *   < 3 面包屑/关键词），同分按索引登记顺序——顶层 Tab 在前，所以「看板」这类
 *   与分类同名的查询不会被子项抢走第一名。
 */
export function searchSettingsEntries(
  entries: readonly SettingsSearchEntry[],
  query: string,
  opts: {
    visibleTabIds: ReadonlySet<SettingsTabId>;
    isMobile: boolean;
    buildKind?: "dev" | "release" | "nogit";
  },
): SettingsSearchEntry[] {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (tokens.length === 0) return [];

  const devBuild = opts.buildKind === "dev";
  const scored: Array<{ entry: SettingsSearchEntry; score: number; order: number }> = [];

  entries.forEach((entry, order) => {
    if (!opts.visibleTabIds.has(entry.tabId)) return;
    if (opts.isMobile && entry.desktopOnly === true) return;
    if (!devBuild && entry.devOnly === true) return;

    let score = 0;
    for (const token of tokens) {
      const tokenScore = scoreToken(entry, token);
      if (tokenScore === null) return;
      score += tokenScore;
    }
    scored.push({ entry, score, order });
  });

  scored.sort((a, b) => a.score - b.score || a.order - b.order);
  return scored.map((hit) => hit.entry);
}
