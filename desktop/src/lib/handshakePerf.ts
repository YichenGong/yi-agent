export type SelectPath =
  | "cache_none"
  | "running_read"
  | "full_resume"
  /**
   * 手机端冷开只读尾部加载（第二阶段）：只发 `thread/readItems({ limit })`，
   * **不** `thread/resume`，因而不建运行环境。与 `full_resume` 分开计数，
   * 否则「冷开到底走了哪条路」在耗时日志里就分辨不出来（spec §3.3）。
   */
  | "readonly_tail"
  | "warm"
  | "empty"
  | "unknown";

export interface HandshakePerfSummary {
  remote: boolean;
  hintsCount: number;
  initMs: number;
  listMs: number;
  metaMs: number;
  slowestMeta: { name: string; ms: number } | null;
  selectMs: number | null;
  selectPath: SelectPath;
  totalMs: number;
  ok: boolean;
}

export interface HandshakePerfTracker {
  markInit(): void;
  markMeta(name: string, ms: number): void;
  markList(): void;
  markSelect(path: SelectPath): void;
  finish(ok: boolean): HandshakePerfSummary;
}

const defaultNow = (): number =>
  typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();

const defaultReport = (summary: HandshakePerfSummary): void => {
  console.info("[perf:handshake]", JSON.stringify(summary));
};

export function createHandshakePerf(opts: {
  remote: boolean;
  hintsCount: number;
  now?: () => number;
  report?: (summary: HandshakePerfSummary) => void;
}): HandshakePerfTracker {
  const now = opts.now ?? defaultNow;
  const report = opts.report ?? defaultReport;
  const startedAt = now();
  let initAt: number | null = null;
  let listAt: number | null = null;
  let selectAt: number | null = null;
  let selectPath: SelectPath = "unknown";
  let slowestMeta: { name: string; ms: number } | null = null;
  let maxMetaMs = 0;

  return {
    markInit() {
      initAt = now();
    },
    markMeta(name: string, ms: number) {
      const rounded = Math.max(0, Math.round(ms));
      if (rounded > maxMetaMs) maxMetaMs = rounded;
      if (slowestMeta === null || rounded > slowestMeta.ms) {
        slowestMeta = { name, ms: rounded };
      }
    },
    markList() {
      listAt = now();
    },
    markSelect(path: SelectPath) {
      selectAt = now();
      selectPath = path;
    },
    finish(ok: boolean): HandshakePerfSummary {
      const endedAt = now();
      const totalMs = Math.max(0, Math.round(endedAt - startedAt));
      const initMs = Math.max(0, Math.round((initAt ?? endedAt) - startedAt));
      const listMs =
        initAt !== null && listAt !== null
          ? Math.max(0, Math.round(listAt - initAt))
          : 0;
      const selectMs =
        listAt !== null && selectAt !== null
          ? Math.max(0, Math.round(selectAt - listAt))
          : null;
      const summary: HandshakePerfSummary = {
        remote: opts.remote,
        hintsCount: opts.hintsCount,
        initMs,
        listMs,
        metaMs: maxMetaMs,
        slowestMeta,
        selectMs,
        selectPath,
        totalMs,
        ok,
      };
      report(summary);
      return summary;
    },
  };
}
