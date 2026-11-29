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
