import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  parseRuntimeSettings,
  parseRuntimeSettingsWrite,
  type RuntimeField,
  type RuntimeSettingsCall,
  type RuntimeSettingsView,
} from "../lib/runtimeSettings";
import {
  acknowledgeRuntimeSave,
  dirtyKeys,
  editRuntimeDraft,
  emptyDraftState,
  mergeRuntimeRead,
  pendingPatch,
  visibleDrafts,
  type RuntimeDraftState,
} from "../lib/runtimeSettingsDrafts";
import { formatError } from "../lib/errorMessage";
import { getActiveLocale, t as translate, useI18n } from "../lib/i18n";
import type { Locale } from "../lib/i18n";
import { RuntimeFieldRow } from "./RuntimeFieldRow";
import {
  SETTINGS_BTN_PRIMARY,
  SETTINGS_BTN_SECONDARY,
  SettingsBanner,
} from "./settings/SettingsPrimitives";

/**
 * 按「影响面从大到小」排：agent 是主循环，compact 是它的兜底。
 *
 * `vision` 紧跟在 compact 之后：它管的是**请求体积**（历史图片张数与长边像素），
 * 影响面和 compact 同属「一次请求发出去多大」，比只管界面呈现的 tui / startup 更靠前。
 * `tui` 是另一个前端，`startup` 只在启动时生效，`power` 影响整机、改动频率最低，放末尾。
 */
export const GROUP_ORDER = ["agent", "compact", "vision", "tui", "startup", "power"];

/** 已知分组的标题（按当前 locale）。未知分组由调用方回落到后端原始 group 名。 */
const GROUP_LABEL_KEYS: Record<string, Keyed> = {
  agent: "settings.runtime.group.agent",
  compact: "settings.runtime.group.compact",
  vision: "settings.runtime.group.vision",
  startup: "settings.runtime.group.startup",
  tui: "settings.runtime.group.tui",
  power: "settings.runtime.group.power",
};

/** 每组一句话说明。后端新增分组时查不到就不渲染，不造空话。 */
const GROUP_HINT_KEYS: Record<string, Keyed> = {
  agent: "settings.runtime.group.agent.hint",
  compact: "settings.runtime.group.compact.hint",
  vision: "settings.runtime.group.vision.hint",
  tui: "settings.runtime.group.tui.hint",
  startup: "settings.runtime.group.startup.hint",
  power: "settings.runtime.group.power.hint",
};

/**
 * 只在桌面有意义的组。
 *
 * `tui` 整的是**桌面主机的命令行界面**（回合结束提示、终端标题、通知方式）：
 * 配对手机改它，改的是另一台机器上 TUI 的行为，而手机自己永远看不到那些提示。
 * 隐藏只发生在渲染层——字段仍进草稿与 `buildPatch`，保存时不会因此漏项。
 */
export const DESKTOP_ONLY_GROUPS: ReadonlySet<string> = new Set(["tui"]);

/**
 * 枚举值的显示文案。**只影响显示**：提交给 `settings/write` 的永远是原始字符串。
 *
 * 不在此表里的字段（数字、自由文本）原样返回——这张表是「补充说明」而不是白名单，
 * 后端将来加选项时前端不至于留空。
 */
const VALUE_LABEL_KEYS: Record<string, Record<string, Keyed>> = {
  "startup.sandbox": {
    "read-only": "settings.runtime.value.sandbox.readOnly",
    "workspace-write": "settings.runtime.value.sandbox.workspaceWrite",
    "danger-full-access": "settings.runtime.value.sandbox.dangerFullAccess",
  },
  "tui.notifications": { true: "settings.runtime.value.on", false: "settings.runtime.value.off" },
  "tui.terminal_title": { true: "settings.runtime.value.on", false: "settings.runtime.value.off" },
  "power.prevent_idle_sleep": { true: "settings.runtime.value.on", false: "settings.runtime.value.off" },
  "tui.notification_method": {
    auto: "settings.runtime.value.notificationMethod.auto",
    osc9: "settings.runtime.value.notificationMethod.osc9",
    bel: "settings.runtime.value.notificationMethod.bel",
  },
  "tui.notification_condition": {
    unfocused: "settings.runtime.value.notificationCondition.unfocused",
    always: "settings.runtime.value.notificationCondition.always",
  },
};

/**
 * 字面量闭合的 key 表。
 *
 * `t()` 的入参是字符串字面量联合；运行时按后端数据拼出来的 key（如
 * `settings.runtime.group.${group}`）无法通过类型检查，也不该那样做——这里把
 * 每个已知用例列成常量表，查不到就回落后端原文。
 */
type Keyed = Parameters<typeof translate>[0];

/**
 * 字段值的中文显示。空串显示成破折号——它出现两处：`agent.system_prompt` 的
 * `default_display`（默认就是「不覆盖」），以及用户清空输入框后的草稿值。
 */
export function labelFor(key: string, raw: string, locale: Locale = getActiveLocale()): string {
  if (raw === "") return translate("settings.runtime.value.none", undefined, locale);
  const keyed = VALUE_LABEL_KEYS[key]?.[raw];
  return keyed !== undefined ? translate(keyed, undefined, locale) : raw;
}

/** 已知后端字段的标题；未知 key 回落后端原文（将来加字段不至于露出 key）。 */
export function fieldLabel(field: RuntimeField, locale: Locale = getActiveLocale()): string {
  if (field.key === "agent.max_turns") return translate("settings.runtime.field.agent.max_turns.label", undefined, locale);
  if (field.key === "agent.max_direct_children") return translate("settings.runtime.field.agent.max_direct_children.label", undefined, locale);
  if (field.key === "agent.max_resident_subagents") return translate("settings.runtime.field.agent.max_resident_subagents.label", undefined, locale);
  if (field.key === "agent.system_prompt") return translate("settings.runtime.field.agent.system_prompt.label", undefined, locale);
  if (field.key === "agent.skills_catalog_budget") return translate("settings.runtime.field.agent.skills_catalog_budget.label", undefined, locale);
  if (field.key === "power.prevent_idle_sleep") return translate("settings.runtime.field.power.prevent_idle_sleep.label", undefined, locale);
  if (field.key === "power.idle_grace_minutes") return translate("settings.runtime.field.power.idle_grace_minutes.label", undefined, locale);
  if (field.key === "power.remote_touch_minutes") return translate("settings.runtime.field.power.remote_touch_minutes.label", undefined, locale);
  if (field.key === "compact.ratio") return translate("settings.runtime.field.compact.ratio.label", undefined, locale);
  if (field.key === "compact.max_context_length") return translate("settings.runtime.field.compact.max_context_length.label", undefined, locale);
  if (field.key === "compact.user_budget_tokens") return translate("settings.runtime.field.compact.user_budget_tokens.label", undefined, locale);
  if (field.key === "compact.tool_budget_tokens") return translate("settings.runtime.field.compact.tool_budget_tokens.label", undefined, locale);
  if (field.key === "vision.max_history_images") return translate("settings.runtime.field.vision.max_history_images.label", undefined, locale);
  if (field.key === "vision.max_image_dimension") return translate("settings.runtime.field.vision.max_image_dimension.label", undefined, locale);
  if (field.key === "startup.sandbox") return translate("settings.runtime.field.startup.sandbox.label", undefined, locale);
  if (field.key === "tui.notifications") return translate("settings.runtime.field.tui.notifications.label", undefined, locale);
  if (field.key === "tui.terminal_title") return translate("settings.runtime.field.tui.terminal_title.label", undefined, locale);
  if (field.key === "tui.notification_method") return translate("settings.runtime.field.tui.notification_method.label", undefined, locale);
  if (field.key === "tui.notification_condition") return translate("settings.runtime.field.tui.notification_condition.label", undefined, locale);
  return field.label;
}

/** 已知后端字段的说明；未知 key 回落后端原文。 */
export function fieldDescription(field: RuntimeField, locale: Locale = getActiveLocale()): string {
  if (field.description === "") return "";
  if (field.key === "agent.max_turns") return translate("settings.runtime.field.agent.max_turns.description", undefined, locale);
  if (field.key === "agent.max_direct_children") return translate("settings.runtime.field.agent.max_direct_children.description", undefined, locale);
  if (field.key === "agent.max_resident_subagents") return translate("settings.runtime.field.agent.max_resident_subagents.description", undefined, locale);
  if (field.key === "agent.system_prompt") return translate("settings.runtime.field.agent.system_prompt.description", undefined, locale);
  if (field.key === "agent.skills_catalog_budget") return translate("settings.runtime.field.agent.skills_catalog_budget.description", undefined, locale);
  if (field.key === "power.prevent_idle_sleep") return translate("settings.runtime.field.power.prevent_idle_sleep.description", undefined, locale);
  if (field.key === "power.idle_grace_minutes") return translate("settings.runtime.field.power.idle_grace_minutes.description", undefined, locale);
  if (field.key === "power.remote_touch_minutes") return translate("settings.runtime.field.power.remote_touch_minutes.description", undefined, locale);
  if (field.key === "compact.ratio") return translate("settings.runtime.field.compact.ratio.description", undefined, locale);
  if (field.key === "compact.max_context_length") return translate("settings.runtime.field.compact.max_context_length.description", undefined, locale);
  if (field.key === "compact.user_budget_tokens") return translate("settings.runtime.field.compact.user_budget_tokens.description", undefined, locale);
  if (field.key === "compact.tool_budget_tokens") return translate("settings.runtime.field.compact.tool_budget_tokens.description", undefined, locale);
  if (field.key === "vision.max_history_images") return translate("settings.runtime.field.vision.max_history_images.description", undefined, locale);
  if (field.key === "vision.max_image_dimension") return translate("settings.runtime.field.vision.max_image_dimension.description", undefined, locale);
  if (field.key === "startup.sandbox") return translate("settings.runtime.field.startup.sandbox.description", undefined, locale);
  if (field.key === "tui.notifications") return translate("settings.runtime.field.tui.notifications.description", undefined, locale);
  if (field.key === "tui.terminal_title") return translate("settings.runtime.field.tui.terminal_title.description", undefined, locale);
  if (field.key === "tui.notification_method") return translate("settings.runtime.field.tui.notification_method.description", undefined, locale);
  if (field.key === "tui.notification_condition") return translate("settings.runtime.field.tui.notification_condition.description", undefined, locale);
  return field.description;
}

/** 分组标题表（当前 locale）。未知分组不在表里，由调用方回落原始 group 名。 */
export function getGroupLabels(locale: Locale = getActiveLocale()): Record<string, string> {
  const labels: Record<string, string> = {};
  for (const [group, key] of Object.entries(GROUP_LABEL_KEYS)) {
    labels[group] = translate(key, undefined, locale);
  }
  return labels;
}

/** 分组说明表（当前 locale）。 */
export function getGroupHints(locale: Locale = getActiveLocale()): Record<string, string> {
  const hints: Record<string, string> = {};
  for (const [group, key] of Object.entries(GROUP_HINT_KEYS)) {
    hints[group] = translate(key, undefined, locale);
  }
  return hints;
}

/** 兼容导出：模块加载时的分组标题。渲染路径请改用 {@link getGroupLabels}。 */
export const GROUP_LABELS: Record<string, string> = getGroupLabels();

/** 兼容导出：模块加载时的分组说明。渲染路径请改用 {@link getGroupHints}。 */
export const GROUP_HINTS: Record<string, string> = getGroupHints();

/**
 * 「运行参数」页。
 *
 * 三态是这一页的核心：`value === null` 是「未设置」，显示默认值并禁用恢复按钮；
 * 有值则显示「已设为 Y」并允许一键恢复。**绝不把 null 归一成默认值**——那正是
 * 旧 web 的 `get_config` 做过的事，它让「保存一次后所有字段都像已设置」。
 *
 * 保存只发用户改过的字段（`buildPatch`），故不会把其余项的当前值整体回写。
 */
/**
 * 成功 / 降级文案的字典 key。
 *
 * 放在模块级而不是组件内联：`describeSuccess` 由保存回调在异步路径上调用，
 * 文案必须走当前 locale（`t(key, ..., locale)`），不能把中文写死在闭包里。
 */
const SAVED_LIVE_KEY: Keyed = "settings.runtime.savedLive";
const SAVED_LEGACY_KEY: Keyed = "settings.runtime.savedLegacy";
const SANDBOX_EXCEPTION_KEY: Keyed = "settings.runtime.sandboxException";

const DEGRADED_KEYS: Record<"last_known_good" | "startup_fallback", Keyed> = {
  last_known_good: "settings.runtime.degraded.lastKnownGood",
  startup_fallback: "settings.runtime.degraded.startupFallback",
};

export function SettingsRuntimeTab({
  call,
  isMobile = false,
  subscribe,
  activeGroup,
  onActiveGroupChange,
  initialGroup,
}: {
  call: RuntimeSettingsCall;
  /**
   * 是否手机端。只影响「显示哪些组」：桌面专属组在手机端不渲染（见
   * {@link DESKTOP_ONLY_GROUPS}）。字段数据本身不受影响，草稿与 patch 仍是全量。
   *
   * 缺省 `false`（桌面），与 `SettingsModelsTab` 同一约定。
   */
  isMobile?: boolean;
  /**
   * 订阅「宿主设置已失效」，用来响应别的窗口/手机/观察器的保存。
   *
   * 由 `App` 经 `SettingsDialog` 传入，因为它需要绑定到**当前 RpcClient**；组件
   * 自己去取全局 client 会在重连后订阅到旧连接上，那台已死的宿主永远不发通知。
   */
  subscribe?: (listener: () => void) => () => void;
  /** 受控的二级分组（`null` = 一级目录）。不传则由组件自己管理。 */
  activeGroup?: string | null;
  /** 用户进入某组或返回一级目录时通知宿主。 */
  onActiveGroupChange?: (group: string | null) => void;
  /** 非受控时的初始分组（深链接 / 单独测试用）。 */
  initialGroup?: string | null;
}) {
  const { t, locale } = useI18n();
  const [fields, setFields] = useState<RuntimeField[]>([]);
  const [path, setPath] = useState("");
  const [view, setView] = useState<RuntimeSettingsView | null>(null);
  const [draftState, setDraftState] = useState<RuntimeDraftState>(emptyDraftState);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<{ ok: boolean; text: string } | null>(null);
  /**
   * 本地读请求序号：只有最后发出的那次读可以落地。
   *
   * 慢响应后到会覆盖新值（旧代码里 `setDrafts(draftsOf(...))` 直接抹掉用户输入）。
   * 不能用内容 revision 排序——它是内容标识不是序号，A→B→A 的合法序列里后端可能
   * 出现相同值。
   */
  const latestRead = useRef(0);
  /**
   * 保存期间的失效提示先攒着，保存后只补一次读。
   *
   * 保存本身会触发一次通知；立刻重读会和「保存结束的权威读」抢同一个状态。
   */
  const invalidatedDuringSave = useRef(false);
  /** 保存中标志的镜像，供订阅回调读取，避免把 `saving` 放进 effect 依赖。 */
  const savingRef = useRef(saving);
  savingRef.current = saving;

  /**
   * 读设置。
   *
   * `showSpinner` 只在**首次加载**为真：后台刷新（失效通知、保存后的权威读）必须
   * 原地更新。把表单换回「读取中…」会卸载再重挂输入框——用户在打字时别人保存
   * 一次，光标和选区就丢了，滚动位置也会跳回顶部。
   */
  const load = useCallback(async (showSpinner = false) => {
    const requestId = ++latestRead.current;
    if (showSpinner) setLoading(true);
    try {
      const parsed = parseRuntimeSettings(await call("settings/read", {}));
      // 迟到的旧读：它描述的已经不是当前状态，直接丢弃。
      if (requestId !== latestRead.current) return;
      setFields(parsed.fields);
      setView(parsed);
      // `path` 只在读成功时更新：它是页脚的上下文，读失败时保留上一次的值，
      // 免得底栏闪一下空白。
      setPath(parsed.path);
      // 只合并：未编辑过的字段跟随远端，已编辑的保留。绝不整体覆盖。
      setDraftState((state) => mergeRuntimeRead(state, parsed.fields));
      // 读成功才清掉错误提示；读失败要留着，不能被旧成功提示掩盖。
      setNotice((current) => (current && !current.ok ? null : current));
    } catch (error) {
      if (requestId !== latestRead.current) return;
      // 保留草稿：读失败时抹掉用户输入是最糟的失败模式。
      setNotice({ ok: false, text: formatError(error) });
    } finally {
      if (requestId === latestRead.current) setLoading(false);
    }
  }, [call]);

  useEffect(() => {
    void load(true);
  }, [load]);

  // 别的进程/窗口保存后就重读。通知只表示「失效」，值仍从 settings/read 取。
  //
  // `saving` 走 ref 而不是依赖项：把它放进依赖会让保存开始/结束各退订重订一次，
  // 那两次重订之间到达的通知就永久丢了——而「保存期间别人也保存了」恰恰是最需要
  // 补读的时刻。
  useEffect(() => {
    if (!subscribe) return;
    return subscribe(() => {
      if (savingRef.current) {
        invalidatedDuringSave.current = true;
        return;
      }
      void load();
    });
  }, [subscribe, load]);

  const grouped = useMemo(() => {
    // 手机端先摘掉桌面专属组，再排其余：`extra` 是把不在 `GROUP_ORDER` 里的
    // 组补到末尾，故过滤必须发生在它之前，否则被隐藏的组会经 `extra` 漏回来。
    const visible = isMobile
      ? fields.filter((f) => !DESKTOP_ONLY_GROUPS.has(f.group))
      : fields;
    const order = GROUP_ORDER.filter((group) => visible.some((f) => f.group === group));
    const extra = [...new Set(visible.map((f) => f.group))].filter(
      (group) => !order.includes(group),
    );
    return [...order, ...extra].map((group) => ({
      group,
      fields: visible.filter((f) => f.group === group),
    }));
  }, [fields, isMobile]);

  const groupLabels = useMemo(() => getGroupLabels(locale), [locale]);
  const groupHints = useMemo(() => getGroupHints(locale), [locale]);

  /**
   * 两级导航：一级是分组目录，二级是单组的字段卡片。
   *
   * 分组状态放在**草稿与保存状态之外**：切换层级绝不能动 `draftState`，
   * 否则用户在二级改了值返回一级就会把未保存的编辑丢掉。
   */
  const [internalGroup, setInternalGroup] = useState<string | null>(initialGroup ?? null);
  const currentGroup = activeGroup !== undefined ? activeGroup : internalGroup;
  const setCurrentGroup = useCallback(
    (next: string | null) => {
      if (activeGroup === undefined) setInternalGroup(next);
      onActiveGroupChange?.(next);
    },
    [activeGroup, onActiveGroupChange],
  );
  /**
   * 当前分组对应的数据。受控值指向一个已被隐藏/不存在的组时回落到一级目录：
   * 手机端切到桌面专属组、或后端删掉某组时，界面不能卡在一个空卡片上。
   */
  const selectedGroupData =
    currentGroup !== null ? (grouped.find((g) => g.group === currentGroup) ?? null) : null;

  const save = async (patch: Record<string, string | null>) => {
    if (Object.keys(patch).length === 0) return;
    // 发起保存时快照代数：保存期间若有新编辑，代数会变，那些键不能被清掉。
    //
    // 直接取本次渲染闭包里的状态：`save` 由当前渲染创建，`patch` 也来自同一份
    // 状态，所以这就是「提交那一刻」的代数。
    //
    // **不能**写在 `setDraftState` 的 updater 里顺便取出：updater 何时执行由
    // React 决定（批处理、重渲染时机），把取值当它的副作用就是在依赖内部实现
    // 细节——取到的可能是空对象，于是每个提交键都被判成「代数未变」而被清掉，
    // 保存期间的新输入随之消失。
    const editsAtSubmit: Record<string, number> = { ...draftState.edits };
    setSaving(true);
    setNotice(null);
    try {
      const receipt = parseRuntimeSettingsWrite(await call("settings/write", { patch }));
      setDraftState((state) => acknowledgeRuntimeSave(state, patch, editsAtSubmit));
      setSaving(false);
      // 保存后一次权威读：回执里的 revision 是本次提交版本，之后可能已被别的
      // 进程推进，所以直接问当前值而不是把回执当成新状态。
      invalidatedDuringSave.current = false;
      // 权威读在前、成功文案在后是有意为之，但读失败不能被成功文案盖掉：
      // spec §8.2 要求后续 read 失败必须可见，否则用户看到绿灯却不知道界面上的
      // 值可能已经不是当前值。`load` 失败时它已经把错误写进 notice，这里只在
      // notice 仍然干净（没有新的失败）时才写成功文案。
      await load();
      setNotice((current) =>
        current && !current.ok ? current : { ok: true, text: describeSuccess(receipt, patch) },
      );
    } catch (error) {
      // 服务端把 `invalid_setting` 的原因放在 message 里，直接内联显示。
      // 必须先过 formatError：RPC 失败给的是 `{code, message}` 对象，
      // 直接 String() 会渲染成 "[object Object]"。
      setNotice({ ok: false, text: formatError(error) });
      setSaving(false);
      if (invalidatedDuringSave.current) {
        invalidatedDuringSave.current = false;
        void load();
      }
    }
  };

  /**
   * 成功文案取决于宿主能力与本批内容。
   *
   * 三件事必须同时成立才敢说「热更新」：宿主报了能力版本、这批里有需要热更新的
   * 键、且没有默认沙箱这类明确例外。
   */
  const describeSuccess = (
    receipt: ReturnType<typeof parseRuntimeSettingsWrite>,
    patch: Record<string, string | null>,
  ): string => {
    if (receipt.live_apply_version !== 1) return translate(SAVED_LEGACY_KEY, undefined, locale);
    const touchesSandbox = Object.keys(patch).some((key) => key.startsWith("startup.sandbox"));
    const overridden = receipt.overridden_keys
      .filter((entry) => entry.key in patch)
      .map((entry) =>
        translate("settings.runtime.overriddenEntry", {
          key: entry.key,
          source: translate(
            entry.source === "override"
              ? "settings.runtime.overriddenBy.override"
              : "settings.runtime.overriddenBy.environment",
            undefined,
            locale,
          ),
        }, locale),
      );
    const parts = [translate(SAVED_LIVE_KEY, undefined, locale)];
    if (touchesSandbox) parts.push(translate(SANDBOX_EXCEPTION_KEY, undefined, locale));
    if (overridden.length > 0) {
      parts.push(translate("settings.runtime.notApplied", { keys: overridden.join("、") }, locale));
    }
    return parts.join(" ");
  };

  /** 「撤销改动」：草稿全部丢掉，显示值回到基线，保存按钮重新禁用。 */
  const resetDrafts = () => {
    setDraftState((state) => ({ ...state, drafts: {}, edits: {}, conflicts: [] }));
    setNotice(null);
  };

  if (loading) return <p className="p-6 text-sm text-fg-subtle">{t("settings.runtime.loading")}</p>;

  const values = visibleDrafts(draftState);
  const patch = pendingPatch(draftState);
  const dirtyCount = Object.keys(patch).length;
  const dirty = dirtyCount > 0;
  const dirtyFieldKeys = new Set(dirtyKeys(draftState));

  if (fields.length === 0) {
    return <p className="p-6 text-sm text-fg-subtle">{t("settings.runtime.empty")}</p>;
  }

  return (
    <div className="flex min-h-full flex-col">
      <div className="flex-1 space-y-6 p-6">
        {notice ? (
          <SettingsBanner
            tone={notice.ok ? "info" : "warning"}
            role={notice.ok ? "status" : "alert"}
            className="flex items-start gap-2"
          >
            <span
              aria-hidden="true"
              className={`mt-1.5 size-1.5 shrink-0 rounded-full ${
                notice.ok ? "bg-trace-success" : "bg-trace-warning"
              }`}
            />
            <span>{notice.text}</span>
          </SettingsBanner>
        ) : null}

        {view?.health?.state === "degraded" ? (
          <SettingsBanner tone="warning" role="alert">
            {t(DEGRADED_KEYS[view.snapshot_origin === "startup_fallback" ? "startup_fallback" : "last_known_good"])}
            {view.health.code ? t("settings.runtime.degraded.code", { code: view.health.code }) : ""}
            {view.health.invalid_keys.length > 0
              ? t("settings.runtime.degraded.invalidKeys", { keys: view.health.invalid_keys.join("、") })
              : ""}
          </SettingsBanner>
        ) : null}

        {draftState.conflicts.length > 0 ? (
          <SettingsBanner tone="warning" role="status">
            {t("settings.runtime.conflicts", { keys: draftState.conflicts.join("、") })}
          </SettingsBanner>
        ) : null}

        {selectedGroupData === null ? (
          <section className="overflow-hidden rounded-xl border border-line bg-surface/55 divide-y divide-line">
            {grouped.map(({ group, fields: rows }) => {
              const customCount = rows.filter((f) => f.value !== null).length;
              const hasDirty = rows.some((f) => dirtyFieldKeys.has(f.key));
              return (
                <button
                  key={group}
                  type="button"
                  data-runtime-group={group}
                  onClick={() => setCurrentGroup(group)}
                  className={`flex w-full items-center justify-between gap-4 px-4 py-3.5 text-left transition-colors hover:bg-raised/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-fg-muted/40 ${isMobile ? "min-h-11" : ""}`}
                >
                  <div className="min-w-0 flex-1">
                    <div className="text-sm font-medium text-fg">
                      {groupLabels[group] ?? group}
                    </div>
                    {groupHints[group] ? (
                      <p className="mt-0.5 text-xs text-fg-subtle">{groupHints[group]}</p>
                    ) : null}
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    {hasDirty ? (
                      <span className="rounded bg-trace-warning/15 px-1.5 py-0.5 text-[11px] font-medium text-trace-warning">
                        {t("settings.runtime.field.unsaved")}
                      </span>
                    ) : null}
                    {customCount > 0 ? (
                      <span className="rounded-full bg-raised px-2 py-0.5 text-[11px] font-normal text-fg-subtle">
                        {t("settings.runtime.customizedCount", { count: customCount })}
                      </span>
                    ) : null}
                    <span aria-hidden="true" className="text-base text-fg-subtle">›</span>
                  </div>
                </button>
              );
            })}
          </section>
        ) : (
          <section key={selectedGroupData.group} className="space-y-3">
            <div className="flex items-start justify-between gap-3 px-0.5">
              <div className="min-w-0">
                <button
                  type="button"
                  onClick={() => setCurrentGroup(null)}
                  className={`inline-flex items-center gap-1 text-xs font-medium text-fg-muted transition-colors hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 ${isMobile ? "min-h-11 -ml-1 px-1" : ""}`}
                >
                  <span aria-hidden="true">‹</span>
                  <span>{t("settings.runtime.backToGroups")}</span>
                </button>
                <div className="mt-1 flex items-center gap-2">
                  <h3 className="text-sm font-semibold text-fg">
                    {groupLabels[selectedGroupData.group] ?? selectedGroupData.group}
                  </h3>
                  {selectedGroupData.fields.filter((f) => f.value !== null).length > 0 ? (
                    <span className="rounded-full bg-raised px-2 py-0.5 text-[11px] font-normal text-fg-subtle">
                      {t("settings.runtime.customizedCount", {
                        count: selectedGroupData.fields.filter((f) => f.value !== null).length,
                      })}
                    </span>
                  ) : null}
                </div>
                {groupHints[selectedGroupData.group] ? (
                  <p className="mt-0.5 text-xs text-fg-subtle">
                    {groupHints[selectedGroupData.group]}
                  </p>
                ) : null}
              </div>
            </div>
            <div className="@container overflow-hidden rounded-xl border border-line bg-surface/55 divide-y divide-line">
              {selectedGroupData.fields.map((field) => (
                <RuntimeFieldRow
                  key={field.key}
                  field={{
                    ...field,
                    label: fieldLabel(field, locale),
                    description: fieldDescription(field, locale),
                  }}
                  value={values[field.key] ?? ""}
                  isDirty={dirtyFieldKeys.has(field.key)}
                  saving={saving}
                  onChange={(next) =>
                    setDraftState((state) => editRuntimeDraft(state, field.key, next))
                  }
                  onRestore={() => void save({ [field.key]: null })}
                  labelFor={labelFor}
                />
              ))}
            </div>
          </section>
        )}
      </div>

      <div className="sticky bottom-0 flex flex-wrap items-center justify-between gap-3 border-t border-line bg-panel/95 px-6 py-3 backdrop-blur-xs">
        <span
          className="min-w-0 flex-1 truncate font-mono text-[11px] text-fg-subtle"
          title={path}
        >
          settings.json · {path}
        </span>
        <div className="flex shrink-0 items-center gap-2.5">
          {dirty ? (
            <span className="text-xs text-trace-warning">{t("settings.runtime.dirtyCount", { count: dirtyCount })}</span>
          ) : null}
          <button
            type="button"
            disabled={saving || !dirty}
            onClick={() => resetDrafts()}
            className={SETTINGS_BTN_SECONDARY}
          >
            {t("settings.runtime.undo")}
          </button>
          <button
            type="button"
            disabled={saving || !dirty}
            onClick={() => void save(patch)}
            className={SETTINGS_BTN_PRIMARY}
          >
            {saving ? t("settings.runtime.saving") : t("settings.runtime.save")}
          </button>
        </div>
      </div>
    </div>
  );
}
