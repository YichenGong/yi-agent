import { useState, useRef, useEffect, type FormEvent } from "react";
import { t as translate, useI18n } from "../lib/i18n";
import { type PairedDevice, defaultRedeem } from "../pairing";
import { parsePairUri } from "../lib/pairUri";
import type { Scope } from "../lib/generated/Scope";
import { QrScanner } from "./QrScanner";
import type { ScanResultHandler } from "../lib/qrScanner";
import { ErrorBoundary } from "../ui/ErrorBoundary";
import { LinkIcon } from "./settings/SettingsIcons";
import {
  SETTINGS_BTN_GHOST,
  SETTINGS_BTN_PRIMARY,
  SETTINGS_BTN_SECONDARY,
  SETTINGS_INPUT_CLASS,
  SettingsBanner,
} from "./settings/SettingsPrimitives";
import { isIos, isTauriRuntime } from "../lib/platform";
import { inferWebDeviceName, sameOriginWsUrl } from "../lib/pairingUrl";
import {
  type StorageLike,
  type RemoteConfig,
  saveRemoteConfig,
  storedRemoteConfig,
} from "../lib/remoteConfig";

/**
 * 手机（iOS）首次启动的配对表单。
 *
 * 与桌面的区别是「无配置即无处可去」：`transportFactory` 在没有持久化远端配置时
 * 退回 `tauriTransport()`，而 iOS 上没有 Tauri IPC——不配对就是死路。所以这一步
 * 必须自己把凭据落盘（`saveRemoteConfig`），配对成功后由宿主重建 transport。
 *
 * 所有副作用都走注入的接缝（`redeem` / `storage`），组件本身不直接摸全局对象：
 * 单测因此能给出假的兑换器与内存 storage，并且默认值只在调用时才求值。
 */

// 四条文案保留为导出的兼容常量：既有测试 import 它们，与渲染结果（zh-CN 下）逐字比对。
// 真正渲染走 `useI18n().t(...)`（见 `t` 调用处）。这里刻意**不再写中文字面量**——
// 取值直接来自字典，既不会与字典漂移，也不会被 `i18nCoverage` 静态守卫误判成
// 硬编码。语义上它们是「当前活动语言下的取值」，默认语言（zh-CN）下即原中文串。
/** 服务端用 4401 表示「码不存在 / 已用过 / 已过期」，三者对客户端不可区分。 */
export const INVALID_CODE_TEXT = translate("pairing.invalidCode");
/** 其余失败（网络、TLS、中继不可达……）统一说法，不臆断原因。 */
export const CONNECT_FAILED_TEXT = translate("pairing.connectFailed");
/** 扫码结果不是合法配对载荷时的文案。 */
export const NOT_A_PAIRING_QR_TEXT = translate("pairing.notPairingQr");
/** 相机不可用（拒绝 / 无设备）时的文案；表单仍可手输。 */
export const CAMERA_UNAVAILABLE_TEXT = translate("pairing.cameraUnavailable");

/**
 * 从 UA 推断机型名，作为设备名的默认值。
 *
 * iPadOS 13+ 的 Safari 默认请求桌面版站点，UA 长成 `Macintosh … Mobile/…`
 * （真 Mac 桌面浏览器不会带 `Mobile`），所以要连 `Macintosh` + `Mobile` 一起认。
 * 认不出来时给 `"iPhone"`：这是 iOS 构建，设备名只是给人看的标签。
 */
export function inferDeviceName(userAgent?: string): string {
  const ua = userAgent ?? (globalThis.navigator?.userAgent ?? "");
  if (/\biPad\b/i.test(ua)) return "iPad";
  if (/\biPhone\b|\biPod\b/i.test(ua)) return "iPhone";
  if (/\bMacintosh\b/i.test(ua) && /\bMobile\b/i.test(ua)) return "iPad";
  return "iPhone";
}

/**
 * 设备名的平台默认值：iOS 沿用原有推断（认不出时 `"iPhone"`），
 * 普通浏览器 / 桌面浏览器用 `inferWebDeviceName()`（如 `"Web Browser"`）。
 */
export function defaultPairingDeviceName(): string {
  return isIos() ? inferDeviceName() : inferWebDeviceName();
}

export interface PairingScreenProps {
  /**
   * 整个提交动作的宿主实现；给了就完全接管（宿主自己负责落盘与后续跳转）。
   * 与 `redeem` 二选一，`onSubmit` 优先。
   */
  onSubmit?: (url: string, code: string, deviceName: string) => Promise<void>;
  /** 中继地址预填（深链接等），用户仍可改。 */
  initialUrl?: string;
  /** 持久化接缝；默认 `localStorage`。 */
  storage?: StorageLike;
  /** 兑换接缝；默认 `defaultRedeem`（中继 URL 走帧，直连走 `?pair=`）。 */
  redeem?: (url: string, code: string, deviceName: string) => Promise<PairedDevice>;
  /** 凭据落盘后回调——宿主据此把 transport 重算成 ws。 */
  onPaired?: () => void;
  /**
   * 重配场景的「返回」；**只在传入时渲染**。
   *
   * 首启配对无处可去（iOS 上没有 Tauri IPC），故那时不传、不渲染——首启路径
   * 的 DOM 因此逐字节不变。已配对的手机进这里则是"再看一眼凭据"，退出该是自由的。
   */
  onCancel?: () => void;
  /**
   * 宿主给的一句提示（如"此设备已被桌面移除"）；**只在传入时渲染**。
   *
   * 与组件内部的 `error` 分开：`error` 是本次提交失败的结果，`notice` 是"你为什么
   * 会看到这个界面"。不传时 DOM 不变。
   */
  notice?: string;
  /** 是否显示「扫码」按钮；默认仅 iOS（远程构建）。 */
  enableScan?: boolean;
  /**
   * 扫码接缝（测试用）：打开扫描器并把文本/错误回调进来，返回 `stop()`。
   * 缺省时用内建 `QrScanner`（真实相机）。
   */
  scan?: (
    onText: ScanResultHandler,
    onError: (e: unknown) => void,
  ) => () => void;
}

/**
 * 只认「码无效/过期」的两种拒绝形态:
 * - `code === 4401`,或文案里带 4401——**直连**路径在握手时以 4401 关帧拒绝;
 * - `code === -32001`——**中继**路径把 `pair/redeem` 当普通 JSON-RPC 调用,
 *   失败时回错误帧(见 `protocol.rs::invalid_pairing_code`),不是关帧。
 *
 * 两者都必须归到同一文案:否则经中继配对时,过期/用过的码会被误报成
 * 「无法连接服务器」,把用户引向排查网络的死路。
 */
function isInvalidCode(e: unknown): boolean {
  const code = (e as { code?: unknown } | null)?.code;
  if (code === 4401 || code === -32001) return true;
  const message = e instanceof Error ? e.message : (e as { message?: unknown } | null)?.message;
  if (typeof message !== "string") return false;
  return message.includes("4401") || message.includes("invalid or expired pairing code");
}

/**
 * 配对回包的 `scope` 落盘前的收敛。
 *
 * 与 `remoteConfig.parseScope` 同一条规则（只认协议里的三个字面量，其余按
 * `control`）：这里不 import 那个私有函数，是为了让「配对写入」与「启动读取」
 * 两条路径各自独立成立，避免为了一个三行函数把模块依赖搅在一起。
 */
function parsePairScope(raw: string): Scope {
  return raw === "observe" || raw === "admin" ? raw : "control";
}

/** `localStorage` 的默认实现；不可用（隐私模式等）时退化为无操作。 */
function defaultStorage(): StorageLike {
  try {
    const s = globalThis.localStorage;
    if (s) return s as StorageLike;
  } catch {
    // 取全局就抛（某些 webview）——落盘失败是可理解的降级点，不是崩溃点。
  }
  return { getItem: () => null, setItem: () => {}, removeItem: () => {} };
}

export function PairingScreen({
  onSubmit,
  initialUrl,
  storage,
  redeem,
  onPaired,
  onCancel,
  notice,
  enableScan,
  scan,
}: PairingScreenProps) {
  const [url, setUrl] = useState(
    () => initialUrl ?? (isTauriRuntime() ? "" : sameOriginWsUrl()),
  );
  const { t } = useI18n();
  const [code, setCode] = useState("");
  const [deviceName, setDeviceName] = useState(() => defaultPairingDeviceName());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [scanning, setScanning] = useState(false);
  const [source, setSource] = useState<"scan" | "manual">("manual");

  /**
   * 当前这次兑换的令牌。**同步占用**：任何 `setState`、外部调用、`await` 之前就
   * 写进 ref——React 的 `busy` 状态要等下一次渲染才可见，同一批次里的第二次
   * 提交（连点两次、扫码帧连发）否则会各发一次兑换请求。
   *
   * 用对象 identity 判断「还是不是我这一次」：返回/卸载会把 `active` 置 false，
   * 晚到的 resolve/reject 因此不能再落盘或跳转。
   */
  const attempt = useRef<{ active: boolean } | null>(null);
  const mounted = useRef(true);
  /** 扫描器当前是否还该接收结果；与 `scanning`（UI）分开，避免渲染延迟。 */
  const scanActive = useRef(false);

  const invalidate = () => {
    if (attempt.current) attempt.current.active = false;
    attempt.current = null;
    scanActive.current = false;
  };

  useEffect(() => {
    // StrictMode 会 setup-cleanup-setup；cleanup 已把 mounted 置 false，
    // 第二次 setup 必须重新启用，否则表单永远拒绝提交。
    mounted.current = true;
    return () => {
      mounted.current = false;
      invalidate();
    };
  }, []);

  const trimmedUrl = url.trim();
  const trimmedCode = code.trim();
  // 空输入即禁用：地址和码都非空才可能成功，先放行再报错只是浪费一次握手。
  const canSubmit = trimmedUrl.length > 0 && trimmedCode.length > 0 && !busy;
  const canScan = (enableScan ?? isIos()) && !busy;

  /**
   * 实际兑换：表单与扫码两条路径都走它。
   *
   * 返回值是**同步准入结果**：`false` 表示这次没被接受（已卸载 / 已有兑换在
   * 进行），调用方据此决定扫码帧要不要继续。异步结果只通过 `live()` 落地。
   */
  const runRedeem = (u: string, c: string, origin: "scan" | "manual"): boolean => {
    if (!mounted.current || attempt.current) return false;
    const current: { active: boolean } = { active: true };
    attempt.current = current; // 先占用，再做任何有副作用的事
    const live = () =>
      mounted.current && current.active && attempt.current === current;
    const name = deviceName.trim() || defaultPairingDeviceName();

    // 识别成功即离开相机：覆盖层必须在 `await` 之前消失。留着它等兑换结果，
    // 用户看到的就是「扫上码之后黑屏」。
    scanActive.current = false;
    setScanning(false);
    if (origin === "scan") {
      setUrl(u);
      setCode(c);
    }
    setSource(origin);
    setError(null);
    setBusy(true);

    void (async () => {
      try {
        if (onSubmit) {
          await onSubmit(u, c, name);
        } else {
          const device = await (redeem ?? defaultRedeem)(u, c, name);
          if (!live()) return;
          const config: RemoteConfig = {
            url: u,
            token: device.token,
            scope: parsePairScope(device.scope),
          };
          saveRemoteConfig(storage ?? defaultStorage(), config);
        }
        // save 与通知放在同一个同步块里：中间不得再让出执行权，否则「已落盘但
        // 用户已返回」的窗口会让宿主重建 transport 到一个已离开的页面。
        if (live()) onPaired?.();
      } catch (err) {
        if (live()) {
          setError(isInvalidCode(err) ? t("pairing.invalidCode") : t("pairing.connectFailed"));
        }
      } finally {
        if (live()) {
          attempt.current = null;
          current.active = false;
          setBusy(false);
        }
      }
    })();
    return true;
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    // 三道同步闸：`canSubmit` 里的是渲染期快照，挡不住同一批次里的第二次提交。
    if (!canSubmit || attempt.current || !mounted.current) return;
    runRedeem(trimmedUrl, trimmedCode, "manual");
  };

  /**
   * 扫到一帧文本：解析成功则回填并**自动配对**；失败返回 `false` 让扫描器继续。
   *
   * 返回 `true` 覆盖「本次帧已被接管或忽略」：扫码循环据此停机，避免同一码被
   * 连续送入、或在离开后继续回调。
   */
  const handleScanText: ScanResultHandler = (text) => {
    if (!mounted.current || !scanActive.current || attempt.current) return true;
    const parsed = parsePairUri(text); // 同步纯函数，中间没有让出执行权
    if (!parsed) {
      setError(t("pairing.notPairingQr"));
      return false; // 扫描器保持打开，可重试
    }
    runRedeem(parsed.relay, parsed.code, "scan");
    return true;
  };

  const handleScanError = () => {
    if (!mounted.current || !scanActive.current || attempt.current) return;
    scanActive.current = false;
    setError(t("pairing.cameraUnavailable"));
    setScanning(false);
  };

  const cancel = () => {
    // 先失效再通知宿主：宿主可能在 `onCancel` 里立刻卸载本组件，晚到的结果
    // 因此既不能落盘也不能跳转。
    //
    // 只失效本次尝试，不把 `mounted` 永久置 false：宿主未必立刻卸载（例如它
    // 只是切走再切回同一个实例）。同时收掉进度：已放弃的兑换不该继续显示
    // 「正在连接桌面…」，否则同一实例再挂回来时表单会永久停在 busy。
    invalidate();
    setBusy(false);
    setScanning(false);
    onCancel?.();
  };

  return (
    <div className="flex h-screen items-center justify-center bg-surface p-4 text-fg">
      <form
        aria-label={t("pairing.form")}
        onSubmit={submit}
        className="w-full max-w-md rounded-2xl border border-line bg-panel p-6 shadow-xl"
      >
        <div
          aria-hidden="true"
          className="mb-4 flex h-10 w-10 items-center justify-center rounded-xl border border-line bg-surface text-fg"
        >
          <LinkIcon />
        </div>
        <h1 className="text-base font-semibold text-fg">{t("pairing.title")}</h1>
        <p className="mt-1 text-xs leading-relaxed text-fg-subtle">
          {t("pairing.intro")}
        </p>

        {notice !== undefined && (
          <SettingsBanner tone="warning" role="status" className="mt-4">
            {notice}
          </SettingsBanner>
        )}

        <div className="mt-4">
          <label
            htmlFor="pairing-url"
            className="block text-xs font-medium text-fg-muted"
          >
            {t("pairing.url")}
          </label>
          <input
            id="pairing-url"
            type="text"
            inputMode="url"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            placeholder="wss://relay.example.com/ws?session=..."
            value={url}
            disabled={busy}
            onChange={(e) => {
              if (mounted.current && !attempt.current) setUrl(e.target.value);
            }}
            className={`${SETTINGS_INPUT_CLASS} mt-1.5`}
          />
        </div>

        <div className="mt-3">
          <label
            htmlFor="pairing-code"
            className="block text-xs font-medium text-fg-muted"
          >
            {t("pairing.code")}
          </label>
          <input
            id="pairing-code"
            type="text"
            autoCapitalize="characters"
            autoCorrect="off"
            spellCheck={false}
            placeholder="XXXX-XXXX"
            value={code}
            disabled={busy}
            onChange={(e) => {
              if (mounted.current && !attempt.current) setCode(e.target.value);
            }}
            className={`${SETTINGS_INPUT_CLASS} mt-1.5 py-2.5 text-center font-mono text-xl font-semibold tracking-[0.3em]`}
          />
        </div>

        <div className="mt-3">
          <label
            htmlFor="pairing-name"
            className="block text-xs font-medium text-fg-muted"
          >
            {t("pairing.deviceName")}
          </label>
          <input
            id="pairing-name"
            type="text"
            value={deviceName}
            disabled={busy}
            onChange={(e) => {
              if (mounted.current && !attempt.current) {
                setDeviceName(e.target.value);
              }
            }}
            className={`${SETTINGS_INPUT_CLASS} mt-1.5`}
          />
        </div>

        {error !== null && !scanning && (
          <SettingsBanner tone="danger" role="alert" className="mt-3">
            {error}
          </SettingsBanner>
        )}

        {busy && (
          <p
            role="status"
            aria-label={t("pairing.progressAria")}
            className="mt-3 text-xs text-fg-muted"
          >
            {source === "scan" ? t("pairing.progressScan") : t("pairing.progress")}
          </p>
        )}

        <button
          type="submit"
          disabled={!canSubmit}
          className={`${SETTINGS_BTN_PRIMARY} mt-4 w-full py-2.5 text-sm`}
        >
          {busy ? t("pairing.pairing") : t("pairing.submit")}
        </button>

        {onCancel && busy && (
          <p className="mt-2 text-xs text-fg-subtle">
            {t("pairing.cancelHint")}
          </p>
        )}

        {onCancel && (
          <button
            type="button"
            onClick={cancel}
            className={`${SETTINGS_BTN_GHOST} mt-2 w-full py-2 text-sm`}
          >
            {t("pairing.back")}
          </button>
        )}

        {canScan && (
          <button
            type="button"
            onClick={() => {
              if (!mounted.current || attempt.current) return;
              scanActive.current = true;
              setError(null);
              setScanning(true);
            }}
            className={`${SETTINGS_BTN_SECONDARY} mt-3 w-full py-2 text-sm`}
          >
            {t("pairing.scan")}
          </button>
        )}

        {scanning && !busy && (
          <div
            role="dialog"
            aria-label={t("pairing.scanDialog")}
            className="fixed inset-0 z-50 flex flex-col bg-black"
          >
            {/*
              头部补安全区（见 index.css 的 `.scan-overlay-bar`）：覆盖层是
              `fixed inset-0`，脱离 `body` 的安全区内边距，刘海/灵动岛会压住
              唯一的出口——用户此前看不到、也点不到它。
            */}
            <div className="scan-overlay-bar flex items-center justify-between gap-3 px-4 pb-3">
              <span className="text-xs text-white/70">{t("pairing.scanHint")}</span>
              <button
                type="button"
                onClick={() => {
                  scanActive.current = false;
                  setScanning(false);
                }}
                // 明确的出口，且触控目标 ≥44px：12px 的「取消」在手机上又小又靠边。
                className="inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center rounded px-3 text-sm text-white/90 hover:text-white"
              >
                {t("pairing.back")}
              </button>
            </div>
            <div className="relative min-h-0 flex-1">
              {/*
                相机取流的一切失败都被就地收敛：此前 `navigator.mediaDevices` 不存在
                时同步 TypeError 会逃逸出 effect、React 卸载整棵树 = 黑屏。
              */}
              <ErrorBoundary onError={handleScanError}>
                {scan ? (
                  <ScanHost scan={scan} onText={handleScanText} onError={handleScanError} />
                ) : (
                  <QrScanner onText={handleScanText} onError={handleScanError} />
                )}
              </ErrorBoundary>
              {error !== null && (
                // 覆盖层压在实时相机画面上（纯黑底），不跟主题走：语义 danger 色在
                // 浅色主题下（--trace-danger 是深红）落在黑底上对比度不足，故这里
                // 沿用覆盖层既有的「黑底白字」约定，只保留定位与安全区类。
                <p
                  role="alert"
                  className="scan-overlay-alert absolute inset-x-0 mx-auto w-fit rounded bg-black/80 px-3 py-1 text-xs text-white"
                >
                  {error}
                </p>
              )}
            </div>
          </div>
        )}
      </form>
    </div>
  );
}

/**
 * 把注入的 `scan` 接缝适配成一个挂载即开启的组件。
 *
 * 回调放进 ref 再交给 effect：`scan` 的 identity 稳定（只随 prop 变），effect 不会
 * 因为父组件每次渲染新建回调而反复开关扫描器。
 */
function ScanHost({
  scan,
  onText,
  onError,
}: {
  scan: NonNullable<PairingScreenProps["scan"]>;
  onText: ScanResultHandler;
  onError: (e: unknown) => void;
}) {
  const ref = useRef({ onText, onError });
  ref.current = { onText, onError };
  useEffect(() => {
    let active = true;
    const stop = scan(
      (text) => {
        if (!active) return true;
        try {
          const accepted = ref.current.onText(text);
          if (accepted !== false) active = false;
          return accepted;
        } catch (error) {
          active = false;
          ref.current.onError(error);
          return true;
        }
      },
      (error) => {
        if (!active) return;
        active = false;
        ref.current.onError(error);
      },
    );
    return () => {
      active = false;
      stop();
    };
  }, [scan]);
  return null;
}

/**
 * 宿主（`App`）用的判定：iOS 且没有任何已持久化的远端配置 → 必须先配对。
 *
 * `storedRemoteConfig` 对损坏/缺失的值一律返回 null，所以「读不出来」与「没配过」
 * 走同一条路：进配对表单，而不是掉进无 Tauri 的死路。
 */
export function needsPairing(
  isIos: boolean,
  storage: StorageLike = defaultStorage(),
  tauri: boolean = isTauriRuntime(),
): boolean {
  return (!tauri || isIos) && storedRemoteConfig(storage) === null;
}
