/**
 * Platform branches for behavior that differs between the desktop build (Tauri
 * IPC, native dialogs) and the remote iOS build (a plain webview, no sidecar).
 *
 * The remote client is identified by the same persisted signal
 * `transportFactory` uses (`lib/remoteConfig`), so both agree on what "remote"
 * means.
 */

import { type StorageLike, storedRemoteConfig } from "./remoteConfig";

const emptyStorage: StorageLike = { getItem: () => null, setItem: () => {}, removeItem: () => {} };

/** Storage to consult when the caller does not inject one. */
function defaultStorage(): StorageLike {
  return (globalThis.localStorage as StorageLike | undefined) ?? emptyStorage;
}

/** True when this build is a paired remote client (the iOS app), not the desktop. */
export function isRemoteClient(storage: StorageLike = defaultStorage()): boolean {
  return storedRemoteConfig(storage) !== null;
}

/**
 * True when the host is iOS (iPhone/iPad/iPod).
 *
 * The Tauri iOS build runs the same React bundle as the desktop, so the platform
 * cannot be told apart by the persisted config alone: on first launch there is
 * none. This sniffs the webview's user agent; iPadOS 13+ reports `Macintosh` with
 * a `Mobile` token (desktop Safari never sends `Mobile`), so that pair counts as
 * iPad too. `navigator` is only touched here, at the edge, so pure logic stays
 * testable by passing a UA in.
 */
/** iPadOS 13+ 的桌面版 UA：`Macintosh` 加 `Mobile`（真 Mac 浏览器不发 Mobile）。 */
function looksLikeIpadDesktopMode(ua: string): boolean {
  return /\bMacintosh\b/i.test(ua) && /\bMobile\b/i.test(ua);
}

export function isIos(userAgent: string = globalThis.navigator?.userAgent ?? ""): boolean {
  if (/\biPhone\b|\biPad\b|\biPod\b/i.test(userAgent)) return true;
  // 认这段的理由同 `inferDeviceName`：漏掉它，iPad 在桌面版 UA 下会被当成
  // 普通 Mac，于是首启不弹配对表单——正好是这条分支要防的死路。
  return looksLikeIpadDesktopMode(userAgent);
}

export interface OpenExternalLinkDeps {
  remote: boolean;
  /** Desktop: `openUrl` from `@tauri-apps/plugin-opener`. */
  native: (url: string) => Promise<void>;
  /** Remote: the webview's `window.open`. Defaults to the global. */
  open?: (url: string, target?: string, features?: string) => unknown;
}

/**
 * Open an external link.
 *
 * Desktop routes through the native opener so the webview is not navigated away.
 * On the iOS remote build there is no Tauri opener, so it falls back to
 * `window.open` — the platform branch that keeps the bundle from invoking a
 * plugin that does not exist.
 */
export async function openExternalLink(url: string, deps: OpenExternalLinkDeps): Promise<void> {
  if (deps.remote) {
    const open = deps.open ?? globalThis.open;
    open(url, "_blank", "noopener");
    return;
  }
  await deps.native(url);
}

/**
 * 桌面操作系统识别（macOS / Windows / Linux）。
 *
 * 前端需要按平台微调几处窗口细节（自绘拖拽条、交通灯留白、快捷键文案、
 * 灵动岛开关）。唯一可用的信号是 webview 的 UA：macOS 的 WKWebView 报
 * `Macintosh` / `Darwin`，Windows 的 WebView2 报 `Windows NT` / `Win64`。
 * 认不出的桌面平台保守归到 `linux`（POSIX 行为），不影响 macOS 既有表现。
 *
 * `userAgent` 可注入，纯逻辑因此能被单测直接覆盖，不必改全局 `navigator`。
 */
export type Platform = "macos" | "windows" | "linux";

function looksLikeWindows(ua: string): boolean {
  return /\bWindows\b|\bWin64\b|\bWin32\b|\bWOW64\b/i.test(ua);
}

function looksLikeMac(ua: string): boolean {
  return /\bMacintosh\b|\bMac OS X\b|\bDarwin\b/i.test(ua);
}

export function detectPlatform(
  userAgent: string = globalThis.navigator?.userAgent ?? "",
): Platform {
  if (looksLikeWindows(userAgent)) return "windows";
  if (looksLikeMac(userAgent)) return "macos";
  return "linux";
}

/** True on the macOS desktop shell. */
export function isMacOS(userAgent?: string): boolean {
  return detectPlatform(userAgent) === "macos";
}

/** True on the Windows desktop shell. */
export function isWindows(userAgent?: string): boolean {
  return detectPlatform(userAgent) === "windows";
}

/**
 * 快捷键的主修饰键文案：macOS 用 `⌘`，其余平台用 `Ctrl+`。
 * 文案里的 `{mod}` 占位符由调用方在渲染期传入（见 `i18n` 的 `t`）。
 */
export function modKeyLabel(userAgent?: string): string {
  return isMacOS(userAgent) ? "⌘" : "Ctrl+";
}

/**
 * 把平台写到 `<html data-platform>`，让 CSS 按平台切换（例如 Windows 由系统
 * 绘制标题栏，不再需要自绘拖拽条）。
 *
 * 没有 DOM 的环境（node 单测）直接跳过，不抛错。
 */
/** 只需要能写 `documentElement.dataset.platform` 的最小文档形状。 */
export interface PlatformRoot {
  documentElement: { dataset: { [key: string]: string | undefined } };
}

export function applyPlatformAttribute(
  doc: PlatformRoot | undefined = typeof document === "undefined"
    ? undefined
    : document,
): void {
  if (doc?.documentElement) {
    doc.documentElement.dataset.platform = detectPlatform();
  }
}

// 模块加载即生效：`main.tsx` 在首帧前 import 本模块，CSS 的选择器在首帧就能匹配。
applyPlatformAttribute();
