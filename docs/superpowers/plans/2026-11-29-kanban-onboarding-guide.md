# 看板用户说明与首次可视化新手引导 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为桌面端项目看板增加 3 步可视化首次新手引导弹窗（`KanbanGuideModal`，含 Superpowers 实时检测与一键起会话安装）、在看板顶栏与空态提供随时重看入口，并补充面向用户的 `docs/kanban-guide.md` 文档及 `README.md` / `docs/guide.md` 入口链接。

**Architecture:** 前端逻辑按三层拆分：`desktop/src/lib/kanbanGuide.ts` 负责纯逻辑（`localStorage` 已读状态、Superpowers 核心技能检测、一键安装提示词与手动命令常量）；`desktop/src/components/KanbanGuideModal.tsx` 负责 3 步可视化弹窗（双轨理念 SVG、四列流转图、Superpowers 检测与安装卡片）；`ProjectKanban.tsx` 与 `App.tsx` 负责宿主接线（两处首次自动触发、随时重看按钮、改造 `newThread` 返回新建 `thread_id` 并通过 `send` 发送安装提示词）。文档层新增 `docs/kanban-guide.md` 并在 `README.md` / `docs/guide.md` 挂链接。

**Tech Stack:** React 19, TypeScript, Tailwind CSS (语义主题 token), Vitest + Testing Library (`jsdom`), Vite。

**Global Constraints:**
- 不新增或修改任何 Rust 后端代码与 RPC 协议，完全复用现有 `skill/list`、`thread/start`、`turn/start`。
- 「已看过看板引导」状态仅存于 `localStorage`（`yi-agent.kanban.guide.seen = "v1"`），读写失败静默降级不抛错。
- 一键安装 Superpowers 必须通过正常新建会话并发送指令给 agent 执行，不绕过权限审批，不后台静默执行 shell 命令。
- 不改变 `superpowers_kanban` dev-only 门控，不改动看板四列状态归属逻辑。
- `KanbanGuideModal` 所有色彩均使用项目语义 token（`bg-panel` / `bg-surface` / `bg-raised` / `border-line` / `border-line-strong` / `text-fg` / `text-fg-muted` / `text-fg-subtle` / `var(--trace-info)` / `var(--trace-success)` / `var(--trace-warning)`），确保深浅主题对比度正常。
- 所有前端测试命令在 `desktop/` 下运行：`npm test`（或单文件 `npx vitest run <file>`）、`npm run build`。

---

## File Structure

- Create: `desktop/src/lib/kanbanGuide.ts` — 已读状态读写、Superpowers 安装判定纯函数、一键安装 prompt 与手动安装命令常量。
- Create: `desktop/src/lib/kanbanGuide.test.ts` — 纯逻辑单元测试。
- Create: `desktop/src/components/KanbanGuideModal.tsx` — 3 步可视化引导弹窗组件。
- Create: `desktop/src/components/KanbanGuideModal.test.tsx` — 弹窗组件单元测试。
- Modify: `desktop/src/components/ProjectKanban.tsx` — 新增可选 `onOpenGuide?: () => void`，在顶栏与 `not_added` 空态增加入口。
- Modify: `desktop/src/components/ProjectKanban.test.tsx` — 增加重看入口单测。
- Modify: `desktop/src/App.tsx` — 接入 `kanbanGuideOpen` 状态、两处首次触发、`closeKanbanGuide`、`newThread` 返回 `Promise<string | null>`、`installSuperpowers` 与 `<KanbanGuideModal />` 渲染。
- Modify: `desktop/src/App.test.tsx` — 增加首次自动弹出、已读后不重弹、重看入口、一键安装新建会话并发送指令的集成测试。
- Create: `docs/kanban-guide.md` — 面向终端用户的中文看板使用手册（含 Mermaid 流程图、四列状态表、Superpowers 安装与 CLI 速查）。
- Modify: `README.md` — 在 superpowers 小节末尾补充看板使用指南链接。
- Modify: `docs/guide.md` — 新增「项目看板（Superpowers Kanban）」小节并链接到 `docs/kanban-guide.md`。

## 执行编排（并行安全）

文件互不重叠的任务并行；`App.tsx` 与 `App.test.tsx` 串行（同一文件、且 `App.tsx`
的类型检查依赖前序任务的产物）。

| 波次 | 任务 | 触及文件（互不重叠才可并行） |
|---|---|---|
| 1（并行） | Task 1 | `lib/kanbanGuide.ts` + test |
| 1（并行） | Task 2 | `components/KanbanGuideModal.tsx` + test |
| 1（并行） | Task 3 | `components/ProjectKanban.tsx` + test |
| 1（并行） | Task 6 | `docs/kanban-guide.md`、`README.md`、`docs/guide.md` |
| 2 | Task 4 | `App.tsx`（依赖 Task 1/2/3 的导出与 prop） |
| 3 | Task 5 | `App.test.tsx`（依赖 Task 4 的接线） |
| 4 | Task 7 | 无代码改动（全量验证） |

---

### Task 1: 纯逻辑模块 `desktop/src/lib/kanbanGuide.ts` + 单元测试

**Files:**
- Create: `desktop/src/lib/kanbanGuide.ts`
- Create: `desktop/src/lib/kanbanGuide.test.ts`

- [x] **Step 1: 编写失败的单元测试 `desktop/src/lib/kanbanGuide.test.ts`**

```ts
import { describe, expect, it } from "vitest";

import {
  KANBAN_GUIDE_STORAGE_KEY,
  KANBAN_GUIDE_VERSION,
  SUPERPOWERS_CORE_SKILLS,
  SUPERPOWERS_INSTALL_PROMPT,
  SUPERPOWERS_MANUAL_INSTALL_CMD,
  detectSuperpowersInstall,
  hasSeenKanbanGuide,
  markKanbanGuideSeen,
  type StorageLike,
} from "./kanbanGuide";
import type { SkillList } from "./skills";

function makeMemoryStorage(initial: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => {
      map.set(k, v);
    },
  };
}

function makeSkillList(groups: SkillList["groups"]): SkillList {
  return {
    groups,
    roots: { project: "/p/.yi-agent/skills", user: "/u/.yi-agent/skills", system: "/s" },
  };
}

describe("kanbanGuide storage", () => {
  it("未写入时返回 false，标记已读后返回 true", () => {
    const storage = makeMemoryStorage();
    expect(hasSeenKanbanGuide(storage)).toBe(false);
    markKanbanGuideSeen(storage);
    expect(storage.getItem(KANBAN_GUIDE_STORAGE_KEY)).toBe(KANBAN_GUIDE_VERSION);
    expect(hasSeenKanbanGuide(storage)).toBe(true);
  });

  it("版本号不匹配时视为未读", () => {
    const storage = makeMemoryStorage({ [KANBAN_GUIDE_STORAGE_KEY]: "v0" });
    expect(hasSeenKanbanGuide(storage)).toBe(false);
  });

  it("存储抛错时安全降级不崩溃", () => {
    const broken: StorageLike = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(hasSeenKanbanGuide(broken)).toBe(false);
    expect(() => markKanbanGuideSeen(broken)).not.toThrow();
  });
});

describe("detectSuperpowersInstall", () => {
  it("空列表判定为未安装", () => {
    const res = detectSuperpowersInstall(makeSkillList([]));
    expect(res.installed).toBe(false);
    expect(res.matchedSkills).toEqual([]);
    expect(res.missingSkills).toEqual([...SUPERPOWERS_CORE_SKILLS]);
  });

  it("命中 brainstorming 与 writing-plans 即判定已安装（跨 scope 也生效）", () => {
    const res = detectSuperpowersInstall(
      makeSkillList([
        {
          scope: "project",
          skills: [{ name: "brainstorming", description: "", path: "/p/b" }],
        },
        {
          scope: "user",
          skills: [
            { name: "writing-plans", description: "", path: "/u/w" },
            { name: "brainstorming", description: "", path: "/u/b" },
          ],
        },
      ]),
    );
    expect(res.installed).toBe(true);
    expect(res.matchedSkills).toEqual(["brainstorming", "writing-plans"]);
    expect(res.missingSkills).toEqual(["using-superpowers", "executing-plans"]);
  });

  it("缺少 brainstorming 或 writing-plans 时即使命中其他核心技能也判定未安装", () => {
    const res = detectSuperpowersInstall(
      makeSkillList([
        {
          scope: "user",
          skills: [
            { name: "using-superpowers", description: "", path: "/u/u" },
            { name: "executing-plans", description: "", path: "/u/e" },
          ],
        },
      ]),
    );
    expect(res.installed).toBe(false);
    expect(res.matchedSkills).toEqual(["using-superpowers", "executing-plans"]);
    expect(res.missingSkills).toEqual(["brainstorming", "writing-plans"]);
  });

  it("全部核心技能齐全时 missingSkills 为空", () => {
    const res = detectSuperpowersInstall(
      makeSkillList([
        {
          scope: "user",
          skills: SUPERPOWERS_CORE_SKILLS.map((name) => ({
            name,
            description: "",
            path: `/u/${name}`,
          })),
        },
      ]),
    );
    expect(res.installed).toBe(true);
    expect(res.matchedSkills).toEqual([...SUPERPOWERS_CORE_SKILLS]);
    expect(res.missingSkills).toEqual([]);
  });
});

describe("kanbanGuide constants", () => {
  it("安装 prompt 与手动命令包含 superpowers 仓库与目标目录", () => {
    expect(SUPERPOWERS_INSTALL_PROMPT).toContain("https://github.com/obra/superpowers.git");
    expect(SUPERPOWERS_INSTALL_PROMPT).toContain("~/.yi-agent/skills");
    expect(SUPERPOWERS_INSTALL_PROMPT).toContain("brainstorming");
    expect(SUPERPOWERS_INSTALL_PROMPT).toContain("writing-plans");
    expect(SUPERPOWERS_MANUAL_INSTALL_CMD).toContain("git clone --depth 1");
    expect(SUPERPOWERS_MANUAL_INSTALL_CMD).toContain("~/.yi-agent/skills/");
  });
});
```

- [x] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/kanbanGuide.test.ts`
Expected: FAIL，报错找不到 `./kanbanGuide`。

- [x] **Step 3: 实现 `desktop/src/lib/kanbanGuide.ts`**

```ts
import type { SkillList } from "./skills";

export const KANBAN_GUIDE_STORAGE_KEY = "yi-agent.kanban.guide.seen";
export const KANBAN_GUIDE_VERSION = "v1";

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function defaultStorage(): StorageLike | null {
  try {
    return typeof globalThis !== "undefined" && "localStorage" in globalThis
      ? globalThis.localStorage
      : null;
  } catch {
    return null;
  }
}

export function hasSeenKanbanGuide(storage?: StorageLike | null): boolean {
  const s = storage === undefined ? defaultStorage() : storage;
  if (!s) return false;
  try {
    return s.getItem(KANBAN_GUIDE_STORAGE_KEY) === KANBAN_GUIDE_VERSION;
  } catch {
    return false;
  }
}

export function markKanbanGuideSeen(storage?: StorageLike | null): void {
  const s = storage === undefined ? defaultStorage() : storage;
  if (!s) return;
  try {
    s.setItem(KANBAN_GUIDE_STORAGE_KEY, KANBAN_GUIDE_VERSION);
  } catch {
    // 隐私模式或配额受限时静默降级，不阻塞引导关闭。
  }
}

export const SUPERPOWERS_CORE_SKILLS = [
  "brainstorming",
  "writing-plans",
  "using-superpowers",
  "executing-plans",
] as const;

export interface SuperpowersStatus {
  installed: boolean;
  /** 在 project / user / system 任意 scope 中命中的核心 skill 名称（按 CORE 顺序去重） */
  matchedSkills: string[];
  /** 缺少的核心 skill 名称 */
  missingSkills: string[];
}

export function detectSuperpowersInstall(list: SkillList): SuperpowersStatus {
  const present = new Set<string>();
  for (const group of list.groups) {
    for (const skill of group.skills) {
      if (skill.name) present.add(skill.name);
    }
  }
  const matchedSkills: string[] = [];
  const missingSkills: string[] = [];
  for (const name of SUPERPOWERS_CORE_SKILLS) {
    if (present.has(name)) matchedSkills.push(name);
    else missingSkills.push(name);
  }
  const installed =
    matchedSkills.length >= 2 &&
    present.has("brainstorming") &&
    present.has("writing-plans");
  return { installed, matchedSkills, missingSkills };
}

export const SUPERPOWERS_MANUAL_INSTALL_CMD = [
  "git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers",
  "mkdir -p ~/.yi-agent/skills",
  "cp -r /tmp/superpowers/skills/* ~/.yi-agent/skills/",
  "rm -rf /tmp/superpowers",
].join("\n");

export const SUPERPOWERS_INSTALL_PROMPT = [
  "请帮我安装 Superpowers 技能集到 `~/.yi-agent/skills/`，步骤如下：",
  "1. 使用 `git clone --depth 1 https://github.com/obra/superpowers.git /tmp/superpowers-install` 克隆仓库（若临时目录已存在先清理）；",
  "2. 确保 `~/.yi-agent/skills` 目录存在，将 `/tmp/superpowers-install/skills/` 下的全部子目录复制到 `~/.yi-agent/skills/`；",
  "3. 清理 `/tmp/superpowers-install` 临时目录；",
  "4. 检查 `~/.yi-agent/skills/` 下已包含 `brainstorming` 和 `writing-plans`，向我简短汇报已安装的技能列表，并提醒下一轮对话即可生效。",
].join("\n");
```

- [x] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/kanbanGuide.test.ts`
Expected: PASS（全部用例通过）。

- [x] **Step 5: 提交 Task 1**

```bash
git add desktop/src/lib/kanbanGuide.ts desktop/src/lib/kanbanGuide.test.ts
git commit -m "feat(desktop): add kanban guide storage and superpowers detection logic"
```

---

### Task 2: 可视化引导弹窗 `desktop/src/components/KanbanGuideModal.tsx` + 单元测试

**Files:**
- Create: `desktop/src/components/KanbanGuideModal.tsx`
- Create: `desktop/src/components/KanbanGuideModal.test.tsx`

- [x] **Step 1: 编写失败的组件测试 `desktop/src/components/KanbanGuideModal.test.tsx`**

```tsx
/** @vitest-environment jsdom */
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { KanbanGuideModal } from "./KanbanGuideModal";

afterEach(() => {
  cleanup();
});

const emptySkills = {
  groups: [],
  roots: { project: "/p/.yi-agent/skills", user: "/u/.yi-agent/skills", system: "/s" },
};

const installedSkills = {
  groups: [
    {
      scope: "user",
      skills: [
        { name: "brainstorming", description: "", path: "/u/b" },
        { name: "writing-plans", description: "", path: "/u/w" },
        { name: "using-superpowers", description: "", path: "/u/u" },
      ],
    },
  ],
  roots: { project: "/p/.yi-agent/skills", user: "/u/.yi-agent/skills", system: "/s" },
};

describe("KanbanGuideModal", () => {
  it("open=false 时不渲染", () => {
    const call = vi.fn().mockResolvedValue(emptySkills);
    const { container } = render(
      <KanbanGuideModal
        open={false}
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={async () => {}}
      />,
    );
    expect(container.childNodes).toHaveLength(0);
    expect(call).not.toHaveBeenCalled();
  });

  it("支持 3 步切换（下一步/上一步/顶部 tab）与 Esc 关闭", async () => {
    const onClose = vi.fn();
    const call = vi.fn().mockResolvedValue(installedSkills);
    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={onClose}
        onInstallSuperpowers={async () => {}}
      />,
    );

    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(screen.getByText(/把「想清楚」和「写代码」拆开/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "下一步" }));
    expect(screen.getByText(/排队中/)).toBeTruthy();
    expect(screen.getByText(/待处理/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "下一步" }));
    expect(await screen.findByText(/Superpowers 已就绪/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "开始使用" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "上一步" }));
    expect(screen.getByText(/四列运转/)).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: /设计理念/ }));
    expect(screen.getByText(/把「想清楚」和「写代码」拆开/)).toBeTruthy();

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("未安装 Superpowers 时展示一键安装按钮，提交中禁用且失败内联报错", async () => {
    const call = vi.fn().mockResolvedValue(emptySkills);
    let rejectInstall!: (e: Error) => void;
    const onInstall = vi.fn(
      () =>
        new Promise<void>((_, reject) => {
          rejectInstall = reject;
        }),
    );

    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={onInstall}
      />,
    );

    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    expect(await screen.findByText(/尚未安装 Superpowers/)).toBeTruthy();

    const btn = screen.getByRole("button", { name: "一键安装 Superpowers" });
    fireEvent.click(btn);
    expect(onInstall).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "正在启动安装会话…" })).toHaveProperty(
      "disabled",
      true,
    );

    rejectInstall(new Error("连接已断开"));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByText(/连接已断开/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "一键安装 Superpowers" })).toHaveProperty(
      "disabled",
      false,
    );
  });

  it("skill/list 报错时仍可点击一键安装与展开手动命令", async () => {
    const call = vi.fn().mockRejectedValue(new Error("rpc failed"));
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    render(
      <KanbanGuideModal
        open
        project="/proj"
        skillsCall={call}
        onClose={() => {}}
        onInstallSuperpowers={async () => {}}
      />,
    );

    fireEvent.click(screen.getByRole("tab", { name: /准备与上手/ }));
    expect(await screen.findByText(/无法自动检测安装状态/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "一键安装 Superpowers" })).toBeTruthy();

    fireEvent.click(screen.getByText("手动安装命令"));
    fireEvent.click(screen.getByRole("button", { name: "复制命令" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(1));
    expect(await screen.findByText("已复制")).toBeTruthy();
  });
});
```

- [x] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/KanbanGuideModal.test.tsx`
Expected: FAIL，报错找不到 `./KanbanGuideModal`。

- [x] **Step 3: 实现 `desktop/src/components/KanbanGuideModal.tsx`**

实现要点（严格遵循 spec §3.3）：
- Props:
  ```ts
  export interface KanbanGuideModalProps {
    open: boolean;
    project?: string | null;
    skillsCall: SkillsCall;
    onClose: () => void;
    onInstallSuperpowers: () => Promise<void>;
  }
  ```
- 打开时复位 `step = 0`、`installError = null`、`installing = false`、`copied = false`，并调用 `listSkills(skillsCall as SkillsRpc, project ?? undefined)` 更新 `probe` 状态（`checking` / `ready` / `error`），用 `cancelled` 标志防止卸载或关闭后 setState。
- 键盘 `Escape` 监听关闭弹窗；遮罩层点击（仅 `e.target === e.currentTarget`）关闭弹窗。
- 顶栏标题「认识项目看板」+ 右上角关闭按钮（`aria-label="关闭"`）。
- 3 个步骤 tab（`role="tablist"` / `role="tab"`，`aria-selected`）：
  - `1. 设计理念`
  - `2. 四列运转`
  - `3. 准备与上手`
- 第 1 步：主旨副标题「把「想清楚」和「写代码」拆开」+ 响应式内联双轨 SVG 流程图（上轨「你和 AI 对齐（前台对话）」4 节点 → 虚线入队交接箭头 → 下轨「看板自动推进（后台隔离）」3 节点，使用 `currentColor`、`var(--trace-info)`、`var(--trace-success)`、`var(--trace-warning)`）+ 三张核心价值卡片。
- 第 2 步：图例色点 + 4 列迷你看板示意（排队中 / 进行中 / 待处理高亮边框 / 已完成）+ 底部提示条（点卡片进对话）。
- 第 3 步：Superpowers 检测卡片（`checking` / `installed` / `missing` / `error` 四态、主按钮「一键安装 Superpowers」/ 次要按钮「重新安装 / 更新」、提交中禁用「正在启动安装会话…」、失败内联 `role="alert"` 报错）+ `<details>` 手动安装命令与复制按钮 + 三步快速上手清单。
- 底部操作栏：左侧 `${step + 1} / 3`，右侧「上一步」（`step > 0`）+「下一步」（`step < 2`）或「开始使用」（`step === 2`，触发 `onClose`）。

- [x] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/KanbanGuideModal.test.tsx`
Expected: PASS。

- [x] **Step 5: 提交 Task 2**

```bash
git add desktop/src/components/KanbanGuideModal.tsx desktop/src/components/KanbanGuideModal.test.tsx
git commit -m "feat(desktop): add 3-step visual KanbanGuideModal component"
```

---

### Task 3: `ProjectKanban.tsx` 增加重看入口 `onOpenGuide` + 测试

**Files:**
- Modify: `desktop/src/components/ProjectKanban.tsx`
- Modify: `desktop/src/components/ProjectKanban.test.tsx`

- [x] **Step 1: 在 `desktop/src/components/ProjectKanban.test.tsx` 追加失败测试**

在 `describe("ProjectKanban", ...)` 末尾追加：
```tsx
  it("传入 onOpenGuide 时在顶栏显示「使用说明」按钮并触发回调", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const onOpenGuide = vi.fn();
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onOpenGuide={onOpenGuide}
      />,
    );
    await waitFor(() => expect(call).toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: "使用说明" }));
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });

  it("not_added 空态且传入 onOpenGuide 时提供「查看看板使用说明」按钮", async () => {
    const call = callWith({
      state: "unavailable",
      reason: "not_added",
      detail: "not registered",
    });
    const onOpenGuide = vi.fn();
    render(
      <ProjectKanban
        enabled
        project="/proj/a"
        call={call}
        onOpenGuide={onOpenGuide}
      />,
    );
    const btn = await screen.findByRole("button", { name: "查看看板使用说明" });
    fireEvent.click(btn);
    expect(onOpenGuide).toHaveBeenCalledTimes(1);
  });
```

- [x] **Step 2: 运行测试确认新用例失败**

Run: `cd desktop && npx vitest run src/components/ProjectKanban.test.tsx`
Expected: 新加 2 个用例 FAIL，旧用例 PASS。

- [x] **Step 3: 修改 `desktop/src/components/ProjectKanban.tsx`**

1. 在 `ProjectKanban` props 中新增可选 `onOpenGuide?: () => void;`。
2. 在顶栏右侧（`<span>{cards.length} 张卡</span>` 旁），当 `onOpenGuide` 存在时渲染：
   ```tsx
   {onOpenGuide && (
     <button
       type="button"
       onClick={onOpenGuide}
       className="rounded px-1.5 py-0.5 text-xs text-fg-muted hover:bg-raised hover:text-fg"
     >
       使用说明
     </button>
   )}
   ```
3. 在 `reason === "not_added"` 分支内，文案下方增加：
   ```tsx
   {onOpenGuide && (
     <button
       type="button"
       onClick={onOpenGuide}
       className="mt-2 rounded border border-line px-2 py-1 text-xs text-fg hover:bg-raised"
     >
       查看看板使用说明
     </button>
   )}
   ```

- [x] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/ProjectKanban.test.tsx`
Expected: PASS。

- [x] **Step 5: 提交 Task 3**

```bash
git add desktop/src/components/ProjectKanban.tsx desktop/src/components/ProjectKanban.test.tsx
git commit -m "feat(desktop): add guide entry buttons to ProjectKanban header and empty state"
```

---

### Task 4: `App.tsx` 宿主接线（首次自动弹出 + 重看 + 一键安装，仅代码）

> **执行顺序约束（并行安全）：** 本任务只改 `desktop/src/App.tsx`，**不要**改
> `desktop/src/App.test.tsx`。集成测试在 Task 5 单独进行，两任务串行，避免同一
> 文件在并行 worktree 里各改一半。

**Files:**
- Modify: `desktop/src/App.tsx`

- [x] **Step 1: 落接线实现**

按下面 Step 4 的 9 条改动实现。实现完只需确认 `cd desktop && npx tsc --noEmit`
（或 `npm run build` 前的 `tsc`）通过；集成测试由 Task 5 编写。

- [x] **Step 2: 提交 Task 4**

```bash
git add desktop/src/App.tsx
git commit -m "feat(desktop): wire KanbanGuideModal first-run triggers and one-click superpowers install"
```

---

## Task 4 实现细节（9 条改动）

**改动清单：**

1. 导入 `KanbanGuideModal` 与 `hasSeenKanbanGuide`、`markKanbanGuideSeen`、`SUPERPOWERS_INSTALL_PROMPT`。
2. 在看板状态区新增：
   ```ts
   const [kanbanGuideOpen, setKanbanGuideOpen] = useState(false);
   const closeKanbanGuide = useCallback(() => {
     markKanbanGuideSeen();
     setKanbanGuideOpen(false);
   }, []);
   ```
3. 修改 `addKanban(cwd: string)`：在 `await c.request("kanban/add", { project: cwd }); await refreshKanbanAdded();` 成功之后：
   ```ts
   if (!hasSeenKanbanGuide()) {
     setKanbanProject(cwd);
     setKanbanGuideOpen(true);
   }
   ```
4. 修改传给侧栏的 `onOpenKanban`：
   ```ts
   onOpenKanban={(cwd: string) => {
     setKanbanProject(cwd);
     if (!hasSeenKanbanGuide()) {
       setKanbanGuideOpen(true);
     }
   }}
   ```
5. 修改 `newThread` 签名为 `const newThread = async (cwd?: string): Promise<string | null> => { ... }`：
   - `if (!c) return null;`
   - 成功路径末尾 `return t.thread_id;`
   - `catch` 分支内保持 `setCurrentError(formatError(e)); force((v) => v + 1); return null;`
   （核对所有现有 `newThread` 调用点：均忽略返回值或 `void newThread(...)`，完全向后兼容。）
6. 核对 `send` 逻辑：
   - `send` 开头读取 `const id = store.currentId;`；
   - `newThread` 中同步执行了 `store.select(t.thread_id)`，因此 `await newThread(project)` 返回非空 `threadId` 时 `store.currentId` 已同步指向 `threadId`；
   - 为防极端竞态（如异步 `refreshThreads()` 期间用户切了会话），给 `send` 增加可选第二参数 `threadIdOverride?: string`（`const id = threadIdOverride ?? store.currentId;`），不改变单参数调用行为。
7. 新增 `installSuperpowers`：
   ```ts
   const installSuperpowers = async () => {
     const targetProject = kanbanProject ?? current?.info?.cwd ?? undefined;
     const threadId = await newThread(targetProject);
     if (!threadId) {
       throw new Error("无法创建安装会话，请检查连接后重试");
     }
     markKanbanGuideSeen();
     setKanbanGuideOpen(false);
     const sent = await send(SUPERPOWERS_INSTALL_PROMPT, threadId);
     if (!sent) {
       setCurrentError("已创建安装会话，但发送安装指令失败，请稍后重试");
       force((v) => v + 1);
     }
   };
   ```
8. 给 `<ProjectKanban ... />` 传入 `onOpenGuide={() => setKanbanGuideOpen(true)}`。
9. 在 `App` 返回的 JSX 底部（与其它顶层 Modal 并列）挂载：
   ```tsx
   <KanbanGuideModal
     open={kanbanGuideOpen}
     project={kanbanProject ?? current?.info?.cwd ?? null}
     skillsCall={skillsCall}
     onClose={closeKanbanGuide}
     onInstallSuperpowers={installSuperpowers}
   />
   ```


补充说明（实现时必须对齐的既有事实）：
- `skillsCall` 已存在于 `App.tsx`（`useCallback`，空依赖，签名 `SkillsCall`），直接复用，不要新建。
- `kanbanProject` 与 `current` 都在作用域内；`current` 是当前会话视图对象（取 `current?.info?.cwd`）。
- `send` 现在签名为 `const send = async (text: string): Promise<boolean>`，第二参数 `threadIdOverride` 为纯增量。
- `newThread` 的五处既有调用点（`onBrowse` / `onNew` / 其它 `void newThread(...)`）忽略返回值即可，不要改它们的语义。
- `<ProjectKanban />` 在 `kanbanProject !== null` 分支内渲染；`onOpenGuide` 传 `() => setKanbanGuideOpen(true)`。
- 顶层 Modal 会与 `SettingsDialog` 等并列放在 `App` 返回 JSX 的末尾，`KanbanGuideModal` 同样放那里。
- 注释风格：本仓中文注释解释「为什么」，新增代码要带同样的注释密度，尤其两处首次触发与 `threadIdOverride` 的竞态理由。

---

### Task 5: `App.test.tsx` 集成测试（首次自动弹出 + 重看 + 一键安装）

> **前置：** Task 4 已完成并合入当前分支（`App.tsx` 已有 `kanbanGuideOpen` /
> `onOpenGuide` / `installSuperpowers`）。本任务**只改** `desktop/src/App.test.tsx`。

**Files:**
- Modify: `desktop/src/App.test.tsx`

既有事实（实现前请自行 `grep` 复核）：
- 全局 `beforeEach` 已 `localStorage.clear()`（`App.test.tsx` 约 729 行），因此不必在每个用例里手清 `KANBAN_GUIDE_STORAGE_KEY`；但**同一用例内**要「模拟未读 → 已读」的状态变化时，仍需显式 `localStorage.removeItem(KANBAN_GUIDE_STORAGE_KEY)`。
- `kanban/add` 默认在 `state.dataSources` 里没有应答即为成功（返回 `undefined` 也可）；失败用 `state.dataSources["kanban/add"] = () => { throw new Error("boom"); }`。
- `thread/start` 默认应答是 `{ thread_id: \`new-${this.requests.length}\`, cwd: "/w", model: "m", permission_mode: "normal" }`。**一键安装断言 `cwd: "/proj"` 时，必须用 `state.dataSources["thread/start"]` 覆盖成回 `cwd: "/proj"` 的应答**，否则默认 `"/w"` 会与断言语义不符（断言应校验请求参数 `params.cwd === "/proj"`，而不是只校验回包）。
- `skill/list` 默认没有应答（返回 `undefined`），`listSkills` 会退化成空列表 ⇒ `KanbanGuideModal` 走 `missing` 分支。写「一键安装」用例时显式 `state.dataSources["skill/list"] = () => ({ groups: [], roots: { project: "/p", user: "/u", system: "/s" } })` 更稳。
- 打开看板的入口是侧栏常驻行 `document.querySelector('[data-kanban-row="/proj"]')`；需要 `state.kanbanFlagEnabled = true` 与 `state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] })` 与 `state.dataSources["kanban/board"] = () => ({ state: "ok", board: { cards: [] } })`。
- 「添加看板」入口是右键分组头菜单：`openGroupMenu("/proj")` + `screen.getByText("添加看板")`（参考同 `describe` 里既有用例）。
- 发送断言看 `clients[0].requests`：`{ method: "thread/start", params }` 与 `{ method: "turn/start", params }`。`turn/start` 的 `params` 结构请按 `send` 实际构造方式断言 `thread_id` 与消息正文（正文在 `send` 里拼进 `turn/start` 的入参，请读一遍 `send` 确认字段名，例如 `input` / `text`）。

- [x] **Step 1: 追加 4 个集成测试**

1. `首次点「添加看板」成功后自动打开项目看板并弹出新手引导`：
   - 清理 `KANBAN_GUIDE_STORAGE_KEY`；
   - 点「添加看板」→ `kanban/add` 成功 → 出现 `role="dialog"` 且含「认识项目看板」；
   - 关闭引导（点「关闭」或「开始使用」）后再次点击项目看板行 `[data-kanban-row="/proj"]`，不再自动弹出 `role="dialog"`。
2. `首次打开已添加项目的看板时自动弹出新手引导，关闭后可从顶栏「使用说明」重看`：
   - 清理 `KANBAN_GUIDE_STORAGE_KEY`；
   - 点击 `[data-kanban-row="/proj"]` → 自动出现「认识项目看板」弹窗；
   - 点「关闭」按钮 → 弹窗消失；
   - 点「使用说明」按钮 → 弹窗重新出现，且 `localStorage` 里的 key 已是 `v1`。
3. `添加看板失败时不弹出新手引导`：
   - `state.dataSources["kanban/add"]` 抛错；
   - 点「添加看板」→ 不出现 `role="dialog"`。
4. `在引导第 3 步点「一键安装 Superpowers」会新建会话并发送安装指令`：
   - mock `skill/list` 返回空列表；
   - 打开引导 → 切到「准备与上手」→ 点击「一键安装 Superpowers」；
   - 断言弹窗关闭、看板退出（`关闭看板` 按钮消失 / `项目卡` 消失）、发出了 `thread/start`（`params.cwd === "/proj"`）与 `turn/start`（`params.thread_id` 等于新会话 ID，正文包含 `SUPERPOWERS_INSTALL_PROMPT` 的关键片段如 `https://github.com/obra/superpowers.git`）。

- [x] **Step 2: 运行新增集成测试确认通过**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "新手引导|一键安装 Superpowers"`
Expected: PASS。

- [x] **Step 3: 运行整个 `App.test.tsx` 确认无回归**

Run: `cd desktop && npx vitest run src/App.test.tsx`
Expected: PASS（新增 4 条与全部既有用例均通过）。

- [x] **Step 4: 提交 Task 5**

```bash
git add desktop/src/App.test.tsx
git commit -m "test(desktop): cover kanban guide first-run, replay entry and one-click install"
```

---

### Task 6: 新增用户文档 `docs/kanban-guide.md` 并联动 `README.md` 与 `docs/guide.md`

**Files:**
- Create: `docs/kanban-guide.md`
- Modify: `README.md`
- Modify: `docs/guide.md`

- [x] **Step 1: 编写 `docs/kanban-guide.md`**

按 spec §3.4.1 编写完整面向用户的中文文档，包含：
1. 什么是项目看板 & 设计理念（含 Mermaid 双轨流程图：`graph LR` 展示前台对话对齐 spec/plan → 入队交接 → 后台独立 worktree 编码/验证 → 串行合并队列 → `main`）。
2. 前置条件：安装 Superpowers（方式一：桌面端看板引导里点击「一键安装 Superpowers」；方式二：终端手动命令，与 `README.md` 一致）。
3. 快速上手（4 步：添加看板 → 对话产出 spec & plan 并说「加到看板」/「先记着」→ 看四列进度与点卡片进会话 → 点「合并」加入串行合并队列与排位/取消）。
4. 状态与异常说明：
   - 四列（排队中 / 进行中 / 待处理 / 已完成）与 9 种卡片状态对照表；
   - 「合并待确认」解锁说明（重启或中断后人工确认解锁）；
   - 「移除看板」与「全局开关暂停」的区别（数据均保留在 `<项目>/.yi-agent/superpowers-kanban/`）。
5. 常用对话口令与 CLI 速查表（`superpowers-kanban add` / `list` / `pre-queue` / `promote` / `merge` / `settle` 等）。

写作要求：
- 先用 `sed -n '1,60p' desktop/src/lib/kanbanColumns.ts` 读四列与状态映射的真实定义，9 种状态的名称必须与代码一致（不要凭印象写）。
- CLI 速查表的子命令名必须是 `superpowers-kanban` 真实存在的：`add` / `add-prequeued` / `promote` / `merge-request` / `merge-finish` / `merge-cancel` / `done` / `list` / `on` / `off` / `archive`。计划里旧写法 `pre-queue` / `merge` / `settle` 是口语别名，**表格里要写真实命令名**，口语别名可放在「你可以直接对 AI 说」一栏。
- 面向终端用户，不写内部实现细节（RPC 名、文件函数名）；章节结构与 spec §3.4.1 一致。

- [x] **Step 2: 更新 `README.md` 与 `docs/guide.md`**

- `README.md`：在「配合 superpowers 使用」小节末尾增加一行：
  `装好 superpowers 后，可以配合项目看板把 spec + plan 交给后台自动开发与串行合入，详见 [看板使用指南](docs/kanban-guide.md)。`
- `docs/guide.md`：新增「## 项目看板（Superpowers Kanban）」小节，简述核心工作流、Superpowers 前置依赖与桌面端引导入口，链接到 `[看板使用指南](kanban-guide.md)`。放在「远程连接（实验性）」之前或之后均可，保持与相邻小节同级（`##`）。

- [x] **Step 3: 提交 Task 6**

```bash
git add docs/kanban-guide.md README.md docs/guide.md
git commit -m "docs: add kanban user guide and link from README and guide"
```

---

### Task 7: 全量前端验证与视觉自检

**Files:**
- No code changes unless verification reveals an issue.

- [x] **Step 1: 运行桌面端全量单元测试**

Run: `cd desktop && npm test`
Expected: 全部测试文件 PASS。

- [x] **Step 2: 运行桌面端 TypeScript 检查与生产构建**

Run: `cd desktop && npm run build`
Expected: `tsc && vite build` 退出码 0，无类型或打包错误。

- [x] **Step 3: 视觉自检（`ui-screenshot`）**

弹窗是固定宽度组件（`max-w-[40rem]`），fixture 见 `.yi-agent/skills/ui-screenshot/SKILL.md`。
若该 skill 没有现成 fixture 覆盖 `KanbanGuideModal`，**不要**临时造页面，改为在报告中说明「无 fixture，视觉自检由人工在桌面端验收」，并在实现里核对所有颜色只用语义 token（`grep -n "bg-\[#\|text-\[#\|border-\[#\|#[0-9a-f]\{6\}" desktop/src/components/KanbanGuideModal.tsx` 应为空）。

- [x] **Step 4: 检查 git 状态与变更范围**

Run: `git status -sb && git diff --stat main...HEAD`
Expected: 仅包含本计划列出的前端与文档文件，无多余调试产物，无任何 Rust / 协议文件改动。

- [x] **Step 5: 同步项目进度记录（如适用）**

`docs/project-management/desktop.md` 若有看板引导相关条目，按完成情况打 `[x]`；无对应条目则不改（不要凭空新增）。此步不单独提交，随 Task 7 的验证结论一起提交或直接并入上一次 commit。
