import { describe, it, expect } from "vitest";
import { insertDroppedPaths, quotePathIfNeeded } from "./droppedPaths";

describe("quotePathIfNeeded", () => {
  it("quotes paths with whitespace and leaves others alone", () => {
    const cases: Array<[string, string, string]> = [
      ["路径不含空白时原样返回", "/Users/me/src", "/Users/me/src"],
      ["路径含空格时用双引号包住", "/Users/me/My Docs", '"/Users/me/My Docs"'],
      ["路径含制表符也算需要引号", "/Users/me/a\tb", '"/Users/me/a\tb"'],
    ];
    for (const [label, input, expected] of cases) {
      expect(quotePathIfNeeded(input), label).toBe(expected);
    }
  });
});

describe("insertDroppedPaths", () => {
  it("inserts dropped paths with quoting, spacing, and caret clamping", () => {
    const cases: Array<[string, string, number, string[], { text: string; caret: number }]> = [
      ["空 draft 光标在 0 时直接插入，不加前导空格", "", 0, ["/Users/me/src"], { text: "/Users/me/src", caret: 13 }],
      ["前面已有内容时补一个空格", "看看", 2, ["/Users/me/src"], { text: "看看 /Users/me/src", caret: 16 }],
      ["前面已是空白时不重复补空格", "看看 ", 3, ["/Users/me/src"], { text: "看看 /Users/me/src", caret: 16 }],
      ["在中间插入时保留后缀文本，光标落在路径末尾", "ab", 1, ["/p"], { text: "a /pb", caret: 4 }],
      ["多条各占一行", "", 0, ["/a", "/b"], { text: "/a\n/b", caret: 5 }],
      ["含空格的那条被引号包住，其余不加", "", 0, ["/a", "/x y"], { text: '/a\n"/x y"', caret: 9 }],
      ["空路径数组时原样返回，光标被夹回合法范围", "hi", 99, [], { text: "hi", caret: 2 }],
    ];
    for (const [label, draft, caret, paths, expected] of cases) {
      expect(insertDroppedPaths(draft, caret, paths), label).toEqual(expected);
    }
    // caret 为负或非有限数时退回安全位置
    expect(insertDroppedPaths("hi", -5, ["/a"]), "caret 为负").toEqual({ text: "/ahi", caret: 2 });
    expect(insertDroppedPaths("hi", Number.NaN, ["/a"]), "caret 为 NaN").toEqual({ text: "hi /a", caret: 5 });
  });
});
