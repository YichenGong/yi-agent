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
} from "./kanbanGuide";
import type { ReadWriteStorage } from "./remoteConfig";
import type { SkillList } from "./skills";

function makeMemoryStorage(initial: Record<string, string> = {}): ReadWriteStorage {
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
    const broken: ReadWriteStorage = {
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
