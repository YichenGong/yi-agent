import { useEffect, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { isRemoteClient, isTauriRuntime } from "../lib/platform";
import {
  applyTheme,
  readCachedTheme,
  resolveTheme,
  watchSystemTheme,
  type ResolvedTheme,
  type Theme,
} from "../lib/theme";
import {
  applyFontScale,
  defaultFontScale,
  readCachedFontScale,
  type FontScale,
} from "../lib/fontScale";
import {
  applyLanguage,
  readCachedLanguage,
  type Language,
} from "../lib/language";
import { formatError } from "../lib/errorMessage";
import { t } from "../lib/i18n";
import type { RpcClient } from "../lib/rpc";

/**
 * 把已解析的二态色板同步给原生标题栏。
 *
 * Windows 由系统绘制标题栏（`decorations: true`）：原生标题栏配色只认
 * `setTheme`，不认页面的 `data-theme`，不同步就会出现「深色页面顶一条亮白
 * 标题栏」。仅 Tauri 桌面壳有窗口 API；浏览器/iOS 直接跳过。窗口 API 在
 * 特殊宿主（缺 metadata 的测试桩、权限未授予）可能**同步**抛错或返回被拒绝的
 * Promise，两种都静默吞掉——标题栏配色失败绝不能影响页面色板。
 */
function syncTitlebarTheme(resolved: ResolvedTheme): void {
  if (!isTauriRuntime()) return;
  try {
    void getCurrentWindow()
      .setTheme(resolved === "dark" ? "dark" : "light")
      .catch(() => {});
  } catch {
    /* 见上：失败不影响页面色板 */
  }
}

/**
 * 设置关注点：设置页与配对界面的开合、首启引导、本机侧车的中继地址、主题。
 *
 * 归属判据是「这是**哪台**客户端的设置」——答案只有一个：本机。所以这批状态
 * 没有会话维度，也不随切会话重置：`settingsOpen` 是模态开合；`relayUrl`/`theme`
 * 是本机偏好（权威在服务端 `preferences.json`，localStorage 只是首屏缓存）；
 * `onboarding` 是首启一次性的引导；
 * `pairingVersion`/`repairing`/`repairNotice` 是「这台设备还能不能用」的配对态。
 *
 * `rpc` 是 4a-4d 那条「取客户端」的 getter：未连接时返回 null。`changeTheme`
 * 逐字保留搬移前的形状——它**不**`return`，而是直接 `.then(ok, fail)`：主题是
 * 乐观更新，写入失败必须自己回退到已确认的基线，静默放弃会把界面留在服务端并
 * 不认可的主题上（故与 diff/进程那套「读不到就静默」的语义不同）。
 *
 * `setCurrentError` 不是本关注点的状态，而是 `changeTheme` 写失败时落回 App 层的
 * 那笔写入（对话里的红字），故由调用方注入。它现在经 `ThreadStore.setSessionError`
 * 落盘，写入即通知订阅者，故失败回退**不需要**额外的强制重渲染 tick——原先跟在
 * 每处 `setCurrentError(...)` 后面的手动重渲染 tick 已随之删除。`saveRelayUrl` 的两条守卫
 * （`isRemoteClient()` 与动态 `invoke`）逐字保留：只有桌面构建有侧车与那条 Tauri
 * 命令，iOS 是纯 ws 客户端，接缝传 undefined 让保存按钮不可用。
 *
 * 跨关注点的编排留在 App（生命周期 effect 与 JSX）：`ui/settings/updated` 的跟随、
 * `ui/settings/read` 的采纳（含「用户已触碰过，旧值不得覆盖」的判据）、4401 进重配、
 * 握手成功时重新武装提示、`OnboardingWizard` 的 `onDone`（它还要 `restartSidecar`/
 * `modelCall`）都还在那边。故本 hook 把 `setTheme`/`themeTouchedRef`/
 * `confirmedThemeRef`/`setOnboarding`/`setRepairing`/`setRepairNotice`/`setRelayUrl`/
 * `repairingRef`/`repairDismissedRef` 一并返回，供那些现场直接读改写。
 */
export function useSettingsState({
  rpc,
  setCurrentError,
  isMobile,
}: {
  /** 取当前的 RPC 客户端；未连接即 null（`changeTheme` 据此把写入整段跳过）。 */
  rpc: () => RpcClient | null;
  /** 往当前会话的 session 上写一条错误（主题写失败的那条红字）。 */
  setCurrentError: (msg: string) => void;
  /**
   * 是否手机端（配对后的 iPhone 客户端）。**唯一用途**是决定字号偏好的归属：
   * 两个平台各占 `preferences.json` 里的一个键，默认档也不同（手机 small、
   * 桌面 standard）。由 App 传下已有的 `useIsMobile()` 结论，本 hook 不重复探测。
   */
  isMobile?: boolean;
}) {
  // 首启引导：`needed && !dismissed` 时用向导盖住主界面。读失败一律按「不需要」
  // 处理，绝不因为一个读失败挡住主界面（见 handshake）。
  const [onboarding, setOnboarding] = useState<{ needed: boolean; reasons: string[] }>({
    needed: false,
    reasons: [],
  });
  // iOS 首启：没有远端配置时先配对。版本号是「让 transport 重算」的触发器——
  // 配对落盘后加一，下面那个 effect 才第一次真正建客户端（此前被
  // `needsPairing` 挡住），这一次读到的是 ws 配置。
  const [pairingVersion, setPairingVersion] = useState(0);
  /**
   * 手机端「重新配对」：true 时全屏呈现配对界面。
   *
   * **非破坏性**——不动已存配置，提交成功才覆盖；点「返回」即回原离线态。
   * 首启配对走 `needsPairing`，与此独立（首启优先）。
   */
  const [repairing, setRepairing] = useState(false);
  /** 自动进入重配时展示的原因（如凭据被移除）；手动进入或返回后清空。 */
  const [repairNotice, setRepairNotice] = useState<string | null>(null);
  /**
   * effect 闭包读不到最新 state，故用 ref 判断「是否已在重配界面」，避免重复进入。
   * 每次渲染同步一次。
   */
  const repairingRef = useRef(false);
  repairingRef.current = repairing;
  /**
   * 用户是否已对"此设备已被移除"这一自动提示做过回答（点了返回）。
   *
   * 没有它，「返回」形同虚设：后台退避重连每轮都会再撞上 4401，于是每轮都把
   * 用户弹回去——用户的决定被反复撤销。握手成功（真的连上了）时重新武装，
   * 因为那之后凭据若再失效就是一件新事，该再提示一次。
   */
  const repairDismissedRef = useRef(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // 「本机侧车要连的中继地址」：首屏由 ui/settings/read 回填，用户在设置页改后
  // 经 Tauri `set_relay_url` 落盘并触发侧车重启。
  const [relayUrl, setRelayUrl] = useState("");
  // 首屏先用缓存渲染，连上后以 ui/settings/read 的权威值为准。
  // 默认「跟随系统」：没有缓存的新用户不该被替着挑一个深色。
  const [theme, setTheme] = useState<Theme>(() => readCachedTheme() ?? "auto");
  // 挂载后主题是否已被更新的选择触碰过（ui/settings/updated 通知或用户
  // changeTheme）。首屏 read 在途时若被触碰，read 返回的旧值不得覆盖它。
  const themeTouchedRef = useRef(false);
  // 服务端已确认（或首屏 read 采纳）的主题，即「乐观更新可以回退到」的基线。
  // 用 ref 而非 state：写失败的回调读到的是最新基线，而不是某次调用时刻的
  // 陈旧闭包值——否则并发写会退回到中间态（见 changeTheme）。
  const confirmedThemeRef = useRef<Theme>(readCachedTheme() ?? "auto");

  // 字号档位：与主题同构（乐观更新 + 写失败回退），但**按平台分键**。
  // 初值先看首屏缓存，没有才用本平台默认——这样手机首帧就是小档，不会先按
  // 桌面的标准档渲染一帧再跳变。
  const [fontScale, setFontScale] = useState<FontScale>(
    () => readCachedFontScale() ?? defaultFontScale(isMobile ?? false),
  );
  // 用户是否已改过档位。首屏 `ui/settings/read` 在途期间若已被触碰，迟到的旧值
  // 不得覆盖它（与 `themeTouchedRef` 同一理由与同一做法）。
  const fontScaleTouchedRef = useRef(false);
  // 服务端已确认的档位，即「写入失败可以回退到」的基线。用 ref 而非 state：
  // 失败回调读到的是最新基线，而不是某次调用时刻的陈旧闭包值。
  const confirmedFontScaleRef = useRef<FontScale>(
    readCachedFontScale() ?? defaultFontScale(isMobile ?? false),
  );

  // 界面语言：三态偏好（跟随系统 / 简体中文 / English），与主题、字号同构。
  // 默认「跟随系统」——没有缓存的新用户由操作系统语言决定，而不是被替着挑一个。
  const [language, setLanguage] = useState<Language>(() => readCachedLanguage() ?? "auto");
  // 用户是否已改过语言。首屏 `ui/settings/read` 在途期间若已被触碰（用户点了
  // 分段按钮，或另一台设备推了 `ui/language/updated`），迟到的旧值不得覆盖它。
  const languageTouchedRef = useRef(false);
  // 服务端已确认（或首屏 read 采纳、或通知推来）的语言，即乐观更新可以回退到的
  // 基线。用 ref 而非 state：失败回调读到的是最新基线，而不是陈旧闭包值。
  const confirmedLanguageRef = useRef<Language>(readCachedLanguage() ?? "auto");

  /**
   * 按平台取 `preferences.json` 里的键名。
   *
   * 两个键共处一个文件（配对手机经 ws 写的是桌面主机那份），写错键就会一端
   * 改字号、另一端观感跟着变。
   */
  const fontScaleKey = isMobile ? "font_scale_ios" : "font_scale_desktop";

  /**
   * 保存侧车的中继地址（设置页「远程访问」的保存按钮调用）。
   *
   * 只有桌面构建有侧车与这条 Tauri 命令；iOS 是纯 ws 客户端，接缝传 undefined
   * 让保存按钮不可用（与 `pickDirectory` 的守卫同一口径）。落盘由宿主完成，并会
   * 杀掉侧车让监管循环用新值重启；成功后本地状态跟上，失败原样抛出由组件内联提示。
   */
  const saveRelayUrl = async (value: string | null): Promise<void> => {
    if (isRemoteClient()) throw new Error(t("common.misc.remoteCannotSetSidecar"));
    const { invoke } = await import("@tauri-apps/api/core");
    await invoke("set_relay_url", { url: value });
    setRelayUrl(value ?? "");
  };

  /**
   * 改字号：立即生效并落盘，失败回退到最近一次已确认的档位。
   *
   * 与 `changeTheme` 逐字同构——包括「失败必须回退」这条：乐观更新后静默放弃
   * 会让界面停在一个服务端并不认可的档位上，下次启动又"自己变回去"。
   */
  const changeFontScale = (next: FontScale) => {
    fontScaleTouchedRef.current = true;
    setFontScale(next);
    const client = rpc();
    // 未连接时没有可写的通道：保持乐观值（它是用户此刻的选择），不报错——
    // 与主题在无客户端时不发请求的语义一致。
    if (!client) {
      confirmedFontScaleRef.current = next;
      return;
    }
    client.request("ui/settings/write", { [fontScaleKey]: next }).then(
      () => {
        confirmedFontScaleRef.current = next;
      },
      (e) => {
        setFontScale(confirmedFontScaleRef.current);
        setCurrentError(formatError(e));
      },
    );
  };

  /**
   * 采纳服务端读到的档位（首屏 `ui/settings/read`）。
   *
   * `null` 表示磁盘上没设（本平台首次运行）：保持当前值，不要用 `undefined`
   * 之类把它抹成默认——那会让用户刚改的档位在握手后被悄悄重置。
   */
  const setFontScaleFromServer = (stored: FontScale | null) => {
    if (stored === null) return;
    if (fontScaleTouchedRef.current) return;
    confirmedFontScaleRef.current = stored;
    setFontScale(stored);
  };

  /**
   * 改界面语言：立即生效并落盘，失败回退到最近一次已确认的偏好。
   *
   * 与 `changeFontScale` 逐字同构——含「无客户端时只在本机生效」这条：未连接时
   * 没有可写的通道，用户此刻的选择仍是有效选择，不该报错。
   * 落盘的是**原始偏好**（`auto` 也是合法值），解析成二态显示语言是 effect 里
   * `applyLanguage` 的事——缓存与界面各存各的形态，混了「跟随系统」就失效了。
   */
  const changeLanguage = (next: Language) => {
    languageTouchedRef.current = true;
    setLanguage(next);
    const client = rpc();
    if (!client) {
      confirmedLanguageRef.current = next;
      return;
    }
    client.request("ui/settings/write", { language: next }).then(
      () => {
        confirmedLanguageRef.current = next;
      },
      (e) => {
        setLanguage(confirmedLanguageRef.current);
        setCurrentError(formatError(e));
      },
    );
  };

  const changeTheme = (next: Theme) => {
    // 立即生效，再落盘。
    themeTouchedRef.current = true;
    setTheme(next);
    rpc()?.request("ui/settings/write", { theme: next }).then(
      () => {
        // 服务端已接受：把它记作新的回退基线。
        confirmedThemeRef.current = next;
      },
      (e) => {
        // 写失败：回退到**最近一次已确认**的主题，而不是本次调用时刻的闭包值。
        // 并发写时后者会退回到中间态（例如先浅后深都失败，却停在深）。
        setTheme(confirmedThemeRef.current);
        setCurrentError(formatError(e));
      },
    );
  };

  useEffect(() => {
    applyTheme(theme);
    syncTitlebarTheme(resolveTheme(theme));
    // 只有「跟随系统」才订阅系统外观：手动锁定深/浅色后，系统再换色也不该
    // 影响界面。effect 的清理函数就是取消订阅本身，故切走即停。
    if (theme !== "auto") return;
    return watchSystemTheme((resolved) => {
      applyTheme("auto");
      // auto 模式下系统换色也要带着原生标题栏一起换。
      syncTitlebarTheme(resolved);
    });
  }, [theme]);

  useEffect(() => {
    applyFontScale(fontScale);
  }, [fontScale]);

  useEffect(() => {
    // 缓存存偏好（三态）、`<html lang>` 存解析结果（二态）；由 applyLanguage 一并维护。
    applyLanguage(language);
  }, [language]);

  return {
    // state：设置/配对 JSX 与生命周期 effect 直接消费。
    onboarding,
    pairingVersion,
    repairing,
    repairNotice,
    settingsOpen,
    relayUrl,
    theme,
    fontScale,
    language,
    // setters：JSX 与生命周期 effect 直接写（跟随推送主题、采纳首屏权威值、
    // 进/出重配、开合设置页、回填中继地址）。
    setOnboarding,
    setPairingVersion,
    setRepairing,
    setRepairNotice,
    setSettingsOpen,
    setRelayUrl,
    setTheme,
    setLanguage,
    // refs：一次性通知闭包与渲染期读它们——主题是否已被触碰/已确认的回退基线、
    // 是否已在重配界面、用户是否已答过那次 4401 自动提示。
    repairingRef,
    repairDismissedRef,
    themeTouchedRef,
    confirmedThemeRef,
    fontScaleTouchedRef,
    confirmedFontScaleRef,
    languageTouchedRef,
    confirmedLanguageRef,
    // actions：JSX 直接消费（设置页的主题切换与中继地址保存）。
    saveRelayUrl,
    changeTheme,
    changeFontScale,
    setFontScaleFromServer,
    changeLanguage,
  };
}
