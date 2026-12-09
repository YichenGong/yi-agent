export interface DecodeStreamFormatter {
  push(chunk: string): string;
  reset(): void;
}

/**
 * 极轻量流式 JSON 字符串解转义器：把工具参数 JSON 流里的 `\n`/`\t`/`\"`/`\\`
 * 实时还原为可读代码行，支持转义符跨分片边界。
 */
export function createDecodeStreamFormatter(): DecodeStreamFormatter {
  let pendingBackslash = false;

  return {
    push(chunk: string): string {
      if (!chunk) return "";
      let out = "";
      for (let i = 0; i < chunk.length; i += 1) {
        const ch = chunk[i];
        if (pendingBackslash) {
          pendingBackslash = false;
          if (ch === "n") out += "\n";
          else if (ch === "t") out += "  ";
          else if (ch === '"') out += '"';
          else if (ch === "\\") out += "\\";
          else if (ch === "r") out += "";
          else out += "\\" + ch;
          continue;
        }
        if (ch === "\\") {
          pendingBackslash = true;
        } else {
          out += ch;
        }
      }
      return out;
    },
    reset(): void {
      pendingBackslash = false;
    },
  };
}
