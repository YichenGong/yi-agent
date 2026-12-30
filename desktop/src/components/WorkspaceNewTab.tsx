/**
 * 右栏「新建标签页」启动器（`new_tab` 标签的内容）。
 *
 * 一个线程第一次打开右栏、或关掉最后一个标签时，面板不会塌成空白，而是停在
 * 这里：居中留白 + 自适应两列卡片网格，点哪张卡就开对应功能标签。
 *
 * 布局写成 `@container` + `@[420px]:grid-cols-2`：右栏可拖宽（260–960px），
 * 用视口断点（`sm:`）判宽度会与面板实际宽度脱节——窗口很宽但面板收窄时仍
 * 挤两列，窗口窄但面板拉宽时反倒只剩一列。
 *
 * 卡片标题复用既有标签条文案（`app.detail.tab.*`），同一功能在标签条与启动器
 * 上叫同一个名字；只有描述与界面级文案是新增的 `app.workspace.*`。
 */
import type { MessageKey } from "../lib/i18n";
import { useI18n } from "../lib/i18n";
import type { SingletonTabKind } from "../hooks/useWorkspaceTabs";
import { FileIcon, type FileIconKind } from "./files/FileIcons";

export interface WorkspaceNewTabProps {
  /** 点卡片时回调，参数是与卡片对应的单例标签种类。 */
  onSelect: (kind: SingletonTabKind) => void;
  /** 推理速度遥测偏好是否打开；关时不渲染该卡片。 */
  showInference: boolean;
  /** 实时演播台实验开关是否打开；关时不渲染该卡片。 */
  showPreview: boolean;
  /** 侧边聊天实验开关是否打开；关时不渲染该卡片。 */
  showSideChat?: boolean;
  /** 正在运行的子 agent 数；> 0 时在卡片标题旁显示计数药丸。 */
  activeSubagentCount?: number;
  /** 正在运行的后台进程数；> 0 时在卡片标题旁显示计数药丸。 */
  activeProcessCount?: number;
}

interface CardSpec {
  kind: SingletonTabKind;
  icon: FileIconKind;
  titleKey: MessageKey;
  descKey: MessageKey;
  /** 计数来源：只有子 agent / 后台进程卡片带 live 计数。 */
  countKind?: "subagents" | "processes";
}

/** 卡片顺序与规格。`files` / `subagents` / `processes` 恒显示，其余按特性门控。 */
const CARD_SPECS: CardSpec[] = [
  {
    kind: "files",
    icon: "files",
    titleKey: "app.detail.tab.files",
    descKey: "app.workspace.card.files.desc",
  },
  {
    kind: "subagents",
    icon: "subagents",
    titleKey: "app.detail.tab.subagents",
    descKey: "app.workspace.card.subagents.desc",
    countKind: "subagents",
  },
  {
    kind: "processes",
    icon: "processes",
    titleKey: "app.detail.tab.processes",
    descKey: "app.workspace.card.processes.desc",
    countKind: "processes",
  },
  {
    kind: "side_chat",
    icon: "side_chat",
    titleKey: "app.detail.tab.sideChat",
    descKey: "app.workspace.card.sideChat.desc",
  },
  {
    kind: "inference",
    icon: "inference",
    titleKey: "app.detail.tab.inference",
    descKey: "app.workspace.card.inference.desc",
  },
  {
    kind: "preview",
    icon: "preview",
    titleKey: "app.detail.tab.preview",
    descKey: "app.workspace.card.preview.desc",
  },
];

export function WorkspaceNewTab({
  onSelect,
  showInference,
  showPreview,
  showSideChat = false,
  activeSubagentCount = 0,
  activeProcessCount = 0,
}: WorkspaceNewTabProps) {
  const { t } = useI18n();

  const enabled: Record<SingletonTabKind, boolean> = {
    files: true,
    subagents: true,
    processes: true,
    inference: showInference,
    preview: showPreview,
    side_chat: showSideChat,
  };

  const countFor = (spec: CardSpec): number => {
    if (spec.countKind === "subagents") return activeSubagentCount;
    if (spec.countKind === "processes") return activeProcessCount;
    return 0;
  };

  return (
    <section
      aria-label={t("app.workspace.newTabTitle")}
      className="@container flex min-h-0 flex-1 flex-col overflow-y-auto bg-surface"
    >
      <div className="mx-auto flex w-full max-w-2xl flex-col px-4 py-8 @[480px]:px-6 @[480px]:py-10">
        <header className="mb-5">
          <h2 className="text-base font-semibold tracking-tight text-fg">
            {t("app.workspace.newTabTitle")}
          </h2>
          <p className="mt-1 text-xs leading-5 text-fg-subtle">
            {t("app.workspace.newTabSubtitle")}
          </p>
        </header>

        <div className="grid grid-cols-1 gap-2.5 @[420px]:grid-cols-2">
          {CARD_SPECS.filter((spec) => enabled[spec.kind]).map((spec) => {
            const count = countFor(spec);
            return (
              <button
                key={spec.kind}
                type="button"
                data-workspace-card={spec.kind}
                onClick={() => onSelect(spec.kind)}
                className="group flex items-start gap-3 rounded-xl border border-line bg-panel/60 p-3.5 text-left transition duration-150 hover:-translate-y-px hover:border-line-strong hover:bg-raised hover:shadow-sm active:translate-y-0 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg-subtle motion-reduce:transition-none"
              >
                <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-line bg-surface text-fg-subtle transition-colors duration-150 group-hover:border-accent-border group-hover:text-accent-fg">
                  <FileIcon kind={spec.icon} className="h-[18px] w-[18px]" />
                </span>
                <span className="min-w-0 flex-1">
                  <span className="flex flex-wrap items-center gap-1.5 text-sm font-medium text-fg">
                    <span>{t(spec.titleKey)}</span>
                    {count > 0 ? (
                      <span className="rounded-full border border-line-strong bg-surface px-1.5 py-px text-[11px] font-medium tabular-nums text-fg-muted">
                        {count}
                      </span>
                    ) : null}
                  </span>
                  <span className="mt-1 block text-xs leading-5 text-fg-subtle">
                    {t(spec.descKey)}
                  </span>
                </span>
              </button>
            );
          })}
        </div>
      </div>
    </section>
  );
}
