/**
 * Browser Web UI (`yi-agent web`) one-time pairing bootstrap.
 *
 * The CLI prints a direct URL `http://127.0.0.1:7292/?pair=<code>`. On first
 * load in a plain browser we redeem that code against the same-origin `/ws`
 * endpoint, persist the device token through the existing remote-config
 * storage, and strip only the `pair` query parameter from the address bar.
 *
 * All external edges (location, history, storage, redeemer, user agent) are
 * injectable so the flow is unit-testable without touching jsdom globals.
 */

import { t } from "./i18n";
import { redeemPairCode, type PairedDevice } from "../pairing";
import {
  type RemoteConfig,
  type StorageLike,
  saveRemoteConfig,
} from "./remoteConfig";

/**
 * Recognise the two invalid/expired-code rejection shapes:
 * - direct path closes the pairing socket with 4401;
 * - relay path returns JSON-RPC error code -32001.
 */
function isInvalidPairingError(e: unknown): boolean {
  const code = (e as { code?: unknown } | null)?.code;
  if (code === 4401 || code === -32001) return true;
  const message = e instanceof Error ? e.message : (e as { message?: unknown } | null)?.message;
  if (typeof message !== "string") return false;
  return message.includes("4401") || message.includes("invalid or expired pairing code");
}

type PairingLocation = Pick<Location, "protocol" | "host"> &
  Partial<Pick<Location, "search" | "pathname" | "hash">>;

export interface ConsumePairDeps {
  /** Location-like object; defaults to `window.location`. */
  location?: PairingLocation;
  /** History-like object (`replaceState`) or a bare replaceState function. */
  history?: Pick<History, "replaceState">;
  replaceState?: Pick<History, "replaceState">["replaceState"];
  /** Persistence seam; defaults to `localStorage`. */
  storage?: StorageLike;
  /** Redeem seam; defaults to `redeemPairCode`. */
  redeem?: (url: string, code: string, deviceName: string) => Promise<PairedDevice>;
  /** User agent used to pick the device name; defaults to `navigator.userAgent`. */
  userAgent?: string;
}

export type ConsumePairResult =
  | { status: "none" }
  | { status: "paired" }
  | { status: "failed"; message: string };

/**
 * Build the same-origin WebSocket URL for the browser UI:
 * `http:` → `ws://host/ws`, `https:` → `wss://host/ws`.
 *
 * Returns an empty string when there is no location to derive an origin from
 * (SSR / bare test environments), rather than throwing on `undefined.protocol`.
 */
export function sameOriginWsUrl(loc?: Pick<Location, "protocol" | "host">): string {
  const target = loc ?? globalThis.location;
  if (!target) return "";
  const scheme = target.protocol === "https:" ? "wss:" : "ws:";
  return `${scheme}//${target.host}/ws`;
}

/**
 * Device name for a browser pairing: iOS-family UAs keep the existing names
 * (`iPhone` / `iPad`, including iPadOS desktop-mode `Macintosh` + `Mobile`),
 * while ordinary desktop browsers report `"Web Browser"`.
 */
export function inferWebDeviceName(ua?: string): string {
  const userAgent = ua ?? (globalThis.navigator?.userAgent ?? "");
  if (/\biPad\b/i.test(userAgent)) return "iPad";
  if (/\biPhone\b|\biPod\b/i.test(userAgent)) return "iPhone";
  if (/\bMacintosh\b/i.test(userAgent) && /\bMobile\b/i.test(userAgent)) return "iPad";
  return "Web Browser";
}

function defaultStorage(): StorageLike {
  try {
    const s = globalThis.localStorage;
    if (s) return s as StorageLike;
  } catch {
    // Private-mode webviews may throw on access; treat as no storage.
  }
  return { getItem: () => null, setItem: () => {}, removeItem: () => {} };
}

function parsePairScope(raw: string): RemoteConfig["scope"] {
  return raw === "observe" || raw === "admin" ? raw : "control";
}

/**
 * Remove only the `pair` query parameter from a URL while preserving the rest
 * of the query string and hash.
 */
function withoutPairParam(
  search: string,
  pathname: string,
  hash: string,
): string {
  const params = new URLSearchParams(search);
  params.delete("pair");
  const rest = params.toString();
  return `${pathname}${rest ? `?${rest}` : ""}${hash}`;
}

/**
 * Redeem a `?pair=<code>` token from the current URL, if present.
 *
 * - No `pair` param → `{ status: "none" }` without side effects.
 * - Success → persist the remote config and remove only `pair` from the URL.
 * - Failure → still remove `pair` from the URL and return a user-facing message.
 */
export async function consumePairCodeFromUrl(
  deps: ConsumePairDeps = {},
): Promise<ConsumePairResult> {
  const loc = deps.location ?? globalThis.location;
  const params = new URLSearchParams(loc.search ?? "");
  const code = params.get("pair");
  if (!code) return { status: "none" };

  const storage = deps.storage ?? defaultStorage();
  const wsUrl = sameOriginWsUrl(loc);
  const redeem = deps.redeem ?? redeemPairCode;
  const deviceName = inferWebDeviceName(deps.userAgent);
  const replaceState =
    deps.replaceState ?? deps.history?.replaceState ?? globalThis.history?.replaceState;

  const cleaned = withoutPairParam(loc.search ?? "", loc.pathname ?? "/", loc.hash ?? "");
  const stripPairFromUrl = () => {
    try {
      replaceState?.call(deps.history ?? globalThis.history, null, "", cleaned);
    } catch {
      // History replacement can fail in restricted webviews; URL cleanup is best-effort.
    }
  };

  try {
    const device = await redeem(wsUrl, code, deviceName);
    saveRemoteConfig(storage, {
      url: wsUrl,
      token: device.token,
      scope: parsePairScope(device.scope),
    });
    stripPairFromUrl();
    return { status: "paired" };
  } catch (err) {
    stripPairFromUrl();
    return {
      status: "failed",
      message: isInvalidPairingError(err)
        ? t("pairing.invalidCode")
        : t("pairing.connectFailed"),
    };
  }
}
