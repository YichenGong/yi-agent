import { useState } from "react";
import { LOCAL_SLOT } from "../lib/slots";
import { useI18n } from "../lib/i18n";
import { Popover } from "../ui/Popover";

/**
 * 环境切换器：本机 ↔ 各个 SSH 服务器。
 *
 * 为什么常驻在侧栏顶部（spec §6.1）：远端会话与本机会话长得一模一样——同一个
 * 转录区、同一个输入框、同一套会话列表。没有一处明确的「我现在在哪台机器上」，
 * 用户会把一条发给远端服务器的指令当成在本机跑。切换器就是那处唯一的、可点击
 * 的答案：它既显示当前环境，也是换环境的入口。
 *
 * 组件本身**不持有**任何连接状态：`servers` / `statuses` 由宿主传入，连接与切换
 * 的副作用全部通过回调交回去。这样它可以在没有任何 Tauri 的测试环境里完整渲染。
 */

/** 一条可选环境（远端服务器）。本机不在这个数组里，它由 {@link LOCAL_SLOT} 固定代表。 */
export interface EnvironmentServer {
  id: string;
  label: string;
  host: string;
}

/**
 * 宿主推送的槽位状态事件（`app-server://status/<slot>`）载荷。
 *
 * 字段名是 camelCase、可选字段缺失即省略（见 `desktop/src-tauri/src/bridge.rs`
 * 的 `StatusEvent`）。`errorCode` 是「这次断开是因为某类可恢复错误」的标记：
 * 主机指纹变更、认证失败都会带它，而 `state` 只会是 `disconnected`。
 */
export interface StatusEventPayload {
  state?: string;
  stage?: string;
  reason?: string;
  errorCode?: string;
}

export interface EnvironmentSwitcherProps {
  servers: EnvironmentServer[];
  /** 槽位 id → 状态串（`connected` / `installing` / `connecting` / `disconnected` / `error`）。 */
  statuses: Record<string, string>;
  /** 当前活动槽位：`local` 或某个服务器的 id。 */
  activeSlot: string;
  /** 槽位 id → 后台待审批条数。缺省 = 0（不显示红点）。 */
  pendingApprovalsBySlot: Record<string, number>;
  onSelectSlot: (slot: string) => void;
  onManageServers: () => void;
}

/** 状态的视觉分档：四档，未知一律按「断开」处理（不谎报已连接）。 */
type DotTone = "connected" | "busy" | "offline" | "error";

function toneOf(status: string | undefined): DotTone {
  switch (status) {
    case "connected":
      return "connected";
    case "installing":
    case "connecting":
      return "busy";
    case "error":
      return "error";
    default:
      // `disconnected`、`undefined` 与任何未来新增的未知值都落到这里：一个
      // 不认识的状态既不能画成绿的（会说谎），也不该画成红点（会误报故障）。
      return "offline";
  }
}

const DOT_CLASS: Record<DotTone, string> = {
  connected: "bg-emerald-500",
  busy: "bg-amber-400",
  offline: "bg-fg-faint",
  error: "bg-red-500",
};

/**
 * 读屏/悬浮提示用的说法；颜色本身对屏幕阅读器不可见，必须另给文字。
 *
 * 存 key 而不是文案：这个模块曾经在加载期求值一份中文常量，语言切换后那张
 * 常量不会跟着变。这里每次渲染按当前 locale 取。
 */
const DOT_LABEL_KEY: Record<
  DotTone,
  "env.dot.connected" | "env.dot.busy" | "env.dot.offline" | "env.dot.error"
> = {
  connected: "env.dot.connected",
  busy: "env.dot.busy",
  offline: "env.dot.offline",
  error: "env.dot.error",
};

function StatusDot({ status }: { status: string | undefined }) {
  const { t } = useI18n();
  const tone = toneOf(status);
  const label = t(DOT_LABEL_KEY[tone]);
  return (
    <span
      data-status-tone={tone}
      title={label}
      aria-label={label}
      className={`inline-block size-2 shrink-0 rounded-full ${DOT_CLASS[tone]}`}
    />
  );
}

function ComputerIcon() {
  return (
    <svg
      aria-hidden="true"
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="shrink-0"
    >
      <rect x="3" y="4" width="18" height="12" rx="1.5" />
      <path d="M8 20h8" />
      <path d="M12 16v4" />
    </svg>
  );
}

function ServerIcon() {
  return (
    <svg
      aria-hidden="true"
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      className="shrink-0"
    >
      <rect x="3" y="4" width="18" height="7" rx="1.5" />
      <rect x="3" y="13" width="18" height="7" rx="1.5" />
      <path d="M7 7.5h.01" />
      <path d="M7 16.5h.01" />
    </svg>
  );
}

/** 后台待审批红点：数字 + 计数，超过 99 截断（宽度是固定的，多出来的位数挤不下）。 */
function PendingBadge({ count }: { count: number }) {
  const { t } = useI18n();
  return (
    <span
      data-pending-badge={count}
      aria-label={t("env.pendingAria", { count })}
      className="ml-auto inline-flex min-w-4 shrink-0 items-center justify-center rounded-full bg-red-500 px-1 text-[10px] leading-4 text-white"
    >
      {count > 99 ? "99+" : count}
    </span>
  );
}

export function EnvironmentSwitcher({
  servers,
  statuses,
  activeSlot,
  pendingApprovalsBySlot,
  onSelectSlot,
  onManageServers,
}: EnvironmentSwitcherProps) {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const activeRemote =
    activeSlot === LOCAL_SLOT
      ? null
      : (servers.find((server) => server.id === activeSlot) ?? null);

  const choose = (slot: string) => {
    setOpen(false);
    onSelectSlot(slot);
  };

  return (
    <div className="relative">
      <button
        type="button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label={t("env.switch")}
        onClick={() => setOpen((v) => !v)}
        className={`flex w-full items-center gap-2 rounded-md border px-2 py-1.5 text-left text-xs ${
          activeRemote
            ? "border-line-strong bg-raised text-fg"
            : "border-line bg-transparent text-fg-muted hover:bg-raised/50"
        }`}
      >
        {activeRemote ? <ServerIcon /> : <ComputerIcon />}
        <span className="min-w-0 flex-1 truncate">
          {activeRemote ? activeRemote.label : t("env.local")}
        </span>
        {activeRemote ? <StatusDot status={statuses[activeRemote.id]} /> : null}
        <span aria-hidden="true" className="shrink-0 text-fg-faint">
          {open ? "▴" : "▾"}
        </span>
      </button>
      <Popover open={open} onClose={() => setOpen(false)}>
        <div
          role="menu"
          className="absolute right-2 left-2 top-full z-30 -mt-1 rounded-md border border-line-strong bg-raised py-1 shadow-xl"
        >
          <button
            type="button"
            role="menuitemradio"
            aria-checked={activeSlot === LOCAL_SLOT}
            onClick={() => choose(LOCAL_SLOT)}
            className={`flex w-full items-center gap-2 px-2 py-1.5 text-left text-xs hover:bg-surface/60 ${
              activeSlot === LOCAL_SLOT ? "text-fg" : "text-fg-muted"
            }`}
          >
            <ComputerIcon />
            <span className="min-w-0 flex-1 truncate">{t("env.local")}</span>
          </button>
          {servers.map((server) => {
            const pending = pendingApprovalsBySlot[server.id] ?? 0;
            return (
              <button
                key={server.id}
                type="button"
                role="menuitemradio"
                aria-checked={server.id === activeSlot}
                onClick={() => choose(server.id)}
                className={`flex w-full items-center gap-2 px-2 py-1.5 text-left text-xs hover:bg-surface/60 ${
                  server.id === activeSlot ? "text-fg" : "text-fg-muted"
                }`}
              >
                <ServerIcon />
                <span className="min-w-0 flex-1 truncate">{server.label}</span>
                {pending > 0 ? <PendingBadge count={pending} /> : null}
                <StatusDot status={statuses[server.id]} />
              </button>
            );
          })}
          <div className="my-1 border-t border-line" />
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setOpen(false);
              onManageServers();
            }}
            className="flex w-full items-center px-2 py-1.5 text-left text-xs text-fg-muted hover:bg-surface/60 hover:text-fg"
          >
            {t("env.manage")}
          </button>
        </div>
      </Popover>
    </div>
  );
}
