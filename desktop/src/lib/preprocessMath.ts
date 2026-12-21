/**
 * 代码感知的 LaTeX 数学分隔符预处理：
 * 1. 把大模型常用的 `\(...\)` 与 `\[...\]` 归一化为 `remark-math` 识别的 `$...$` / `$$...$$`。
 * 2. 对单 `$` 做货币防误判保护：不符合行内公式边界规则的独立 `$` 转义为 `\$`，
 *    避免 `It costs $5 and $10.` 被 `remark-math` 误配对成公式。
 * 3. 严格跳过围栏代码块（``` / ~~~）、行内代码 span（任意长度反引号）与反斜杠转义序列。
 * 4. 未闭合的流式半成品公式原样保留，绝不抛异常。
 */

const isWhitespace = (ch: string | undefined): boolean =>
  ch === " " || ch === "\t" || ch === "\n" || ch === "\r";

const isAsciiAlphaNum = (ch: string | undefined): boolean =>
  ch !== undefined && /[A-Za-z0-9]/.test(ch);

const isDigit = (ch: string | undefined): boolean => ch !== undefined && /[0-9]/.test(ch);

/** 检查位置 `pos` 是否处于行首（允许最多 3 个前导空格），若是且遇到 >=3 个 ` 或 ~ 则返回围栏信息。 */
function matchFenceOpen(
  text: string,
  pos: number,
): { char: "`" | "~"; count: number; lineEnd: number } | null {
  if (pos > 0 && text[pos - 1] !== "\n") return null;
  let i = pos;
  let spaces = 0;
  while (i < text.length && text[i] === " " && spaces < 3) {
    i++;
    spaces++;
  }
  const ch = text[i];
  if (ch !== "`" && ch !== "~") return null;
  let count = 0;
  while (i < text.length && text[i] === ch) {
    i++;
    count++;
  }
  if (count < 3) return null;
  // CommonMark: backtick fence info string cannot contain backticks.
  let lineEnd = i;
  while (lineEnd < text.length && text[lineEnd] !== "\n") {
    if (ch === "`" && text[lineEnd] === "`") return null;
    lineEnd++;
  }
  return { char: ch, count, lineEnd };
}

/** 从 `pos`（行首）判断是否匹配闭合围栏。 */
function isFenceClose(text: string, pos: number, char: "`" | "~", minCount: number): number {
  let i = pos;
  let spaces = 0;
  while (i < text.length && text[i] === " " && spaces < 3) {
    i++;
    spaces++;
  }
  let count = 0;
  while (i < text.length && text[i] === char) {
    i++;
    count++;
  }
  if (count < minCount) return -1;
  while (i < text.length && (text[i] === " " || text[i] === "\t" || text[i] === "\r")) {
    i++;
  }
  if (i === text.length || text[i] === "\n") {
    return i < text.length ? i + 1 : i;
  }
  return -1;
}

/** 在 `start` 之后查找未转义的 `closeSeq`（`\)` 或 `\]`），可选禁止跨空行。 */
function findUnescapedClose(
  text: string,
  start: number,
  closeSeq: "\\)" | "\\]",
  allowBlankLine: boolean,
): number {
  let i = start;
  while (i < text.length) {
    if (!allowBlankLine && text[i] === "\n" && text[i + 1] === "\n") {
      return -1;
    }
    if (text[i] === "\\" && i + 1 < text.length) {
      if (text[i] === closeSeq[0] && text[i + 1] === closeSeq[1]) {
        return i;
      }
      // 跳过被转义的两个字符（如 \\ 或 \) 以外的转义）
      i += 2;
      continue;
    }
    i++;
  }
  return -1;
}

/** 查找与单 `$` 匹配的闭合 `$`（Pandoc / GitHub 启发式防货币误判）。 */
function findValidSingleDollarClose(text: string, openPos: number): number {
  // 开启 `$` 之前不能是字母/数字（如 foo$x$）
  if (openPos > 0 && isAsciiAlphaNum(text[openPos - 1])) return -1;
  // 开启 `$` 紧随其后不能是空白或另一个 `$`
  const nextCh = text[openPos + 1];
  if (nextCh === undefined || isWhitespace(nextCh) || nextCh === "$") return -1;

  let i = openPos + 1;
  while (i < text.length) {
    const ch = text[i];
    if (ch === "\n") {
      if (text[i + 1] === "\n") return -1;
      // 不得跨入下一行行首的围栏代码块（``` / ~~~，允许最多 3 个前导空格）
      if (matchFenceOpen(text, i + 1)) return -1;
      i++;
      continue;
    }
    if (ch === "\\" && i + 1 < text.length) {
      i += 2;
      continue;
    }
    // 不得跨入行内代码 span（反引号是屏障；被转义的反引号已由上面的转义分支跳过）
    if (ch === "`") return -1;
    if (ch === "$") {
      // 不把 `$$` 当作单 `$` 闭合符
      if (text[i + 1] === "$") return -1;
      const prevCh = text[i - 1];
      const afterCh = text[i + 1];
      // 闭合 `$` 前不能是空白，后不能紧跟数字（防 `$5 and $10`）
      if (!isWhitespace(prevCh) && !isDigit(afterCh)) {
        return i;
      }
      return -1;
    }
    i++;
  }
  return -1;
}

export function preprocessMath(markdown: string): string {
  if (!markdown.includes("$") && !markdown.includes("\\(") && !markdown.includes("\\[")) {
    return markdown;
  }

  let out = "";
  let i = 0;
  const n = markdown.length;

  while (i < n) {
    // 1. 围栏代码块（行首 ``` 或 ~~~）
    const fence = matchFenceOpen(markdown, i);
    if (fence) {
      let cursor = fence.lineEnd < n ? fence.lineEnd + 1 : n;
      while (cursor < n) {
        const closeEnd = isFenceClose(markdown, cursor, fence.char, fence.count);
        if (closeEnd !== -1) {
          cursor = closeEnd;
          break;
        }
        const nextNl = markdown.indexOf("\n", cursor);
        cursor = nextNl === -1 ? n : nextNl + 1;
      }
      out += markdown.slice(i, cursor);
      i = cursor;
      continue;
    }

    const ch = markdown[i];

    // 2. 行内代码 span（CommonMark 任意长度反引号）
    if (ch === "`") {
      let ticks = 0;
      while (i + ticks < n && markdown[i + ticks] === "`") ticks++;
      const closePattern = "`".repeat(ticks);
      let search = i + ticks;
      let closePos = -1;
      while (search < n) {
        const idx = markdown.indexOf(closePattern, search);
        if (idx === -1) break;
        const beforeOk = idx === 0 || markdown[idx - 1] !== "`";
        const afterOk = idx + ticks >= n || markdown[idx + ticks] !== "`";
        if (beforeOk && afterOk) {
          closePos = idx + ticks;
          break;
        }
        search = idx + 1;
      }
      if (closePos !== -1) {
        out += markdown.slice(i, closePos);
        i = closePos;
      } else {
        out += markdown.slice(i, i + ticks);
        i += ticks;
      }
      continue;
    }

    // 3. 反斜杠转义与 \( / \[ 分隔符
    if (ch === "\\" && i + 1 < n) {
      const next = markdown[i + 1];
      if (next === "[") {
        const closeIdx = findUnescapedClose(markdown, i + 2, "\\]", true);
        if (closeIdx !== -1) {
          const inner = markdown.slice(i + 2, closeIdx).trim();
          if (inner.length > 0) {
            const needLeadingNl = out.length > 0 && !out.endsWith("\n");
            const prefix = needLeadingNl ? "\n" : out.length === 0 ? "\n" : "";
            const nextChar = markdown[closeIdx + 2];
            const suffix = nextChar === "\n" ? "" : "\n";
            out += `${prefix}$$\n${inner}\n$$${suffix}`;
            i = closeIdx + 2;
            continue;
          }
        }
        out += "\\[";
        i += 2;
        continue;
      }

      if (next === "(") {
        const closeIdx = findUnescapedClose(markdown, i + 2, "\\)", false);
        if (closeIdx !== -1) {
          const inner = markdown.slice(i + 2, closeIdx).trim();
          if (inner.length > 0) {
            out += `$${inner}$`;
            i = closeIdx + 2;
            continue;
          }
        }
        out += "\\(";
        i += 2;
        continue;
      }

      // 其他转义（如 \$、\\、\( 前的 \\）：整对原样跳过
      out += markdown.slice(i, i + 2);
      i += 2;
      continue;
    }

    // 4. 块级 $$...$$ 原样跳过，避免内部触发单 $ 规则
    if (ch === "$" && markdown[i + 1] === "$") {
      let j = i + 2;
      let closeIdx = -1;
      while (j < n) {
        if (markdown[j] === "\\" && j + 1 < n) {
          j += 2;
          continue;
        }
        if (markdown[j] === "$" && markdown[j + 1] === "$") {
          closeIdx = j + 2;
          break;
        }
        j++;
      }
      if (closeIdx !== -1) {
        out += markdown.slice(i, closeIdx);
        i = closeIdx;
      } else {
        // 流式未闭合 $$，原样保留到末尾
        out += markdown.slice(i);
        i = n;
      }
      continue;
    }

    // 5. 单 $ 行内公式 vs 货币防误判
    if (ch === "$") {
      const closeIdx = findValidSingleDollarClose(markdown, i);
      if (closeIdx !== -1) {
        out += markdown.slice(i, closeIdx + 1);
        i = closeIdx + 1;
      } else {
        out += "\\$";
        i += 1;
      }
      continue;
    }

    out += ch;
    i += 1;
  }

  return out;
}
