import { describe, expect, it } from "vitest";
import { createDecodeStreamFormatter } from "./decodeStreamFormatter";

describe("createDecodeStreamFormatter", () => {
  it("unescapes \\n, \\t, \\\", \\\\ within a single chunk", () => {
    const f = createDecodeStreamFormatter();
    expect(f.push('fn main() {\\n\\tprintln!(\\"hi\\\\n\\");\\n}')).toBe(
      'fn main() {\n  println!("hi\\n");\n}',
    );
  });

  it("handles escape sequences split across chunk boundaries", () => {
    const f = createDecodeStreamFormatter();
    expect(f.push("line1\\")).toBe("line1");
    expect(f.push("nline2\\")).toBe("\nline2");
    expect(f.push('"quoted\\"')).toBe('"quoted"');
  });

  it("resets pending backslash state", () => {
    const f = createDecodeStreamFormatter();
    expect(f.push("abc\\")).toBe("abc");
    f.reset();
    expect(f.push("n")).toBe("n");
  });
});
