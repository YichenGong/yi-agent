/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { useSettingsState } from "./useSettingsState";
import { FONT_SCALE_STORAGE_KEY, type FontScale } from "../lib/fontScale";
import { SYSTEM_LIGHT_QUERY } from "../lib/theme";
import { LANGUAGE_STORAGE_KEY } from "../lib/language";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

/**
 * Windows 由系统绘制标题栏（decorations: true）：标题栏配色只认 `setTheme`，
 * 不认页面的 `data-theme`。这里观察 `setTheme` 收到的 resolved 值，保证自绘
 * 色板与原生标题栏同步（否则深色界面里顶一条亮白标题栏）。
 */
const { setThemeSpy } = vi.hoisted(() => ({ setThemeSpy: vi.fn(async () => {}) }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({ setTheme: setThemeSpy }),
}));

afterEach(() => {
  vi.unstubAllGlobals();
  restoreTauriHost();
  setThemeSpy.mockClear();
  localStorage.clear();
  delete document.documentElement.dataset.fontScale;
  delete document.documentElement.dataset.theme;
  document.documentElement.lang = "";
});

/** 一个只回成功的 RPC 替身：记录每次 `ui/settings/write` 的参数。 */
function okRpc() {
  const calls: Array<{ method: string; params: unknown }> = [];
  const client = {
    request: async (method: string, params: unknown) => {
      calls.push({ method, params });
      return { ok: true };
    },
  };
  // 接缝的形状只要求 `request`，故这里不必造完整的 RpcClient。
  return { calls, rpc: () => client as never };
}

const mount = (opts: { isMobile?: boolean; rpc?: ReturnType<typeof okRpc> } = {}) =>
  renderHook(() =>
    useSettingsState({
      rpc: (opts.rpc ?? okRpc()).rpc,
      setCurrentError: vi.fn(),
      isMobile: opts.isMobile ?? false,
    }),
  );

describe("useSettingsState font scale", () => {
  it("starts the phone on the small tier and the desktop on standard", () => {
    // 用户报的是「手机上字有点大」。首启档位必须按平台分开，否则要么手机
    // 没变小，要么桌面观感被改动。
    expect(mount({ isMobile: true }).result.current.fontScale).toBe("small");
    // 首屏缓存是**每台设备自己的** localStorage；测试里两次挂载共用一份，
    // 故先清掉，模拟「这是另一台从没配过的设备」。
    localStorage.clear();
    expect(mount({ isMobile: false }).result.current.fontScale).toBe("standard");
  });

  it("prefers the cached tier over the platform default", () => {
    // 首屏缓存先渲染，避免闪一下默认档再跳变（与主题同理）。
    localStorage.setItem(FONT_SCALE_STORAGE_KEY, "large");
    expect(mount({ isMobile: true }).result.current.fontScale).toBe("large");
  });

  it("writes the phone key on a phone and the desktop key on the desktop", () => {
    // 两个键共处一个 preferences.json（配对手机写的是桌面主机那份），
    // 写错键就会一端改字号、另一端观感跟着变。
    const phone = okRpc();
    const phoneHook = mount({ isMobile: true, rpc: phone });
    act(() => phoneHook.result.current.changeFontScale("large"));
    expect(phone.calls).toContainEqual({
      method: "ui/settings/write",
      params: { font_scale_ios: "large" },
    });

    const desktop = okRpc();
    const desktopHook = mount({ isMobile: false, rpc: desktop });
    act(() => desktopHook.result.current.changeFontScale("large"));
    expect(desktop.calls).toContainEqual({
      method: "ui/settings/write",
      params: { font_scale_desktop: "large" },
    });
  });

  it("applies the tier to <html> and caches it", () => {
    const hook = mount({ isMobile: true });
    act(() => hook.result.current.changeFontScale("large"));
    expect(document.documentElement.dataset.fontScale).toBe("large");
    expect(localStorage.getItem(FONT_SCALE_STORAGE_KEY)).toBe("large");
  });

  it("rolls back to the confirmed tier when the write fails", async () => {
    // 乐观更新后写失败必须回退，否则界面停在一个服务端并不认可的档位上，
    // 下次启动就"自己变回去"——与主题的失败处理同一口径。
    const setCurrentError = vi.fn();
    const failing = {
      request: () => Promise.reject(new Error("boom")),
    };
    const hook = renderHook(() =>
      useSettingsState({
        rpc: () => failing as never,
        setCurrentError,
        isMobile: true,
      }),
    );
    // 等 rejection 落地：回退发生在 `.then` 的失败回调里，不在 changeFontScale
    // 返回的那一刻。
    await act(async () => {
      hook.result.current.changeFontScale("large");
      await Promise.resolve();
    });
    expect(hook.result.current.fontScale).toBe("small");
    expect(setCurrentError).toHaveBeenCalled();
  });

  it("lets the first read adopt the stored value only until the user touches it", () => {
    // 与主题同款「触碰标记」：首屏 read 在途期间用户已选了档，迟到的旧值
    // 不得把它覆盖回原样。
    const hook = mount({ isMobile: true });
    act(() => hook.result.current.changeFontScale("large"));

    act(() => {
      const stored: FontScale = "small";
      hook.result.current.setFontScaleFromServer(stored);
    });
    expect(hook.result.current.fontScale).toBe("large");
  });
});

/**
 * 主题：默认「跟随系统」，并且只有 `auto` 才订阅系统外观。
 *
 * 这几条用例的核心是**取消订阅**：手动锁定深浅色之后，系统外观再怎么变都不该
 * 影响界面。只断言「auto 时跟随」会漏掉这条——跟随逻辑本来就在跑，问题恰恰
 * 出在它没被停掉。
 */
describe("useSettingsState theme", () => {
  /** 一个可手动触发的 `matchMedia` 替身：既能回当前值，也能推 change 事件。 */
  function systemAppearance(initiallyLight: boolean) {
    const listeners = new Set<(event: { matches: boolean }) => void>();
    let light = initiallyLight;
    const matchMedia = (query: string) => ({
      get matches() {
        return query === SYSTEM_LIGHT_QUERY ? light : false;
      },
      media: query,
      addEventListener: (_: string, cb: (event: { matches: boolean }) => void) => {
        listeners.add(cb);
      },
      removeEventListener: (_: string, cb: (event: { matches: boolean }) => void) => {
        listeners.delete(cb);
      },
    });
    return {
      matchMedia,
      set(lightNow: boolean) {
        light = lightNow;
        for (const cb of [...listeners]) act(() => cb({ matches: lightNow }));
      },
      get listenerCount() {
        return listeners.size;
      },
    };
  }

  it("defaults to auto when nothing is cached", () => {
    // 新用户的默认体验是跟随系统，而不是替他们挑一个深色。
    expect(mount().result.current.theme).toBe("auto");
  });

  it("follows the system appearance live while the preference is auto", () => {
    const system = systemAppearance(false);
    vi.stubGlobal("matchMedia", system.matchMedia);
    mount();
    expect(document.documentElement.dataset.theme).toBe("dark");

    system.set(true);
    expect(document.documentElement.dataset.theme).toBe("light");

    system.set(false);
    expect(document.documentElement.dataset.theme).toBe("dark");
  });

  it("stops following the system once the user pins dark or light", () => {
    const system = systemAppearance(true);
    vi.stubGlobal("matchMedia", system.matchMedia);
    const hook = mount();
    expect(document.documentElement.dataset.theme).toBe("light");

    act(() => hook.result.current.changeTheme("dark"));
    expect(document.documentElement.dataset.theme).toBe("dark");
    // 取消订阅：否则系统一换色，用户刚锁定的深色就被悄悄改掉。
    expect(system.listenerCount).toBe(0);

    system.set(true);
    expect(document.documentElement.dataset.theme).toBe("dark");

    // 切回 auto 要继续跟随，且此刻的解析结果立刻生效。
    act(() => hook.result.current.changeTheme("auto"));
    expect(document.documentElement.dataset.theme).toBe("light");
    expect(system.listenerCount).toBe(1);
  });

  it("writes auto to the host when the user picks follow-system", () => {
    const rpc = okRpc();
    const hook = mount({ rpc });
    act(() => hook.result.current.changeTheme("auto"));
    expect(rpc.calls).toContainEqual({
      method: "ui/settings/write",
      params: { theme: "auto" },
    });
    expect(hook.result.current.theme).toBe("auto");
  });
});

describe("useSettingsState titlebar theme sync", () => {
  it("sets the native titlebar theme to the resolved value in the Tauri runtime", async () => {
    stubTauriHost();
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query === SYSTEM_LIGHT_QUERY ? true : false,
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    const hook = mount();
    await act(async () => {
      await Promise.resolve();
    });
    expect(setThemeSpy).toHaveBeenLastCalledWith("light");

    await act(async () => {
      hook.result.current.changeTheme("dark");
      await Promise.resolve();
    });
    expect(setThemeSpy).toHaveBeenLastCalledWith("dark");
  });

  it("does not call the window API outside the Tauri runtime", async () => {
    restoreTauriHost();
    const hook = mount();
    await act(async () => {
      await Promise.resolve();
      hook.result.current.changeTheme("light");
      await Promise.resolve();
    });
    expect(setThemeSpy).not.toHaveBeenCalled();
  });

  it("swallows a setTheme rejection so the color scheme still applies", async () => {
    stubTauriHost();
    setThemeSpy.mockRejectedValueOnce(new Error("permission denied"));
    const hook = mount();
    await act(async () => {
      await Promise.resolve();
    });
    hook.result.current.changeTheme("dark");
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });
    expect(setThemeSpy).toHaveBeenCalledWith("dark");
    expect(document.documentElement.dataset.theme).toBe("dark");
  });
});

/**
 * 语言：三态偏好，写 `language` 键，与主题/字号同一套「乐观更新 + 失败回退」。
 *
 * 除了落盘，它还要产出界面语言——`document.documentElement.lang` 是 `resolveLanguage`
 * 的结果（二态），localStorage 里存的却是原始偏好（三态）。混成一个会让
 * 「跟随系统」在系统语言变化后失去意义。
 */
describe("useSettingsState language", () => {
  it("defaults to follow-system and prefers the cached preference", () => {
    expect(mount().result.current.language).toBe("auto");
    localStorage.setItem(LANGUAGE_STORAGE_KEY, "en");
    expect(mount().result.current.language).toBe("en");
  });

  it("writes the raw preference and applies the resolved locale", async () => {
    const rpc = okRpc();
    const hook = mount({ rpc });
    await act(async () => {
      hook.result.current.changeLanguage("en");
      await Promise.resolve();
    });
    expect(rpc.calls).toContainEqual({
      method: "ui/settings/write",
      params: { language: "en" },
    });
    expect(hook.result.current.language).toBe("en");
    expect(document.documentElement.lang).toBe("en");
    // 缓存存的是偏好本身，"en" 恰好与解析结果相同，再验一次 auto 才分得清。
    expect(localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBe("en");
    expect(hook.result.current.confirmedLanguageRef.current).toBe("en");
  });

  it("caches the raw preference rather than the resolved locale", async () => {
    const hook = mount();
    await act(async () => {
      hook.result.current.changeLanguage("auto");
      await Promise.resolve();
    });
    // 测试环境 auto 解析为 zh-CN，但偏好必须原样存 "auto"。
    expect(document.documentElement.lang).toBe("zh-CN");
    expect(localStorage.getItem(LANGUAGE_STORAGE_KEY)).toBe("auto");
  });

  it("rolls back to the confirmed preference when the write fails", async () => {
    const setCurrentError = vi.fn();
    const failing = { request: () => Promise.reject(new Error("boom")) };
    const hook = renderHook(() =>
      useSettingsState({
        rpc: () => failing as never,
        setCurrentError,
        isMobile: false,
      }),
    );
    await act(async () => {
      hook.result.current.changeLanguage("en");
      await Promise.resolve();
    });
    expect(hook.result.current.language).toBe("auto");
    expect(document.documentElement.lang).toBe("zh-CN");
    expect(setCurrentError).toHaveBeenCalled();
  });

  it("accepts the choice locally when there is no client", async () => {
    // 未连接时没有可写的通道：保持乐观值，不报错（与主题/字号同一口径）。
    const hook = renderHook(() =>
      useSettingsState({
        rpc: () => null,
        setCurrentError: vi.fn(),
        isMobile: false,
      }),
    );
    await act(async () => {
      hook.result.current.changeLanguage("en");
      await Promise.resolve();
    });
    expect(hook.result.current.language).toBe("en");
    expect(hook.result.current.confirmedLanguageRef.current).toBe("en");
  });
});
