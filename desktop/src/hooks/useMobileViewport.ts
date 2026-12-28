import { useEffect } from "react";

/**
 * Track the mobile on-screen keyboard via `visualViewport` and expose the
 * real visible height as `--mobile-vvh` on `<html>`.
 *
 * iOS Safari's `100dvh` does not shrink when the soft keyboard opens, so the
 * composer ends up hidden behind it. Writing the live `visualViewport.height`
 * into a CSS variable lets `[data-mobile="true"] body` follow the keyboard.
 */
export function useMobileViewport(enabled: boolean): void {
  useEffect(() => {
    if (!enabled || typeof window === "undefined") return;
    const vv = window.visualViewport;
    if (!vv) return;
    const root = document.documentElement;
    const sync = () => {
      root.style.setProperty("--mobile-vvh", `${Math.round(vv.height)}px`);
    };
    sync();
    vv.addEventListener("resize", sync);
    vv.addEventListener("scroll", sync);
    return () => {
      vv.removeEventListener("resize", sync);
      vv.removeEventListener("scroll", sync);
      root.style.removeProperty("--mobile-vvh");
    };
  }, [enabled]);
}
