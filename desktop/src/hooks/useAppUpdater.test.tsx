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
    expect(upd.downloadAndInstall).toHaveBeenCalledTimes(1);

    // A retry after failure must re-run downloadAndInstall (the in-flight
    // guard must have been reset on the error path).
    await act(async () => {
      await result.current.installUpdate();
    });

    expect(upd.downloadAndInstall).toHaveBeenCalledTimes(2);
    expect(result.current.state).toEqual({
      phase: "error",
      version: "0.1.26",
      message: "signature mismatch",
    });
  });

  it("ignores a late-resolving quiet check while an install is in progress", async () => {
    let emit: ((ev: DownloadEventLike) => void) | undefined;
    let resolveDownload!: () => void;
    let resolveCheck!: (upd: UpdateLike) => void;
    const active = makeUpdate("0.1.26", {
      onDownload: (cb) => {
        emit = cb;
        return new Promise<void>((res) => {
          resolveDownload = res;
        });
      },
    });
    const late = makeUpdate("0.1.27");
    let checkCalls = 0;
    const check = vi.fn(() => {
      checkCalls += 1;
      if (checkCalls === 1) return Promise.resolve<UpdateLike | null>(active);
      return new Promise<UpdateLike | null>((res) => {
        resolveCheck = res;
      });
    });
    const relaunch = vi.fn(async () => {});

    const { result } = renderHook(() =>
      useAppUpdater({ enabled: true, check, relaunch }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(INITIAL_CHECK_DELAY_MS);
    });
    expect(result.current.state).toEqual({
      phase: "available",
      version: "0.1.26",
      notes: null,
    });

    // Kick off the periodic check; its promise stays pending.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(CHECK_INTERVAL_MS);
    });
    expect(check).toHaveBeenCalledTimes(2);

    let installPromise!: Promise<void>;
    act(() => {
      installPromise = result.current.installUpdate();
    });
    act(() => {
      emit?.({ event: "Started", data: { contentLength: 200 } });
      emit?.({ event: "Progress", data: { chunkLength: 50 } });
    });
    expect(result.current.state).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 50,
      totalBytes: 200,
      percent: 25,
    });

    // The in-flight check now resolves with a newer update. It must not close
    // the active handle or overwrite the downloading state.
    await act(async () => {
      resolveCheck(late);
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(active.close).not.toHaveBeenCalled();
    expect(late.close).toHaveBeenCalledTimes(1);
    expect(result.current.state).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 50,
      totalBytes: 200,
      percent: 25,
    });

    // Finish the install so no promise leaks past the test.
    await act(async () => {
      emit?.({ event: "Finished" });
      resolveDownload();
      await installPromise;
    });
    expect(result.current.state).toEqual({ phase: "installing", version: "0.1.26" });
  });

  it("runs downloadAndInstall only once for back-to-back installUpdate calls", async () => {
    let resolveDownload!: () => void;
    const upd = makeUpdate("0.1.26", {
      onDownload: () =>
        new Promise<void>((res) => {
          resolveDownload = res;
        }),
    });
    const check = vi.fn(async () => upd);
    const relaunch = vi.fn(async () => {});

    const { result } = renderHook(() =>
      useAppUpdater({ enabled: true, check, relaunch }),
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(INITIAL_CHECK_DELAY_MS);
    });
    expect(result.current.state.phase).toBe("available");

    let first!: Promise<void>;
    let second!: Promise<void>;
    act(() => {
      first = result.current.installUpdate();
      second = result.current.installUpdate();
    });

    expect(upd.downloadAndInstall).toHaveBeenCalledTimes(1);

    await act(async () => {
      resolveDownload();
      await Promise.all([first, second]);
    });

    expect(upd.downloadAndInstall).toHaveBeenCalledTimes(1);
    expect(relaunch).toHaveBeenCalledTimes(1);
    expect(result.current.state).toEqual({ phase: "installing", version: "0.1.26" });
  });
});
