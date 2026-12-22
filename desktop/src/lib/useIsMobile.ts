/**
 * Detect the phone/narrow layout and drive it.
 *
 * The desktop build, the iOS build and the browser Web UI share one bundle. On
 * a phone (or any narrow viewport) the two desktop side columns (the 256px
 * session list and the 288px sub-agent rail) leave the chat almost no width, so
 * they become off-canvas drawers instead. This hook answers "is this the mobile
 * layout" and mirrors the answer onto `<html data-mobile>` so the CSS can
 * switch the layout.
 *
 * Layout is deliberately decoupled from transport: the signal is `isIos()` OR a
 * narrow viewport (`(max-width: 767px)`), never `isRemoteClient()`. A desktop
 * browser paired with the relay still gets the full three-column desktop UI.
 * Only iOS locks pinch-zoom; locking it in a desktop browser would be wrong.
 */
import { useEffect, useState } from "react";
import { isIos } from "./platform";

/** The viewport width below which the layout switches to drawers. */
export const MOBILE_VIEWPORT_QUERY = "(max-width: 767px)";

/**
 * Pure predicate behind {@link useIsMobile}. Takes both signals as arguments so
 * the decision is unit-testable without a DOM or a real navigator.
 */
export function detectMobile(onIos: boolean, narrowViewport: boolean): boolean {
  return onIos || narrowViewport;
}

/** The minimum shape `lockZoom` needs, so tests can pass a bare document. */
type ViewportHost = Pick<Document, "querySelector">;

const ZOOM_OFF: ReadonlyArray<[string, string]> = [
  ["maximum-scale", "1"],
  ["user-scalable", "no"],
];

/**
 * Refuse pinch-zoom on the phone client, in place.
 *
 * WKWebView pinch-zooms by default; once magnified the webview no longer fits the
 * screen and every scroll turns into two-axis panning — which is exactly the
 * "after zooming it needs dragging" symptom. No CSS property can forbid user
 * scaling; the viewport meta is the only switch.
 *
 * The directive is *edited*, never rewritten: `width` and `viewport-fit` are
 * load-bearing for the layout (the latter gates every `env(safe-area-inset-*)`),
 * and stale `maximum-scale`/`user-scalable` pairs are dropped first — two rival
 * declarations of the same key resolve by parser whim, not by order.
 *
 * No-op when there is no viewport meta (the desktop build is a Tauri webview
 * whose file:// HTML we do not own).
 */
export function lockZoom(doc: ViewportHost = document): void {
  const meta = doc.querySelector<HTMLMetaElement>('meta[name="viewport"]');
  if (!meta) return;

  const parts = (meta.getAttribute("content") ?? "")
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean)
    .filter((part) => {
      const key = part.split("=")[0].trim().toLowerCase();
      return !ZOOM_OFF.some(([forbidden]) => forbidden === key);
    });

  for (const [key, value] of ZOOM_OFF) parts.push(`${key}=${value}`);
  meta.setAttribute("content", parts.join(", "));
}

/** Current narrow-viewport verdict; false when the host has no matchMedia. */
function narrowViewportNow(): boolean {
  if (typeof window === "undefined") return false;
  return window.matchMedia?.(MOBILE_VIEWPORT_QUERY)?.matches ?? false;
}

/** True when the UI should use the mobile (drawer) layout. */
export function useIsMobile(): boolean {
  const onIos = isIos();
  const [mobile, setMobile] = useState<boolean>(() =>
    detectMobile(onIos, narrowViewportNow()),
  );

  useEffect(() => {
    if (typeof window === "undefined") return;
    const query = window.matchMedia?.(MOBILE_VIEWPORT_QUERY);
    if (!query) return;
    // Sync once: the viewport may have changed between first render and effect.
    setMobile(detectMobile(onIos, query.matches));
    const onChange = (event: { matches: boolean }) => {
      setMobile(detectMobile(onIos, event.matches));
    };
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, [onIos]);

  useEffect(() => {
    const root = document.documentElement;
    root.dataset.mobile = mobile ? "true" : "false";
    // Pinch-zoom only needs pinning on iOS; a desktop browser must keep its zoom.
    if (onIos) lockZoom(document);
    return () => {
      delete root.dataset.mobile;
    };
  }, [mobile, onIos]);

  return mobile;
}
