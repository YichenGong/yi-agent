# 灵动岛（macOS 系统浮窗）实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 给桌面应用加一个 dev-only 的 macOS 独立浮窗，常驻屏幕上方居中，报告「正在跑」与「已跑完待关注」的会话，点击标题跳到对应会话。

**Architecture:** 主窗口是唯一数据源。它从现有 `ThreadStore` 推导出一份扁平显示模型，经 Tauri 命令交给 Rust；Rust 建/销毁浮窗并用定向事件推送模型；浮窗只渲染，点击时把 `threadId` 回传 Rust，Rust 转发给主窗口执行跳转。浮窗不持有任何后台连接。

**Tech Stack:** Rust（Tauri 2.11.6、`tauri-flags`）、React 19 + TypeScript、Vite（多入口）、vitest + testing-library、`tauri::test::mock_app`。

设计文档：`docs/superpowers/specs/2026-11-24-dynamic-island-design.md`

## Global Constraints

- **禁止在 `main` 分支改代码**。所有工作在本 worktree 的分支上进行。
- 新增 flag 必须 `default: false`，必须带 `expires_on`，名字 snake_case 且发布后不改。
- 所有自定义 Tauri 命令必须同时出现在三处：`lib.rs` 的 `generate_handler![]`、`build.rs` 的 `APP_COMMANDS`、某个 `capabilities/*.json` 的 `permissions`。漏一处 `tests/app_command_capability.rs` 会红。
- 浮窗 capability 必须只覆盖 `dynamic-island`，**不得**出现 `"*"`、`plugin-`、`probe-`（`the_plugin_page_is_not_covered_by_any_capability` 守着）。
- 前端动效一律用 `motion-safe:` 前缀或 `matchMedia("(prefers-reduced-motion: reduce)")` 判定，不允许裸 `animate-*`。
- 字号只用 Tailwind 的 `text-xs` / `text-sm`，不写死 `px`（`fontScaleCss.test.ts` 守着）。
- 颜色只用语义 token（`bg-panel`、`text-fg`、`border-line-strong` 等），新引入文字色必须通过 `themeContrast.test.ts` 的 4.5:1 要求。
- 浮窗页面 `html` / `body` 背景必须是 `transparent`。
- 提交前跑 `cargo fmt --all`（在 `yi-agent-rs/` 下）与 `cd desktop && npx tsc --noEmit`。
- 不写 `Co-Authored-By` 行；commit message 用 conventional commits。

---

## 文件结构

**新增**

| 文件 | 职责 |
|---|---|
| `yi-agent-rs/crates/yi-agent-flags/src/registry.rs`（改） | 登记 `dynamic_island` flag |
| `desktop/src/lib/island/model.ts` | 显示模型类型 + 纯函数推导（**无 React**） |
| `desktop/src/lib/island/model.test.ts` | 上者的单测 |
| `desktop/src/lib/island/time.ts` | 相对时间格式化（纯函数） |
| `desktop/src/lib/island/time.test.ts` | 上者的单测 |
| `desktop/src/lib/island/marquee.ts` | 轮播索引推进（纯函数） |
| `desktop/src/lib/island/marquee.test.ts` | 上者的单测 |
| `desktop/src/lib/island/report.ts` | 浅比较 + 上报节流（纯函数 + 一次性封装） |
| `desktop/src/lib/island/report.test.ts` | 上者的单测 |
| `desktop/src/components/DynamicIsland.tsx` | 浮窗根组件（只有它管「隐藏/高度」） |
| `desktop/src/components/FinishedRow.tsx` | 单条完成项 |
| `desktop/src/components/FinishedList.tsx` | 完成列表 + 「还有 N 个」 |
| `desktop/src/components/RunningMarquee.tsx` | 单行轮播（自己管定时器） |
| `desktop/src/components/DynamicIsland.test.tsx` | 组件测试 |
| `desktop/src/island.tsx` | 浮窗入口（`createRoot`） |
| `desktop/island.html` | 浮窗 HTML 入口 |
| `desktop/src/lib/islandBridge.ts` | 主窗口侧：把模型交给 Rust + 处理跳转请求 |
| `desktop/src-tauri/src/island.rs` | Rust：窗口生命周期、模型分发、跳转转发 |
| `desktop/src-tauri/capabilities/dynamic-island.json` | 浮窗最小权限 |
| `desktop/scripts/browser/island.html` + `island.tsx` | 截图 fixture |

**修改**

| 文件 | 改什么 |
|---|---|
| `desktop/src-tauri/tauri.conf.json` | 加 `app.macOSPrivateApi: true` |
| `desktop/src-tauri/Cargo.toml` | `tauri` 加 `macos-private-api` feature |
| `desktop/src-tauri/build.rs` | `APP_COMMANDS` 加三条命令 |
| `desktop/src-tauri/src/lib.rs` | `mod island;`、注册命令、`setup` 里建岛 |
| `desktop/src-tauri/capabilities/default.json` | 主窗口加 `allow-island-report` |
| `desktop/vite.config.ts` | 多入口（`index.html` + `island.html`） |
| `desktop/src/App.tsx` | flag state、上报 effect、跳转处理 |
| `desktop/src/hooks/useHandshakeRecovery.ts` | 握手时读 `dynamic_island` flag |
| `desktop/src/App.test.tsx` | mock 里补 `dynamic_island` 行 |
| `desktop/scripts/browser/shot.mjs` | `PAGES` 加三个 fixture |
| `docs/project-management/desktop.md` | 记录本次功能与判据 |

---

## Task 1: 登记 flag

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-flags/src/registry.rs:18-48`
- Test: 同文件 `mod tests`（`:70` 起）

**Interfaces:**
- Produces: 常量 `DYNAMIC_ISLAND_FLAG: &str == "dynamic_island"`；`REGISTRY` 里多一条 `FlagDef`。

- [ ] **Step 1: 写失败的测试**

在 `registry.rs` 的 `mod tests` 里，紧跟 `the_side_conversation_flag_is_registered` 之后加：

```rust
    #[test]
    fn the_dynamic_island_flag_is_registered() {
        let def = find(DYNAMIC_ISLAND_FLAG).expect("dynamic_island must be in the registry");
        assert!(
            !def.default,
            "the dynamic island must default to off: it is dev-only"
        );
        assert!(!def.summary.is_empty(), "the settings page shows this line");
        assert!(!def.owner.is_empty());
        assert_eq!(
            DYNAMIC_ISLAND_FLAG, "dynamic_island",
            "the name is the flags.json key; renaming it after release orphans user settings"
        );
    }
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd yi-agent-rs && cargo test -p yi-agent-flags the_dynamic_island_flag_is_registered
```

Expected: 编译失败，`cannot find value DYNAMIC_ISLAND_FLAG in this scope`。

- [ ] **Step 3: 加常量与注册项**

在 `registry.rs` 的 `pub const SIDE_CONVERSATION_FLAG` 之后加：

```rust
/// 灵动岛：macOS 屏幕上方常驻浮窗。dev-only：stable 构建下恒关。
pub const DYNAMIC_ISLAND_FLAG: &str = "dynamic_island";
```

在 `REGISTRY` 数组末尾（`SIDE_CONVERSATION_FLAG` 那一项之后）加：

```rust
    FlagDef {
        name: DYNAMIC_ISLAND_FLAG,
        summary: "灵动岛：屏幕上方常驻浮窗，报告进行中与已完成的任务",
        owner: "yichen",
        expires_on: "2027-06-30",
        default: false,
    },
```

- [ ] **Step 4: 跑全部 flags 测试**

```bash
cd yi-agent-rs && cargo test -p yi-agent-flags
```

Expected: 全绿。特别注意 `no_flag_is_past_its_expiry_date`（`2027-06-30` 在未来）与 `every_flag_defaults_to_off`。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-flags/src/registry.rs
git commit -m "feat(flags): 登记 dynamic_island 实验开关"
```

---

## Task 2: 显示模型的纯函数推导

**Files:**
- Create: `desktop/src/lib/island/model.ts`
- Test: `desktop/src/lib/island/model.test.ts`

**Interfaces:**
- Consumes: 无（纯函数，输入由调用方拼）。
- Produces:
  - `type IslandOutcome = "completed" | "failed" | "interrupted"`
  - `interface IslandFinished { threadId: string; title: string; outcome: IslandOutcome; completedAt: number }`
  - `interface IslandRunning { threadId: string; title: string }`
  - `interface IslandModel { running: IslandRunning[]; finished: IslandFinished[]; finishedOverflow: number }`
  - `interface IslandInput { threadId: string; title: string; status: "idle" | "running" | "awaiting_approval"; unread: boolean; outcome: IslandOutcome | null; completedAt: number }`
  - `const ISLAND_MAX_FINISHED: 3`
  - `function buildIslandModel(inputs: readonly IslandInput[], currentId: string | null): IslandModel`
  - `function islandModelIsEmpty(m: IslandModel): boolean`

**判定规则（照设计文档 §4.2）：**
- running：`status === "running"`
- finished：`unread && threadId !== currentId`
- finished 按 `completedAt` 倒序，最多 3 条，其余计入 `finishedOverflow`
- running 按 `threadId` 字典序稳定排序
- `outcome` 为 `null` 时按 `"completed"` 计（服务端未给状态时不谎报失败）

- [ ] **Step 1: 写失败的测试**

`desktop/src/lib/island/model.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import {
  buildIslandModel,
  islandModelIsEmpty,
  type IslandInput,
} from "./model";

/** 一条「在跑」的输入。 */
const running = (id: string): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "running",
  unread: false,
  outcome: null,
  completedAt: 0,
});

/** 一条「跑完且未读」的输入。 */
const finished = (id: string, completedAt: number, outcome: IslandInput["outcome"] = "completed"): IslandInput => ({
  threadId: id,
  title: `title-${id}`,
  status: "idle",
  unread: true,
  outcome,
  completedAt,
});

describe("buildIslandModel", () => {
  it("returns an empty model when nothing is running and nothing is unread", () => {
    const m = buildIslandModel([], null);
    expect(m).toEqual({ running: [], finished: [], finishedOverflow: 0 });
    expect(islandModelIsEmpty(m)).toBe(true);
  });

  it("reports only running threads when nothing finished", () => {
    const m = buildIslandModel([running("b"), running("a")], null);
    expect(m.running.map((r) => r.threadId)).toEqual(["a", "b"]);
    expect(m.finished).toEqual([]);
  });

  it("reports only finished threads when nothing is running", () => {
    const m = buildIslandModel([finished("a", 100)], null);
    expect(m.running).toEqual([]);
    expect(m.finished).toHaveLength(1);
    expect(islandModelIsEmpty(m)).toBe(false);
  });

  // 设计文档 §4.2：awaiting_approval 在等人，不算在跑。
  it("does not treat awaiting_approval as running", () => {
    const waiting: IslandInput = { ...running("a"), status: "awaiting_approval" };
    expect(buildIslandModel([waiting], null).running).toEqual([]);
  });

  // 设计文档 §4.2：当前正在看的会话跑完不该提示。store.select 已清 unread，
  // 这里再钉一次，防止将来有人改 select 语义时把岛带坏。
  it("excludes the currently selected thread from finished", () => {
    const m = buildIslandModel([finished("a", 100)], "a");
    expect(m.finished).toEqual([]);
    expect(islandModelIsEmpty(m)).toBe(true);
  });

  it("still reports the current thread as running", () => {
    const m = buildIslandModel([running("a")], "a");
    expect(m.running.map((r) => r.threadId)).toEqual(["a"]);
  });

  it("sorts finished newest first", () => {
    const m = buildIslandModel(
      [finished("old", 100), finished("new", 300), finished("mid", 200)],
      null,
    );
    expect(m.finished.map((f) => f.threadId)).toEqual(["new", "mid", "old"]);
  });

  it("caps finished at three and counts the overflow", () => {
    const m = buildIslandModel(
      [finished("a", 100), finished("b", 200), finished("c", 300), finished("d", 400), finished("e", 500)],
      null,
    );
    expect(m.finished.map((f) => f.threadId)).toEqual(["e", "d", "c"]);
    expect(m.finishedOverflow).toBe(2);
  });

  it("reports zero overflow at exactly three", () => {
    const m = buildIslandModel([finished("a", 1), finished("b", 2), finished("c", 3)], null);
    expect(m.finishedOverflow).toBe(0);
  });

  // 服务端没给 outcome 时不能谎报失败：按完成显示。
  it("falls back to completed when outcome is unknown", () => {
    const m = buildIslandModel([finished("a", 100, null)], null);
    expect(m.finished[0].outcome).toBe("completed");
  });

  it("carries the three outcomes through unchanged", () => {
    const m = buildIslandModel(
      [finished("a", 100, "failed"), finished("b", 200, "interrupted")],
      null,
    );
    expect(m.finished.map((f) => f.outcome)).toEqual(["interrupted", "failed"]);
  });

  it("does not mutate the input array", () => {
    const input = [finished("a", 100), finished("b", 200)];
    buildIslandModel(input, null);
    expect(input.map((i) => i.threadId)).toEqual(["a", "b"]);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop && npx vitest run src/lib/island/model.test.ts
```

Expected: FAIL，`Failed to resolve import "./model"`。

- [ ] **Step 3: 实现**

`desktop/src/lib/island/model.ts`：

```ts
/**
 * 浮窗要显示的模型：只用「已经算好的字符串」，不暴露 ThreadView。
 *
 * 为什么不传原始视图（设计文档 §7.2）：浮窗一旦能读到 `status`/水位，它就会
 * 慢慢长出业务判断，最终与主窗口两份逻辑打架。这里只给它「要显示什么」。
 */

export type IslandOutcome = "completed" | "failed" | "interrupted";

export interface IslandFinished {
  threadId: string;
  title: string;
  outcome: IslandOutcome;
  /** epoch 毫秒，用于排序与「N 分钟前」。 */
  completedAt: number;
}

export interface IslandRunning {
  threadId: string;
  title: string;
}

export interface IslandModel {
  running: IslandRunning[];
  finished: IslandFinished[];
  /** 超过 {@link ISLAND_MAX_FINISHED} 的条数，渲染成「还有 N 个」。 */
  finishedOverflow: number;
}

/** 主窗口交给本模块的扁平输入，由 App 从 ThreadStore 拼出。 */
export interface IslandInput {
  threadId: string;
  title: string;
  status: "idle" | "running" | "awaiting_approval";
  unread: boolean;
  /** `null` = 服务端没给状态，按 completed 显示（不谎报失败）。 */
  outcome: IslandOutcome | null;
  completedAt: number;
}

/** 完成列表最多显示几条。设计文档 §4.3。 */
export const ISLAND_MAX_FINISHED = 3;

/**
 * 从扁平输入推导显示模型。
 *
 * 两条判据与侧栏徽标逐字一致（`App.tsx:3113`）：两处语义必须相同，否则用户会
 * 看到「侧栏有蓝点但岛上没有」。
 */
export function buildIslandModel(
  inputs: readonly IslandInput[],
  currentId: string | null,
): IslandModel {
  const running: IslandRunning[] = [];
  const finished: IslandFinished[] = [];

  for (const input of inputs) {
    // 严格 running：awaiting_approval 在等人，没在干活（`lib/runningSessions.ts:12`）。
    if (input.status === "running") {
      running.push({ threadId: input.threadId, title: input.title });
    }
    // 当前会话跑完不算「待关注」：用户正看着。
    if (input.unread && input.threadId !== currentId) {
      finished.push({
        threadId: input.threadId,
        title: input.title,
        outcome: input.outcome ?? "completed",
        completedAt: input.completedAt,
      });
    }
  }

  // 稳定排序：运行中按 id。不能按状态变化重排，否则轮播顺序会跳（§4.3）。
  running.sort((a, b) => (a.threadId < b.threadId ? -1 : a.threadId > b.threadId ? 1 : 0));
  // 完成按时间倒序：最近的在最上面。
  finished.sort((a, b) => b.completedAt - a.completedAt);

  const overflow = Math.max(0, finished.length - ISLAND_MAX_FINISHED);

  return {
    running,
    finished: finished.slice(0, ISLAND_MAX_FINISHED),
    finishedOverflow: overflow,
  };
}

/** 空模型 = 浮窗该完全隐藏（设计文档 §2「空闲完全隐藏」）。 */
export function islandModelIsEmpty(model: IslandModel): boolean {
  return model.running.length === 0 && model.finished.length === 0;
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd desktop && npx vitest run src/lib/island/model.test.ts
```

Expected: 全部 PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/model.ts desktop/src/lib/island/model.test.ts
git commit -m "feat(island): 显示模型推导与判据"
```

---

## Task 3: 相对时间格式化

**Files:**
- Create: `desktop/src/lib/island/time.ts`
- Test: `desktop/src/lib/island/time.test.ts`

**Interfaces:**
- Produces: `function relativeTime(completedAt: number, now: number): string`

**规则：**

| 差值 | 输出 |
|---|---|
| < 0（时钟回拨）或 < 60s | `刚刚` |
| < 60min | `N 分钟前` |
| < 24h | `N 小时前` |
| >= 24h | `N 天前` |

- [ ] **Step 1: 写失败的测试**

`desktop/src/lib/island/time.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import { relativeTime } from "./time";

const NOW = 1_700_000_000_000;
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

describe("relativeTime", () => {
  it("says 刚刚 under a minute", () => {
    expect(relativeTime(NOW, NOW)).toBe("刚刚");
    expect(relativeTime(NOW - 59_000, NOW)).toBe("刚刚");
  });

  it("says 刚刚 when the clock went backwards", () => {
    // 服务端时间戳比本机时钟还新时不该显示「-2 分钟前」。
    expect(relativeTime(NOW + 5 * MINUTE, NOW)).toBe("刚刚");
  });

  it("counts minutes", () => {
    expect(relativeTime(NOW - MINUTE, NOW)).toBe("1 分钟前");
    expect(relativeTime(NOW - 59 * MINUTE, NOW)).toBe("59 分钟前");
  });

  it("switches to hours at exactly one hour", () => {
    expect(relativeTime(NOW - HOUR, NOW)).toBe("1 小时前");
    expect(relativeTime(NOW - 23 * HOUR, NOW)).toBe("23 小时前");
  });

  it("switches to days at exactly one day", () => {
    expect(relativeTime(NOW - DAY, NOW)).toBe("1 天前");
    expect(relativeTime(NOW - 5 * DAY, NOW)).toBe("5 天前");
  });

  it("floors rather than rounds", () => {
    // 119 秒是「1 分钟前」，不是「2 分钟前」。
    expect(relativeTime(NOW - 119_000, NOW)).toBe("1 分钟前");
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop && npx vitest run src/lib/island/time.test.ts
```

Expected: FAIL，无法解析 `./time`。

- [ ] **Step 3: 实现**

`desktop/src/lib/island/time.ts`：

```ts
/**
 * 「N 分钟前」。纯函数：`now` 由调用方传入，方便测试与避免组件里读时钟。
 *
 * 与 `lib/relativeTime.ts` 分开：那个服务侧栏（分钟/小时粒度更粗、文案不同），
 * 岛的文案要与「刚刚」这类短提示对齐，共用会逼着两边同时改。
 */
const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

export function relativeTime(completedAt: number, now: number): string {
  const delta = now - completedAt;
  // 负差值 = 服务端时间戳比本机新（时钟漂移）。按「刚刚」处理，不显示负数。
  if (!Number.isFinite(delta) || delta < MINUTE) return "刚刚";
  if (delta < HOUR) return `${Math.floor(delta / MINUTE)} 分钟前`;
  if (delta < DAY) return `${Math.floor(delta / HOUR)} 小时前`;
  return `${Math.floor(delta / DAY)} 天前`;
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd desktop && npx vitest run src/lib/island/time.test.ts
```

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/time.ts desktop/src/lib/island/time.test.ts
git commit -m "feat(island): 相对时间格式化"
```

---

## Task 4: 轮播索引推进

**Files:**
- Create: `desktop/src/lib/island/marquee.ts`
- Test: `desktop/src/lib/island/marquee.test.ts`

**Interfaces:**
- Produces: `function nextMarqueeIndex(current: number, length: number): number`

**规则：** `length <= 0` 返回 0；否则 `(current + 1) % length`；`current` 越界时归 0。**注意**：渲染时用 `safeMarqueeIndex` 兜底，而不是对 `length` 取模 —— 取模会把过期索引悄悄映射到**另一条**会话上（索引 4、列表 5 条时取模仍是 4），而过期值并不携带「当前是谁」。见 Step 3 注释。

- [ ] **Step 1: 写失败的测试**

`desktop/src/lib/island/marquee.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import { nextMarqueeIndex } from "./marquee";

describe("nextMarqueeIndex", () => {
  it("advances within the list", () => {
    expect(nextMarqueeIndex(0, 3)).toBe(1);
    expect(nextMarqueeIndex(1, 3)).toBe(2);
  });

  it("wraps back to zero at the end", () => {
    expect(nextMarqueeIndex(2, 3)).toBe(0);
  });

  it("stays at zero for an empty or single-item list", () => {
    expect(nextMarqueeIndex(0, 0)).toBe(0);
    expect(nextMarqueeIndex(5, 0)).toBe(0);
    expect(nextMarqueeIndex(0, 1)).toBe(0);
  });

  it("recovers from an out-of-range index", () => {
    // 列表从 5 条缩到 3 条后，旧索引 4 必须能回到合法范围。
    expect(nextMarqueeIndex(4, 3)).toBe(0);
    expect(nextMarqueeIndex(99, 2)).toBe(0);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop && npx vitest run src/lib/island/marquee.test.ts
```

Expected: FAIL，无法解析 `./marquee`。

- [ ] **Step 3: 实现**

`desktop/src/lib/island/marquee.ts`：

```ts
/**
 * 走马灯的下一个索引。纯函数，定时器与 DOM 都在组件里。
 *
 * 单独抽出来的理由：越界与空列表是最容易出错的两处，而它们在 JSX 里很难断言。
 */
export function nextMarqueeIndex(current: number, length: number): number {
  if (length <= 0) return 0;
  // `current` 可能因列表缩短而越界（5 条变 3 条，索引还是 4）。先归零再前进，
  // 让下一次从头部重新开始，而不是停在一个渲染时还要再取模的位置。
  if (current < 0 || current >= length) return 0;
  return (current + 1) % length;
}

/**
 * 渲染时用的安全索引。
 *
 * 定时器不一定抢在重新渲染之前跑：完成项被点掉后列表变短，此时 `index` 还是
 * 旧值。直接索引会取到 `undefined` 而渲染空白一帧。
 */
export function safeMarqueeIndex(current: number, length: number): number {
  if (length <= 0) return 0;
  if (current < 0 || current >= length) return 0;
  return current;
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd desktop && npx vitest run src/lib/island/marquee.test.ts
```

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/marquee.ts desktop/src/lib/island/marquee.test.ts
git commit -m "feat(island): 走马灯索引推进"
```

---

## Task 5: 模型上报的浅比较

**Files:**
- Create: `desktop/src/lib/island/report.ts`
- Test: `desktop/src/lib/island/report.test.ts`

**Interfaces:**
- Consumes: `IslandModel`（Task 2）
- Produces: `function islandModelsEqual(a: IslandModel | null, b: IslandModel): boolean`

**为什么必须有：** `force` 是每次通知都会触发的 tick（流式输出期间每秒几十次）。不做比较会让浮窗每秒重排几十次（设计文档 §7.3）。

- [ ] **Step 1: 写失败的测试**

`desktop/src/lib/island/report.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import { islandModelsEqual } from "./report";
import type { IslandModel } from "./model";

const empty: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

const withOneRunning: IslandModel = {
  running: [{ threadId: "a", title: "A" }],
  finished: [],
  finishedOverflow: 0,
};

const withOneFinished: IslandModel = {
  running: [],
  finished: [{ threadId: "a", title: "A", outcome: "completed", completedAt: 100 }],
  finishedOverflow: 0,
};

describe("islandModelsEqual", () => {
  it("treats null as different from anything", () => {
    expect(islandModelsEqual(null, empty)).toBe(false);
  });

  it("compares structurally, not by identity", () => {
    expect(islandModelsEqual({ ...empty }, { ...empty })).toBe(true);
    expect(islandModelsEqual({ ...withOneRunning }, withOneRunning)).toBe(true);
  });

  it("detects a changed running title", () => {
    const renamed: IslandModel = {
      ...withOneRunning,
      running: [{ threadId: "a", title: "A renamed" }],
    };
    expect(islandModelsEqual(withOneRunning, renamed)).toBe(false);
  });

  it("detects a changed running id", () => {
    const other: IslandModel = {
      ...withOneRunning,
      running: [{ threadId: "b", title: "A" }],
    };
    expect(islandModelsEqual(withOneRunning, other)).toBe(false);
  });

  it("detects a changed outcome", () => {
    const failed: IslandModel = {
      ...withOneFinished,
      finished: [{ ...withOneFinished.finished[0], outcome: "failed" }],
    };
    expect(islandModelsEqual(withOneFinished, failed)).toBe(false);
  });

  it("detects a changed completedAt", () => {
    const later: IslandModel = {
      ...withOneFinished,
      finished: [{ ...withOneFinished.finished[0], completedAt: 200 }],
    };
    expect(islandModelsEqual(withOneFinished, later)).toBe(false);
  });

  it("detects a different overflow count", () => {
    expect(islandModelsEqual({ ...empty, finishedOverflow: 2 }, empty)).toBe(false);
  });

  it("detects a different length", () => {
    expect(islandModelsEqual(withOneRunning, empty)).toBe(false);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop && npx vitest run src/lib/island/report.test.ts
```

Expected: FAIL，无法解析 `./report`。

- [ ] **Step 3: 实现**

`desktop/src/lib/island/report.ts`：

```ts
import type { IslandModel } from "./model";

/**
 * 两个模型是否逐字段相同。用于「变了才上报」的去抖。
 *
 * 只做三层浅比较（结构就三层，深比较没有必要）：长度 → running 每条
 * id/title → finished 每条 id/title/outcome/completedAt，外加 overflow。
 *
 * `a === null` 代表「还没上报过」，永远算不同，让第一次一定发出去。
 */
export function islandModelsEqual(a: IslandModel | null, b: IslandModel): boolean {
  if (a === null) return false;
  if (a.finishedOverflow !== b.finishedOverflow) return false;
  if (a.running.length !== b.running.length) return false;
  if (a.finished.length !== b.finished.length) return false;

  for (let i = 0; i < a.running.length; i += 1) {
    const x = a.running[i];
    const y = b.running[i];
    if (x.threadId !== y.threadId || x.title !== y.title) return false;
  }
  for (let i = 0; i < a.finished.length; i += 1) {
    const x = a.finished[i];
    const y = b.finished[i];
    if (
      x.threadId !== y.threadId ||
      x.title !== y.title ||
      x.outcome !== y.outcome ||
      x.completedAt !== y.completedAt
    ) {
      return false;
    }
  }
  return true;
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd desktop && npx vitest run src/lib/island/report.test.ts
```

Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/report.ts desktop/src/lib/island/report.test.ts
git commit -m "feat(island): 模型浅比较用于上报去抖"
```

---

## Task 6: 三个组件

**Files:**
- Create: `desktop/src/components/FinishedRow.tsx`
- Create: `desktop/src/components/FinishedList.tsx`
- Create: `desktop/src/components/RunningMarquee.tsx`
- Create: `desktop/src/components/DynamicIsland.tsx`
- Test: `desktop/src/components/DynamicIsland.test.tsx`

**Interfaces:**
- Consumes: `IslandModel`、`IslandFinished`、`IslandRunning`、`relativeTime`、`nextMarqueeIndex`、`safeMarqueeIndex`
- Produces:
  - `<FinishedRow item={IslandFinished} now={number} onOpen={(threadId: string) => void} />`
  - `<FinishedList items={IslandFinished[]} overflow={number} now={number} onOpen={...} />`
  - `<RunningMarquee items={IslandRunning[]} onOpen={...} intervalMs?: number} />`
  - `<DynamicIsland model={IslandModel} now={number} onOpen={(threadId: string) => void} />`

**视觉约定（设计文档 §8.4）：**
- 单行（只有 running）：`rounded-full`
- 多行：`rounded-2xl`
- 底色 `bg-panel`，边框 `border border-line-strong`
- 完成项行高紧凑，`text-xs`；标题 `truncate` 防长标题撑宽
- 图标：`✓` fg-muted / `✗` trace-danger / `⊘` fg-subtle（与下方代码块的 `OUTCOME_COLOR` 一致；`✗` 不能用固定色 `red-400`，浅色主题下只有 2.2:1）

- [ ] **Step 1: 写失败的测试**

`desktop/src/components/DynamicIsland.test.tsx`：

```tsx
/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DynamicIsland } from "./DynamicIsland";
import { RunningMarquee } from "./RunningMarquee";
import type { IslandModel, IslandRunning } from "../lib/island/model";

const NOW = 1_700_000_000_000;

const empty: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

const runningOnly: IslandModel = {
  running: [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const finishedOnly: IslandModel = {
  running: [],
  finished: [
    { threadId: "f1", title: "迁移数据库", outcome: "failed", completedAt: NOW - 60_000 },
    { threadId: "f2", title: "补测试", outcome: "completed", completedAt: NOW - 120_000 },
  ],
  finishedOverflow: 1,
};

const mixed: IslandModel = {
  running: [{ threadId: "r1", title: "重构登录模块" }],
  finished: [{ threadId: "f1", title: "迁移数据库", outcome: "completed", completedAt: NOW - 60_000 }],
  finishedOverflow: 0,
};

afterEach(cleanup);

// 本工作区没有 `@testing-library/jest-dom`，`toBeInTheDocument` 不存在（会直接
// 抛 TypeError）。断言只用 vitest 内置的 `toBeTruthy` / `toBeNull`，与
// `StatusBar.test.tsx:38-39` 同一口径。

describe("DynamicIsland", () => {
  it("renders nothing at all for an empty model", () => {
    const { container } = render(<DynamicIsland model={empty} now={NOW} onOpen={() => {}} />);
    expect(container.firstChild).toBeNull();
  });

  it("renders the running marquee when only running exists", () => {
    render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText(/2 个运行中/)).toBeTruthy();
  });

  it("renders the finished list with an overflow hint", () => {
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("迁移数据库")).toBeTruthy();
    expect(screen.getByText("补测试")).toBeTruthy();
    expect(screen.getByText(/还有 1 个/)).toBeTruthy();
  });

  it("renders both sections when finished and running coexist", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("迁移数据库")).toBeTruthy();
    expect(screen.getByText(/1 个运行中/)).toBeTruthy();
  });

  it("reports the clicked finished thread id", () => {
    const onOpen = vi.fn();
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={onOpen} />);
    // 项目统一用 `fireEvent` 而不是 `user-event`（后者没有安装）。
    fireEvent.click(screen.getByText("迁移数据库"));
    expect(onOpen).toHaveBeenCalledWith("f1");
  });

  it("shows 刚才 for a just-finished item", () => {
    const justNow: IslandModel = {
      running: [],
      finished: [{ threadId: "f1", title: "刚跑完", outcome: "completed", completedAt: NOW - 1000 }],
      finishedOverflow: 0,
    };
    render(<DynamicIsland model={justNow} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("刚刚")).toBeTruthy();
  });

  // 三种结果必须视觉可分（图标不同），否则用户看不出哪个失败了。
  it("distinguishes failed from completed", () => {
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={() => {}} />);
    const rows = screen.getAllByTestId("island-finished-row");
    expect(rows[0].textContent).toContain("✗");
    expect(rows[1].textContent).toContain("✓");
  });

  it("marks the finished list as the status region for assistive tech", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} />);
    const region = screen.getByRole("status");
    // 播报区必须包含完成项（用户需要被告诉的就是这个）……
    expect(region.textContent).toContain("迁移数据库");
    // ……且不能包含走马灯：`role="status"` 隐含 `aria-atomic="true"`，走马灯
    // 每 4 秒转一次会把完成提示重读冲掉。
    expect(region.textContent).not.toContain("个运行中");
  });

  // 播报区必须**先于内容存在**：live region 只在「节点已在 DOM、之后内容变化」
  // 时才播报。若等第一条完成项到来时才插入 region，读屏软件普遍不播报，
  // 而「任务跑完了」正是本功能存在的唯一理由。
  it("mounts the live region before the first finished item arrives", () => {
    const { rerender } = render(
      <DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />,
    );
    // 只有运行中时，region 已经在 DOM 里，且是空的（不能把胶囊撑高）。
    const region = screen.getByRole("status");
    expect(region.textContent).toBe("");

    rerender(
      <DynamicIsland
        model={{
          running: [],
          finished: [
            { threadId: "f1", title: "刚刚跑完", outcome: "completed", completedAt: NOW - 1000 },
          ],
          finishedOverflow: 0,
        }}
        now={NOW}
        onOpen={() => {}}
      />,
    );
    // 同一个节点，内容变了——这才是会被播报的形态。
    expect(screen.getByRole("status")).toBe(region);
    expect(region.textContent).toContain("刚刚跑完");
  });

  it("keeps the marquee out of the live region content", () => {
    // 走马灯可以存在，但它的文字不能进播报区，否则每 4 秒重读一次。
    render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByRole("status").textContent ?? "").not.toContain("个运行中");
  });

  // 设计文档 §8.4：动效必须遵守「减少动态效果」。
  // 断言方式：任何以 `animate-` 开头的类名都是裸用（无 motion-safe 前缀），
  // 一律算违规。`motion-safe:animate-pulse` 不以 `animate-` 开头，能通过。
  it("does not animate unconditionally", () => {
    const { container } = render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    const offenders: string[] = [];
    for (const node of container.querySelectorAll("*")) {
      for (const className of node.className.split(/\s+/)) {
        if (className.startsWith("animate-")) offenders.push(className);
      }
    }
    expect(offenders, "use motion-safe:animate-* instead of a bare animate-*").toEqual([]);
  });
});

/**
 * 走马灯是用户点名的核心交互（「像走马灯一样播放这几个任务」），行为必须有测试
 * 钉住，不能只测「渲染出了 2 个运行中」。四条：会自己往前走、悬停停下、点击
 * 打开的是当前显示的那条、单条不起定时器。
 *
 * 用 `vi.useFakeTimers` + `act(advanceTimersByTime)`，与 `ThreadSidebar.test.tsx:345`
 * 同一套做法（本仓库没有 user-event）。
 */
describe("RunningMarquee", () => {
  const two: IslandRunning[] = [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ];

  afterEach(() => {
    vi.useRealTimers();
  });

  it("rotates to the next title on its own", () => {
    vi.useFakeTimers();
    render(<RunningMarquee items={two} onOpen={() => {}} intervalMs={1000} />);
    // 排序保证：r1 在前（`buildIslandModel` 按 threadId 排），先看到 r1。
    expect(screen.getByText("重构登录模块")).toBeTruthy();
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByText("修复打包脚本")).toBeTruthy();
    // 走完一圈回到第一条。
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByText("重构登录模块")).toBeTruthy();
  });

  it("pauses while hovered and resumes after leaving", () => {
    vi.useFakeTimers();
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} intervalMs={1000} />);
    const root = container.firstElementChild as HTMLElement;
    fireEvent.mouseEnter(root);
    act(() => {
      vi.advanceTimersByTime(5000);
    });
    // 悬停期间一个字节都不许动，否则想点时正好换走（设计文档 §5）。
    expect(screen.getByText("重构登录模块")).toBeTruthy();
    fireEvent.mouseLeave(root);
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByText("修复打包脚本")).toBeTruthy();
  });

  it("opens the thread currently displayed, not the first one", () => {
    vi.useFakeTimers();
    const onOpen = vi.fn();
    render(<RunningMarquee items={two} onOpen={onOpen} intervalMs={1000} />);
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    fireEvent.click(screen.getByText("修复打包脚本"));
    expect(onOpen).toHaveBeenCalledWith("r2");
  });

  it("does not start a timer for a single running thread", () => {
    vi.useFakeTimers();
    const onOpen = vi.fn();
    render(<RunningMarquee items={[two[0]]} onOpen={onOpen} intervalMs={1000} />);
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(screen.getByText("重构登录模块")).toBeTruthy();
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop && npx vitest run src/components/DynamicIsland.test.tsx
```

Expected: FAIL，无法解析 `./DynamicIsland`。

- [ ] **Step 3: 实现 FinishedRow**

`desktop/src/components/FinishedRow.tsx`：

```tsx
import { relativeTime } from "../lib/island/time";
import type { IslandFinished, IslandOutcome } from "../lib/island/model";

/**
 * 完成列表的一行。纯展示：不知道「待关注」是怎么算出来的，只负责画与点击。
 *
 * 三种结果的图标必须不同：用户扫一眼就要知道哪条失败了，不能全靠读标题。
 */
const OUTCOME_ICON: Record<IslandOutcome, string> = {
  completed: "✓",
  failed: "✗",
  interrupted: "⊘",
};

const OUTCOME_COLOR: Record<IslandOutcome, string> = {
  completed: "text-fg-muted",
  // 不能用 `text-red-400`：它是固定色 #f87171，压在浅色主题的 --raised(#e5e5e5)
  // 上只有 2.2:1，看不清。`--trace-danger` 会随主题切换（深 #f87171 / 浅 #b91c1c），
  // 两套主题下都 >= 5.1:1。这是仓库里唯一跨主题的红。
  failed: "text-trace-danger",
  interrupted: "text-fg-subtle",
};

export function FinishedRow({
  item,
  now,
  onOpen,
}: {
  item: IslandFinished;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  return (
    <button
      type="button"
      data-testid="island-finished-row"
      // 岛是 alwaysOnTop 窗口里唯一可点的东西，整行都是热区，不做小图标点击。
      className="flex w-full items-center gap-2 rounded px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      onClick={() => onOpen(item.threadId)}
      title={item.title}
    >
      <span aria-hidden="true" className={`shrink-0 ${OUTCOME_COLOR[item.outcome]}`}>
        {OUTCOME_ICON[item.outcome]}
      </span>
      {/* 长标题截断：岛宽固定，标题撑开会把时间挤没。 */}
      <span className="min-w-0 flex-1 truncate">{item.title}</span>
      {/* 时间每分钟变一次。放在播报区里会让读屏软件每分钟重播整个列表，
          所以对辅助技术隐藏——用户要的是「谁跑完了」，不是「几分钟前」。 */}
      <span className="shrink-0 text-fg-subtle" aria-hidden="true">
        {relativeTime(item.completedAt, now)}
      </span>
    </button>
  );
}
```

- [ ] **Step 4: 实现 FinishedList**

`desktop/src/components/FinishedList.tsx`：

```tsx
import { FinishedRow } from "./FinishedRow";
import type { IslandFinished } from "../lib/island/model";

/**
 * 完成列表 + 「还有 N 个」。只排版，不判断要不要显示哪条。
 *
 * **播报区必须常驻**（这是本组件最容易被改坏的地方）：ARIA live region 只在
 * 「节点已经存在于 DOM、之后内容发生变化」时才会被播报。若在第一条完成项到来
 * 时才插入整个 region，那是一次「带内容的新节点插入」，NVDA / JAWS / VoiceOver
 * 普遍不播报 —— 正好废掉本功能存在的唯一理由。所以只要岛可见，region 就在，
 * 空的时候用 `sr-only` 占位（零高度、不可见，不会把胶囊撑大）。
 */
export function FinishedList({
  items,
  overflow,
  now,
  onOpen,
}: {
  items: IslandFinished[];
  overflow: number;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  // 空时既要有节点，又不能占位：`sr-only` 是绝对定位的视觉隐藏，不产生高度。
  const containerClass =
    items.length === 0 ? "sr-only" : "flex flex-col gap-0.5 py-1";

  return (
    // 播报区放在这里而不是根节点：只播报「哪些任务跑完了」。`role="status"`
    // 的隐含 `aria-atomic="true"` 在这个范围内是我们想要的语义——列表一变就
    // 完整读一遍，而不是只读差异。
    <div className={containerClass} role="status" aria-live="polite">
      {items.map((item) => (
        <FinishedRow key={item.threadId} item={item} now={now} onOpen={onOpen} />
      ))}
      {overflow > 0 && (
        // 纯文本，不可点：展开更多不在本期范围（设计文档 §12）。
        <div className="px-3 py-0.5 text-xs text-fg-subtle">{`还有 ${overflow} 个`}</div>
      )}
    </div>
  );
}
```

- [ ] **Step 5: 实现 RunningMarquee**

`desktop/src/components/RunningMarquee.tsx`：

```tsx
import { useEffect, useState } from "react";
import { nextMarqueeIndex, safeMarqueeIndex } from "../lib/island/marquee";
import type { IslandRunning } from "../lib/island/model";

/** 轮播间隔。4 秒：够读完一条标题，又不至于慢到以为卡住。 */
const DEFAULT_INTERVAL_MS = 4000;

/**
 * 单行走马灯。自己管定时器与悬停暂停，不把这两件事交给父组件。
 *
 * 为什么不交给父组件：父组件是纯展示的，一旦它开始存「当前第几条」，每次模型
 * 更新都会重排它的依赖，轮播跟着跳。
 */
export function RunningMarquee({
  items,
  onOpen,
  intervalMs = DEFAULT_INTERVAL_MS,
}: {
  items: IslandRunning[];
  onOpen: (threadId: string) => void;
  intervalMs?: number;
}) {
  const [index, setIndex] = useState(0);
  const [paused, setPaused] = useState(false);

  // 列表长度变了就归零：否则点掉一条后旧索引可能指向不存在的项。
  useEffect(() => {
    setIndex(0);
  }, [items.length]);

  useEffect(() => {
    // 单条不轮播：定时器空转只会白费 CPU，且会让「悬停暂停」看起来没反应。
    if (paused || items.length <= 1) return;
    const timer = setInterval(() => {
      setIndex((current) => nextMarqueeIndex(current, items.length));
    }, intervalMs);
    return () => clearInterval(timer);
  }, [paused, items.length, intervalMs]);

  if (items.length === 0) return null;

  const shown = items[safeMarqueeIndex(index, items.length)];

  return (
    <button
      type="button"
      className="flex w-full items-center gap-2 rounded-full px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      // 走马灯整体不进播报区：标题每 4 秒变一次，让它参与播报会把完成提示淹掉。
      // 给它一个静态 aria-label，辅助技术仍能知道「有几个在跑」，但不会被打断。
      aria-label={`${items.length} 个运行中`}
      // 设计文档 §5：悬停暂停，否则想点时它正好换走。
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onClick={() => onOpen(shown.threadId)}
      title={shown.title}
    >
      <span aria-hidden="true" className="shrink-0 text-fg-muted motion-safe:animate-pulse">
        ◐
      </span>
      <span aria-hidden="true" className="shrink-0 text-fg-muted">{`${items.length} 个运行中 ·`}</span>
      <span aria-hidden="true" className="min-w-0 flex-1 truncate">{shown.title}</span>
    </button>
  );
}
```

- [ ] **Step 6: 实现 DynamicIsland**

`desktop/src/components/DynamicIsland.tsx`：

```tsx
import { FinishedList } from "./FinishedList";
import { RunningMarquee } from "./RunningMarquee";
import { islandModelIsEmpty, type IslandModel } from "../lib/island/model";

/**
 * 浮窗根组件。唯一职责：空模型不渲染，非空时按「完成在上、运行在下」排版。
 *
 * `now` 由入口传入而不是在这里读时钟：组件必须可测，读时钟会让断言随真实时间
 * 漂移。入口每秒推进一次 `now`，相对时间才会自己走。
 */
export function DynamicIsland({
  model,
  now,
  onOpen,
}: {
  model: IslandModel;
  now: number;
  onOpen: (threadId: string) => void;
}) {
  // 完全隐藏：连根节点都不渲染（设计文档 §2）。
  if (islandModelIsEmpty(model)) return null;

  const hasFinished = model.finished.length > 0;
  // 只有一行时用胶囊形状；多行用圆角矩形。形状要随内容变，否则单行时
  // 大圆角会把文字挤得很难看。
  const singleRow = !hasFinished;

  return (
    <div
      // 根节点刻意不挂 `role="status"`：它隐含 `aria-atomic="true"`，会把整个岛
      // 当成一个原子区域——走马灯每 4 秒转一次就让读屏软件重读全岛，正好把
      // 「任务跑完了」这条用户最需要的信息淹掉。播报区下沉到完成列表。
      className={[
        "w-full overflow-hidden border border-line-strong bg-panel text-fg shadow-lg",
        singleRow ? "rounded-full" : "rounded-2xl",
      ].join(" ")}
    >
      {/* 无条件渲染：播报区要先于「第一条完成项」存在，否则读屏不会播报。 */}
      <FinishedList
        items={model.finished}
        overflow={model.finishedOverflow}
        now={now}
        onOpen={onOpen}
      />
      {model.running.length > 0 && (
        <div className={hasFinished ? "border-t border-line" : undefined}>
          <RunningMarquee items={model.running} onOpen={onOpen} />
        </div>
      )}
    </div>
  );
}
```

- [ ] **Step 7: 跑组件测试**

```bash
cd desktop && npx vitest run src/components/DynamicIsland.test.tsx
```

Expected: 全部 PASS。测试用的是 `fireEvent`（项目统一做法，见 `ApprovalBanner.test.tsx:3`）；`@testing-library/user-event` 没有安装，不要引它。

- [ ] **Step 8: 类型检查**

```bash
cd desktop && npx tsc --noEmit
```

Expected: 无输出（通过）。

- [ ] **Step 9: 提交**

```bash
git add desktop/src/components/DynamicIsland.tsx desktop/src/components/FinishedRow.tsx desktop/src/components/FinishedList.tsx desktop/src/components/RunningMarquee.tsx desktop/src/components/DynamicIsland.test.tsx
git commit -m "feat(island): 灵工岛四个组件与组件测试"
```

---

## Task 7: 浮窗独立入口页

**Files:**
- Create: `desktop/island.html`
- Create: `desktop/src/island.tsx`
- Modify: `desktop/vite.config.ts`

**Interfaces:**
- Consumes: `DynamicIsland`（Task 6）、`IslandModel`、`@tauri-apps/api/event` 的 `listen`、`@tauri-apps/api/core` 的 `invoke`
- Produces: 一个可通过 `island.html` 加载的页面，监听 `island://model` 事件并渲染。

**为什么独立入口**：复用 `index.html` 会把整个 App（含 sidecar 握手）拉进浮窗，那正是设计文档 §3.2 要避免的。

- [ ] **Step 1: 写 HTML 入口**

`desktop/island.html`：

```html
<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta
      name="viewport"
      content="width=device-width, initial-scale=1.0, viewport-fit=cover"
    />
    <title>Dynamic Island</title>
    <script>
      // 与主窗口同一份主题缓存，否则会一个亮一个暗。浮窗读同一个键，不写。
      try {
        var t = localStorage.getItem("app.theme");
        if (typeof t === "string" && t.trim().toLowerCase() === "light") {
          document.documentElement.dataset.theme = "light";
        }
      } catch (e) {}
    </script>
    <style>
      /*
       * 透明窗口的前提是页面也透明。漏掉这条，窗口透明了但页面铺了一层底色，
       * 浮窗会变成一个不透明的方块（设计文档 §6.1）。
       */
      html,
      body {
        background: transparent;
        margin: 0;
        overflow: hidden;
      }
      #root {
        display: inline-block;
      }
    </style>
  </head>
  <body>
    <div id="root"></div>
    <script type="module" src="/src/island.tsx"></script>
  </body>
</html>
```

- [ ] **Step 2: 写浮窗入口**

`desktop/src/island.tsx`：

```tsx
/**
 * 浮窗入口。刻意不 import App：那个模块会建 RPC 客户端、拉会话列表、连 sidecar，
 * 全部是不该出现在浮窗里的东西（设计文档 §3.2「浮窗是哑终端」）。
 *
 * 数据只有一条来路：Rust 推来的 `island://model`。点击只有一条去路：`invoke`
 * 告诉 Rust 要打开哪条会话。
 */
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { DynamicIsland } from "./components/DynamicIsland";
import type { IslandModel } from "./lib/island/model";
import "./index.css";

const EMPTY: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

function IslandRoot() {
  const [model, setModel] = useState<IslandModel>(EMPTY);
  // 相对时间要自己走：不推进的话「刚刚」会永远停在「刚刚」。
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    const unlisten = listen<IslandModel>("island://model", (event) => {
      setModel(event.payload);
    });
    return () => {
      void unlisten.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);

  // 尺寸由 DOM 决定、由 Rust 设置：窗口大小必须贴着胶囊，否则透明窗口会
  // 挡住下面一片点击（设计文档 §6.3）。
  //
  // 用 ResizeObserver 而不是 `useEffect(..., [model])`：后者只在模型变化后量，
  // 漏掉「模型没变但布局变了」的情况 —— 标题换行、字体加载完成、系统缩放变化
  // 都会改高度。而且 `setModel` 之后同步量到的是**上一帧**的 DOM，那一次必然
  // 量错。观察器在布局真正变化之后才回调，两种问题一起消失。
  useEffect(() => {
    const root = document.getElementById("root");
    if (!root) return;
    const observer = new ResizeObserver(() => {
      void reportSize();
    });
    observer.observe(root);
    // 观察器只在变化时回调，首帧没有变化就不会触发，所以这里补量一次。
    void reportSize();
    return () => observer.disconnect();
  }, []);

  const open = (threadId: string) => {
    void invoke("island_open_thread", { threadId });
  };

  return <DynamicIsland model={model} now={now} onOpen={open} />;
}

/**
 * 上一次真正发出去的尺寸。
 *
 * 必须有这个守卫，否则会成环：ResizeObserver 报告新高度 → 调 `island_resize`
 * → 窗口变大 → 内容重排 → 观察器再报 → 再 IPC。而 `Math.ceil` 还会把亚像素
 * 抖动放大成连续的 1px 变化。相同整数尺寸直接跳过，环就断了。
 */
let lastSize = "";

/** 量出根节点尺寸交给 Rust。空模型时给 0，让 Rust 把窗口藏起来。 */
async function reportSize(): Promise<void> {
  const root = document.getElementById("root");
  const width = root ? Math.ceil(root.getBoundingClientRect().width) : 0;
  const height = root ? Math.ceil(root.getBoundingClientRect().height) : 0;

  const key = `${width}x${height}`;
  if (key === lastSize) return;
  lastSize = key;

  try {
    await invoke("island_resize", { width, height });
  } catch {
    // 尺寸没设上不该让浮窗崩：下次尺寸变化会再试。同时清掉记录，让同一个
    // 尺寸在下一次回调时还能重试。
    lastSize = "";
  }
}

const container = document.getElementById("root");
if (container) createRoot(container).render(<IslandRoot />);
```

- [ ] **Step 3: 配置多入口**

`desktop/vite.config.ts` 里，在 `plugins: [react()],` 之后加 `build.rollupOptions.input`：

```ts
  // 两个 HTML 入口：`index.html` 是主窗口，`island.html` 是灵动岛浮窗。
  // 不显式列出的话 Vite 只认 index.html，浮窗加载会 404。
  build: {
    rollupOptions: {
      input: {
        main: "index.html",
        island: "island.html",
      },
    },
  },
```

- [ ] **Step 4: 类型检查与构建**

```bash
cd desktop && npx tsc --noEmit
```

Expected: 通过（`island.tsx` 会被 `tsconfig.json` 的 `include: ["src"]` 覆盖）。

```bash
cd desktop && npx vite build 2>&1 | tail -20
```

Expected: 产物里出现 `dist/island.html`。确认一下：

```bash
cd desktop && ls dist/island.html
```

Expected: 文件存在。

- [ ] **Step 5: 提交**

```bash
git add desktop/island.html desktop/src/island.tsx desktop/vite.config.ts
git commit -m "feat(island): 浮窗独立入口与多入口构建"
```

---

## Task 8: Rust 侧窗口与三条命令

**Files:**
- Create: `desktop/src-tauri/src/island.rs`
- Modify: `desktop/src-tauri/src/lib.rs:78-134`（`mod`、`generate_handler!`、`setup`）
- Modify: `desktop/src-tauri/build.rs:41-80`（`APP_COMMANDS`）
- Modify: `desktop/src-tauri/capabilities/default.json`
- Create: `desktop/src-tauri/capabilities/dynamic-island.json`
- Modify: `desktop/src-tauri/tauri.conf.json`（`macOSPrivateApi`）
- Modify: `desktop/src-tauri/Cargo.toml`（tauri feature）

**Interfaces:**
- Consumes: `desktop_lib::island` 模块
- Produces:
  - `pub const ISLAND_WINDOW: &str = "dynamic-island";`
  - `#[tauri::command] fn island_report(app: AppHandle, model: IslandModel) -> Result<(), String>`
  - `#[tauri::command] fn island_open_thread(app: AppHandle, thread_id: String) -> Result<(), String>`
  - `#[tauri::command] fn island_resize(app: AppHandle, width: f64, height: f64) -> Result<(), String>`
  - `fn apply_model<R: Runtime>(app: &AppHandle<R>, model: IslandModel) -> tauri::Result<()>`（内部）
  - `fn place_centered_at_top<R: Runtime>(app: &AppHandle<R>, width: f64) -> tauri::Result<(f64, f64)>`（内部，可测）

**约束：**
- 窗口 `label` 硬编码在 Rust（不能由前端指定，否则能绕过 capability）。
- 三条命令必须同步进 `build.rs` 的 `APP_COMMANDS` 与对应 capability，否则 `tests/app_command_capability.rs` 会红。
- **`default.json` 必须把三条全部放行，不是只放 `allow-island-report`。**
  原因：`app_command_capability.rs` 的 `the_main_window_is_allowed_every_app_command`
  要求主窗口 capability 覆盖 `generate_handler![]` 里的**每一条**命令，少一条直接红。
  只加 `allow-island-report` 会让它报 `missing ["allow-island-open-thread",
  "allow-island-resize"]`。
- 既然主窗口也持有另外两条的权限，**真正的隔离不能只靠 capability**，必须由
  Rust 侧校验调用方 label：`island_report` 只接受 `main`，`island_open_thread` /
  `island_resize` 只接受 `dynamic-island`。见 Step 4b。

- [ ] **Step 1: 写失败的 Rust 单测**

在 `desktop/src-tauri/src/island.rs`（先只写测试与最小骨架）：

```rust
//! 灵动岛的窗口生命周期与模型分发。
//!
//! 三条边界（设计文档 §3.2 / §6）：
//! 1. 主窗口是唯一数据源；浮窗不发业务 RPC，只回传「打开哪条会话」。
//! 2. 窗口尺寸贴着内容；否则透明窗口会挡住屏幕上方一大片点击。
//! 3. label 由这里硬编码，不由前端指定 —— capability 靠 label 授权。

use serde::{Deserialize, Serialize};

/// 浮窗的窗口 label。
pub const ISLAND_WINDOW: &str = "dynamic-island";

/// 屏幕顶部留白（逻辑像素）。菜单栏高度因机型而异，40 是安全值：
/// 不会压住菜单栏，又足够贴近顶部。
const TOP_MARGIN: f64 = 40.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandFinished {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub title: String,
    pub outcome: String,
    #[serde(rename = "completedAt")]
    pub completed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandRunning {
    #[serde(rename = "threadId")]
    pub thread_id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IslandModel {
    pub running: Vec<IslandRunning>,
    pub finished: Vec<IslandFinished>,
    #[serde(rename = "finishedOverflow")]
    pub finished_overflow: u32,
}

impl IslandModel {
    /// 空模型 = 该把窗口藏起来。
    fn is_empty(&self) -> bool {
        self.running.is_empty() && self.finished.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_model_is_empty() {
        let model = IslandModel {
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        };
        assert!(model.is_empty());
    }

    #[test]
    fn running_alone_is_not_empty() {
        let model = IslandModel {
            running: vec![IslandRunning {
                thread_id: "a".into(),
                title: "A".into(),
            }],
            finished: vec![],
            finished_overflow: 0,
        };
        assert!(!model.is_empty());
    }

    // overflow 单独存在不算内容：它是「没有可见完成项」的计数，
    // 渲染层永远不会只靠它出岛（模型推导保证 finished 非空）。
    #[test]
    fn overflow_without_rows_is_still_empty() {
        let model = IslandModel {
            running: vec![],
            finished: vec![],
            finished_overflow: 2,
        };
        assert!(model.is_empty());
    }

    #[test]
    fn the_window_label_is_the_documented_one() {
        // 这个字符串同时出现在 capability 的 `windows` 与前端入口，
        // 改它必须三处一起改，所以钉死。
        assert_eq!(ISLAND_WINDOW, "dynamic-island");
    }

    // 居中位置：屏幕上宽 1440 时，宽 320 的岛应落在 x=560。
    #[test]
    fn centres_horizontally_at_the_top() {
        let (x, y) = super::centered_at_top(1440.0, 900.0, 320.0);
        assert_eq!(x, 560.0);
        assert_eq!(y, TOP_MARGIN);
    }

    // 岛比屏幕还宽时（窄屏），x 不能是负数 —— 那会把窗口推到屏幕外。
    #[test]
    fn clamps_to_zero_when_wider_than_the_screen() {
        let (x, _) = super::centered_at_top(200.0, 900.0, 320.0);
        assert_eq!(x, 0.0);
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop/src-tauri && cargo test island:: 2>&1 | tail -20
```

Expected: 编译失败，`cannot find function centered_at_top`。

- [ ] **Step 3: 实现位置计算与窗口管理**

在 `island.rs` 的 `impl IslandModel` 之后、`#[cfg(test)]` 之前插入：

```rust
/// 岛在屏幕上的逻辑坐标（左上角）。
///
/// 单独抽出来是为了可测：真实屏幕尺寸在 CI 上不可得，而这套算术
/// （居中 + 夹取）恰恰是最容易写错的部分。
pub fn centered_at_top(screen_width: f64, _screen_height: f64, island_width: f64) -> (f64, f64) {
    // 夹到 0：窄屏上岛可能比屏幕还宽，负 x 会把窗口推到屏幕左侧之外，
    // 用户会以为它没出现。
    let x = ((screen_width - island_width) / 2.0).max(0.0);
    (x, TOP_MARGIN)
}

/// 把模型交给浮窗：必要时建窗口、按内容设尺寸、定向推事件。
///
/// 空模型不销毁窗口，只隐藏 —— WebView 冷启动有几百毫秒白屏，反复建/销毁
/// 会让岛在「有任务/没任务」之间肉眼可见地闪（设计文档 §10）。
pub fn apply_model<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    model: IslandModel,
) -> tauri::Result<()> {
    use tauri::{Emitter, EventTarget, Manager};

    let Some(window) = app.get_webview_window(ISLAND_WINDOW) else {
        // 窗口由 `ensure_window` 在 setup 时建好；到这里还没有说明创建失败过，
        // 直接放弃这一帧，不要在这里补建（那会把错误埋进事件循环）。
        return Ok(());
    };

    if model.is_empty() {
        window.hide()?;
        return Ok(());
    }

    // 先推模型再显示：顺序反了会先看到上一帧的旧内容。
    // 窗口真正的尺寸由前端测完通过 `island_resize` 设置（那里也会 `show`），
    // 这里的 `show` 只保证「有内容就一定可见」。
    app.emit_to(
        EventTarget::AnyLabel {
            label: ISLAND_WINDOW.to_string(),
        },
        "island://model",
        model,
    )?;
    window.show()?;
    Ok(())
}

/// 创建浮窗。只在 flag 打开时调用一次。
///
/// 属性逐条对应设计文档 §6.1，每一条都有实际后果，不要「简化」：
/// - `transparent` + `macOSPrivateApi`：否则胶囊外是一块灰矩形。
/// - `decorations(false)`：否则有标题栏。
/// - `always_on_top`：否则切到别的 app 就看不见。
/// - `skip_taskbar`：否则 Dock 里多一个窗口。
/// - `focusable(false)` + `accept_first_mouse`：点击不夺走用户当前输入焦点，
///   但第一次点击仍然生效（否则要点两下）。
/// - `shadow(false)`：系统阴影会画出圆角矩形的边，破坏胶囊形状。
/// - `visible_on_all_workspaces`：切 Space 时岛不消失。
pub fn ensure_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> tauri::Result<()> {
    use tauri::Manager;

    if app.get_webview_window(ISLAND_WINDOW).is_some() {
        return Ok(());
    }

    let window = tauri::WebviewWindowBuilder::new(
        app,
        ISLAND_WINDOW,
        tauri::WebviewUrl::App("island.html".into()),
    )
    .title("Dynamic Island")
    .inner_size(320.0, 64.0)
    .transparent(true)
    .decorations(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focusable(false)
    .accept_first_mouse(true)
    .shadow(false)
    .visible_on_all_workspaces(true)
    .resizable(false)
    .visible(false)
    .build()?;

    // 位置：主显示器顶部居中。用主显示器而不是主窗口所在的那块：
    // 用户把主窗口拖到副屏时，岛不该跟着跑过去（设计文档 §12）。
    if let Some(monitor) = window.primary_monitor()? {
        let scale = monitor.scale_factor();
        let size = monitor.size();
        let (x, y) = centered_at_top(
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
            320.0,
        );
        window.set_position(tauri::LogicalPosition::new(x, y))?;
    }

    // 创建即隐藏：等第一份模型来了再显示，避免开关瞬间闪一个空框。
    window.hide()?;
    Ok(())
}

/// 销毁浮窗。flag 关掉时调用。
pub fn destroy_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window(ISLAND_WINDOW) {
        let _ = window.destroy();
    }
}

// 先写这个最小版本，Step 4b 会加上调用方校验（签名改成 WebviewWindow）。
#[tauri::command]
pub fn island_report<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    model: IslandModel,
) -> Result<(), String> {
    apply_model(&app, model).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn island_open_thread<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    thread_id: String,
) -> Result<(), String> {
    use tauri::{Emitter, Manager};

    // 先确认这条会话真的在浮窗当前看到的模型里。不校验的话，浮窗可以请求
    // 打开任意 thread_id（设计文档 §7.1「权限收口点」）。
    let known = app
        .try_state::<IslandSnapshot>()
        .map(|snapshot| snapshot.contains(&thread_id))
        .unwrap_or(false);
    if !known {
        return Err(format!("unknown thread {thread_id}"));
    }

    // 转发给主窗口执行。主窗口负责 selectThread、markRead、前置窗口 ——
    // 这些副作用只有它知道该怎么做（设计文档 §3.2）。
    app.emit_to(
        EventTarget::AnyLabel {
            label: crate::window::MAIN_WINDOW.to_string(),
        },
        "island://open-thread",
        thread_id,
    )
    .map_err(|e| e.to_string())?;

    // 主窗口被别的 app 挡住时，切了会话用户也看不到。
    if let Some(main) = app.get_webview_window(crate::window::MAIN_WINDOW) {
        let _ = main.show();
        let _ = main.set_focus();
    }
    Ok(())
}

#[tauri::command]
pub fn island_resize<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    use tauri::Manager;

    let Some(window) = app.get_webview_window(ISLAND_WINDOW) else {
        return Ok(());
    };
    // 0 尺寸是「我不需要显示」的信号，藏起来而不是设一个 0x0 的窗口
    // （某些平台会对 0 尺寸报错）。
    if width <= 0.0 || height <= 0.0 {
        let _ = window.hide();
        return Ok(());
    }

    // 尺寸贴着内容：透明窗口里多出来的每一像素都会挡住下面的点击
    // （设计文档 §6.3），所以这里不做「最小宽度」之类的兜底。
    window
        .set_size(tauri::LogicalSize::new(width, height))
        .map_err(|e| e.to_string())?;

    // 设完正尺寸必须 `show()`，让尺寸自己把窗口叫回来。
    //
    // 不加这一句会有一个真实的时序坑：前端挂载时 `#root` 还是空的，首次测量
    // 发的是 `0x0`，上面那段会 `hide()` 掉窗口。之后模型到达、内容渲染、观察器
    // 报出真实尺寸 —— 如果这里不 `show()`，窗口就一直是隐藏的，只能等下一次
    // 模型变化（`apply_model` 里的 `show()`）才重现。用户看到的是「岛该出现
    // 却没出现」。加上这一句，正尺寸即可自愈，不依赖调用顺序。
    window.show().map_err(|e| e.to_string())?;

    if let Some(monitor) = window.primary_monitor().map_err(|e| e.to_string())? {
        let scale = monitor.scale_factor();
        let size = monitor.size();
        let (x, y) = centered_at_top(
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
            width,
        );
        window
            .set_position(tauri::LogicalPosition::new(x, y))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// 浮窗当前看到的模型快照。`island_open_thread` 用它校验 id 真实性。
pub struct IslandSnapshot(std::sync::Mutex<IslandModel>);

impl IslandSnapshot {
    pub fn new() -> Self {
        Self(std::sync::Mutex::new(IslandModel {
            running: vec![],
            finished: vec![],
            finished_overflow: 0,
        }))
    }

    /// 记下最新模型，供 `island_open_thread` 校验。
    pub fn record(&self, model: &IslandModel) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = model.clone();
        }
    }

    pub fn contains(&self, thread_id: &str) -> bool {
        let Ok(guard) = self.0.lock() else {
            return false;
        };
        guard.running.iter().any(|r| r.thread_id == thread_id)
            || guard.finished.iter().any(|f| f.thread_id == thread_id)
    }
}
```

- [ ] **Step 4: 让 `island_report` 记录快照**

把 `island_report` 改成先记快照再分发：

```rust
#[tauri::command]
pub fn island_report<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    model: IslandModel,
) -> Result<(), String> {
    use tauri::Manager;
    // 先记快照：`island_open_thread` 的校验依赖它，而校验可能在模型推送
    // 之后立刻发生（用户点得快）。
    if let Some(snapshot) = app.try_state::<IslandSnapshot>() {
        snapshot.record(&model);
    }
    apply_model(&app, model).map_err(|e| e.to_string())
}
```

- [ ] **Step 4b: 按调用方 label 收权限**

主窗口拿得到三条权限（Step 8 的要求），所以「谁能调哪条」必须在 Rust 里自己判。
在 `island.rs` 加：

```rust
/// 只允许指定窗口调用。capability 是「窗口被允许调用哪些命令」，粒度到不了
/// 「这条命令只许哪个窗口调」——所以在这里补。
fn require_caller<R: tauri::Runtime>(
    webview: &tauri::WebviewWindow<R>,
    expected: &str,
) -> Result<(), String> {
    if webview.label() != expected {
        return Err(format!(
            "island command is only callable from `{expected}`, not `{}`",
            webview.label()
        ));
    }
    Ok(())
}
```

三条命令的签名从 `app: tauri::AppHandle<R>` 改成同时接收调用方：

```rust
#[tauri::command]
pub fn island_report<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    model: IslandModel,
) -> Result<(), String> {
    require_caller(&webview, crate::window::MAIN_WINDOW)?;
    let app = webview.app_handle().clone();
    if let Some(snapshot) = app.try_state::<IslandSnapshot>() {
        snapshot.record(&model);
    }
    apply_model(&app, model).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn island_open_thread<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    thread_id: String,
) -> Result<(), String> {
    require_caller(&webview, ISLAND_WINDOW)?;
    // …其余逻辑不变，`app` 换成 `webview.app_handle().clone()`
}

#[tauri::command]
pub fn island_resize<R: tauri::Runtime>(
    webview: tauri::WebviewWindow<R>,
    width: f64,
    height: f64,
) -> Result<(), String> {
    require_caller(&webview, ISLAND_WINDOW)?;
    // …其余逻辑不变
}
```

Tauri 允许命令注入 `WebviewWindow` 参数（它实现 `CommandArg`），拿到的就是
发起调用的那个窗口。

- [ ] **Step 5: 跑 Rust 单测**

```bash
cd desktop/src-tauri && cargo test island:: 2>&1 | tail -20
```

Expected: 6 个测试全部 PASS。

- [ ] **Step 6: 开 macOS 私有 API 与 Cargo feature**

`desktop/src-tauri/Cargo.toml` 里把 tauri 依赖改成带 feature：

```toml
tauri = { version = "2", features = ["macos-private-api"] }
```

`desktop/src-tauri/tauri.conf.json` 的 `app` 对象里加（与 `windows` 同级）：

```json
    "macOSPrivateApi": true,
```

- [ ] **Step 7: 注册模块、命令与 state**

`desktop/src-tauri/src/lib.rs`：

顶部模块声明区（`mod window;` 附近）加：

```rust
#[cfg(desktop)]
pub mod island;
```

`generate_handler![...]` 列表里，`bridge::plugin_bind_host` 之后加：

```rust
            island::island_report,
            island::island_open_thread,
            island::island_resize
```

`.manage(bridge::Sidecar::new())` 之后加一行：

```rust
        .manage(island::IslandSnapshot::new())
```

`setup` 闭包里，`window::fit_main_window` 那段之后加：

```rust
            // 浮窗只在 dev 且开关打开时才有意义；先建好并保持隐藏，
            // 等主窗口第一份模型到达再显示（设计文档 §10「保活」）。
            if yi_agent_flags::is_enabled(yi_agent_flags::registry::DYNAMIC_ISLAND_FLAG) {
                if let Err(err) = island::ensure_window(app.handle()) {
                    eprintln!("[island] window creation failed: {err}");
                }
            }
```

- [ ] **Step 8: 同步 ACL 三处**

`desktop/src-tauri/build.rs` 的 `APP_COMMANDS` 数组末尾（`"foreground_root_recovery_operation",` 之后）加：

```rust
    "island_report",
    "island_open_thread",
    "island_resize",
```

`desktop/src-tauri/capabilities/default.json` 的 `permissions` 末尾（`"allow-runtime-active-migration"` 之后）加**三条**：

```json
    "allow-island-report",
    "allow-island-open-thread",
    "allow-island-resize"
```

三条都要加。少一条 `app_command_capability.rs` 就红——它要求主窗口放行
`generate_handler![]` 里的每一条命令。多出来的两条不会削弱安全边界：真正的
调用方校验在 Step 4b 的 `require_caller`。

新建 `desktop/src-tauri/capabilities/dynamic-island.json`：

```json
{
  "$schema": "../gen/schemas/desktop-schema.json",
  "identifier": "dynamic-island",
  "description": "The island window renders a pushed model and asks the host to open a thread. It gets no business RPC, no remote and no runtime commands: the island must not hold a backend connection of its own.",
  "windows": ["dynamic-island"],
  "permissions": ["core:event:default", "allow-island-open-thread", "allow-island-resize"]
}
```

- [ ] **Step 9: 跑能力护栏测试**

```bash
cd desktop/src-tauri && cargo test --test app_command_capability 2>&1 | tail -20
```

Expected: 4 个测试全部 PASS。若报 `the main window capability is missing these app permissions`，说明 Step 8 的 `default.json` 漏了 `allow-island-report`。

- [ ] **Step 10: 全量编译**

```bash
cd desktop/src-tauri && cargo build 2>&1 | tail -20
```

Expected: 编译通过。`transparent(true)` 若报 `TransparentWindowApiNotEnabled`，说明 Step 6 的 Cargo feature 没生效——确认 `Cargo.toml` 改的是 `tauri` 而非 `tauri-build`。

- [ ] **Step 11: 提交**

```bash
cd desktop/src-tauri && cargo fmt
cd ../.. && git add desktop/src-tauri/src/island.rs desktop/src-tauri/src/lib.rs desktop/src-tauri/build.rs desktop/src-tauri/capabilities/ desktop/src-tauri/Cargo.toml desktop/src-tauri/Cargo.lock desktop/src-tauri/tauri.conf.json
git commit -m "feat(island): 浮窗窗口、三条命令与最小权限"
```

---

## Task 9: 主窗口侧接线

**Files:**
- Create: `desktop/src/lib/islandBridge.ts`
- Modify: `desktop/src/App.tsx`（flag state、上报 effect、跳转处理）
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts:165-174`（读 flag）
- Modify: `desktop/src/App.test.tsx:466-495`（mock 补一行）

**Interfaces:**
- Consumes: `IslandModel`、`buildIslandModel`、`islandModelsEqual`、`IslandInput`
- Produces:
  - `function collectIslandInputs(groups, pinned, store): IslandInput[]`（纯函数，可测）
  - `function useIslandReporter(...)`（封装「比较 → invoke」）

**为什么要 `collectIslandInputs` 单独可测**：它是「ThreadStore + 会话列表 → 扁平输入」的唯一转换点，两份数据源（`groups`、`pinned`）漏一处就会让刚改名的会话显示旧标题。

- [ ] **Step 1: 写失败的测试**

`desktop/src/lib/islandBridge.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import { collectIslandInputs } from "./islandBridge";
import { ThreadStore } from "./threadStore";
import type { ThreadSummary, WorkspaceGroup } from "./protocol";

/** 造一条最小 ThreadSummary：只填必填字段，可选字段留空即「旧服务端」。 */
function summary(id: string, title: string): ThreadSummary {
  return {
    thread_id: id,
    cwd: "/tmp",
    model: "m",
    created_at: 0,
    updated_at: 0,
    title,
  };
}

/** 注意字段名是 `workspace` 而不是 `cwd`（`protocol.ts:278-284`）。 */
function group(threads: ThreadSummary[]): WorkspaceGroup {
  return { workspace: "/tmp", exists: true, threads };
}

describe("collectIslandInputs", () => {
  it("returns nothing for an empty store", () => {
    const store = new ThreadStore();
    expect(collectIslandInputs([], [], store)).toEqual([]);
  });

  it("reads status and unread from the store, title from the list", () => {
    const store = new ThreadStore();
    store.view("a").status = "running";
    const inputs = collectIslandInputs([group([summary("a", "重构登录")])], [], store);
    expect(inputs).toHaveLength(1);
    expect(inputs[0]).toEqual({
      threadId: "a",
      title: "重构登录",
      status: "running",
      unread: false,
      outcome: null,
      completedAt: 0,
    });
  });

  // 刚改名的会话只在一个列表里更新过，另一份还是旧标题。两份都要查。
  it("prefers the pinned copy's title when the thread is pinned", () => {
    const store = new ThreadStore();
    store.view("a");
    const inputs = collectIslandInputs(
      [group([summary("a", "旧标题")])],
      [summary("a", "新标题")],
      store,
    );
    expect(inputs[0].title).toBe("新标题");
  });

  it("does not emit duplicates for a pinned thread", () => {
    const store = new ThreadStore();
    store.view("a");
    const inputs = collectIslandInputs([group([summary("a", "A")])], [summary("a", "A")], store);
    expect(inputs).toHaveLength(1);
  });

  it("skips threads the store has never seen", () => {
    // 列表里有、store 里没有 = 还没来得及建视图，此时没有权威状态可报。
    const store = new ThreadStore();
    const inputs = collectIslandInputs([group([summary("ghost", "G")])], [], store);
    expect(inputs).toEqual([]);
  });

  it("carries the outcome from the session", () => {
    const store = new ThreadStore();
    const view = store.view("a");
    view.session.lastStatus = "failed";
    const inputs = collectIslandInputs([group([summary("a", "A")])], [], store);
    expect(inputs[0].outcome).toBe("failed");
  });

  it("carries the completion watermark", () => {
    const store = new ThreadStore();
    const view = store.view("a");
    view.unread = true;
    view.lastCompletedAt = 12345;
    const inputs = collectIslandInputs([group([summary("a", "A")])], [], store);
    expect(inputs[0].completedAt).toBe(12345);
    expect(inputs[0].unread).toBe(true);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

```bash
cd desktop && npx vitest run src/lib/islandBridge.test.ts
```

Expected: FAIL，无法解析 `./islandBridge`。

- [ ] **Step 3: 实现 collected inputs**

`desktop/src/lib/islandBridge.ts`：

```ts
import type { ThreadStore } from "./threadStore";
import type { ThreadSummary, WorkspaceGroup } from "./protocol";
import type { IslandInput, IslandOutcome } from "./island/model";

/**
 * 把「会话列表 + ThreadStore」折成浮窗要的扁平输入。
 *
 * 两份标题都查：`groups` 与 `pinned` 都持有同一批 ThreadSummary 的副本，
 * `thread/titleChanged` 会同时改（`lib/threadListUpdate.ts:14-40`），但手工
 * 改名走的是全量刷新，中间可能短暂不一致。置顶副本更新得更早，所以优先它。
 *
 * 跳过 store 里没有的会话：那种会话还没收到过任何通知，`status` 无从谈起，
 * 报一个猜测的 `idle` 只会让岛闪一下又消失。
 */
export function collectIslandInputs(
  groups: readonly WorkspaceGroup[],
  pinned: readonly ThreadSummary[],
  store: ThreadStore,
): IslandInput[] {
  const titles = new Map<string, string>();
  // 先写分组里的，再用置顶覆盖：置顶是更权威的那份。
  for (const group of groups) {
    for (const thread of group.threads) {
      titles.set(thread.thread_id, thread.title ?? "(untitled)");
    }
  }
  for (const thread of pinned) {
    titles.set(thread.thread_id, thread.title ?? "(untitled)");
  }

  const inputs: IslandInput[] = [];
  for (const [threadId, title] of titles) {
    const view = store.peek(threadId);
    if (!view) continue;
    const outcome = (view.session.lastStatus ?? null) as IslandOutcome | null;
    inputs.push({
      threadId,
      title,
      status: view.status,
      unread: view.unread,
      outcome,
      completedAt: view.lastCompletedAt,
    });
  }
  return inputs;
}
```

- [ ] **Step 4: 跑测试确认通过**

```bash
cd desktop && npx vitest run src/lib/islandBridge.test.ts
```

Expected: PASS。若 `ThreadSummary` 的必填字段与我写的不符，`tsc` 会指出缺哪些——照错误补齐即可（这是类型检查在替你发现协议变化）。

- [ ] **Step 5: 握手时读 flag**

`desktop/src/hooks/useHandshakeRecovery.ts`：把 `:165-174` 那段读 `lead_agent` 的代码改成同时读 `dynamic_island`：

```ts
        let leadOn = false;
        let islandOn = false;
        try {
          const flags = await globalReader.request<{
            flags?: Array<{ name?: unknown; enabled?: unknown }>;
          }>("flags/list", {});
          const rows = flags.flags ?? [];
          leadOn = rows.find((f) => f.name === "lead_agent")?.enabled === true;
          islandOn = rows.find((f) => f.name === "dynamic_island")?.enabled === true;
        } catch {
          // fail-closed：读不到就当关，与 Rust 侧同一口径。
          leadOn = false;
          islandOn = false;
        }
        setLeadAgentEnabled(leadOn);
        setIslandEnabled(islandOn);
```

在 `HandshakeRecoveryDeps` 接口里、`setLeadAgentEnabled` 之后加：

```ts
  setIslandEnabled: (v: boolean) => void;
```

- [ ] **Step 6: App 侧接线**

`desktop/src/App.tsx`：

（a）`leadAgentEnabled` 的 state 定义（`:452-454`）之后加：

```tsx
  /**
   * 灵动岛开关（`flags/list` 里的 `dynamic_island`）。`null` = 还不知道。
   *
   * 与 `leadAgentEnabled` 同一套语义：只有 `=== true` 才算开，`null` 时
   * 不创建浮窗（fail-closed，与 Rust 侧 `is_enabled` 同口径）。
   */
  const [islandEnabled, setIslandEnabled] = useState<boolean | null>(null);
```

（b）`flagsCall` 的 `flags/set` 回灌处（`:1021` 附近，`setLeadAgentEnabled(read("lead_agent"));` 之后）加：

```tsx
        // 开关必须调用 Rust 侧立即建/销毁窗口（设计文档 §9「改完立即生效」）。
        // 只回灌 state 的话，用户拨完开关界面毫无变化——窗口不会自己出现，
        // 关掉后旧窗口也不会自己消失。失败只记日志：开关本身已经生效，
        // 下一次启动 `setup` 会补建。
        const islandOn = read("dynamic_island");
        setIslandEnabled(islandOn);
        void (async () => {
          try {
            const { invoke } = await import("@tauri-apps/api/core");
            await invoke("island_set_enabled", { enabled: islandOn });
          } catch {
            // 浏览器环境（vitest / 纯 web）没有这条命令，静默跳过。
          }
        })();
```

（c）把 `setIslandEnabled` 传给握手依赖。找到构造 `useHandshakeRecovery({...})` 实参的位置（搜索 `setLeadAgentEnabled,`），在它旁边加 `setIslandEnabled,`。

（d）在组件体里、`statuses` 那段（`:3102`）之后加浮窗上报：

```tsx
  /**
   * 浮窗上报：模型变了才发。
   *
   * **刻意不写依赖数组。** 这不是漏写：`status` / `unread` / `lastCompletedAt`
   * 全挂在 `ThreadStore` 这个可变对象上，React 看不见它们的写入。
   * `turn/completed` 只改 store 再调 `force()` 换一个 tick 让整棵树重绘，
   * `groups` / `pinned` 两个数组的引用**不会变**。所以写成
   * `useEffect(..., [sess.groups, sess.pinned])` 会让「任务跑完」这个核心事件
   * 永远不进 effect——岛不再报告完成。要加依赖就必须先把 store 的变更
   * 提升成 state，那是另一个量级的改动，不在本期。
   *
   * 每帧的代价已经量过：`collectIslandInputs` 是一次 `Map` 构建 + N 次
   * `store.peek`（O(N)，N = 会话条数，量级几十到几百），微秒级。真正贵的是
   * IPC，而 IPC 由下面的 `islandModelsEqual` 挡掉了（设计文档 §7.3）。
   * 所以这里接受「每帧算一遍、变了才发」，不要再用 `useMemo` 包一层——
   * 包了反而会因为依赖不全而漏掉完成事件。
   */
  const islandModelRef = useRef<IslandModel | null>(null);
  useEffect(() => {
    // 开关没开就不上报：甚至不该让 Rust 侧多做一次比较。
    if (islandEnabled !== true) {
      islandModelRef.current = null;
      return;
    }
    const next = buildIslandModel(
      collectIslandInputs(sess.groups, sess.pinned, store),
      sess.currentId,
    );
    if (islandModelsEqual(islandModelRef.current, next)) return;
    islandModelRef.current = next;
    void (async () => {
      try {
        const { invoke } = await import("@tauri-apps/api/core");
        await invoke("island_report", { model: next });
      } catch {
        // 上报失败不该影响对话：浮窗是附属视图，下次模型变化会再试。
        islandModelRef.current = null;
      }
    })();
  });
```

（e）在同一个组件体里加跳转监听（放在上面那段之后）：

```tsx
  /**
   * 浮窗要求打开某条会话。
   *
   * 复用 `selectThread` 而不是自己拼：它负责 markRead、按 running/warm/cold
   * 选 readItems 或 resume、清旁支视图。漏任何一步都会让用户看到旧内容
   * （设计文档 §5）。
   */
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const stop = await listen<string>("island://open-thread", (event) => {
          void selectThread(event.payload);
        });
        if (disposed) stop();
        else unlisten = stop;
      } catch {
        // 浏览器环境（vitest / 纯 web）没有 Tauri 事件，静默跳过。
      }
    })();
    return () => {
      disposed = true;
      unlisten?.();
    };
    // selectThread 每轮重建，但监听只注册一次：用 ref 读最新实现，
    // 否则每次通知都会重装监听器。
  }, []);
```

**注意**：上面 `selectThread` 在闭包里捕获的是首次渲染那一版。若 `selectThread` 依赖 state（它确实依赖），闭包会拿到旧值。因此改成 ref 转发——在 `setCurrentError` 之类 ref 的初始化附近加：

```tsx
  // 浮窗的跳转监听只注册一次，但 selectThread 每轮重绘都是新函数。
  // 用 ref 转发，避免监听器捕获第一帧的旧实现。
  const selectThreadRef = useRef(selectThread);
  useEffect(() => {
    selectThreadRef.current = selectThread;
  }, [selectThread]);
```

并把监听回调改成 `void selectThreadRef.current(event.payload);`。

- [ ] **Step 7: 补 App.test.tsx 的 mock**

`desktop/src/App.test.tsx` 的 `flags/list` mock（`:466` 起）里，`side_conversation` 那一项之后加：

```tsx
            {
              name: "dynamic_island",
              summary: "灵动岛",
              enabled: state.islandFlagEnabled,
              expires_on: "2027-06-30",
              source: state.islandFlagEnabled ? "file" : "default",
            },
```

在 `vi.hoisted` 的 state 对象里、`sideConversationFlagEnabled` 之后加：

```tsx
    // `flags/list` 里 `dynamic_island` 的值。默认**关**：既有用例都不该因为
    // 多了一个浮窗上报而多出没预期的 invoke 调用。
    islandFlagEnabled: false,
```

- [ ] **Step 8: 跑前端测试**

```bash
cd desktop && npx vitest run src/lib/islandBridge.test.ts src/App.test.tsx 2>&1 | tail -30
```

Expected: 全绿。若 `App.test.tsx` 报「not allowed by ACL」之类，说明 mock 里 `invoke` 没处理 `island_report`——在那个 mock 的 `invoke` 分支里加一条静默返回：

```tsx
    if (cmd === "island_report") return undefined;
```

- [ ] **Step 9: 类型检查**

```bash
cd desktop && npx tsc --noEmit
```

Expected: 通过。

- [ ] **Step 10: 提交**

```bash
git add desktop/src/lib/islandBridge.ts desktop/src/lib/islandBridge.test.ts desktop/src/App.tsx desktop/src/hooks/useHandshakeRecovery.ts desktop/src/App.test.tsx
git commit -m "feat(island): 主窗口上报模型与跳转接线"
```

---

## Task 10: 截图 fixture

**Files:**
- Create: `desktop/scripts/browser/island.html`
- Create: `desktop/scripts/browser/island.tsx`
- Modify: `desktop/scripts/browser/shot.mjs:20-26`

**Interfaces:**
- Consumes: `DynamicIsland`
- Produces: `--page island-idle` / `island-running` / `island-mixed`

- [ ] **Step 1: 写 fixture 页面**

`desktop/scripts/browser/island.html`：

```html
<!doctype html>
<html data-theme="dark" data-font-scale="standard">
  <head>
    <meta charset="utf-8" />
    <title>dynamic island fixture</title>
    <style>
      /* 模拟浮窗的真实底色：透明。截图里要能看出胶囊边界，靠的是组件自己的
         边框与底色，不能靠页面底色。 */
      html,
      body {
        background: #0a0a0a;
        margin: 0;
      }
      #root {
        display: inline-block;
        padding: 24px;
      }
    </style>
  </head>
  <body>
    <div id="root"></div>
    <script type="module" src="/scripts/browser/island.tsx"></script>
  </body>
</html>
```

- [ ] **Step 2: 写 fixture 组件**

`desktop/scripts/browser/island.tsx`：

```tsx
/**
 * 灵动岛的浏览器 fixture。
 *
 * 渲染**真实**的 `DynamicIsland` 与项目自己的 `index.css`，所以截图里的
 * 高度、圆角、截断行为就是用户看到的。场景切换由 `window.islandProbe`
 * 同步驱动，不带定时器 —— 轮播自己有空转的 interval，但那不影响静态布局。
 *
 * 边界：headless Chrome 不是 WKWebView。截图能看布局与配色，**不能**证明
 * 透明窗口、置顶、鼠标行为。
 */
import { useState } from "react";
import { createRoot } from "react-dom/client";

import { DynamicIsland } from "../../src/components/DynamicIsland";
import type { IslandModel } from "../../src/lib/island/model";
import "../../src/index.css";

const NOW = 1_700_000_000_000;
const MINUTE = 60_000;

const IDLE: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

const RUNNING: IslandModel = {
  running: [
    { threadId: "r1", title: "重构登录模块的鉴权分支" },
    { threadId: "r2", title: "修复打包脚本的路径推断" },
    { threadId: "r3", title: "补全会话恢复的边界测试" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const MIXED: IslandModel = {
  running: [
    { threadId: "r1", title: "重构登录模块的鉴权分支" },
    { threadId: "r2", title: "修复打包脚本的路径推断" },
  ],
  finished: [
    { threadId: "f1", title: "迁移数据库到新 schema", outcome: "failed", completedAt: NOW - 3 * MINUTE },
    { threadId: "f2", title: "补全会话恢复的边界测试", outcome: "completed", completedAt: NOW - 8 * MINUTE },
    // 故意写一个很长的标题：验证 truncate 而不是把岛撑宽。
    {
      threadId: "f3",
      title: "把远端项目的连接池配置与本地默认值对齐并补上回归测试",
      outcome: "interrupted",
      completedAt: NOW - 22 * MINUTE,
    },
  ],
  finishedOverflow: 2,
};

function Fixture() {
  const [model, setModel] = useState<IslandModel>(MIXED);
  (window as unknown as { islandProbe: unknown }).islandProbe = {
    idle: () => setModel(IDLE),
    running: () => setModel(RUNNING),
    mixed: () => setModel(MIXED),
  };
  return <DynamicIsland model={model} now={NOW} onOpen={() => {}} />;
}

createRoot(document.getElementById("root")!).render(<Fixture />);
```

- [ ] **Step 3: 注册三个 fixture**

`desktop/scripts/browser/shot.mjs` 的 `PAGES`（`:20-26`）加三行：

```js
  "island-idle": "/scripts/browser/island.html",
  "island-running": "/scripts/browser/island.html",
  "island-mixed": "/scripts/browser/island.html",
```

三个 page 共用一份 fixture，靠 `--probe` 切场景（这是 `--probe` 存在的理由，见 `shot.mjs:19`）。

- [ ] **Step 4: 出三张截图**

```bash
cd desktop && npm run shot -- --page island-mixed --viewport 720x400 --probe "islandProbe.mixed()"
```

Expected: 打印绝对路径，落在 `.artifacts/shots/island-mixed-720x400.png`。

```bash
cd desktop && npm run shot -- --page island-mixed --viewport 720x400 --probe "islandProbe.running()" --out .artifacts/shots/island-running.png
cd desktop && npm run shot -- --page island-mixed --viewport 720x400 --probe "islandProbe.idle()" --out .artifacts/shots/island-idle.png
```

Expected: 三张图都在。

- [ ] **Step 5: 看图确认**

用 `view_image` 打开三张图，逐条核对：

- `island-idle`：**空白**（组件返回 null，这是唯一允许的空白图，`--allow-blank` 可能需要）
- `island-running`：单行胶囊，圆角是完全圆的，有 ◐ 与「3 个运行中 ·」
- `island-mixed`：圆角矩形，三条完成项（✗ / ✓ / ⊘ 三个不同图标），「还有 2 个」，下方一行运行中

若 `island-idle` 报单色检查失败，加 `--allow-blank`（这份 fixture 的空场景**本来**就是空白，是预期结果）。

- [ ] **Step 6: 提交**

```bash
git add desktop/scripts/browser/island.html desktop/scripts/browser/island.tsx desktop/scripts/browser/shot.mjs
git commit -m "test(island): 三个场景的截图 fixture"
```

---

## Task 11: 真机验收与文档

**Files:**
- Modify: `docs/project-management/desktop.md`

**这一步不能自动化**：透明窗口、置顶、鼠标穿透、点击不夺焦点都是 WKWebView + AppKit 的行为，headless Chrome 证明不了。

- [ ] **Step 1: 打包 dev 版并打开开关**

从 worktree 根目录执行（把 `<worktree>` 换成本次工作副本的实际路径）：

```bash
cd <worktree>/desktop
npm run build
npx tauri build --bundles app --config '{"build":{"beforeBuildCommand":""}}'
```

产物在 `desktop/src-tauri/target/release/bundle/macos/*.app`。启动后在「设置 → 实验功能」打开 `dynamic_island`。

- [ ] **Step 2: 逐条验收**

| # | 检查 | 通过标准 |
|---|---|---|
| 1 | 岛出现 | 屏幕上方居中，与主窗口标题栏无重叠 |
| 2 | 主窗口移动/缩放/最小化 | 岛位置不变 |
| 3 | 切 Space（Ctrl+←/→） | 岛仍在 |
| 4 | 同时跑两个任务 | 走马灯每 4 秒换一条 |
| 5 | 鼠标停在运行中那行 | 停止切换；移开后继续 |
| 6 | 等一个任务跑完 | 出现完成项，带「刚刚」 |
| 7 | 点完成项 | 跳到该会话；主窗口到前台；该条消失 |
| 8 | 全屏播放视频 | 岛仍在；只挡住胶囊那一小块，其余位置点击正常 |
| 9 | 关掉开关 | 岛立即消失 |
| 10 | 深浅色切换 | 岛跟随 |
| 11 | 系统「减少动态效果」打开 | 无过渡动画，直接切换 |

任何一条不通过就停下修，不要继续。

- [ ] **Step 3: 更新项目进度文档**

`docs/project-management/desktop.md` 里加一条（格式照该文件已有条目）：

```markdown
- [x] 灵动岛（dev-only 实验功能）：macOS 系统级浮窗，屏幕上方居中常驻，
      报告进行中与已完成待关注的会话，点击标题跳到对应会话。
      判据：`desktop/src-tauri/src/island.rs` 建窗与三条命令；
      `desktop/src/lib/island/model.ts` 的 `buildIslandModel`；
      开关 `yi-agent-rs/crates/yi-agent-flags/src/registry.rs` 的
      `DYNAMIC_ISLAND_FLAG`；真机验收 11 条见设计文档 §11.5。
```

同步更新 `docs/project-management/README.md` 的模块索引计数（若该文件按模块统计完成数）。

- [ ] **Step 4: 跑完整门禁**

```bash
cd yi-agent-rs && just ci 2>&1 | tail -20
```

Expected: `CI passed`。

```bash
cd desktop && npx tsc --noEmit && npx vitest run 2>&1 | tail -20
```

Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
git add docs/project-management/desktop.md docs/project-management/README.md
git commit -m "docs(island): 记录灵动岛功能与验收判据"
```

---

## 自检记录

**Spec 覆盖核对**

| 设计文档章节 | 由哪个 Task 实现 |
|---|---|
| §2 空闲隐藏 | Task 2 `islandModelIsEmpty` + Task 6 `DynamicIsland` 早退 |
| §3.2 主窗口唯一数据源 | Task 9 `collectIslandInputs` + 上报 |
| §3.3 事件广播 | Task 8 `apply_model` 的 `emit_to` |
| §4.2 两条判据 | Task 2 `buildIslandModel` |
| §4.3 排序与截断 | Task 2 + 单测 |
| §5 交互（点击/悬停/前置窗口） | Task 6 `RunningMarquee` 悬停、Task 8 `island_open_thread` 前置窗口、Task 9 `selectThread` 复用 |
| §6.1 窗口属性 | Task 8 `ensure_window` |
| §6.2 位置 | Task 8 `centered_at_top` |
| §6.3 尺寸贴内容 | Task 7 `reportSize` + Task 8 `island_resize` |
| §6.4 鼠标穿透的偏差 | Task 11 验收第 8 条（明写为「只挡胶囊」） |
| §6.5 私有 API | Task 8 Step 6 |
| §6.6 最小权限 | Task 8 Step 8 |
| §7 三条命令 + 一个事件 | Task 8 |
| §7.3 去抖 | Task 5 `islandModelsEqual` + Task 9 |
| §8.1 独立入口 | Task 7 |
| §8.2 组件结构 | Task 6 |
| §8.3 纯函数优先 | Task 2/3/4/5 |
| §8.4 视觉约定 | Task 6（含 `motion-safe` 断言测试） |
| §8.5 透明背景 | Task 7 `island.html` 内联样式 |
| §9 开关 | Task 1 + Task 9 |
| §10 Rust 模块 | Task 8 |
| §11 测试分层 | Task 2-6 单测、Task 10 截图、Task 11 真机 |
| §12 明确不做 | 各 Task 未实现，Task 6 `FinishedList` 注释说明 overflow 不可点 |

**类型一致性核对**

- `IslandModel` 在 TS（Task 2）与 Rust（Task 8）两侧字段名一致：`running` / `finished` / `finishedOverflow`；内部字段用 `#[serde(rename)]` 对齐 camelCase。
- `IslandFinished.outcome` TS 侧是 `"completed" | "failed" | "interrupted"`，Rust 侧是 `String`（宽松）。**这是刻意的**：Rust 只透传不判断，收紧成枚举会让新增结果类型需要两端同时改。
- `nextMarqueeIndex` / `safeMarqueeIndex` 在 Task 4 定义，Task 6 使用，签名一致。
- `buildIslandModel` 的 `IslandInput` 在 Task 2 定义，Task 9 `collectIslandInputs` 返回它，字段逐一对应。

**一处偏离设计文档**

设计文档 §6.4 原文说「`set_ignore_cursor_events(false)` 常开」，计划里**没有调用**这个 API（默认就是 false，调用是多余的）。窗口尺寸贴内容已覆盖该需求；验收第 8 条明确以「只挡胶囊」为标准。
