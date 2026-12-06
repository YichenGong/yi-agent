import { describe, it, expect } from "vitest";
import {
  activeProcessCount,
  aggregateProcessStatus,
  countLines,
  formatElapsed,
  isActive,
  partitionProcesses,
  processDisplayName,
  processPresentation,
  requestsIdleSleepPrevention,
  statusColor,
  statusLabel,
} from "./processes";
import type { ProcessInfo, ProcessStatus } from "./protocol";

const st = (state: string, code?: number | null): ProcessStatus =>
  code === undefined ? { state } : { state, code };

const p = (id: string, state: string, name?: string): ProcessInfo => ({
  process_id: id,
  name: name ?? null,
  pid: 4242,
  command: "npm run dev",
  cwd: "/tmp",
  status: st(state),
  ready: state === "ready",
  on_exit: "kill",
  exit_code: null,
  elapsed_sec: 1.5,
});

import { setActiveLocale } from "./i18n";
describe("processes folding", () => {
  it("treats starting/running/ready as active", () => {
    expect(isActive(st("starting"))).toBe(true);
    expect(isActive(st("running"))).toBe(true);
    expect(isActive(st("ready"))).toBe(true);
  });

  it("treats exited/killed/failed_to_start as terminal", () => {
    expect(isActive(st("exited"))).toBe(false);
    expect(isActive(st("killed"))).toBe(false);
    expect(isActive(st("failed_to_start"))).toBe(false);
  });

  it("reads the state out of the wire object, not the object itself", () => {
    // 线协议是 `{"state":"running"}`；若把它当字符串用，这里会全判成终态。
    expect(isActive({ state: "running", code: null })).toBe(true);
  });

  it("splits a list into active and finished, keeping order", () => {
    const { active, finished } = partitionProcesses([
      p("proc_1", "running", "dev"),
      p("proc_2", "exited"),
      p("proc_3", "ready", "server"),
      p("proc_4", "killed"),
    ]);
    expect(active.map((x) => x.process_id)).toEqual(["proc_1", "proc_3"]);
    expect(finished.map((x) => x.process_id)).toEqual(["proc_2", "proc_4"]);
  });

  it("falls back to the process id when there is no name", () => {
    expect(processDisplayName(p("proc_7", "running"))).toBe("proc_7");
    expect(processDisplayName(p("proc_8", "running", "dev"))).toBe("dev");
  });

  it("maps every status to a distinct semantic color and label", () => {
    // 语义 token 而非字面色阶：`text-emerald-400` 在浅色主题下不可读，
    // 且不随主题切换（见 `index.css` 的 `--trace-*`）。
    expect(statusColor(st("running"))).toBe("text-trace-info");
    expect(statusColor(st("starting"))).toBe("text-trace-warning");
    expect(statusColor(st("ready"))).toBe("text-trace-success");
    expect(statusColor(st("exited"))).toBe("text-fg-subtle");
    expect(statusColor(st("killed"))).toBe("text-fg-subtle");
    expect(statusColor(st("failed_to_start"))).toBe("text-trace-danger");
    expect(statusLabel(st("failed_to_start"))).toBe("启动失败");
  });

  it("degrades gracefully on an unknown state instead of crashing", () => {
    expect(statusLabel({ state: "some_future_state" })).toBe("some_future_state");
    expect(isActive({ state: "some_future_state" })).toBe(false);
  });

  it("formats elapsed seconds with one decimal", () => {
    expect(formatElapsed(1.54)).toBe("1.5s");
    expect(formatElapsed(0)).toBe("0.0s");
  });
});

describe("processPresentation", () => {
  it("presents starting as an active warning", () => {
    expect(processPresentation(st("starting"))).toEqual({
      label: "启动中",
      active: true,
      tone: "warning",
      colorClass: "text-trace-warning",
    });
  });

  it("presents running as an active info state", () => {
    expect(processPresentation(st("running"))).toEqual({
      label: "运行中",
      active: true,
      tone: "info",
      colorClass: "text-trace-info",
    });
  });

  it("presents ready as an active success", () => {
    expect(processPresentation(st("ready"))).toEqual({
      label: "就绪",
      active: true,
      tone: "success",
      colorClass: "text-trace-success",
    });
  });

  it("presents a clean exit as neutral", () => {
    expect(processPresentation(st("exited"), 0)).toEqual({
      label: "已退出",
      active: false,
      tone: "neutral",
      colorClass: "text-fg-subtle",
    });
  });

  it("presents a non-zero exit as danger, from the wire code or the argument", () => {
    // code 从线协议带出来（`{"state":"exited","code":1}`）
    expect(processPresentation({ state: "exited", code: 1 })).toEqual({
      label: "异常退出",
      active: false,
      tone: "danger",
      colorClass: "text-trace-danger",
    });
    // 显式传入覆盖线协议缺值；137 = SIGKILL，也是异常退出
    expect(processPresentation(st("exited"), 137)).toEqual({
      label: "异常退出",
      active: false,
      tone: "danger",
      colorClass: "text-trace-danger",
    });
  });

  it("presents an exit without a code as neutral, not as a failure", () => {
    // `code: null` 只意味着「没有退出码」，不是「失败了」。别把 null 当 0 以外的
    // 任何东西来做危险判定，否则正常关闭会被染红。
    expect(processPresentation(st("exited", null))).toEqual({
      label: "已退出",
      active: false,
      tone: "neutral",
      colorClass: "text-fg-subtle",
    });
    expect(processPresentation(st("exited"), null)).toEqual({
      label: "已退出",
      active: false,
      tone: "neutral",
      colorClass: "text-fg-subtle",
    });
  });

  it("presents killed as neutral (user-initiated, not a failure)", () => {
    expect(processPresentation(st("killed"))).toEqual({
      label: "已终止",
      active: false,
      tone: "neutral",
      colorClass: "text-fg-subtle",
    });
  });

  it("presents failed_to_start as danger", () => {
    expect(processPresentation(st("failed_to_start"))).toEqual({
      label: "启动失败",
      active: false,
      tone: "danger",
      colorClass: "text-trace-danger",
    });
  });

  it("echoes an unknown state verbatim instead of crashing", () => {
    expect(processPresentation({ state: "some_future_state" })).toEqual({
      label: "some_future_state",
      active: false,
      tone: "neutral",
      colorClass: "text-fg-subtle",
    });
  });
});

describe("statusLabel / statusColor delegates", () => {
  it("labels an abnormal exit through the shared presentation", () => {
    expect(statusLabel({ state: "exited", code: 1 })).toBe("异常退出");
    expect(statusLabel(st("exited"), 3)).toBe("异常退出");
    expect(statusLabel(st("exited"), 0)).toBe("已退出");
  });

  it("colors an abnormal exit through the shared presentation", () => {
    expect(statusColor({ state: "exited", code: 2 })).toBe("text-trace-danger");
    expect(statusColor(st("exited"), 0)).toBe("text-fg-subtle");
  });
});

describe("activeProcessCount", () => {
  it("counts only the active processes", () => {
    const list: ProcessInfo[] = [
      p("a", "running"),
      p("b", "ready"),
      p("c", "exited"),
      p("d", "failed_to_start"),
    ];
    expect(activeProcessCount(list)).toBe(2);
  });

  it("is zero for an empty or fully finished list", () => {
    expect(activeProcessCount([])).toBe(0);
    expect(activeProcessCount([p("c", "exited"), p("d", "killed")])).toBe(0);
  });
});

describe("aggregateProcessStatus", () => {
  it("spins while any active process is starting or running", () => {
    // `ready` 也在推进之外——一个就绪的服务不该让环转起来。
    expect(aggregateProcessStatus([
      p("a", "ready"),
      p("b", "starting"),
      p("c", "exited"),
    ])).toEqual({ state: "running" });
    expect(aggregateProcessStatus([p("a", "ready"), p("b", "running")])).toEqual({
      state: "running",
    });
  });

  it("falls back to the ready dot when every active process is merely ready", () => {
    expect(aggregateProcessStatus([p("a", "ready"), p("b", "ready")])).toEqual({ state: "ready" });
  });

  it("prefers the spinning ring over the ready dot regardless of list order", () => {
    // 顺序不该决定图标形状：先就绪后运行与反过来必须是同一个答案。
    expect(aggregateProcessStatus([p("a", "ready"), p("b", "running")])).toEqual(
      aggregateProcessStatus([p("b", "running"), p("a", "ready")]),
    );
  });
});

describe("formatElapsed", () => {
  it("clamps negatives to zero instead of rendering '-3.0s'", () => {
    expect(formatElapsed(-3)).toBe("0.0s");
  });

  it("keeps one decimal below a minute", () => {
    expect(formatElapsed(0)).toBe("0.0s");
    expect(formatElapsed(1.54)).toBe("1.5s");
    expect(formatElapsed(59.9)).toBe("59.9s");
    // 截断而非四舍五入:不然这里会变成 `60.0s`,与「一分钟内只显示秒」矛盾。
    expect(formatElapsed(59.95)).toBe("59.9s");
  });

  it("switches to m:ss and h:mm, zero padded", () => {
    expect(formatElapsed(60)).toBe("1m 00s");
    expect(formatElapsed(65)).toBe("1m 05s");
    expect(formatElapsed(3599)).toBe("59m 59s");
    expect(formatElapsed(3600)).toBe("1h 00m");
    expect(formatElapsed(3665)).toBe("1h 01m");
  });
});

describe("countLines", () => {
  it("counts zero lines for empty text", () => {
    expect(countLines("")).toBe(0);
  });

  it("counts one line for a single line with or without a trailing newline", () => {
    expect(countLines("a")).toBe(1);
    expect(countLines("a\n")).toBe(1);
  });

  it("does not count the empty tail after a trailing newline", () => {
    expect(countLines("a\nb")).toBe(2);
    expect(countLines("a\nb\n")).toBe(2);
    expect(countLines("a\n\nb")).toBe(3);
  });
});

describe("prevent_idle_sleep backward compatibility", () => {
  it("reads a missing field (old sidecar) as false", () => {
    // 原有无字段 fixture：旧 sidecar 不返回该键。
    const legacy = p("p1", "running");
    expect(legacy.prevent_idle_sleep).toBeUndefined();
    expect(requestsIdleSleepPrevention(legacy)).toBe(false);
  });

  it("keeps explicit false and true distinct", () => {
    expect(
      requestsIdleSleepPrevention({ ...p("p1", "running"), prevent_idle_sleep: false }),
    ).toBe(false);
    expect(
      requestsIdleSleepPrevention({ ...p("p1", "running"), prevent_idle_sleep: true }),
    ).toBe(true);
  });

  it("carries true and false through the partition unchanged", () => {
    const optedIn = { ...p("p1", "running"), prevent_idle_sleep: true };
    const optedOut = { ...p("p2", "running"), prevent_idle_sleep: false };
    const { active } = partitionProcesses([optedIn, optedOut]);
    expect(active.map(requestsIdleSleepPrevention)).toEqual([true, false]);
    // 原显示契约不变：同一个 state 仍然归到同一组、同一个名字。
    expect(active.map((info) => processDisplayName(info))).toEqual(["p1", "p2"]);
  });

  it("reads process/read results with the same rule", () => {
    const legacyRead = {
      process_id: "p1",
      name: null,
      stdout: "",
      stderr: "",
      next_cursor: 0,
      truncated: false,
      status: st("running"),
      ready: true,
    };
    expect(requestsIdleSleepPrevention(legacyRead)).toBe(false);
    expect(
      requestsIdleSleepPrevention({ ...legacyRead, prevent_idle_sleep: true }),
    ).toBe(true);
  });
});

describe("process presentation (en)", () => {
  it("localizes labels and keeps an unknown state echoed raw", () => {
    setActiveLocale("en");
    try {
      expect(statusLabel(st("starting"))).toBe("Starting");
      expect(statusLabel(st("ready"))).toBe("Ready");
      expect(statusLabel(st("exited"), 0)).toBe("Exited");
      expect(statusLabel(st("exited"), 1)).toBe("Abnormal exit");
      expect(statusLabel({ state: "some_future_state" })).toBe("some_future_state");
    } finally {
      setActiveLocale("zh-CN");
    }
  });
});

