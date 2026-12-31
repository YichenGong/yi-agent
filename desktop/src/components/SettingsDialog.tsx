import { useCallback, useEffect, useRef, useState } from "react";
import { Modal } from "../ui/Modal";
import type { KeyboardEvent } from "react";
import type { Theme } from "../lib/theme";
import type { FontScale } from "../lib/fontScale";
import { SettingsGeneralTab } from "./SettingsGeneralTab";
import { SettingsFeaturesTab } from "./SettingsFeaturesTab";
import { SettingsRemoteTab } from "./SettingsRemoteTab";
import { RemoteSettings } from "../RemoteSettings";
import {
  SettingsModelsTab,
  type ModelsTargetServer,
} from "./SettingsModelsTab";
import { SettingsSkillsTab } from "./SettingsSkillsTab";
import { SettingsMcpTab } from "./SettingsMcpTab";
import { SettingsWebSearchTab } from "./SettingsWebSearchTab";
import { SettingsRuntimeTab } from "./SettingsRuntimeTab";
import { SettingsKanbanTab } from "./SettingsKanbanTab";
import { SettingsTagsTab } from "./SettingsTagsTab";
import { SettingsFlagsTab } from "./SettingsFlagsTab";
import { SettingsPageContainer } from "./settings/SettingsPrimitives";
import { CloseIcon, SettingsTabIcon } from "./settings/SettingsIcons";
import { getDefaultTagNames, type TagId } from "../lib/threadTags";
import { useAppServices } from "../contexts/AppServicesContext";
import type { Language } from "../lib/language";
import { useI18n, type MessageKey } from "../lib/i18n";
import { isTauriRuntime } from "../lib/platform";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { RpcClient } from "../lib/rpc";
import type { EnvironmentServer } from "../hooks/useRemoteEnvironments";

/**
 * 左侧 Tab 栏。加一个 Tab 只需往这张表里加项，再在下面渲染它的面板。
 *
 * `label` 存的是**文案 key** 而不是成品文案：`MCP` 这类专名在两种语言下同形，
 * 但 key 仍然走字典，免得日后出现「中文改了、英文忘改」的分叉。
 */
const TABS = [
  { id: "general", label: "settings.tabs.general" },
  // 正式版可见：灵动岛等内建特色功能不再受 build kind 闸门约束。
  { id: "features", label: "settings.tabs.features" },
  { id: "runtime", label: "settings.tabs.runtime" },
  { id: "remote", label: "settings.tabs.remote" },
  { id: "models", label: "settings.tabs.models" },
  { id: "skills", label: "settings.tabs.skills" },
  { id: "mcp", label: "settings.tabs.mcp" },
  { id: "websearch", label: "settings.tabs.webSearch" },
  { id: "kanban", label: "settings.tabs.kanban" },
  { id: "tags", label: "settings.tabs.tags" },
  // 只有 dev 构建可见；过滤在渲染期做（见 `visibleTabs`），常量表保持完整。
  { id: "flags", label: "settings.tabs.flags" },
] as const satisfies ReadonlyArray<{ id: string; label: MessageKey }>;

/** 对外可见的 Tab id：宿主用 `initialTab` 打开指定分类。 */
export type SettingsTabId = (typeof TABS)[number]["id"];

type TabId = SettingsTabId;

/** Tab 与面板的 id 约定：`aria-controls`/`aria-labelledby` 靠它俩对上。 */
const tabId = (id: TabId) => `settings-tab-${id}`;
const panelId = (id: TabId) => `settings-panel-${id}`;

export function SettingsDialog({
  open,
  isMobile = false,
  theme,
  onThemeChange,
  fontScale,
  onFontScaleChange,
  language,
  onLanguageChange,
  dynamicIslandEnabled,
  onToggleDynamicIsland,
  inferenceTelemetryEnabled,
  onToggleInferenceTelemetry,
  liveStageEnabled,
  onToggleLiveStage,
  cesDemoEnabled,
  onToggleCesDemo,
  onClose,
  onServerRemoved,
  modelsTargetServer,
  initialModelsSlot,
  initialKanbanSlot,
  autoAddRemoteServer,
  remoteEnabled,
  remoteServers,
  onBrowseRemoteServer,
  onRemoveRemoteWorkspace,
  onConnectServer,
  skillsProjects,
  skillsDefaultProject,
  mcpProjects,
  mcpDefaultProject,
  mcpThreadId,
  mcpThreadProject,
  relayUrl,
  saveRelayUrl,
  tagNames,
  saveTagName,
  appVersion,
  buildKind,
  initialTab,
}: {
  open: boolean;
  /**
   * 手机端（配对后的 iPhone 客户端）：居中弹窗改成整屏页面。由宿主把已有的
   * `useIsMobile()` 结论传下来，本组件不重复探测——`<html data-mobile>` 只能有
   * 一个设置者，两处 effect 会重复写 `dataset`。
   *
   * 只影响两件事：导航方向（`aria-orientation`）与「模型」Tab 的表格/卡片形态。
   * 其余外观覆写全在 `index.css` 的 `[data-mobile="true"]` 前缀规则里，桌面不匹配。
   */
  isMobile?: boolean;
  theme: Theme;
  onThemeChange: (theme: Theme) => void;
  /**
   * 当前字号档位。缺省时「通用」页不渲染这一节（见 `SettingsGeneralTab`）。
   */
  fontScale?: FontScale;
  onFontScaleChange?: (scale: FontScale) => void;
  /**
   * 当前界面语言偏好（三态）。缺省时「通用」页不渲染语言这一节——与字号同一
   * 口径：宿主没提供能力就不给一组点了没反应的按钮。
   */
  language?: Language;
  onLanguageChange?: (language: Language) => void;
  /**
   * 「特色功能」页的灵动岛开关。缺省 `undefined` 表示宿主没提供（手机端由宿主
   * 显式不传）：此时该页不渲染这一项，而不是给一个拨不动的复选框。
   */
  dynamicIslandEnabled?: boolean;
  onToggleDynamicIsland?: (next: boolean) => void;
  /**
   * 「特色功能」页的推理速度可视化开关。缺省 `undefined` 表示宿主没提供该能力：
   * 此时该页不渲染这一项，与灵动岛同一口径。
   */
  inferenceTelemetryEnabled?: boolean;
  onToggleInferenceTelemetry?: (next: boolean) => void;
  /**
   * 「特色功能」页的实时演播台开关。缺省 `undefined` 表示宿主没提供该能力：
   * 此时该页不渲染这一项，与灵动岛同一口径。
   */
  liveStageEnabled?: boolean;
  onToggleLiveStage?: (next: boolean) => void;
  /**
   * 「特色功能」页的 CES Demo 模式开关。缺省 `undefined` 表示宿主没提供该能力：
   * 此时该页不渲染这一项，与灵动岛同一口径。
   */
  cesDemoEnabled?: boolean;
  onToggleCesDemo?: (next: boolean) => void;
  onClose: () => void;
  /** 远端服务器被删除（`remote_remove` 成功）后通知宿主清理该槽位。 */
  onServerRemoved?: (slot: string) => void;
  /** 非空时「模型」Tab 显示远端横幅，标明当前读写的是该服务器的 models.json。 */
  modelsTargetServer?: ModelsTargetServer | null;
  /** 打开时「模型」Tab 预选的目标槽位（`"local"` 或 server id）。 */
  initialModelsSlot?: Slot | null;
  /** 打开时「看板」Tab 预选的目标槽位（`"local"` 或 server id）。 */
  initialKanbanSlot?: Slot | null;
  /** 打开「远程」Tab 时自动展开新增服务器表单（来自「添加远程工作区…」）。 */
  autoAddRemoteServer?: boolean;
  /** 远端环境闸门：关闭时远程相关入口不出现。 */
  remoteEnabled?: boolean;
  /** 已配置的远程服务器（目标选择器与远程工作区列表用）。 */
  remoteServers?: EnvironmentServer[];
  /** 某台服务器的「添加文件夹」：按需建连后打开绑定该槽位的目录选择器。 */
  onBrowseRemoteServer?: (serverId: Slot) => void | Promise<void>;
  /** 移除某台服务器已保存的远程工作区。 */
  onRemoveRemoteWorkspace?: (serverId: Slot, path: string) => void | Promise<void>;
  /** 模型页目标未连接时的一键连接接缝。 */
  onConnectServer?: (slot: Slot) => Promise<RpcClient | null>;
  /** 「技能」Tab 可选的配置项目（绝对路径）。 */
  skillsProjects?: string[];
  /** 「技能」Tab 首选项目（当前对话的工作目录）。 */
  skillsDefaultProject?: string;
  /** 「MCP」Tab 可选的配置项目（绝对路径）。 */
  mcpProjects?: string[];
  /** 「MCP」Tab 首选项目（当前对话的工作目录）。 */
  mcpDefaultProject?: string;
  /** 「MCP」Tab：当前打开的会话，用于写盘后立刻重载它的工具集。 */
  mcpThreadId?: string;
  /** 「MCP」Tab：当前会话的工作目录，用于判断「选中项目就是它自己的项目」。 */
  mcpThreadProject?: string;
  /** 中继地址预填。 */
  relayUrl?: string;
  /**
   * 「远程访问」Tab 保存侧车中继地址的接缝（桌面宿主接到 Tauri 的
   * `set_relay_url`）。缺省时保存按钮不可用（iOS 构建没有该 Tauri 命令）。
   */
  saveRelayUrl?: (value: string | null) => Promise<void>;
  /** 已解析的标签显示名（6 键齐全）。缺省时「标签」Tab 只读回退默认名。 */
  tagNames?: Record<TagId, string>;
  /** 「标签」Tab 保存单个颜色显示名的接缝（写 ui/settings/write）。 */
  saveTagName?: (tagId: TagId, name: string) => Promise<void> | void;
  /**
   * 应用版本展示串（壳版本优先、后端 `build/info` 版本兜底）。缺省或空白时
   * 「通用」页不渲染「关于」小节（见 `SettingsGeneralTab`）。
   */
  appVersion?: string;
  /**
   * 宿主经 `build/info` 得到的构建类型。只有 `"dev"` 才渲染「实验功能」Tab：
   * stable 上 `flags/*` 这些方法根本不存在（-32601），渲染出来的面板只会报错。
   */
  buildKind?: "dev" | "release" | "nogit";
  /**
   * 打开时直接落到哪个分类。由宿主传「本次打开要看的页」——看板顶栏的「并发设置」
   * 用它一步进到「看板」页，而不是让人再找一遍。不在可见表里时忽略（回落到通用）。
   */
  initialTab?: SettingsTabId;
}) {
  // 译函数叫 `tr` 而非 `t`：Tab 循环里的局部变量也叫 `t`（Tab 项），同名会遮蔽。
  const { t: tr } = useI18n();
  /**
   * 宿主能力接缝全部取自 `AppServicesContext`——这里是它们唯一的来源。
   *
   * 面板曾经还接受显式 prop 覆盖（`prop ?? services?.xxx` 双轨），但生产中
   * `App` 早就不传那些 prop 了，两条路只剩一条被走到；留着的可选 prop 只会让
   * 测试与生产走不同路径。子面板的 props 仍保留各自的窄类型（`ModelsCall` /
   * `SkillsCall` 等），与这里的 `rpcCall` 兼容，子面板隔离不被破坏。
   */
  const {
    registry,
    rpcCall,
    localRpc,
    hostInvoke,
    runtimeSettingsSubscribe,
    kanbanSettingsCall,
    flagsCall,
  } = useAppServices();

  /**
   * 模型页按槽位取客户端：远端取注册表里的活连接，本机固定取本地槽位
   * （不能用随活动槽位漂移的 `rpc()`，否则在远端会话里会写错机器）。
   */
  const getClientForSlot = useCallback(
    (slot: Slot): RpcClient | null => {
      if (slot === LOCAL_SLOT) return registry.get(LOCAL_SLOT) ?? localRpc() ?? null;
      return registry.get(slot) ?? null;
    },
    [registry, localRpc],
  );
  /**
   * 手机端的两级导航位置。桌面端恒为 `"panel"`（从不渲染分类列表）。
   *
   * 手机上分类可能有 5 个以上，等宽横条在 320pt 上放不下（第 5 格只剩 64px，
   * 「远程访问」四字溢出）。列表 → 子页的结构把横向宽度从约束里摘掉。
   */
  /**
   * 实际渲染的 Tab 表。`flags` 依赖宿主告诉我们的构建类型——不能靠「请求失败就
   * 隐藏」这种事后判断，那会让面板先闪一次错误。
   */
  const visibleTabs = TABS.filter((tab) => {
    if (tab.id === "flags") return buildKind === "dev";
    // 「远程访问」是**Tauri 桌面主机侧**的配置：铸配对码、填侧车要连的中继端点。
    // 手机是已经被配对的那一端——它既铸不出码，也改不了另一台机器的侧车地址；
    // 纯浏览器客户端也没有 Tauri 宿主（铸码/写侧车配置都走不通），故整页不出现
    // （连分类行也不留，免得点进一个空页）。
    if (tab.id === "remote" && (!isTauriRuntime() || isMobile)) return false;
    return true;
  });
  const [active, setActive] = useState<TabId>("general");
  /** 桌面端头部栏里「设置 / ⟨分类⟩」的第二段；选中的 Tab 不在可见表里时留空。 */
  const activeTab = visibleTabs.find((tab) => tab.id === active);
  const [phonePane, setPhonePane] = useState<"list" | "panel">("panel");
  /**
   * 「模型」Tab 当前预选的目标槽位。`initialModelsSlot` 只在本次打开时生效；
   * 用户在页内切换目标后由 `onTargetChange` 回写，切走再回来仍保持选择。
   */
  const [modelsSlot, setModelsSlot] = useState<Slot | null>(initialModelsSlot ?? null);
  /**
   * 「看板」Tab 当前预选的目标槽位，与 {@link modelsSlot} 同构：`initialKanbanSlot`
   * 只在本次打开时生效，用户在页内切换后由 `onTargetChange` 回写。
   */
  const [kanbanSlot, setKanbanSlot] = useState<Slot | null>(null);
  /** 从子页返回后要重新落焦的分类。`null` = 无需落焦。 */
  const [pendingFocus, setPendingFocus] = useState<TabId | null>(null);
  /** 分类行的 DOM 句柄，返回时把焦点还给对应行。 */
  const categoryRefs = useRef<Partial<Record<TabId, HTMLButtonElement | null>>>(
    {},
  );
  /** 子页的返回按钮，进入子页时落焦于此。 */
  const backRef = useRef<HTMLButtonElement | null>(null);
  // roving tabIndex：只有选中的 Tab 是 Tab 停靠点，↑↓←→ 在表内移动。
  const tabRefs = useRef<Partial<Record<TabId, HTMLButtonElement | null>>>({});
  // 打开前的焦点归处，关闭时原样还给它（通常是那个「设置」触发按钮）。
  const restoreRef = useRef<HTMLElement | null>(null);
  // 打开瞬间要落焦的 Tab：只认「本次打开」的选区，避免选区一变就重跑打开副作用。
  const activeAtOpen = useRef<TabId>("general");
  activeAtOpen.current = active;

  useEffect(() => {
    if (!open) {
      // 关闭时清掉本次打开期间的选择：否则下次正常打开「模型」/「看板」页仍停在
      // 上次看过的远端服务器上（`initialTargetSlot` 为 null 时尤其明显）。
      setModelsSlot(null);
      setKanbanSlot(null);
      return;
    }
    setModelsSlot(initialModelsSlot ?? null);
    setKanbanSlot(initialKanbanSlot ?? null);
    // 桌面端恒为 "panel"（从不渲染分类列表）；手机端每次打开都从分类列表起步——
    // 上次停在哪个子页与本次打开无关，留着会让人以为设置只有那一页。
    const requested =
      initialTab !== undefined && visibleTabs.some((tab) => tab.id === initialTab)
        ? initialTab
        : null;
    if (requested !== null) setActive(requested);
    // 指定了分类就直奔它：手机端也直接进子页，而不是先停在分类列表。
    setPhonePane(isMobile && requested === null ? "list" : "panel");
    restoreRef.current =
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    // 落焦在选中的 Tab 上：键盘用户一进来就在 tablist 里，箭头键随即可用。
    // `initialTab` 的 `setActive` 要到下一帧才生效，这里直接读它，避免焦点停在旧页。
    tabRefs.current[requested ?? activeAtOpen.current]?.focus();
    // 关闭（open 转 false）或卸载时把焦点还给来处。
    return () => restoreRef.current?.focus();
    // `visibleTabs` 由 props 推导、无独立身份，故依赖表只列输入本身。
    // `initialModelsSlot` / `initialKanbanSlot` 同属「本次打开」的快照，一并列出。
  }, [open, isMobile, initialTab, initialModelsSlot, initialKanbanSlot]);
  // 手机端进子页后落焦在「返回」：这是该页唯一的导航控件，键盘/读屏用户一进来就能
  // 退回去。桌面端没有返回按钮，该 effect 自然不生效。
  useEffect(() => {
    if (!open || !isMobile || phonePane !== "panel") return;
    backRef.current?.focus();
  }, [open, isMobile, phonePane, active]);

  // 返回列表后把焦点还给来源行。用 effect 而不是在 onClick 里直接 focus：那一刻该行
  // 还没挂载。`pendingFocus` 用完即清，故 effect 不会重复触发。掉到 body 上会让
  // 键盘/读屏用户丢掉位置。
  useEffect(() => {
    if (pendingFocus === null) return;
    categoryRefs.current[pendingFocus]?.focus();
    setPendingFocus(null);
  }, [pendingFocus]);

  if (!open) return null;

  /** 表内箭头/Home/End 导航：移动选区并同步把焦点带过去。 */
  const onTablistKeyDown = (e: KeyboardEvent) => {
    const i = visibleTabs.findIndex((t) => t.id === active);
    if (i < 0) return;
    // aria-orientation="vertical"，但左右键同样惯例可用。
    let next = i;
    if (e.key === "ArrowDown" || e.key === "ArrowRight")
      next = (i + 1) % visibleTabs.length;
    else if (e.key === "ArrowUp" || e.key === "ArrowLeft")
      next = (i - 1 + visibleTabs.length) % visibleTabs.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = visibleTabs.length - 1;
    else return;
    e.preventDefault();
    const id = visibleTabs[next].id;
    setActive(id);
    tabRefs.current[id]?.focus();
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      overlayClassName="fixed inset-0 z-50 flex items-center justify-center"
      // 该 backdrop 必须留在遮罩内、面板前：手机上由 CSS 隐藏，也是测试的选择器。
      overlayBackdrop={
        <div
          data-settings-backdrop
          className="absolute inset-0 bg-black/50"
          onClick={onClose}
        />
      }
      ariaLabel={tr("settings.dialog.title")}
      // 桌面端放宽到 86vw / max-w-4xl 并锁住纵向区间（min/max）：内容从 70vw 的
      // 窄条里放出来，同时不会在超大屏上被拉成一条。`flex` 仍是**横向**：左栏与
      // 内容并排（手机端的 `flex-direction: column` 由 `index.css` 的
      // `[data-mobile="true"] .settings-shell` 给，这里不重复声明）。手机端也不套
      // 这套尺寸——它是 `fixed inset-0` 的整屏页，`max-h` 会把高屏机型的高度截断。
      panelClassName={`settings-shell relative flex overflow-hidden rounded-xl border border-line bg-panel text-fg shadow-2xl ${
        isMobile ? "" : "h-[78vh] max-h-[760px] min-h-[520px] w-[86vw] max-w-4xl"
      }`}
    >
      {/*
        桌面：左侧竖栏 tablist（`aria-orientation="vertical"` + roving tabIndex）。
        手机：不渲染 tablist——分类列表与子页二选一。手机上留一个隐藏 tablist 会与
        可见列表争可访问名，读屏会念出两套导航。
      */}
      {!isMobile && (
        <nav
          role="tablist"
          aria-orientation="vertical"
          onKeyDown={onTablistKeyDown}
          className="settings-nav flex w-52 shrink-0 flex-col overflow-y-auto border-r border-line bg-panel-top/35 p-2.5"
        >
          {visibleTabs.map((t) => (
            <button
              key={t.id}
              id={tabId(t.id)}
              ref={(el) => {
                tabRefs.current[t.id] = el;
              }}
              role="tab"
              aria-selected={t.id === active}
              aria-controls={panelId(t.id)}
              tabIndex={t.id === active ? 0 : -1}
              onClick={() => setActive(t.id)}
              className="flex w-full items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-[13px] text-fg-muted transition-colors hover:bg-raised/60 hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 aria-selected:bg-raised aria-selected:font-medium aria-selected:text-fg aria-selected:shadow-xs"
            >
              <SettingsTabIcon tabId={t.id} className="h-4 w-4 shrink-0" />
              <span className="truncate">{tr(t.label)}</span>
            </button>
          ))}
        </nav>
      )}
      {/*
        手机端要靠 `order` 把标题栏排到 Tab 条之前（DOM 里 nav 是 shell 的第一个
        子元素，标题栏却嵌在这个包裹层里）；跨层级无法直接重排，故手机端给这一层
        `display: contents` 让它「消失」，其子元素升为 shell 的 flex item。桌面端
        该类无任何样式命中，DOM 与观感逐字节不变。
      */}
      <div className="settings-body flex min-w-0 flex-1 flex-col">
        <div className="settings-header flex shrink-0 items-center justify-between gap-3 border-b border-line bg-panel-top/60 px-5 py-3.5">
          <div className="flex min-w-0 items-center gap-2">
            {/* 手机端子页的返回：44px 触控目标，与关闭按钮同一标准。 */}
            {isMobile && phonePane === "panel" && (
              <button
                ref={backRef}
                type="button"
                aria-label={tr("settings.dialog.back")}
                onClick={() => {
                  // 记下来源分类，等列表挂载后由上面的 effect 落焦。
                  setPendingFocus(active);
                  setPhonePane("list");
                }}
                className="flex size-11 shrink-0 items-center justify-center rounded text-fg-subtle hover:text-fg"
              >
                ‹
              </button>
            )}
            {isMobile ? (
              // 手机端子页的标题保持原样（整屏页里没有左侧竖栏，靠它说明这是设置）。
              <span className="text-xs text-fg-subtle">
                {tr("settings.dialog.title")}
              </span>
            ) : (
              // 桌面端头部栏带上当前分类：宽栏下左侧 Tab 与内容相距更远，读屏与
              // 视觉上都靠这段面包屑确认「我在设置里的哪一页」。
              <>
                {/* `shrink-0`：宽分类名很长时，由分类名自己截断，别把根标签挤成两行。 */}
                <span className="shrink-0 text-xs text-fg-subtle">
                  {tr("settings.dialog.title")}
                </span>
                {activeTab && (
                  <>
                    <span aria-hidden="true" className="text-fg-faint">
                      /
                    </span>
                    <span className="truncate text-sm font-semibold text-fg">
                      {tr(activeTab.label)}
                    </span>
                  </>
                )}
              </>
            )}
          </div>
          {/* 手机端给足 44px 触控目标（Apple HIG，与抽屉按钮同一标准）——手机上
              遮罩被 CSS 隐藏，关闭只能靠这颗按钮或 Escape。桌面端收到 28px 见方，
              与头部栏 3.5 的纵向节奏对齐。 */}
          <button
            type="button"
            aria-label={tr("settings.dialog.close")}
            onClick={onClose}
            className={`flex shrink-0 items-center justify-center rounded-md text-fg-muted transition-colors hover:bg-raised hover:text-fg focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-fg-muted/40 ${
              isMobile ? "size-11" : "h-7 w-7"
            }`}
          >
            <CloseIcon className="h-4 w-4" />
          </button>
        </div>
        {isMobile && phonePane === "list" ? (
          // 分类列表：每行一个分类，点进去才渲染面板。
          <nav className="settings-categories flex min-h-0 flex-1 flex-col">
            {visibleTabs.map((t) => (
              <button
                key={t.id}
                ref={(el) => {
                  categoryRefs.current[t.id] = el;
                }}
                type="button"
                data-settings-category={t.id}
                onClick={() => {
                  setActive(t.id);
                  setPhonePane("panel");
                }}
                className="flex items-center justify-between border-b border-line px-4 text-left text-sm text-fg"
              >
                {tr(t.label)}
                <span aria-hidden="true" className="text-fg-subtle">
                  ›
                </span>
              </button>
            ))}
          </nav>
        ) : (
          // 一次只渲染选中的面板；id/aria-labelledby 在桌面端与 tablist 成对，
          // 手机端没有 tablist，故那对属性不再有匹配目标（无害，保留以免两端分叉）。
          <div
            role="tabpanel"
            id={panelId(active)}
            aria-labelledby={isMobile ? undefined : tabId(active)}
            className="settings-panel min-h-0 flex-1 overflow-y-auto"
          >
            {active === "general" ? (
              <SettingsGeneralTab
                theme={theme}
                onThemeChange={onThemeChange}
                fontScale={fontScale}
                onFontScaleChange={onFontScaleChange}
                language={language}
                onLanguageChange={onLanguageChange}
                appVersion={appVersion}
                buildKind={buildKind}
              />
            ) : active === "features" ? (
              // 桌面端拨灵动岛；手机端由子组件自己按 isMobile 收成空状态
              // （宿主本就不传开关，两处同时防呆）。
              <SettingsFeaturesTab
                isMobile={isMobile}
                dynamicIslandEnabled={dynamicIslandEnabled}
                onToggleDynamicIsland={onToggleDynamicIsland}
                inferenceTelemetryEnabled={inferenceTelemetryEnabled}
                onToggleInferenceTelemetry={onToggleInferenceTelemetry}
                liveStageEnabled={liveStageEnabled}
                onToggleLiveStage={onToggleLiveStage}
                cesDemoEnabled={cesDemoEnabled}
                onToggleCesDemo={onToggleCesDemo}
              />
            ) : active === "remote" && isTauriRuntime() && !isMobile ? (
              // 手机端整页不显示：「远程访问」配的是**桌面主机侧**的配对
              // （铸配对码、填侧车要连的中继端点）。手机是已经被配对的那一端，
              // 手机上既铸不出码，也改不了另一台机器的侧车地址。
              // 与「运行参数」页不显示 tui 组同一判据。
              // 远端项目面板排在中继设置**之前**：先有项目，才有「经中继看到
              // 哪个项目」可配。闸门关着时它自己 `return null`，不占位置。
              // 两块统一收进共享页面容器（页边距 + 纵向节奏 + `data-settings-page`
              // 挂点），与其余重做过的 Tab 同一套版式。
              <SettingsPageContainer dataPage="remote">
                <RemoteSettings
                  invoke={hostInvoke}
                  onServerRemoved={onServerRemoved}
                  autoOpenAddForm={autoAddRemoteServer}
                  onAddFolder={
                    onBrowseRemoteServer
                      ? (serverId) => {
                          // `RemoteDirPicker` 与设置弹窗同为 z-50 且后者后渲染：
                          // 不先关掉设置，选目录弹窗会被完全遮住（两个模态还会
                          // 同时抢 Esc）。选完目录会展开该远程工作区并进入草稿，
                          // 设置本就不是用户此刻要去的地方。
                          onClose();
                          void onBrowseRemoteServer(serverId);
                        }
                      : undefined
                  }
                  onConfigureModels={(serverId) => {
                    // 切到「模型」并把目标预选为这台服务器：用户点的是「给这台
                    // 机器配模型」，不是继续看远程服务器列表。
                    setModelsSlot(serverId);
                    setActive("models");
                  }}
                  onRemoveRemoteWorkspace={onRemoveRemoteWorkspace}
                />
                <SettingsRemoteTab
                  call={rpcCall}
                  initialRelayUrl={relayUrl}
                  saveRelayUrl={saveRelayUrl}
                />
              </SettingsPageContainer>
            ) : active === "models" ? (
              <SettingsModelsTab
                call={rpcCall}
                isMobile={isMobile}
                targetServer={modelsTargetServer}
                remoteEnabled={remoteEnabled}
                remoteServers={remoteServers}
                initialTargetSlot={modelsSlot ?? initialModelsSlot ?? null}
                getClientForSlot={getClientForSlot}
                onConnectServer={onConnectServer}
                onTargetChange={setModelsSlot}
              />
            ) : active === "skills" ? (
              <SettingsSkillsTab
                call={rpcCall}
                projects={skillsProjects ?? []}
                defaultProject={skillsDefaultProject}
              />
            ) : active === "mcp" ? (
              <SettingsMcpTab
                call={rpcCall}
                projects={mcpProjects ?? []}
                defaultProject={mcpDefaultProject}
                threadId={mcpThreadId}
                threadProject={mcpThreadProject}
              />
            ) : active === "runtime" ? (
              <SettingsRuntimeTab
                call={rpcCall}
                isMobile={isMobile}
                subscribe={runtimeSettingsSubscribe}
              />
            ) : active === "websearch" ? (
              <SettingsWebSearchTab call={rpcCall} />
            ) : active === "kanban" ? (
              <SettingsKanbanTab
                call={kanbanSettingsCall}
                isMobile={isMobile}
                remoteEnabled={remoteEnabled}
                remoteServers={remoteServers}
                initialTargetSlot={kanbanSlot ?? initialKanbanSlot ?? null}
                getClientForSlot={getClientForSlot}
                onConnectServer={onConnectServer}
                onTargetChange={setKanbanSlot}
              />
            ) : active === "tags" ? (
              <SettingsTagsTab
                // 兜底也按当前 locale 取：模块加载时的常量会把中文默认名冻到英文界面里。
                tagNames={tagNames ?? getDefaultTagNames()}
                onSave={saveTagName ?? (() => {})}
              />
            ) : active === "flags" ? (
              <SettingsFlagsTab call={flagsCall} />
            ) : null}
          </div>
        )}
      </div>
    </Modal>
  );
}
