/**
 * 静态守卫：界面代码里不许再出现硬编码中文。
 *
 * 为什么需要这条：i18n 是**逐文件迁移**的，`tsc` 对此完全没有约束——漏掉一句
 * 「确定」照样编译通过，只有切到英文界面时才会突兀地冒出中文。人工 review 也
 * 靠不住：一个文件几百行，混在注释里的中文比字符串还多，肉眼扫不出漏掉的那一句。
 *
 * 判据刻意保守，只抓「确定是界面文案」的情形：
 * - 先剥掉注释（注释里中文是允许的，而且很多——本仓库注释就是中文写的）；
 * - 再找剩余代码里的汉字；
 * - 白名单只放**母语自称**（endonym）：`简体中文` / `English` 在两种界面语言下
 *   都必须原样显示，翻译了用户反而找不到自己的语言。
 *
 * 抓不到的东西（刻意的）：运行时从字典里拼出来的字符串、后端下发的原始文案、
 * 测试文件本身。
 */
import { describe, expect, it } from "vitest";

/*
 * 扫描范围：`src/components/` 与 `src/ui/` 整棵树，外加三个顶层界面文件
 * （`App.tsx` / `RemoteSettings.tsx` / `island.tsx`）。
 *
 * `lib/` 是纯逻辑，Task 4 已单独迁移并有自己的测试；`hooks/` 里的中文基本只出现在
 * 注释里，扫进来只会制造噪声。
 */

/**
 * 允许原样出现的汉字串（母语自称）。
 *
 * 语言选择器上的「简体中文」必须保持中文写法：英文界面下若译成
 * "Simplified Chinese"，中文用户反而认不出来。`SettingsGeneralTab.tsx` 是唯一
 * 该持有它的地方，别处一律不算白名单。
 */
const ENDONYM_ALLOWLIST: Array<{ text: string; onlyIn: string }> = [
  { text: "简体中文", onlyIn: "src/components/SettingsGeneralTab.tsx" },
];

const HAN = /[\u4e00-\u9fff]/;

/**
 * 去掉注释，保留行号。
 *
 * 逐字符扫描而不是正则替换：`//` 可能出现在字符串里（`"https://..."`），正则会把
 * 它当成注释起点，把后面整行错算成注释——那会**漏报**真正的硬编码文案。写成
 * 状态机就只认真正的注释。
 *
 * 三态栈：`code` / `block-comment` / `string` / `template`。模板字面量里的
 * `${...}` 会回到代码态（表达式里可能有字符串、可能跨行），`}` 再退出表达式，
 * 否则一个跨行的 `` `${a}\n...` `` 会让后半个文件被整段当成字符串，白白漏报。
 */
export function stripComments(source: string): string[] {
  const lines = source.split("\n");
  const out: string[] = [];

  type Mode = "code" | "block" | "template";
  let mode: Mode = "code";
  /** 代码态下正在解析的字符串引号；`null` 表示不在字符串里。 */
  let quote: string | null = null;
  /** 模板 `${` 表达式嵌套深度；0 表示在模板文本里。 */
  let templateExprDepth = 0;

  for (const line of lines) {
    let kept = "";
    let i = 0;
    while (i < line.length) {
      const ch = line[i];
      const next = line[i + 1];

      if (mode === "block") {
        if (ch === "*" && next === "/") {
          mode = "code";
          i += 2;
        } else {
          i += 1;
        }
        continue;
      }

      if (quote !== null) {
        kept += ch;
        if (ch === "\\") {
          kept += line[i + 1] ?? "";
          i += 2;
          continue;
        }
        if (ch === quote) {
          quote = null;
          i += 1;
          // 字符串在代码态里结束；下面继续按代码态扫描本行剩余部分。
        } else {
          i += 1;
        }
        continue;
      }

      if (mode === "template") {
        if (templateExprDepth === 0) {
          // 模板文本：原样保留（其中可能有中文，正是我们要抓的）。
          kept += ch;
          if (ch === "\\") {
            kept += line[i + 1] ?? "";
            i += 2;
            continue;
          }
          if (ch === "`") {
            mode = "code";
            i += 1;
            continue;
          }
          if (ch === "$" && line[i + 1] === "{") {
            kept += "{";
            templateExprDepth = 1;
            i += 2;
            continue;
          }
          i += 1;
          continue;
        }
        // 模板表达式内部：按代码态处理，但记录花括号深度。
        if (ch === "{") templateExprDepth += 1;
        if (ch === "}") {
          templateExprDepth -= 1;
          kept += ch;
          i += 1;
          continue;
        }
      }

      // —— 代码态（含模板表达式内部）——
      if (ch === "/" && next === "*") {
        mode = "block";
        i += 2;
        continue;
      }
      if (ch === "/" && next === "/") {
        break;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        kept += ch;
        i += 1;
        continue;
      }
      if (ch === "`") {
        mode = "template";
        templateExprDepth = 0;
        kept += ch;
        i += 1;
        continue;
      }
      kept += ch;
      i += 1;
    }
    out.push(kept);
  }
  return out;
}

/** 返回 `[{line, text}]`：该文件在剥离注释后仍含汉字的行。 */
export function findHardcodedChinese(
  relPath: string,
  source: string,
): Array<{ line: number; text: string }> {
  const allow = ENDONYM_ALLOWLIST.filter((entry) => entry.onlyIn === relPath).map(
    (entry) => entry.text,
  );
  const hits: Array<{ line: number; text: string }> = [];
  stripComments(source).forEach((line, index) => {
    let remaining = line;
    for (const allowed of allow) remaining = remaining.split(allowed).join("");
    if (HAN.test(remaining)) {
      hits.push({ line: index + 1, text: line.trim() });
    }
  });
  return hits;
}

describe("i18n coverage guard", () => {
  it("contains no hardcoded Chinese in UI sources outside the endonym allowlist", () => {
    // 用 Vite 的 `import.meta.glob` 而不是 `node:fs`：测试跑在 jsdom 环境下，
    // `fs` 相对路径会跟着 cwd 漂移；glob 由打包器静态解析，路径与仓库结构绑定。
    const modules = import.meta.glob<string>(
      // 必须写成字面量：Vite 在构建期静态解析这个调用，`...map()` 会让它解析失败。
      [
        "/src/components/**/*.{ts,tsx}",
        "/src/ui/**/*.{ts,tsx}",
        "/src/App.tsx",
        "/src/RemoteSettings.tsx",
        "/src/island.tsx",
      ],
      { query: "?raw", import: "default", eager: true },
    );

    const offenders: string[] = [];
    for (const [absPath, source] of Object.entries(modules)) {
      // `/src/components/Foo.tsx` → `src/components/Foo.tsx`
      const relPath = absPath.replace(/^\//, "");
      // 测试文件自己就写着中文断言，不是界面文案；字典文件是中文的**存放地**。
      if (/\.test\.(ts|tsx)$/.test(relPath)) continue;
      if (relPath.startsWith("src/lib/i18n/messages/")) continue;
      for (const hit of findHardcodedChinese(relPath, source)) {
        offenders.push(`desktop/${relPath}:${hit.line}  ${hit.text}`);
      }
    }

    expect(
      offenders,
      offenders.length === 0
        ? ""
        : `硬编码中文（请改成 t("...") 并在对应字典模块里补中英两条）：\n${offenders.join("\n")}`,
    ).toEqual([]);
  });
});
