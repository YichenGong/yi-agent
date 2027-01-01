import { useEffect, useRef, useState } from "react";
import QRCode from "qrcode";
import { buildPairUri, phoneRelayUrl } from "../lib/pairUri";
import { getActiveLocale, t as translate, useI18n } from "../lib/i18n";
import { DeviceIcon, QrPlaceholderIcon } from "./settings/SettingsIcons";
import {
  SETTINGS_BTN_DANGER,
  SETTINGS_BTN_PRIMARY,
  SETTINGS_BTN_SECONDARY,
  SETTINGS_INPUT_CLASS,
  SettingsBanner,
  SettingsEmptyState,
  SettingsSection,
} from "./settings/SettingsPrimitives";

/**
 * 桌面「远程访问」设置页。
 *
 * 三件事：铸一枚配对码给手机输、出示中继地址让用户知道该往手机里填什么、
 * 列出/撤销已配对设备。
 *
 * 所有 RPC 都走注入的 `call` 接缝（形如 `RpcClient.request`），组件不碰全局：
 * 单测因此能给出一个假调用器，纯逻辑（错误映射、倒计时、行删除）无需真服务端。
 */

/** `call` 的接缝形状，与 `RpcClient.request` 一致。 */
export type RemoteCall = (method: string, params: unknown) => Promise<unknown>;

export interface SettingsRemoteTabProps {
  /** RPC 接缝；缺省时组件仍渲染（只读演示），但按钮不可用。 */
  call?: RemoteCall;
  /** 中继地址预填（宿主从已持久化的远端配置里读），用户仍可改。 */
  initialRelayUrl?: string;
  /**
   * 保存「本机侧车要连的中继地址」的接缝（桌面宿主接到 Tauri 的 `set_relay_url`）。
   * 空串按其语义传 `null`（清除配置 → 侧车回到纯 stdio）。缺省时保存按钮不可用。
   */
  saveRelayUrl?: (value: string | null) => Promise<void>;
}

/** 一条 `pair/create` 结果。 */
export interface PairingCodePayload {
  code: string;
  expires_in: number;
}

/** 一台已配对设备（`device/list` 的行）。 */
export interface PairedDeviceRow {
  id: string;
  name: string;
  scope: string;
  created_at?: number;
  last_seen_at?: number;
}

/**
 * 服务端拒绝「非管理员」。桌面 stdio 客户端是 Admin；网络客户端一律得这个码。
 *
 * 模块级常量保留为**兼容导出**：错误映射在异步路径上无法拿 React 上下文，走
 * 模块级 `t()`。渲染文案请用组件内的 `t("settings.remote.adminRequired")`。
 */
export function adminRequiredText(locale = getActiveLocale()): string {
  return translate("settings.remote.adminRequired", undefined, locale);
}

/** 无 `call`（宿主没接缝）时的中性提示：不是错误，只是这个面板没接通。 */
export function disconnectedText(locale = getActiveLocale()): string {
  return translate("settings.remote.disconnected", undefined, locale);
}

/** 兼容导出：模块加载时的文案。渲染路径请改用组件内的 `t()`。 */
export const ADMIN_REQUIRED_TEXT = adminRequiredText();
/** 兼容导出：模块加载时的文案。渲染路径请改用组件内的 `t()`。 */
export const DISCONNECTED_TEXT = disconnectedText();

function isAdminRequired(e: unknown): boolean {
  return (e as { code?: unknown } | null)?.code === -32014;
}

/**
 * 把任意抛出错映射成一句给人看的话。
 *
 * `-32014` 单独说「需要桌面端权限」——这是网络客户端（Control scope）的必然结局，
 * 点名原因比回显协议码有用；其余错误优先回显服务端文案，退而求其次 toString。
 */
function errorText(e: unknown): string {
  if (isAdminRequired(e)) return adminRequiredText();
  const message = (e as { message?: unknown } | null)?.message;
  if (typeof message === "string" && message.length > 0) return message;
  return e instanceof Error ? e.message : String(e);
}

export function SettingsRemoteTab({
  call,
  initialRelayUrl,
  saveRelayUrl,
}: SettingsRemoteTabProps) {
  const { t } = useI18n();
  const [relayUrl, setRelayUrl] = useState(initialRelayUrl ?? "");
  const [code, setCode] = useState<string | null>(null);
  const [remaining, setRemaining] = useState(0);
  const [devices, setDevices] = useState<PairedDeviceRow[]>([]);
  const [deviceError, setDeviceError] = useState<string | null>(null);
  const [codeError, setCodeError] = useState<string | null>(null);
  const [minting, setMinting] = useState(false);
  const [revokingId, setRevokingId] = useState<string | null>(null);
  // 保存状态：null 未保存过、true「已保存，正在重连」、字符串为失败原因。
  const [saveState, setSaveState] = useState<null | true | string>(null);
  /**
   * 上一次「已经落盘」的中继地址（首尾已 trim）。
   *
   * 脏标记不能直接对着 `initialRelayUrl` 比：宿主不一定会立刻把新值回灌成 prop，
   * 那时保存按钮会一边显示「已保存」、一边还亮着「有事要做」的主按钮样式。
   */
  const [savedRelayUrl, setSavedRelayUrl] = useState(() =>
    (initialRelayUrl ?? "").trim(),
  );
  // 宿主后来把新配置读回来时，以它为准。
  useEffect(() => {
    setSavedRelayUrl((initialRelayUrl ?? "").trim());
  }, [initialRelayUrl]);

  // 倒计时句柄。每次铸新码都先清旧的，卸载时也必须清——否则测试会看到悬挂的定时器。
  const timer = useRef<ReturnType<typeof setInterval> | null>(null);

  const refreshDevices = async () => {
    if (!call) return;
    try {
      const result = (await call("device/list", {})) as {
        devices?: PairedDeviceRow[];
      };
      setDevices(result?.devices ?? []);
      setDeviceError(null);
    } catch (e) {
      setDevices([]);
      setDeviceError(errorText(e));
    }
  };

  useEffect(() => {
    void refreshDevices();
    return () => {
      if (timer.current !== null) clearInterval(timer.current);
    };
    // 仅挂载时拉一次；`call` 变化由宿主重建组件处理。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // 配对码旁的二维码：码与中继地址都就绪才渲染。地址为空时退回纯文本码（降级）。
  // 二维码要装的是**手机侧**端点：字段里填的是电脑侧 `/connect`，手机得连 `/ws`，
  // 故派生后再编码（两路由不同，原样塞会让手机注册成 agent）。派生失败则退回原值。
  //
  // 以 `<img src="data:image/svg+xml…">` 而非内联 SVG 呈现：图片自带独立文档，
  // 应用内的 CSS（深色主题的文字色、字体）不会渗进码图，且能放进纯白静区外框
  // ——扫码枪/相机靠的就是这块浅色留白。`QRCode.toString` 是确定性本地输出，
  // 编成 data URL 无需 canvas（jsdom 里 `toDataURL` 不可用）。
  const [qrDataUrl, setQrDataUrl] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    if (code === null || relayUrl.trim().length === 0) {
      setQrDataUrl(null);
      return;
    }
    const phone = phoneRelayUrl(relayUrl.trim()) ?? relayUrl.trim();
    QRCode.toString(buildPairUri(phone, code), { type: "svg", margin: 1 })
      .then((svg) => {
        if (!cancelled) {
          setQrDataUrl(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`);
        }
      })
      .catch(() => {
        if (!cancelled) setQrDataUrl(null);
      });
    return () => {
      cancelled = true;
    };
  }, [code, relayUrl]);

  const mint = async () => {
    if (!call) return;
    setMinting(true);
    setCodeError(null);
    try {
      const result = (await call("pair/create", {})) as PairingCodePayload;
      const total = Math.max(0, Math.floor(result.expires_in));
      if (timer.current !== null) clearInterval(timer.current);
      setCode(result.code);
      setRemaining(total);
      timer.current = setInterval(() => {
        setRemaining((n) => {
          if (n <= 1) {
            if (timer.current !== null) clearInterval(timer.current);
            timer.current = null;
            return 0;
          }
          return n - 1;
        });
      }, 1000);
    } catch (e) {
      setCodeError(errorText(e));
    } finally {
      setMinting(false);
    }
  };

  const revoke = async (id: string) => {
    if (!call) return;
    setRevokingId(id);
    setDeviceError(null);
    try {
      // 服务端 ack 的字段名是 `revoked`（`server.rs` 的 `device/revoke` 分支）。
      // 曾误读 `removed`——`undefined` 恒为假，于是服务端已经删掉记录、UI 却
      // 什么都不做：按钮看起来「点了没用」。
      const result = (await call("device/revoke", { device_id: id })) as { revoked?: boolean };
      // 只有服务端确认删掉才撤行；`revoked:false` 说明它还在。
      if (result?.revoked) setDevices((rows) => rows.filter((row) => row.id !== id));
    } catch (e) {
      setDeviceError(errorText(e));
    } finally {
      setRevokingId(null);
    }
  };

  /**
   * 保存本机侧车要连的中继地址。空白 → `null`（清除配置，侧车回到纯 stdio）。
   *
   * 宿主在落盘后会杀掉侧车让监管循环用新值重启，故成功提示是「已保存，正在重连」。
   */
  const save = async () => {
    if (!saveRelayUrl) return;
    setSaveState(null);
    const value = relayUrl.trim();
    try {
      await saveRelayUrl(value.length === 0 ? null : value);
      setSavedRelayUrl(value);
      setSaveState(true);
    } catch (e) {
      setSaveState(errorText(e));
    }
  };

  // 「有未保存改动」时才用主按钮：保存按钮的主/次态本身就是「是否有事要做」的提示。
  const dirty = relayUrl.trim() !== savedRelayUrl;

  return (
    <div className="space-y-6">
      <SettingsSection
        title={t("settings.remote.pairCodeLabel")}
        dataSection="remote-pairing"
        dataSettingKey="remote.pairing"
      >
        {/* `@container` 必须挂在父层：容器查询只作用于**后代**，与 `@md:` 写在同一
            元素上时永远不生效（卡片宽度随弹窗变化，故按容器宽而非视口宽断行）。 */}
        <div className="@container p-4">
          <div className="grid grid-cols-1 gap-5 @md:grid-cols-[1fr_auto] @md:items-center">
            <div className="min-w-0 space-y-3">
              <p className="text-xs leading-relaxed text-fg-subtle">
                {t("settings.remote.qrHintPrefix")}
                <strong className="font-medium text-fg-muted">
                  {t("settings.remote.phoneEndpoint")}
                </strong>
                （<code>…/ws?session=…</code>）{t("settings.remote.qrHintBody")}
                <strong className="font-medium text-fg-muted">
                  {t("settings.remote.desktopEndpoint")}
                </strong>
                （<code>…/connect?session=…</code>）{t("settings.remote.qrHintSuffix")}
              </p>

              {code !== null && (
                <div className="flex flex-wrap items-center gap-2.5">
                  <div
                    aria-label={t("settings.remote.pairCodeLabel")}
                    className="rounded-lg bg-panel/60 px-4 py-3 font-mono text-2xl font-semibold tracking-[0.28em] text-fg"
                  >
                    {code}
                  </div>
                  <span className="rounded-full border border-line bg-raised/60 px-2 py-1 text-xs text-fg-subtle">
                    {t("settings.remote.remaining", { seconds: remaining })}
                  </span>
                </div>
              )}

              <button
                type="button"
                onClick={() => void mint()}
                disabled={!call || minting}
                className={SETTINGS_BTN_PRIMARY}
              >
                {minting ? t("settings.remote.minting") : t("settings.remote.mint")}
              </button>

              {codeError !== null && (
                <SettingsBanner tone="danger" role="alert">
                  {codeError}
                </SettingsBanner>
              )}
            </div>

            <div className="justify-self-start @md:justify-self-end">
              {qrDataUrl !== null ? (
                // `bg-white` 是全局唯一的字面颜色例外：二维码对比度规范要求浅色静区。
                <div className="inline-flex items-center justify-center rounded-xl bg-white p-3 shadow-xs">
                  <img
                    src={qrDataUrl}
                    alt={t("settings.remote.qrLabel")}
                    aria-label={t("settings.remote.qrLabel")}
                    className="h-40 w-40 block"
                  />
                </div>
              ) : (
                // 占位框与真实二维码同尺寸：拿到码前后右栏不跳动。
                <div className="flex h-[184px] w-[184px] items-center justify-center rounded-xl bg-panel/50 text-fg-faint">
                  <QrPlaceholderIcon />
                </div>
              )}
            </div>
          </div>
        </div>
      </SettingsSection>

      <SettingsSection
        title={t("settings.remote.relayLabel")}
        dataSection="remote-relay"
        dataSettingKey="remote.relay"
      >
        <div className="space-y-3 p-4">
          <div className="space-y-1.5">
            <div className="flex flex-col gap-2 sm:flex-row sm:items-center">
              {/* 区块标题已经是同一句话，可见的 label 只会把标题重复印一遍；保留
                  `sr-only` 的 label，输入框的可访问名依然是它。放在这一行里（绝对
                  定位，不占位）而不是外层 `space-y` 栈里：否则它虽然不可见，
                  `space-y-1.5` 仍会给下一个兄弟补出 6px 的空档。 */}
              <label htmlFor="remote-relay-url" className="sr-only">
                {t("settings.remote.relayLabel")}
              </label>
              <input
                id="remote-relay-url"
                type="text"
                inputMode="url"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                placeholder="wss://relay.example.com/connect?session=..."
                value={relayUrl}
                onChange={(e) => setRelayUrl(e.target.value)}
                className={SETTINGS_INPUT_CLASS}
              />
              <button
                type="button"
                onClick={() => void save()}
                disabled={!saveRelayUrl}
                className={`${dirty ? SETTINGS_BTN_PRIMARY : SETTINGS_BTN_SECONDARY} shrink-0`}
              >
                {t("settings.remote.save")}
              </button>
            </div>
            <p className="text-xs leading-relaxed text-fg-subtle">
              {t("settings.remote.relayHintPrefix")}
              <code>…/connect?session=…</code>
              {t("settings.remote.relayHintMiddle")}
              <code>…/ws?session=…</code>。
            </p>
          </div>

          {saveState === true && (
            <SettingsBanner tone="success" role="status">
              {t("settings.remote.savedReconnecting")}
            </SettingsBanner>
          )}
          {typeof saveState === "string" && (
            <SettingsBanner tone="danger" role="alert">
              {saveState}
            </SettingsBanner>
          )}
        </div>
      </SettingsSection>

      <SettingsSection
        title={t("settings.remote.devicesTitle")}
        dataSection="remote-devices"
        dataSettingKey="remote.devices"
      >
        {deviceError !== null && (
          <div className="p-4">
            <SettingsBanner tone="danger" role="alert">
              {deviceError}
            </SettingsBanner>
          </div>
        )}
        {devices.length === 0 ? (
          deviceError === null && (
            <SettingsEmptyState
              icon={<DeviceIcon />}
              title={
                call ? t("settings.remote.noDevices") : t("settings.remote.disconnected")
              }
            />
          )
        ) : (
          <ul className="divide-y divide-line">
            {devices.map((device) => (
              <li
                key={device.id}
                className="flex items-center justify-between gap-3 px-4 py-3"
              >
                <div className="flex min-w-0 items-center gap-2.5">
                  <DeviceIcon className="h-4 w-4 shrink-0 text-fg-subtle" />
                  <div className="min-w-0">
                    <p className="truncate text-sm font-medium text-fg">{device.name}</p>
                    <p className="text-xs text-fg-subtle">{device.scope}</p>
                  </div>
                </div>
                <button
                  type="button"
                  aria-label={t("settings.remote.revokeDevice", { name: device.name })}
                  onClick={() => void revoke(device.id)}
                  disabled={!call || revokingId === device.id}
                  className={`${SETTINGS_BTN_DANGER} shrink-0`}
                >
                  {t("settings.remote.revoke")}
                </button>
              </li>
            ))}
          </ul>
        )}
      </SettingsSection>
    </div>
  );
}
