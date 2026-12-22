/**
 * Explicitly simulate the Tauri desktop host inside jsdom.
 *
 * `platform.isTauriRuntime()` keys off `window.__TAURI_INTERNALS__`; without it
 * the app treats the host as the browser Web UI (`isRemoteClient() === true`,
 * `transportFactory` throws when unpaired). jsdom exposes a bare `window`, so
 * tests that cover the desktop (Tauri IPC + local sidecar) path must opt in
 * here instead of relying on the default environment.
 */

interface TauriWindow {
  __TAURI_INTERNALS__?: unknown;
}

/** Install the Tauri IPC marker on the jsdom `window`. */
export function stubTauriHost(): void {
  Object.defineProperty(window, "__TAURI_INTERNALS__", {
    configurable: true,
    writable: true,
    value: {},
  });
}

/** Remove the marker, returning the environment to the browser-host default. */
export function restoreTauriHost(): void {
  delete (window as unknown as TauriWindow).__TAURI_INTERNALS__;
}
