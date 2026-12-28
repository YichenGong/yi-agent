import { useEffect, useRef } from "react";
import { defaultFontScale, type FontScale } from "../lib/fontScale";
import {
  MENU_ACTION_EVENT,
  matchShortcutKeydown,
  parseAppShortcutAction,
  stepFontScale,
  type AppShortcutAction,
} from "../lib/shortcuts";

export type MenuActionSubscriber = (
  handler: (payload: unknown) => void,
) => (() => void) | Promise<() => void>;

/** 快捷键能直接打开的右栏单例标签（不含 `files` / `inference` / `preview`）。 */
export type DetailShortcutTab = "subagents" | "diff" | "processes";

export interface UseAppShortcutsDeps {
  isMobile: boolean;
  /** True when onboarding wizard or pairing/repairing full-screen gate is shown. */
  blockedByOverlay: boolean;
  settingsOpen: boolean;
  currentThreadId: string | null;
  currentWorkspaceCwd: string | null;
  fallbackWorkspaceCwd: string | null;
  turnRunning: boolean;
  fontScale: FontScale;
  onOpenSettings: () => void;
  onNewThread: (cwd?: string) => void;
  onOpenWorkspace: () => void;
  onToggleSidebar: () => void;
  onChangeFontScale: (next: FontScale) => void;
  onStopTurn: () => void;
  onOpenDetailTab: (tab: DetailShortcutTab) => void;
  /** Test seam for subscribing to `menu://action`; defaults to `@tauri-apps/api/event`. */
  listenMenuAction?: MenuActionSubscriber;
}

const CROSS_SOURCE_DEDUP_MS = 120;

async function defaultListenMenuAction(
  handler: (payload: unknown) => void,
): Promise<() => void> {
  try {
    const { listen } = await import("@tauri-apps/api/event");
    return await listen<unknown>(MENU_ACTION_EVENT, (event) => {
      handler(event.payload);
    });
  } catch {
    // Browser / non-Tauri runtime: fall back to DOM keydown only.
    return () => {};
  }
}

export function useAppShortcuts(deps: UseAppShortcutsDeps): void {
  const depsRef = useRef(deps);
  depsRef.current = deps;

  useEffect(() => {
    let last: { action: AppShortcutAction; source: "keyboard" | "menu"; at: number } | null = null;

    const dispatch = (action: AppShortcutAction, source: "keyboard" | "menu"): boolean => {
      const now = Date.now();
      if (
        last &&
        last.action === action &&
        last.source !== source &&
        now - last.at < CROSS_SOURCE_DEDUP_MS
      ) {
        return true;
      }
      last = { action, source, at: now };

      const d = depsRef.current;
      if (d.blockedByOverlay) return false;

      switch (action) {
        case "open-settings":
          d.onOpenSettings();
          return true;
        case "new-thread":
          if (d.settingsOpen) return false;
          d.onNewThread(d.currentWorkspaceCwd ?? d.fallbackWorkspaceCwd ?? undefined);
          return true;
        case "open-workspace":
          if (d.settingsOpen) return false;
          d.onOpenWorkspace();
          return true;
        case "toggle-sidebar":
          if (d.isMobile) return false;
          d.onToggleSidebar();
          return true;
        case "zoom-in": {
          const next = stepFontScale(d.fontScale, "in");
          if (next !== d.fontScale) d.onChangeFontScale(next);
          return true;
        }
        case "zoom-out": {
          const next = stepFontScale(d.fontScale, "out");
          if (next !== d.fontScale) d.onChangeFontScale(next);
          return true;
        }
        case "zoom-reset": {
          const target = defaultFontScale(d.isMobile);
          if (target !== d.fontScale) d.onChangeFontScale(target);
          return true;
        }
        case "stop-turn":
          if (d.settingsOpen || !d.currentThreadId || !d.turnRunning) return false;
          d.onStopTurn();
          return true;
        case "detail-tab-subagents":
          if (d.isMobile || d.settingsOpen || !d.currentThreadId) return false;
          d.onOpenDetailTab("subagents");
          return true;
        case "detail-tab-diff":
          if (d.isMobile || d.settingsOpen || !d.currentThreadId) return false;
          d.onOpenDetailTab("diff");
          return true;
        case "detail-tab-processes":
          if (d.isMobile || d.settingsOpen || !d.currentThreadId) return false;
          d.onOpenDetailTab("processes");
          return true;
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      const action = matchShortcutKeydown(e);
      if (!action) return;
      if (dispatch(action, "keyboard")) {
        e.preventDefault();
      }
    };

    document.addEventListener("keydown", onKeyDown);

    let cancelled = false;
    let unlisten: (() => void) | null = null;
    const subscribe = depsRef.current.listenMenuAction ?? defaultListenMenuAction;
    Promise.resolve(
      subscribe((payload) => {
        const action = parseAppShortcutAction(payload);
        if (action) dispatch(action, "menu");
      }),
    ).then((fn) => {
      if (cancelled) {
        fn();
      } else {
        unlisten = fn;
      }
    });

    return () => {
      cancelled = true;
      document.removeEventListener("keydown", onKeyDown);
      unlisten?.();
    };
  }, []);
}
