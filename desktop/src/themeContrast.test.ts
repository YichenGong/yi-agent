/** @vitest-environment node */
import { describe, expect, it } from "vitest";
// @ts-ignore -- node 内置模块;本包不依赖 @types/node
import { readFileSync, readdirSync } from "node:fs";

/**
 * 语义 token 的可读性门禁。
 *
 * 为什么需要这条测试：chrome 验收脚本能测真实合成背景下的对比度，但它跑在
 * `npm run test:browser:subagent-trace` 里，不是每次 `just desktop-check` 都执行。
 * 曾经 `--fg-faint` 在浅色主题压到 `--raised` 上只有 4.23:1 却通过了全量单测——
 * 因为没有任何单测读过 CSS。这里直接把「文字对**最差**底色 >= 4.5:1」钉死。
 *
 * 测的是最差底色而不是某个具体底色：token 的用处跨越 surface/panel/raised，
 * 只对上其中一层达标没有意义。
 */

const dir = String((import.meta as unknown as { dirname: string }).dirname);

const read = (file: string) =>
  readFileSync(`${dir}/${file}`, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

/** 从某段选择器块里取出全部 `--name: #rrggbb;`。 */
function tokens(block: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const match of block.matchAll(/(--[a-z-]+):\s*(#[0-9a-f]{6})\s*;/g)) {
    out[match[1]] = match[2];
  }
  return out;
}

function blockAfter(source: string, selector: string): string {
  const start = source.indexOf(selector);
  expect(start, `missing selector ${selector}`).toBeGreaterThanOrEqual(0);
  const open = source.indexOf("{", start);
  const close = source.indexOf("}", open);
  return source.slice(open + 1, close);
}

function channel(value: number): number {
  const c = value / 255;
  return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
}

function luminance(hex: string): number {
  const raw = hex.replace("#", "");
  const [r, g, b] = [0, 2, 4].map((i) => parseInt(raw.slice(i, i + 2), 16));
  return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
}

function contrast(foreground: string, background: string): number {
  const [a, b] = [luminance(foreground), luminance(background)];
  const [hi, lo] = [Math.max(a, b), Math.min(a, b)];
  return (hi + 0.05) / (lo + 0.05);
}

const css = read("index.css");
const dark = tokens(blockAfter(css, ":root {"));
const light = tokens(blockAfter(css, '[data-theme="light"]'));

const themes = [
  { name: "dark", tokens: dark },
  { name: "light", tokens: light },
];

/** 每套主题里所有可能承载正文的底色。 */
const BACKGROUNDS = ["--surface", "--panel", "--panel-top", "--raised", "--accent-soft", "--accent-soft-hover"];

/** 会以文字形式出现在这些小字号位置的 token。 */
const FOREGROUNDS = ["--fg", "--fg-muted", "--fg-subtle", "--fg-faint"];

const FLOOR = 4.5;

describe("semantic text contrast", () => {
  for (const theme of themes) {
    describe(theme.name, () => {
      it("defines every token the panel reads", () => {
        for (const name of [...BACKGROUNDS, ...FOREGROUNDS]) {
          expect(theme.tokens[name], `${theme.name} is missing ${name}`).toMatch(/^#[0-9a-f]{6}$/);
        }
      });

      for (const fg of FOREGROUNDS) {
        it(`${fg} reaches ${FLOOR}:1 on every background`, () => {
          for (const bg of BACKGROUNDS) {
            const value = contrast(theme.tokens[fg], theme.tokens[bg]);
            expect(
              value,
              `${theme.name} ${fg}=${theme.tokens[fg]} on ${bg}=${theme.tokens[bg]}`,
            ).toBeGreaterThanOrEqual(FLOOR);
          }
        });
      }

      it("keeps a visible hierarchy between the muted steps", () => {
        // 全部提到同一个亮度就没有层级了：读者无法从明暗区分主次。
        //
        // 极性随主题翻转：深色主题里「更淡」= 更亮，浅色主题里「更淡」= 更暗，
        // 所以先按 --fg 相对 --surface 的方向定极性，再要求逐档单调。
        const steps = ["--fg", "--fg-muted", "--fg-subtle", "--fg-faint"].map((name) =>
          luminance(theme.tokens[name]),
        );
        const darkerIsWeaker =
          luminance(theme.tokens["--fg"]) < luminance(theme.tokens["--surface"]);
        for (let i = 1; i < steps.length; i += 1) {
          const moved = darkerIsWeaker ? steps[i] > steps[i - 1] : steps[i] < steps[i - 1];
          expect(
            moved,
            `${theme.name} step ${i} does not continue the hierarchy`,
          ).toBe(true);
        }
      });
    });
  }
});

describe("inference & composer pill semantic contrast", () => {
  for (const theme of themes) {
    it(`${theme.name}: --inference-accent reaches ${FLOOR}:1 on --surface and --panel`, () => {
      const accent = theme.tokens["--inference-accent"];
      expect(accent, `${theme.name} missing --inference-accent`).toMatch(/^#[0-9a-f]{6}$/);
      for (const bg of ["--surface", "--panel"]) {
        expect(
          contrast(accent, theme.tokens[bg]),
          `${theme.name} --inference-accent=${accent} on ${bg}=${theme.tokens[bg]}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    });

    it(`${theme.name}: defines --inference-prefill and --inference-tool hex tokens`, () => {
      expect(theme.tokens["--inference-prefill"]).toMatch(/^#[0-9a-f]{6}$/);
      expect(theme.tokens["--inference-tool"]).toMatch(/^#[0-9a-f]{6}$/);
    });
  }

  it("light: YOLO pill foreground/background reaches 4.5:1", () => {
    expect(contrast(light["--yolo-fg"], light["--yolo-bg"])).toBeGreaterThanOrEqual(FLOOR);
  });

  for (const theme of themes) {
    it(`${theme.name}: Stop icon button reaches ${FLOOR}:1 on bg, hover, and --surface`, () => {
      const bg = theme.tokens["--stop-bg"];
      const hover = theme.tokens["--stop-hover"];
      const fg = theme.tokens["--stop-fg"];
      expect(bg, `${theme.name} missing --stop-bg`).toMatch(/^#[0-9a-f]{6}$/);
      expect(hover, `${theme.name} missing --stop-hover`).toMatch(/^#[0-9a-f]{6}$/);
      expect(fg, `${theme.name} missing --stop-fg`).toMatch(/^#[0-9a-f]{6}$/);
      expect(contrast(fg, bg)).toBeGreaterThanOrEqual(FLOOR);
      expect(contrast(fg, hover)).toBeGreaterThanOrEqual(FLOOR);
      expect(contrast(bg, theme.tokens["--surface"])).toBeGreaterThanOrEqual(FLOOR);
    });
  }
});

describe("attachment badge contrast", () => {
  const BADGE_TOKENS = [
    "--attach-badge-pdf",
    "--attach-badge-doc",
    "--attach-badge-sheet",
    "--attach-badge-web",
    "--attach-badge-text",
  ];

  for (const theme of themes) {
    it(`${theme.name}: attachment badge tokens are 6-digit hex and keep white text legible (>= 3:1)`, () => {
      for (const token of BADGE_TOKENS) {
        const bg = theme.tokens[token];
        expect(bg, `${theme.name} missing ${token}`).toMatch(/^#[0-9a-f]{6}$/);
        // Bold uppercase 10px badge with white ink: enforce >= 3:1 minimum legibility
        // (PDF/DOC/SHEET/TEXT reach >= 4.5:1 in light mode).
        expect(
          contrast("#ffffff", bg),
          `${theme.name} #ffffff on ${token}=${bg}`,
        ).toBeGreaterThanOrEqual(3);
      }
    });
  }
});

describe("incoming session bubble semantic contrast", () => {
  const INCOMING_TOKENS = [
    "--incoming-peer-bg",
    "--incoming-peer-border",
    "--incoming-peer-accent",
    "--incoming-peer-chip-bg",
    "--incoming-lead-bg",
    "--incoming-lead-border",
    "--incoming-lead-accent",
    "--incoming-lead-chip-bg",
  ];

  for (const theme of themes) {
    it(`${theme.name}: incoming bubble tokens are 6-digit hex and reach ${FLOOR}:1 text contrast`, () => {
      for (const token of INCOMING_TOKENS) {
        expect(theme.tokens[token], `${theme.name} missing ${token}`).toMatch(/^#[0-9a-f]{6}$/);
      }
      expect(
        contrast(theme.tokens["--fg"], theme.tokens["--incoming-peer-bg"]),
        `${theme.name} --fg on --incoming-peer-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--fg"], theme.tokens["--incoming-lead-bg"]),
        `${theme.name} --fg on --incoming-lead-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--incoming-peer-accent"], theme.tokens["--incoming-peer-bg"]),
        `${theme.name} --incoming-peer-accent on --incoming-peer-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--incoming-lead-accent"], theme.tokens["--incoming-lead-bg"]),
        `${theme.name} --incoming-lead-accent on --incoming-lead-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--fg-muted"], theme.tokens["--incoming-peer-chip-bg"]),
        `${theme.name} --fg-muted on --incoming-peer-chip-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
      expect(
        contrast(theme.tokens["--fg-muted"], theme.tokens["--incoming-lead-chip-bg"]),
        `${theme.name} --fg-muted on --incoming-lead-chip-bg`,
      ).toBeGreaterThanOrEqual(FLOOR);
    });
  }
});

/**
 * 焦点环的对比度门禁（WCAG 2.2 SC 1.4.11，非文字 3:1）。
 *
 * 为什么单独一条：焦点环曾用 `--line-strong`（深色 #404040）画，压在 `--surface`
 * 上只有 1.91:1、压在 `--panel` 上 1.73:1——比改之前浏览器默认的蓝环（3.31:1）
 * *更难看清*。文字对比度门禁抓不到它：那是边框色不是文字色，而这条环恰恰是
 * 键盘用户唯一的「我现在在哪」信号。
 *
 * 所以这里钉的是「拿来做焦点环的 token 也必须过 3:1」，并且直接读 CSS 源码，
 * 使新增一个不合格的环色在单测阶段就红。
 */
const FOCUS_FLOOR = 3;

/**
 * 组件里真正被用作 `outline-*` 的 token，从源码里扫出来。
 *
 * 硬编码一份白名单只能证明「我改过的那几个」合格；扫实际用法才能证明「此刻
 * 没有任何一个焦点环用的是不合格的颜色」。`outline-none` / `outline-2` /
 * `outline-offset-*` 不是颜色，按 token 前缀筛掉。
 */
function outlineTokensInUse(): string[] {
  const files = readdirSync(dir, { recursive: true })
    .map(String)
    .filter((file) => /\.tsx$/.test(file) && !/\.test\.tsx$/.test(file));
  const found = new Set<string>();
  for (const file of files) {
    const source = readFileSync(`${dir}/${file}`, "utf8");
    for (const match of source.matchAll(/outline-(?:fg|line|surface|panel|raised)[a-z-]*/g)) {
      found.add(`--${match[0].slice("outline-".length)}`);
    }
  }
  return [...found].sort();
}

/** 拿来做焦点环的 token：既含登记过的，也含源码里实际用到的。 */
const FOCUS_RINGS = ["--fg-subtle"];

describe("focus ring contrast", () => {
  for (const theme of themes) {
    describe(theme.name, () => {
      for (const ring of FOCUS_RINGS) {
        it(`${ring} reaches ${FOCUS_FLOOR}:1 on every background it rings`, () => {
          for (const bg of BACKGROUNDS) {
            const value = contrast(theme.tokens[ring], theme.tokens[bg]);
            expect(
              value,
              `${theme.name} focus ring ${ring}=${theme.tokens[ring]} on ${bg}=${theme.tokens[bg]}`,
            ).toBeGreaterThanOrEqual(FOCUS_FLOOR);
          }
        });
      }

      it("every token the components use as an outline clears the non-text floor", () => {
        const used = outlineTokensInUse();
        expect(used.length, "no outline token found; did the scan break?").toBeGreaterThan(0);
        for (const ring of used) {
          expect(theme.tokens[ring], `${theme.name} uses ${ring} but it is not a defined token`)
            .toMatch(/^#[0-9a-f]{6}$/);
          for (const bg of BACKGROUNDS) {
            const value = contrast(theme.tokens[ring], theme.tokens[bg]);
            expect(
              value,
              `${theme.name} ${ring}=${theme.tokens[ring]} is used as an outline but only ` +
                `${value.toFixed(2)}:1 on ${bg}=${theme.tokens[bg]}`,
            ).toBeGreaterThanOrEqual(FOCUS_FLOOR);
          }
        }
      });

      it("does not ring focus with a token that fails the non-text floor", () => {
        // 反向断言：把曾经的回归值钉成反面教材，避免有人「统一」回 line-strong。
        const value = contrast(theme.tokens["--line-strong"], theme.tokens["--surface"]);
        expect(
          value,
          `${theme.name} --line-strong on --surface is ${value.toFixed(2)}:1; ` +
            "it is a border colour and must not be used for focus rings",
        ).toBeLessThan(FOCUS_FLOOR);
      });
    });
  }
});

describe("light code highlighting contrast", () => {
  const highlight = read("lib/highlight-light.css");

  /**
   * 代码块可能落在这些底色上：自身底色最亮（--panel），raised 与新增的
   * --panel-top 更暗。--panel-top 是侧栏顶部品牌区，代码块一般不在那里，
   * 但它是本主题最深的语义底色，一并钉住才不会让「最差一格」漏检。
   */
  const CODE_BACKGROUNDS = ["--panel", "--raised", "--panel-top"];

  const pairs: Array<[label: string, selector: string]> = [
    ["comment", ".hljs-comment"],
    ["keyword", ".hljs-keyword"],
  ];

  for (const [label, selector] of pairs) {
    it(`${label} tokens reach ${FLOOR}:1 on the code backgrounds`, () => {
      const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const rule = highlight.match(
        new RegExp(`\\[data-theme="light"\\]\\s*${escaped}[^{}]*\\{([^{}]*)\\}`, "g"),
      );
      expect(rule, `missing rule for ${selector}`).not.toBeNull();
      const colors = [...rule!.join("").matchAll(/color:\s*(#[0-9a-f]{6})\s*;/g)].map(
        (match) => match[1],
      );
      expect(colors.length, `no color found for ${selector}`).toBeGreaterThan(0);
      for (const color of colors) {
        for (const bg of CODE_BACKGROUNDS) {
          const value = contrast(color, light[bg]);
          expect(
            value,
            `${label} ${color} on ${bg}=${light[bg]}`,
          ).toBeGreaterThanOrEqual(FLOOR);
        }
      }
    });
  }
});

/**
 * 侧栏「新建会话」按钮的表面层次。
 *
 * 参考原图里这颗按钮是**浅于顶栏**的卡片：顶栏 `--panel-top` 略深，按钮
 * `--accent-soft` 略浅，视觉上才「浮」在顶栏上。深色主题同构（按钮比顶栏亮）。
 * 这里钉死关系与浅色主题的原图取色，防止将来调色把层次磨平。
 */
describe("new thread button surface hierarchy", () => {
  it("keeps --accent-soft lighter than --panel-top in both themes", () => {
    expect(luminance(light["--accent-soft"])).toBeGreaterThan(luminance(light["--panel-top"]));
    expect(luminance(dark["--accent-soft"])).toBeGreaterThan(luminance(dark["--panel-top"]));
    expect(light["--accent-soft"]).toBe("#ffffff");
    expect(light["--accent-soft-border"]).toBe("#e2e6ec");
  });
});

describe("accent semantic contrast", () => {
  const ACCENT_TOKENS = [
    "--accent-tint",
    "--accent-fg",
    "--accent-border",
    "--accent-solid",
    "--accent-track",
  ];

  for (const theme of themes) {
    it(`${theme.name}: defines all accent hex tokens and --accent-fg reaches ${FLOOR}:1 on tint/surface/panel`, () => {
      for (const token of ACCENT_TOKENS) {
        expect(theme.tokens[token], `${theme.name} missing ${token}`).toMatch(/^#[0-9a-f]{6}$/);
      }
      const fg = theme.tokens["--accent-fg"];
      for (const bg of ["--accent-tint", "--surface", "--panel"]) {
        const value = contrast(fg, theme.tokens[bg]);
        expect(
          value,
          `${theme.name} --accent-fg=${fg} on ${bg}=${theme.tokens[bg]}`,
        ).toBeGreaterThanOrEqual(FLOOR);
      }
    });
  }
});

/**
 * 组件里引用的语义色工具类必须真实声明在 `index.css` 的 `@theme inline` 中。
 *
 * 曾经组件误写了 `bg-accent`、`text-accent`、`bg-base`——Tailwind v4 对未声明的
 * 自定义色类静默跳过，不生成任何 CSS 规则，导致「保存」按钮变成透明底 + `text-white`
 *（浅色主题下文字完全看不见）。这里直接扫描源码并比对 `@theme inline`，
 * 把未定义的语义色类拦在单测阶段。
 */
describe("semantic color utility classes exist in @theme inline", () => {
  const SEMANTIC_PREFIXES = [
    "surface",
    "panel",
    "raised",
    "accent",
    "line",
    "fg",
    "trace",
    "inference",
    "yolo",
    "stop",
    "attach",
    "incoming",
    "quote",
    "base",
  ];

  // Tailwind 内置的非颜色工具类，恰好与 `base` 前缀同名。
  const BUILTIN_NON_COLOR = new Set(["text-base"]);

  it("defines every semantic-prefix color utility used in desktop/src", () => {
    const themeBlock = blockAfter(css, "@theme inline");
    const defined = new Set(
      [...themeBlock.matchAll(/--color-([a-z0-9-]+)\s*:/g)].map((m) => m[1]),
    );
    expect(defined.size, "failed to parse --color-* tokens from @theme inline").toBeGreaterThan(0);

    const utilityRe = new RegExp(
      `(?<![a-zA-Z0-9_-])(?:bg|text|border|ring|outline|fill|stroke|divide|from|to|via)-((?:${SEMANTIC_PREFIXES.join("|")})(?:-[a-z0-9-]+)?)(?![a-zA-Z0-9_-])`,
      "g",
    );

    const files = readdirSync(dir, { recursive: true })
      .map(String)
      .filter((file) => /\.(?:ts|tsx)$/.test(file) && !/\.test\.(?:ts|tsx)$/.test(file));

    const unknown: string[] = [];
    for (const file of files) {
      const lines = readFileSync(`${dir}/${file}`, "utf8").split("\n");
      lines.forEach((line, index) => {
        for (const match of line.matchAll(utilityRe)) {
          const full = match[0];
          const token = match[1];
          if (BUILTIN_NON_COLOR.has(full)) continue;
          if (!defined.has(token)) {
            unknown.push(`${file}:${index + 1}: ${full}`);
          }
        }
      });
    }

    expect(
      unknown,
      `Found undefined semantic color utility classes (not in @theme inline):\n${unknown.join("\n")}`,
    ).toEqual([]);
  });
});
