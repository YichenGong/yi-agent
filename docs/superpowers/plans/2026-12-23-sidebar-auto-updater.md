# 会话侧边栏自动更新按钮 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在桌面端（Tauri 2，macOS arm64 + Windows x64）左侧会话侧边栏右下角实现自动更新按钮，后台静默检测 GitHub Releases 新版本，用户点击即可应用内下载、校验签名、原地替换并自动重启，并在发版流水线中产出对应的签名更新产物与 `latest.json`。

**Architecture:** 桌面壳通过官方 `tauri-plugin-updater` 与 `tauri-plugin-process` 提供签名验证、原子替换和重启能力（重启复用现有 `RunEvent::ExitRequested` 清理 sidecar）。前端拆分为纯状态机 `desktop/src/lib/appUpdater.ts`、带依赖注入的定时器/IPC Hook `desktop/src/hooks/useAppUpdater.ts` 和紧凑按钮+运行中确认弹窗组件 `desktop/src/components/UpdateButton.tsx`，通过 `App.tsx` → `MainLayout.tsx` → `ThreadSidebar.tsx` 挂载在侧边栏底部栏最右侧（`ml-auto`）。发版侧在 macOS `codesign` 之后与 Windows Authenticode 签名之后分别用 `tauri signer sign` 生成 `.sig`，再由 `desktop/scripts/generate-updater-manifest.mjs` 在 `github-release` 阶段汇总生成 `latest.json`。

**Tech Stack:** Tauri 2 (`tauri-plugin-updater`, `tauri-plugin-process`), React 19, TypeScript, Tailwind CSS v4, Vitest, Node.js (ESM), GitHub Actions

## Global Constraints

- **Spec 路径：** `docs/superpowers/specs/2026-12-23-sidebar-auto-updater-design.md`
- **宿主边界：** 仅桌面端 Tauri 运行时（`isTauriRuntime() && !isIos()`）启用 updater；Web 端与 iOS 端不初始化、不请求网络、不渲染按钮。
- **更新源：** `https://github.com/YichenGong/yi-agent/releases/latest/download/latest.json`。
- **检查周期：** 启动延迟 `5_000ms` 首次静默检查，之后每 `4 * 60 * 60 * 1000ms`（4 小时）检查一次；静默检查失败吞错不打扰用户。
- **按钮展示：** `idle` / `checking` 不渲染；`available` 显示紧凑高亮按钮；`downloading` / `installing` 禁用防重复点击；`error` 可点击重试。
- **运行中会话保护：** 点击更新时若 `runningCount > 0`，先弹 `Modal` 确认框；空闲时直接开始下载安装。
- **本地开发兼容：** 无 `TAURI_SIGNING_PRIVATE_KEY` 时本地 `tauri build`、GitLab `release-dmg.sh` 与 `just ci` 必须照常通过。
- **i18n 对称：** `zh/shell.ts` 与 `en/shell.ts` 新增 key 必须完全一致（`i18nCoverage.test.ts` 校验）。
- **CI 门禁：** 最终提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，桌面 UI 改动用 `ui-screenshot` 验证深浅主题与窄/宽侧边栏渲染效果。

---

### Task 1: 纯更新状态机与格式化工具（`appUpdater.ts`）

**Files:**
- Create: `desktop/src/lib/appUpdater.ts`
- Test: `desktop/src/lib/appUpdater.test.ts`

**Interfaces:**
- Consumes: 无外部业务依赖。
- Produces:
  - `INITIAL_CHECK_DELAY_MS: number` (`5_000`)
  - `CHECK_INTERVAL_MS: number` (`4 * 60 * 60 * 1000`)
  - `UpdaterState`（判别联合：`idle` / `checking` / `available` / `downloading` / `installing` / `error`）
  - `UpdaterAction`（判别联合：`check_start` / `check_none` / `check_available` / `download_start` / `download_progress` / `install_start` / `fail`）
  - `computeDownloadPercent(downloadedBytes: number, totalBytes: number | null): number | null`
  - `reduceUpdaterState(state: UpdaterState, action: UpdaterAction): UpdaterState`
  - `summarizeReleaseNotes(notes: string | null, maxLen?: number): string | null`

- [ ] **Step 1: 编写失败单测**

Create `desktop/src/lib/appUpdater.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import {
  CHECK_INTERVAL_MS,
  INITIAL_CHECK_DELAY_MS,
  computeDownloadPercent,
  reduceUpdaterState,
  summarizeReleaseNotes,
  type UpdaterState,
} from "./appUpdater";

describe("appUpdater", () => {
  it("exports expected timing constants", () => {
    expect(INITIAL_CHECK_DELAY_MS).toBe(5_000);
    expect(CHECK_INTERVAL_MS).toBe(4 * 60 * 60 * 1000);
  });

  it("computes clamped integer download percent or null when total unknown", () => {
    expect(computeDownloadPercent(0, null)).toBeNull();
    expect(computeDownloadPercent(50, 0)).toBeNull();
    expect(computeDownloadPercent(50, -10)).toBeNull();
    expect(computeDownloadPercent(0, 100)).toBe(0);
    expect(computeDownloadPercent(33, 100)).toBe(33);
    expect(computeDownloadPercent(150, 100)).toBe(100);
  });

  it("transitions idle -> checking -> available -> downloading -> installing", () => {
    let s: UpdaterState = { phase: "idle" };
    s = reduceUpdaterState(s, { type: "check_start" });
    expect(s).toEqual({ phase: "checking" });

    s = reduceUpdaterState(s, { type: "check_available", version: "0.1.26", notes: "Fix bug" });
    expect(s).toEqual({ phase: "available", version: "0.1.26", notes: "Fix bug" });

    s = reduceUpdaterState(s, { type: "download_start", version: "0.1.26", totalBytes: 200 });
    expect(s).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 0,
      totalBytes: 200,
      percent: 0,
    });

    s = reduceUpdaterState(s, { type: "download_progress", chunkBytes: 50 });
    expect(s).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 50,
      totalBytes: 200,
      percent: 25,
    });

    s = reduceUpdaterState(s, { type: "install_start" });
    expect(s).toEqual({ phase: "installing", version: "0.1.26" });
  });

  it("ignores background check actions while downloading or installing", () => {
    const downloading: UpdaterState = {
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 40,
      totalBytes: 100,
      percent: 40,
    };
    expect(reduceUpdaterState(downloading, { type: "check_start" })).toEqual(downloading);
    expect(reduceUpdaterState(downloading, { type: "check_none" })).toEqual(downloading);
    expect(
      reduceUpdaterState(downloading, {
        type: "check_available",
        version: "0.1.27",
        notes: null,
      }),
    ).toEqual(downloading);

    const installing: UpdaterState = { phase: "installing", version: "0.1.26" };
    expect(reduceUpdaterState(installing, { type: "check_none" })).toEqual(installing);
  });

  it("keeps available state when a background check_start runs so button does not flicker", () => {
    const avail: UpdaterState = { phase: "available", version: "0.1.26", notes: null };
    expect(reduceUpdaterState(avail, { type: "check_start" })).toEqual(avail);
  });

  it("records error state with version and allows retrying download_start", () => {
    const downloading: UpdaterState = {
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 10,
      totalBytes: 100,
      percent: 10,
    };
    const errored = reduceUpdaterState(downloading, {
      type: "fail",
      version: "0.1.26",
      message: "network timeout",
    });
    expect(errored).toEqual({
      phase: "error",
      version: "0.1.26",
      message: "network timeout",
    });

    const retried = reduceUpdaterState(errored, {
      type: "download_start",
      version: "0.1.26",
      totalBytes: null,
    });
    expect(retried).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 0,
      totalBytes: null,
      percent: null,
    });
  });

  it("summarizes multiline release notes cleanly", () => {
    expect(summarizeReleaseNotes(null)).toBeNull();
    expect(summarizeReleaseNotes("   \n  ")).toBeNull();
    expect(summarizeReleaseNotes("Line 1\n\nLine 2")).toBe("Line 1 Line 2");
    expect(summarizeReleaseNotes("a".repeat(200), 20)).toBe(`${"a".repeat(19)}…`);
  });
});
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop && npx vitest run src/lib/appUpdater.test.ts`
Expected: FAIL (`Cannot find module './appUpdater'`).

- [ ] **Step 3: 实现 `desktop/src/lib/appUpdater.ts`**

Create `desktop/src/lib/appUpdater.ts`:

```ts
export const INITIAL_CHECK_DELAY_MS = 5_000;
export const CHECK_INTERVAL_MS = 4 * 60 * 60 * 1000;

export type UpdaterState =
  | { phase: "idle" }
  | { phase: "checking" }
  | { phase: "available"; version: string; notes: string | null }
  | {
      phase: "downloading";
      version: string;
      downloadedBytes: number;
      totalBytes: number | null;
      percent: number | null;
    }
  | { phase: "installing"; version: string }
  | { phase: "error"; version: string; message: string };

export type UpdaterAction =
  | { type: "check_start" }
  | { type: "check_none" }
  | { type: "check_available"; version: string; notes: string | null }
  | { type: "download_start"; version: string; totalBytes: number | null }
  | { type: "download_progress"; chunkBytes: number }
  | { type: "install_start" }
  | { type: "fail"; version: string; message: string };

export function computeDownloadPercent(
  downloadedBytes: number,
  totalBytes: number | null,
): number | null {
  if (totalBytes === null || totalBytes <= 0) return null;
  const raw = Math.floor((Math.max(0, downloadedBytes) / totalBytes) * 100);
  return Math.max(0, Math.min(100, raw));
}

export function reduceUpdaterState(state: UpdaterState, action: UpdaterAction): UpdaterState {
  const busy = state.phase === "downloading" || state.phase === "installing";

  switch (action.type) {
    case "check_start":
      if (busy || state.phase === "available" || state.phase === "error") return state;
      return { phase: "checking" };
    case "check_none":
      if (busy) return state;
      return { phase: "idle" };
    case "check_available":
      if (busy) return state;
      return { phase: "available", version: action.version, notes: action.notes };
    case "download_start":
      return {
        phase: "downloading",
        version: action.version,
        downloadedBytes: 0,
        totalBytes: action.totalBytes,
        percent: computeDownloadPercent(0, action.totalBytes),
      };
    case "download_progress": {
      if (state.phase !== "downloading") return state;
      const downloadedBytes = state.downloadedBytes + Math.max(0, action.chunkBytes);
      return {
        ...state,
        downloadedBytes,
        percent: computeDownloadPercent(downloadedBytes, state.totalBytes),
      };
    }
    case "install_start":
      if (state.phase !== "downloading") return state;
      return { phase: "installing", version: state.version };
    case "fail":
      return { phase: "error", version: action.version, message: action.message };
  }
}

export function summarizeReleaseNotes(notes: string | null, maxLen = 140): string | null {
  if (!notes) return null;
  const compact = notes.replace(/\s+/g, " ").trim();
  if (!compact) return null;
  if (compact.length <= maxLen) return compact;
  return `${compact.slice(0, Math.max(1, maxLen - 1))}…`;
}
```

- [ ] **Step 4: 运行单测确认通过**

Run: `cd desktop && npx vitest run src/lib/appUpdater.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/appUpdater.ts desktop/src/lib/appUpdater.test.ts
git commit -m "feat(desktop): add pure app updater state machine"
```

---

### Task 2: Tauri 桌面壳集成 `tauri-plugin-updater` 与 `tauri-plugin-process`

**Files:**
- Modify: `desktop/package.json`
- Modify: `desktop/src-tauri/Cargo.toml`
- Modify: `desktop/src-tauri/src/lib.rs`
- Modify: `desktop/src-tauri/capabilities/default.json`
- Modify: `desktop/src-tauri/tauri.conf.json`

**Interfaces:**
- Consumes: Tauri 2 runtime (`tauri = "2"`), existing `RunEvent::ExitRequested` sidecar shutdown.
- Produces:
  - 桌面端 Tauri IPC 命令 `plugin:updater|*` 与 `plugin:process|restart`（仅桌面端可用，iOS 构建排除）。
  - 前端依赖 `@tauri-apps/plugin-updater` 与 `@tauri-apps/plugin-process`。

- [ ] **Step 1: 安装前端 Tauri 插件依赖**

Run: `cd desktop && npm install @tauri-apps/plugin-updater @tauri-apps/plugin-process`
Expected: `desktop/package.json` 与 `desktop/package-lock.json` 更新成功。

- [ ] **Step 2: 在 `desktop/src-tauri/Cargo.toml` 添加桌面端条件依赖**

在 `desktop/src-tauri/Cargo.toml` 末尾（`[dev-dependencies]` 之前）新增：

```toml
[target.'cfg(not(any(target_os = "android", target_os = "ios")))'.dependencies]
# 仅桌面端启用应用内自动更新与重启；iOS 走 App Store / TestFlight，不编译 updater。
tauri-plugin-updater = "2"
tauri-plugin-process = "2"
```

- [ ] **Step 3: 在 `desktop/src-tauri/src/lib.rs` 的 `#[cfg(desktop)]` 注册插件**

在 `desktop/src-tauri/src/lib.rs` 中 `#[cfg(desktop)] let builder = builder` 链内添加：

```rust
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
```

- [ ] **Step 4: 更新 `desktop/src-tauri/capabilities/default.json` 与 `desktop/src-tauri/tauri.conf.json`**

在 `desktop/src-tauri/capabilities/default.json` 的 `permissions` 数组中追加：

```json
    "updater:default",
    "process:allow-restart"
```

在 `desktop/src-tauri/tauri.conf.json` 顶层追加 `plugins` 配置（公钥先留空串或占位，待仓库一次性生成密钥后填入；`createUpdaterArtifacts` 默认不开启以免阻塞无私钥本地构建）：

```json
  "plugins": {
    "updater": {
      "pubkey": "",
      "endpoints": [
        "https://github.com/YichenGong/yi-agent/releases/latest/download/latest.json"
      ]
    }
  }
```

- [ ] **Step 5: 验证 Rust 编译与测试**

Run: `cd desktop/src-tauri && cargo check --tests && cargo test`
Expected: PASS（无编译错误，既有 Rust 单测全绿）。

- [ ] **Step 6: Commit**

```bash
git add desktop/package.json desktop/package-lock.json desktop/src-tauri/Cargo.toml desktop/src-tauri/Cargo.lock desktop/src-tauri/src/lib.rs desktop/src-tauri/capabilities/default.json desktop/src-tauri/tauri.conf.json
git commit -m "feat(desktop): register tauri updater and process plugins"
```

---

### Task 3: `useAppUpdater` Hook（定时静默检查 + 下载安装与重启）

**Files:**
- Create: `desktop/src/hooks/useAppUpdater.ts`
- Test: `desktop/src/hooks/useAppUpdater.test.tsx`

**Interfaces:**
- Consumes: `desktop/src/lib/appUpdater.ts` (`UpdaterState`, `reduceUpdaterState`, `INITIAL_CHECK_DELAY_MS`, `CHECK_INTERVAL_MS`), `desktop/src/lib/platform.ts` (`isTauriRuntime`, `isIos`).
- Produces:
  - `AppUpdaterHandle`: `{ state: UpdaterState; installUpdate: () => Promise<void> }`
  - `useAppUpdater(deps?: AppUpdaterDeps): AppUpdaterHandle`

- [ ] **Step 1: 编写失败单测**

Create `desktop/src/hooks/useAppUpdater.test.tsx`:

```tsx
// @vitest-environment jsdom
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAppUpdater, type UpdateLike, type DownloadEventLike } from "./useAppUpdater";
import { CHECK_INTERVAL_MS, INITIAL_CHECK_DELAY_MS } from "../lib/appUpdater";

function makeUpdate(
  version: string,
  opts?: {
    body?: string | null;
    onDownload?: (cb: (ev: DownloadEventLike) => void) => Promise<void>;
  },
): UpdateLike {
  return {
    version,
    body: opts?.body ?? null,
    downloadAndInstall: vi.fn(async (cb) => {
      if (opts?.onDownload) {
        await opts.onDownload(cb ?? (() => {}));
        return;
      }
      cb?.({ event: "Started", data: { contentLength: 100 } });
      cb?.({ event: "Progress", data: { chunkLength: 60 } });
      cb?.({ event: "Progress", data: { chunkLength: 40 } });
      cb?.({ event: "Finished" });
    }),
    close: vi.fn(async () => {}),
  };
}

describe("useAppUpdater", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("stays idle and never calls check when disabled (web/iOS)", async () => {
    const check = vi.fn(async () => null);
    const relaunch = vi.fn(async () => {});
    const { result } = renderHook(() =>
      useAppUpdater({ enabled: false, check, relaunch }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(CHECK_INTERVAL_MS * 2);
    });

    expect(check).not.toHaveBeenCalled();
    expect(result.current.state).toEqual({ phase: "idle" });
  });

  it("checks after initial delay and periodically, surfacing available update", async () => {
    const upd = makeUpdate("0.1.26", { body: "New feature" });
    const check = vi.fn(async () => upd);
    const relaunch = vi.fn(async () => {});

    const { result } = renderHook(() =>
      useAppUpdater({ enabled: true, check, relaunch }),
    );

    expect(check).not.toHaveBeenCalled();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(INITIAL_CHECK_DELAY_MS);
    });

    expect(check).toHaveBeenCalledTimes(1);
    expect(result.current.state).toEqual({
      phase: "available",
      version: "0.1.26",
      notes: "New feature",
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(CHECK_INTERVAL_MS);
    });
    expect(check).toHaveBeenCalledTimes(2);
  });

  it("swallows silent check errors without entering error phase", async () => {
    const check = vi.fn(async () => {
      throw new Error("offline");
    });
    const relaunch = vi.fn(async () => {});

    const { result } = renderHook(() =>
      useAppUpdater({ enabled: true, check, relaunch }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(INITIAL_CHECK_DELAY_MS);
    });

    expect(result.current.state).toEqual({ phase: "idle" });
  });

  it("downloads with progress, installs, and relaunches when user calls installUpdate", async () => {
    let emit: ((ev: DownloadEventLike) => void) | undefined;
    let resolveDownload!: () => void;
    const upd = makeUpdate("0.1.26", {
      onDownload: (cb) => {
        emit = cb;
        return new Promise<void>((res) => {
          resolveDownload = res;
        });
      },
    });
    const check = vi.fn(async () => upd);
    const relaunch = vi.fn(async () => {});

    const { result } = renderHook(() =>
      useAppUpdater({ enabled: true, check, relaunch }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(INITIAL_CHECK_DELAY_MS);
    });

    let installPromise!: Promise<void>;
    act(() => {
      installPromise = result.current.installUpdate();
    });

    act(() => {
      emit?.({ event: "Started", data: { contentLength: 200 } });
      emit?.({ event: "Progress", data: { chunkLength: 100 } });
    });

    expect(result.current.state).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 100,
      totalBytes: 200,
      percent: 50,
    });

    await act(async () => {
      emit?.({ event: "Finished" });
      resolveDownload();
      await installPromise;
    });

    expect(result.current.state).toEqual({ phase: "installing", version: "0.1.26" });
    expect(relaunch).toHaveBeenCalledTimes(1);
  });

  it("enters error phase when downloadAndInstall rejects and allows retry", async () => {
    const upd = makeUpdate("0.1.26", {
      onDownload: async () => {
        throw new Error("signature mismatch");
      },
    });
    const check = vi.fn(async () => upd);
    const relaunch = vi.fn(async () => {});

    const { result } = renderHook(() =>
      useAppUpdater({ enabled: true, check, relaunch }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(INITIAL_CHECK_DELAY_MS);
    });

    await act(async () => {
      await result.current.installUpdate();
    });

    expect(result.current.state).toEqual({
      phase: "error",
      version: "0.1.26",
      message: "signature mismatch",
    });
    expect(relaunch).not.toHaveBeenCalled();
  });
});
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop && npx vitest run src/hooks/useAppUpdater.test.tsx`
Expected: FAIL (`Cannot find module './useAppUpdater'`).

- [ ] **Step 3: 实现 `desktop/src/hooks/useAppUpdater.ts`**

Create `desktop/src/hooks/useAppUpdater.ts`:

```ts
import { useCallback, useEffect, useReducer, useRef } from "react";
import {
  CHECK_INTERVAL_MS,
  INITIAL_CHECK_DELAY_MS,
  reduceUpdaterState,
  type UpdaterState,
} from "../lib/appUpdater";
import { isIos, isTauriRuntime } from "../lib/platform";
import { errorMessage } from "../lib/errorMessage";

export type DownloadEventLike =
  | { event: "Started"; data: { contentLength?: number } }
  | { event: "Progress"; data: { chunkLength: number } }
  | { event: "Finished" };

export interface UpdateLike {
  version: string;
  body?: string | null;
  downloadAndInstall: (onEvent?: (event: DownloadEventLike) => void) => Promise<void>;
  close: () => Promise<void>;
}

export interface AppUpdaterDeps {
  enabled?: boolean;
  initialDelayMs?: number;
  intervalMs?: number;
  check?: () => Promise<UpdateLike | null>;
  relaunch?: () => Promise<void>;
}

export interface AppUpdaterHandle {
  state: UpdaterState;
  installUpdate: () => Promise<void>;
}

async function defaultCheck(): Promise<UpdateLike | null> {
  const { check } = await import("@tauri-apps/plugin-updater");
  return (await check()) as UpdateLike | null;
}

async function defaultRelaunch(): Promise<void> {
  const { relaunch } = await import("@tauri-apps/plugin-process");
  await relaunch();
}

export function useAppUpdater(deps?: AppUpdaterDeps): AppUpdaterHandle {
  const enabled = deps?.enabled ?? (isTauriRuntime() && !isIos());
  const initialDelayMs = deps?.initialDelayMs ?? INITIAL_CHECK_DELAY_MS;
  const intervalMs = deps?.intervalMs ?? CHECK_INTERVAL_MS;
  const checkFn = deps?.check ?? defaultCheck;
  const relaunchFn = deps?.relaunch ?? defaultRelaunch;

  const [state, dispatch] = useReducer(reduceUpdaterState, { phase: "idle" });
  const stateRef = useRef<UpdaterState>(state);
  stateRef.current = state;

  const updateRef = useRef<UpdateLike | null>(null);
  const mountedRef = useRef(true);
  const checkRef = useRef(checkFn);
  checkRef.current = checkFn;
  const relaunchRef = useRef(relaunchFn);
  relaunchRef.current = relaunchFn;

  const replaceUpdateHandle = useCallback((next: UpdateLike | null) => {
    const prev = updateRef.current;
    updateRef.current = next;
    if (prev && prev !== next) {
      void prev.close().catch(() => {});
    }
  }, []);

  const checkQuietly = useCallback(async () => {
    const cur = stateRef.current;
    if (cur.phase === "downloading" || cur.phase === "installing") return;
    dispatch({ type: "check_start" });
    try {
      const found = await checkRef.current();
      if (!mountedRef.current) {
        if (found) void found.close().catch(() => {});
        return;
      }
      if (!found) {
        replaceUpdateHandle(null);
        dispatch({ type: "check_none" });
        return;
      }
      replaceUpdateHandle(found);
      dispatch({
        type: "check_available",
        version: found.version,
        notes: found.body ?? null,
      });
    } catch {
      if (!mountedRef.current) return;
      // 静默检查失败不打扰用户；若此前已发现版本则保持不动，否则退回 idle。
      if (stateRef.current.phase === "checking") {
        dispatch({ type: "check_none" });
      }
    }
  }, [replaceUpdateHandle]);

  useEffect(() => {
    mountedRef.current = true;
    if (!enabled) {
      return () => {
        mountedRef.current = false;
      };
    }

    let intervalId: ReturnType<typeof setInterval> | null = null;
    const timeoutId = setTimeout(() => {
      void checkQuietly();
      intervalId = setInterval(() => {
        void checkQuietly();
      }, intervalMs);
    }, initialDelayMs);

    return () => {
      mountedRef.current = false;
      clearTimeout(timeoutId);
      if (intervalId !== null) clearInterval(intervalId);
      replaceUpdateHandle(null);
    };
  }, [enabled, initialDelayMs, intervalMs, checkQuietly, replaceUpdateHandle]);

  const installUpdate = useCallback(async () => {
    const cur = stateRef.current;
    if (cur.phase === "downloading" || cur.phase === "installing") return;

    let target = updateRef.current;
    const fallbackVersion =
      cur.phase === "available" || cur.phase === "error" ? cur.version : "";

    try {
      if (!target) {
        target = await checkRef.current();
        if (!mountedRef.current) {
          if (target) void target.close().catch(() => {});
          return;
        }
        if (!target) {
          dispatch({ type: "check_none" });
          return;
        }
        replaceUpdateHandle(target);
      }

      const version = target.version;
      dispatch({ type: "download_start", version, totalBytes: null });

      await target.downloadAndInstall((ev) => {
        if (!mountedRef.current) return;
        if (ev.event === "Started") {
          dispatch({
            type: "download_start",
            version,
            totalBytes: ev.data.contentLength ?? null,
          });
        } else if (ev.event === "Progress") {
          dispatch({ type: "download_progress", chunkBytes: ev.data.chunkLength });
        } else if (ev.event === "Finished") {
          dispatch({ type: "install_start" });
        }
      });

      if (!mountedRef.current) return;
      dispatch({ type: "install_start" });
      await relaunchRef.current();
    } catch (err) {
      if (!mountedRef.current) return;
      const version = target?.version || fallbackVersion;
      dispatch({
        type: "fail",
        version,
        message: errorMessage(err),
      });
    }
  }, [replaceUpdateHandle]);

  return { state, installUpdate };
}
```

- [ ] **Step 4: 运行单测确认通过**

Run: `cd desktop && npx vitest run src/hooks/useAppUpdater.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useAppUpdater.ts desktop/src/hooks/useAppUpdater.test.tsx
git commit -m "feat(desktop): add useAppUpdater hook for silent checks and install"
```

---

### Task 4: i18n 文案与 `UpdateButton` 组件（含运行中会话确认弹窗）

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts`
- Create: `desktop/src/components/UpdateButton.tsx`
- Test: `desktop/src/components/UpdateButton.test.tsx`

**Interfaces:**
- Consumes: `UpdaterState`, `summarizeReleaseNotes` from `../lib/appUpdater`; `Modal` from `../ui/Modal`; `useI18n` from `../lib/i18n`.
- Produces:
  - `UpdateButtonProps`: `{ state: UpdaterState; runningCount: number; onInstall: () => void }`
  - `UpdateButton(props: UpdateButtonProps): JSX.Element | null`

- [ ] **Step 1: 在 `zh/shell.ts` 与 `en/shell.ts` 添加对称文案**

在 `desktop/src/lib/i18n/messages/zh/shell.ts` 末尾（`} as const;` 前）追加：

```ts
  // ══════════════════════════════════════════════════════════════════════════
  // updater.* —— 侧边栏右下角自动更新按钮
  // ══════════════════════════════════════════════════════════════════════════
  "updater.available": "下载新版本",
  "updater.availableAria": "下载新版本 v{version}",
  "updater.availableTitle": "发现新版本 v{version}，点击下载并重启更新",
  "updater.availableTitleWithNotes": "发现新版本 v{version}：{notes}",
  "updater.downloading": "{percent}%",
  "updater.downloadingUnknown": "下载中",
  "updater.downloadingTitle": "正在下载 v{version}...",
  "updater.installing": "安装中…",
  "updater.installingTitle": "正在安装 v{version} 并准备重启...",
  "updater.retry": "重试更新",
  "updater.errorTitle": "更新 v{version} 失败：{error}（点击重试）",
  "updater.confirmTitle": "有会话正在运行",
  "updater.confirmBody":
    "当前有 {count} 个会话正在运行，立即更新将中断这些任务并重启应用。",
  "updater.confirmCancel": "取消",
  "updater.confirmProceed": "立即更新",
```

在 `desktop/src/lib/i18n/messages/en/shell.ts` 末尾（`};` 前）追加：

```ts
  // ══════════════════════════════════════════════════════════════════════════
  // updater.* — sidebar bottom-right auto-update button
  // ══════════════════════════════════════════════════════════════════════════
  "updater.available": "Download update",
  "updater.availableAria": "Download update v{version}",
  "updater.availableTitle": "New version v{version} available. Click to download and restart",
  "updater.availableTitleWithNotes": "New version v{version}: {notes}",
  "updater.downloading": "{percent}%",
  "updater.downloadingUnknown": "Downloading",
  "updater.downloadingTitle": "Downloading v{version}...",
  "updater.installing": "Installing…",
  "updater.installingTitle": "Installing v{version} and preparing to restart...",
  "updater.retry": "Retry update",
  "updater.errorTitle": "Update to v{version} failed: {error} (click to retry)",
  "updater.confirmTitle": "Sessions are running",
  "updater.confirmBody":
    "{count} session(s) are currently running. Updating now will interrupt them and restart the app.",
  "updater.confirmCancel": "Cancel",
  "updater.confirmProceed": "Update now",
```

- [ ] **Step 2: 编写 `UpdateButton` 失败单测**

Create `desktop/src/components/UpdateButton.test.tsx`:

```tsx
// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { I18nProvider } from "../lib/i18n";
import { UpdateButton } from "./UpdateButton";
import type { UpdaterState } from "../lib/appUpdater";

afterEach(cleanup);

function renderButton(state: UpdaterState, runningCount = 0, onInstall = vi.fn()) {
  const res = render(
    <I18nProvider initialLanguage="zh-CN">
      <UpdateButton state={state} runningCount={runningCount} onInstall={onInstall} />
    </I18nProvider>,
  );
  return { ...res, onInstall };
}

describe("UpdateButton", () => {
  it("renders nothing when idle or checking", () => {
    const r1 = renderButton({ phase: "idle" });
    expect(r1.container.querySelector("[data-update-button]")).toBeNull();
    cleanup();

    const r2 = renderButton({ phase: "checking" });
    expect(r2.container.querySelector("[data-update-button]")).toBeNull();
  });

  it("renders available label and installs immediately when no sessions are running", () => {
    const { onInstall } = renderButton({
      phase: "available",
      version: "0.1.26",
      notes: "Speed improvements",
    });
    const btn = screen.getByRole("button", { name: "下载新版本 v0.1.26" });
    expect(btn.textContent).toContain("下载新版本");
    expect(btn.getAttribute("title")).toContain("Speed improvements");

    fireEvent.click(btn);
    expect(onInstall).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("prompts confirmation modal when sessions are running", () => {
    const { onInstall } = renderButton(
      { phase: "available", version: "0.1.26", notes: null },
      2,
    );

    fireEvent.click(screen.getByRole("button", { name: "下载新版本 v0.1.26" }));
    expect(onInstall).not.toHaveBeenCalled();

    const dialog = screen.getByRole("dialog");
    expect(dialog.textContent).toContain("当前有 2 个会话正在运行");

    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onInstall).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "下载新版本 v0.1.26" }));
    fireEvent.click(screen.getByRole("button", { name: "立即更新" }));
    expect(onInstall).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows disabled download progress and installing state", () => {
    renderButton({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 42,
      totalBytes: 100,
      percent: 42,
    });
    const downloadingBtn = document.querySelector("[data-update-button]") as HTMLButtonElement;
    expect(downloadingBtn.disabled).toBe(true);
    expect(downloadingBtn.textContent).toContain("42%");
    cleanup();

    renderButton({ phase: "installing", version: "0.1.26" });
    const installingBtn = document.querySelector("[data-update-button]") as HTMLButtonElement;
    expect(installingBtn.disabled).toBe(true);
    expect(installingBtn.textContent).toContain("安装中…");
  });

  it("allows retrying from error phase", () => {
    const { onInstall } = renderButton({
      phase: "error",
      version: "0.1.26",
      message: "checksum failed",
    });
    const btn = document.querySelector("[data-update-button]") as HTMLButtonElement;
    expect(btn.disabled).toBe(false);
    expect(btn.getAttribute("title")).toContain("checksum failed");

    fireEvent.click(btn);
    expect(onInstall).toHaveBeenCalledTimes(1);
  });
});
```

- [ ] **Step 3: 运行单测确认失败**

Run: `cd desktop && npx vitest run src/components/UpdateButton.test.tsx`
Expected: FAIL (`Cannot find module './UpdateButton'`).

- [ ] **Step 4: 实现 `desktop/src/components/UpdateButton.tsx`**

Create `desktop/src/components/UpdateButton.tsx`:

```tsx
import { useId, useRef, useState } from "react";
import { summarizeReleaseNotes, type UpdaterState } from "../lib/appUpdater";
import { useI18n } from "../lib/i18n";
import { Modal } from "../ui/Modal";

export interface UpdateButtonProps {
  state: UpdaterState;
  runningCount: number;
  onInstall: () => void;
}

export function UpdateButton({ state, runningCount, onInstall }: UpdateButtonProps) {
  const { t } = useI18n();
  const [confirmOpen, setConfirmOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const titleId = useId();

  if (state.phase === "idle" || state.phase === "checking") {
    return null;
  }

  const busy = state.phase === "downloading" || state.phase === "installing";

  const handleClick = () => {
    if (busy) return;
    if (runningCount > 0) {
      setConfirmOpen(true);
      return;
    }
    onInstall();
  };

  const handleConfirm = () => {
    setConfirmOpen(false);
    onInstall();
  };

  let label: string;
  let title: string;
  let ariaLabel: string;
  let toneClass: string;

  if (state.phase === "available") {
    const notes = summarizeReleaseNotes(state.notes);
    label = t("updater.available");
    ariaLabel = t("updater.availableAria", { version: state.version });
    title = notes
      ? t("updater.availableTitleWithNotes", { version: state.version, notes })
      : t("updater.availableTitle", { version: state.version });
    toneClass =
      "border-accent-soft-border bg-accent-soft text-fg hover:bg-accent-soft-hover";
  } else if (state.phase === "downloading") {
    label =
      state.percent !== null
        ? t("updater.downloading", { percent: state.percent })
        : t("updater.downloadingUnknown");
    ariaLabel = t("updater.downloadingTitle", { version: state.version });
    title = ariaLabel;
    toneClass = "border-line-strong bg-raised/70 text-fg-muted cursor-wait";
  } else if (state.phase === "installing") {
    label = t("updater.installing");
    ariaLabel = t("updater.installingTitle", { version: state.version });
    title = ariaLabel;
    toneClass = "border-line-strong bg-raised/70 text-fg-muted cursor-wait";
  } else {
    label = t("updater.retry");
    title = t("updater.errorTitle", { version: state.version, error: state.message });
    ariaLabel = title;
    toneClass = "border-red-500/40 bg-red-500/10 text-red-400 hover:bg-red-500/20";
  }

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        data-update-button=""
        data-update-phase={state.phase}
        disabled={busy}
        aria-label={ariaLabel}
        title={title}
        onClick={handleClick}
        className={`inline-flex shrink-0 items-center gap-1 rounded-md border px-2 py-1 text-xs font-medium transition-colors ${toneClass}`}
      >
        {busy ? (
          <svg
            viewBox="0 0 16 16"
            className="size-3.5 shrink-0 animate-spin"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.75"
            aria-hidden="true"
          >
            <circle cx="8" cy="8" r="5.5" className="opacity-25" />
            <path d="M13.5 8a5.5 5.5 0 0 0-5.5-5.5" strokeLinecap="round" />
          </svg>
        ) : (
          <svg
            viewBox="0 0 16 16"
            className="size-3.5 shrink-0"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.75"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M8 2.5v7.5" />
            <path d="m4.75 7.25 3.25 3.25 3.25-3.25" />
            <path d="M3 13h10" />
          </svg>
        )}
        <span className="whitespace-nowrap">{label}</span>
      </button>

      <Modal
        open={confirmOpen}
        onClose={() => setConfirmOpen(false)}
        restoreFocusTo={triggerRef}
        labelledBy={titleId}
        overlayClassName="fixed inset-0 z-50 flex items-center justify-center bg-black/50 p-4"
        panelClassName="w-full max-w-sm rounded-xl border border-line-strong bg-surface p-4 shadow-2xl"
      >
        <h2 id={titleId} className="text-sm font-semibold text-fg">
          {t("updater.confirmTitle")}
        </h2>
        <p className="mt-2 text-xs leading-relaxed text-fg-muted">
          {t("updater.confirmBody", { count: runningCount })}
        </p>
        <div className="mt-4 flex justify-end gap-2">
          <button
            type="button"
            onClick={() => setConfirmOpen(false)}
            className="rounded-md border border-line-strong px-3 py-1.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"
          >
            {t("updater.confirmCancel")}
          </button>
          <button
            type="button"
            onClick={handleConfirm}
            className="rounded-md border border-accent-soft-border bg-accent-soft px-3 py-1.5 text-xs font-medium text-fg hover:bg-accent-soft-hover"
          >
            {t("updater.confirmProceed")}
          </button>
        </div>
      </Modal>
    </>
  );
}
```

- [ ] **Step 5: 运行组件单测与 i18n 覆盖率单测**

Run: `cd desktop && npx vitest run src/components/UpdateButton.test.tsx src/lib/i18n/i18nCoverage.test.ts`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts desktop/src/components/UpdateButton.tsx desktop/src/components/UpdateButton.test.tsx
git commit -m "feat(desktop): add UpdateButton component and i18n strings"
```

---

### Task 5: 挂载到 `ThreadSidebar` 右下角并接入 `MainLayout` / `App`

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/MainLayout.tsx`
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `UpdateButton` (`./UpdateButton`), `UpdaterState` (`../lib/appUpdater`), `useAppUpdater` (`../hooks/useAppUpdater`).
- Produces: `ThreadSidebar` 可选 prop `updater?: { state: UpdaterState; onInstall: () => void }`。

- [ ] **Step 1: 在 `ThreadSidebar.test.tsx` 新增侧边栏右下角更新按钮测试**

在 `desktop/src/components/ThreadSidebar.test.tsx` 末尾追加测试：
- 当未传 `updater` 时，底部栏不出现 `[data-update-button]`；
- 当传入 `updater={{ state: { phase: "available", version: "0.1.26", notes: null }, onInstall }}` 时，底部栏右侧渲染 `[data-update-button]` 且处于 `ml-auto` 容器内，点击触发 `onInstall`。

- [ ] **Step 2: 运行测试确认新用例失败**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: FAIL（`ThreadSidebar` 尚不支持 `updater` prop）。

- [ ] **Step 3: 修改 `ThreadSidebar.tsx`、`MainLayout.tsx` 与 `App.tsx`**

1. `desktop/src/components/ThreadSidebar.tsx`：
   - 引入 `UpdateButton` 与 `type UpdaterState`；
   - `Props` 新增可选字段 `updater?: { state: UpdaterState; onInstall: () => void }`；
   - 底部栏改造为：
     ```tsx
      <div className="mt-auto flex items-center gap-1.5 border-t border-line p-2">
        <button
          type="button"
          aria-label={t("sidebar.settings")}
          title={t("sidebar.settings")}
          onClick={onOpenSettings}
          className="shrink-0 rounded p-1 text-fg-subtle hover:bg-raised/50 hover:text-fg"
        >
          ...
        </button>
        <div className="min-w-0 flex-1">
          <ActiveSessionCount
            count={runningCount}
            subagentCount={runningSubagents}
            stale={statusStale}
          />
        </div>
        {updater && (
          <div className="ml-auto shrink-0">
            <UpdateButton
              state={updater.state}
              runningCount={runningCount}
              onInstall={updater.onInstall}
            />
          </div>
        )}
      </div>
     ```
2. `desktop/src/components/MainLayout.tsx`：
   - `MainLayoutModel["sidebar"]` 新增 `updater?: { state: UpdaterState; onInstall: () => void }`；
   - `<ThreadSidebar ... updater={sidebar.updater} />`。
3. `desktop/src/App.tsx`：
   - 调用 `const appUpdater = useAppUpdater();`；
   - 在 `sidebar` 对象中传入 `updater: { state: appUpdater.state, onInstall: () => void appUpdater.installUpdate() }`。

- [ ] **Step 4: 运行前端测试与类型检查**

Run: `cd desktop && npx tsc --noEmit && npx vitest run src/components/ThreadSidebar.test.tsx src/App.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/MainLayout.tsx desktop/src/App.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): mount UpdateButton in ThreadSidebar bottom-right"
```

---

### Task 6: 发版更新清单脚本与 GitHub Release 流水线集成

**Files:**
- Create: `desktop/scripts/generate-updater-manifest.mjs`
- Create: `desktop/scripts/generate-updater-manifest.test.ts`
- Modify: `desktop/scripts/package-npm-app.sh`
- Modify: `desktop/scripts/package-npm-app-windows.mjs`
- Modify: `.github/workflows/release.yml`

**Interfaces:**
- Produces:
  - `buildUpdaterManifest(params)` 导出纯函数，生成标准 Tauri v2 `latest.json` 对象。
  - CLI 入口：`node desktop/scripts/generate-updater-manifest.mjs --version <V> --dist <dir> --out <file> [--repo YichenGong/yi-agent]`。
  - macOS 产物：`yi-agent-rs/dist/yi-agent_${VERSION}_aarch64.app.tar.gz`（及私钥存在时的 `.sig`）。
  - Windows 产物：`yi-agent-rs/dist/yi-agent_${VERSION}_x64-setup.exe.sig`（私钥存在时）。

- [ ] **Step 1: 编写 `generate-updater-manifest` 失败单测**

Create `desktop/scripts/generate-updater-manifest.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import { buildUpdaterManifest } from "./generate-updater-manifest.mjs";

describe("buildUpdaterManifest", () => {
  it("builds standard Tauri v2 latest.json for macOS arm64 and Windows x64", () => {
    const manifest = buildUpdaterManifest({
      version: "0.1.26",
      repo: "YichenGong/yi-agent",
      pubDate: "2026-12-23T00:00:00Z",
      notes: "Release v0.1.26",
      platforms: {
        "darwin-aarch64": {
          assetName: "yi-agent_0.1.26_aarch64.app.tar.gz",
          signature: "SIG_MAC\n",
        },
        "windows-x86_64": {
          assetName: "yi-agent_0.1.26_x64-setup.exe",
          signature: "SIG_WIN\n",
        },
      },
    });

    expect(manifest).toEqual({
      version: "0.1.26",
      notes: "Release v0.1.26",
      pub_date: "2026-12-23T00:00:00Z",
      platforms: {
        "darwin-aarch64": {
          signature: "SIG_MAC",
          url: "https://github.com/YichenGong/yi-agent/releases/download/v0.1.26/yi-agent_0.1.26_aarch64.app.tar.gz",
        },
        "windows-x86_64": {
          signature: "SIG_WIN",
          url: "https://github.com/YichenGong/yi-agent/releases/download/v0.1.26/yi-agent_0.1.26_x64-setup.exe",
        },
      },
    });
  });

  it("throws when platforms is empty or a signature is blank", () => {
    expect(() =>
      buildUpdaterManifest({
        version: "0.1.26",
        repo: "YichenGong/yi-agent",
        pubDate: "2026-12-23T00:00:00Z",
        notes: "Release",
        platforms: {},
      }),
    ).toThrow(/at least one platform/i);

    expect(() =>
      buildUpdaterManifest({
        version: "0.1.26",
        repo: "YichenGong/yi-agent",
        pubDate: "2026-12-23T00:00:00Z",
        notes: "Release",
        platforms: {
          "darwin-aarch64": {
            assetName: "yi-agent_0.1.26_aarch64.app.tar.gz",
            signature: "   ",
          },
        },
      }),
    ).toThrow(/empty signature/i);
  });
});
```

- [ ] **Step 2: 运行单测确认失败**

Run: `cd desktop && npx vitest run scripts/generate-updater-manifest.test.ts`
Expected: FAIL (`Cannot find module './generate-updater-manifest.mjs'`).

- [ ] **Step 3: 实现 `desktop/scripts/generate-updater-manifest.mjs`**

Create `desktop/scripts/generate-updater-manifest.mjs`:

```js
#!/usr/bin/env node
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

export function buildUpdaterManifest({ version, repo, pubDate, notes, platforms }) {
  const entries = Object.entries(platforms ?? {});
  if (entries.length === 0) {
    throw new Error("buildUpdaterManifest requires at least one platform entry");
  }
  const tag = `v${version.replace(/^v/, "")}`;
  const outPlatforms = {};
  for (const [target, info] of entries) {
    const signature = String(info?.signature ?? "").trim();
    if (!signature) {
      throw new Error(`empty signature for platform ${target}`);
    }
    const assetName = String(info?.assetName ?? "").trim();
    if (!assetName) {
      throw new Error(`empty assetName for platform ${target}`);
    }
    outPlatforms[target] = {
      signature,
      url: `https://github.com/${repo}/releases/download/${tag}/${assetName}`,
    };
  }
  return {
    version: version.replace(/^v/, ""),
    notes,
    pub_date: pubDate,
    platforms: outPlatforms,
  };
}

function parseArgs(argv) {
  const args = {};
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (key.startsWith("--")) {
      args[key.slice(2)] = argv[i + 1];
      i += 1;
    }
  }
  return args;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const version = String(args.version ?? "").replace(/^v/, "");
  const distDir = resolve(args.dist ?? "yi-agent-rs/dist");
  const outFile = resolve(args.out ?? join(distDir, "latest.json"));
  const repo = args.repo ?? "YichenGong/yi-agent";
  if (!version) {
    throw new Error("--version is required");
  }

  const candidates = [
    ["darwin-aarch64", `yi-agent_${version}_aarch64.app.tar.gz`],
    ["windows-x86_64", `yi-agent_${version}_x64-setup.exe`],
  ];

  const platforms = {};
  for (const [target, assetName] of candidates) {
    const sigPath = join(distDir, `${assetName}.sig`);
    if (existsSync(sigPath)) {
      platforms[target] = {
        assetName,
        signature: readFileSync(sigPath, "utf8"),
      };
    }
  }

  const manifest = buildUpdaterManifest({
    version,
    repo,
    pubDate: new Date().toISOString(),
    notes: `See GitHub Release v${version}`,
    platforms,
  });

  writeFileSync(outFile, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  console.log(`wrote ${outFile} (${Object.keys(platforms).join(", ")})`);
}

const invokedDirectly =
  process.argv[1] &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href;

if (invokedDirectly) {
  main();
}
```

- [ ] **Step 4: 更新 macOS/Windows 打包脚本与 `.github/workflows/release.yml`**

1. `desktop/scripts/package-npm-app.sh`（在 `codesign --verify --strict "$APP_SRC"` 之后、复制到 npm 子包之后）：
   - 打包 `yi-agent-rs/dist/yi-agent_${VERSION}_aarch64.app.tar.gz`；
   - 若 `[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]`，执行 `(cd "$HERE" && npx tauri signer sign "$UPDATER_TAR")` 生成 `.sig`；否则打印跳过提示。
2. `desktop/scripts/package-npm-app-windows.mjs`（在 `signAndVerify([nsisPath, msiPath])` 之后）：
   - 若 `process.env.TAURI_SIGNING_PRIVATE_KEY` 存在，调用 `npx tauri signer sign <nsisPath>` 生成 `${nsisPath}.sig` 并复制到 `releaseDir`。
3. `.github/workflows/release.yml`：
   - `macos-release` 的 `npm-pack-desktop` 步骤与 `windows-release` 的 `Build Windows desktop installers` 步骤传入：
     ```yaml
     env:
       TAURI_SIGNING_PRIVATE_KEY: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY }}
       TAURI_SIGNING_PRIVATE_KEY_PASSWORD: ${{ secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD }}
     ```
   - `Upload macOS/Linux release assets` 增加 `yi-agent-rs/dist/*.app.tar.gz` 与 `yi-agent-rs/dist/*.app.tar.gz.sig`（按存在上传）；
   - `Upload Windows release assets` 增加 `yi-agent-rs/dist/*-setup.exe.sig`；
   - `github-release` job 在校验既有 6 个基础资产后，若 `yi-agent-rs/dist/*.sig` 存在则执行 `node desktop/scripts/generate-updater-manifest.mjs --version "$VERSION" --dist yi-agent-rs/dist --out yi-agent-rs/dist/latest.json`，并将 `*.app.tar.gz`、`*.sig`、`latest.json` 一并加入 `softprops/action-gh-release@v2` 的 `files`。

- [ ] **Step 5: 运行脚本单测**

Run: `cd desktop && npx vitest run scripts/generate-updater-manifest.test.ts`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add desktop/scripts/generate-updater-manifest.mjs desktop/scripts/generate-updater-manifest.test.ts desktop/scripts/package-npm-app.sh desktop/scripts/package-npm-app-windows.mjs .github/workflows/release.yml
git commit -m "ci(release): sign desktop updater bundles and generate latest.json"
```

---

### Task 7: UI 视觉验收、全量测试与进度更新

**Files:**
- Modify: `desktop/scripts/browser/home-page.tsx`（可选：仅当需要支持 `?updater=available` 等查询参数截图验证时）
- Modify: `docs/project-management/` 对应桌面端进度文件与 `docs/project-management/README.md`

- [ ] **Step 1: 使用 `ui-screenshot` 验证深/浅主题与窄/宽侧边栏渲染效果**

Run: `cd desktop && npm run shot -- --page home-page`（以及带更新按钮状态的截图检查）
Expected: 右下角更新按钮与左侧设置按钮、运行中计数对齐自然，无重叠、无换行撑破底部栏。

- [ ] **Step 2: 跑全量前端测试与 Rust 格式化 + CI 门禁**

Run:
```bash
cd desktop && npm test && npm run build
cd ../yi-agent-rs && cargo fmt --all && just ci
```
Expected: `CI passed`。

- [ ] **Step 3: 同步更新项目进度文档并提交**

更新 `docs/project-management/` 对应条目与 `docs/project-management/README.md` 计数，执行 commit。
