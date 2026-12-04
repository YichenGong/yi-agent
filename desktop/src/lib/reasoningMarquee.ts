/** 单行最大视觉宽度（ASCII 计 1，CJK 等宽字符计 2；44 ≈ 22 个汉字或 44 个英文字符）。 */
export const MAX_LINE_UNITS = 44;

/** 触发句读切分的最小视觉宽度，避免「好。」「1.」这种极短前缀单独占一行。 */
export const MIN_PUNCT_BREAK_UNITS = 10;

/** 定长切分时向前回溯寻找英文单词空格的最大视觉宽度。 */
const WORD_BREAK_LOOKBACK_UNITS = 12;

const SENTENCE_PUNCT = new Set(["。", "！", "？", "；", ".", "!", "?", ";"]);

/**
 * 需要「词尾」判定的 ASCII 句读标点。中文句读永远可以断；但 ASCII 的 `.` / `!` /
 * `?` / `;` 还大量出现在标识符、文件名、缩写与小数里（`session.ts`、`e.g.`、
 * `1.5`、`foo();`），无条件断开会把 `session.ts` 切成 `session.` + `ts`——既不是
 * 句子边界，又会让单行快翻窗把一行拆成无意义的两截。
 */
const ASCII_SENTENCE_PUNCT = new Set([".", "!", "?", ";"]);

/** ASCII 标点之后是否已到词尾：串尾、空白或另一个句读标点。 */
function atAsciiTokenEdge(next: string | undefined): boolean {
  return next === undefined || next === " " || SENTENCE_PUNCT.has(next);
}

/** 估算单个字符（码点）的视觉宽度：ASCII 计 1，其余宽字符计 2。 */
export function visualUnits(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  return cp <= 0x7f ? 1 : 2;
}

/**
 * 将原始 CoT 文本切分为单行快翻片段。
 *
 * 规则：
 * 1. 按换行拆段，合并段内连续水平空白并跳过空段；
 * 2. 遇到句末标点且当前行已满 `MIN_PUNCT_BREAK_UNITS` 且后面仍有内容时切分；
 * 3. 累计视觉宽度达到 `MAX_LINE_UNITS` 时切分（优先在末尾 `WORD_BREAK_LOOKBACK_UNITS`
 *    内的空格处断开，避免英文单词腰斩）。
 */
export function splitReasoningLines(text: string): string[] {
  if (!text) return [];
  const paragraphs = text.replace(/\r\n?/g, "\n").split("\n");
  const out: string[] = [];

  for (const raw of paragraphs) {
    const para = raw.replace(/[ \t]+/g, " ").trim();
    if (!para) continue;

    const chars = Array.from(para);
    let buf = "";
    let units = 0;
    let lastSpaceIdx = -1;
    let unitsAtLastSpace = 0;

    for (let i = 0; i < chars.length; i += 1) {
      const ch = chars[i];
      const w = visualUnits(ch);

      // 即将超过行宽上限：先吐出当前行
      if (units + w > MAX_LINE_UNITS && buf.length > 0) {
        if (
          lastSpaceIdx > 0 &&
          units - unitsAtLastSpace <= WORD_BREAK_LOOKBACK_UNITS
        ) {
          const head = buf.slice(0, lastSpaceIdx).trim();
          const tail = buf.slice(lastSpaceIdx + 1);
          if (head) out.push(head);
          buf = tail;
          units = 0;
          for (const tc of Array.from(buf)) units += visualUnits(tc);
        } else {
          const flushed = buf.trim();
          if (flushed) out.push(flushed);
          buf = "";
          units = 0;
        }
        lastSpaceIdx = -1;
        unitsAtLastSpace = 0;
        if (ch === " " && buf.length === 0) continue;
      }

      if (ch === " ") {
        lastSpaceIdx = buf.length;
        unitsAtLastSpace = units;
      }
      buf += ch;
      units += w;

      if (
        SENTENCE_PUNCT.has(ch) &&
        units >= MIN_PUNCT_BREAK_UNITS &&
        i + 1 < chars.length &&
        (!ASCII_SENTENCE_PUNCT.has(ch) || atAsciiTokenEdge(chars[i + 1]))
      ) {
        const flushed = buf.trim();
        if (flushed) out.push(flushed);
        buf = "";
        units = 0;
        lastSpaceIdx = -1;
        unitsAtLastSpace = 0;
        // 跳过标点后的紧邻空格
        if (chars[i + 1] === " ") i += 1;
      }
    }

    const tail = buf.trim();
    if (tail) out.push(tail);
  }

  return out;
}

/**
 * 计算下一次纵向翻页的目标行索引。
 *
 * - 落后 <= 3 行时逐行推进，观感最流畅；
 * - 落后 > 3 行时跳过过旧的中间行，只保留最近 3 行连贯滚过，避免长时间落后实时进度。
 */
export function pickNextMarqueeCursor(cursor: number, lineCount: number): number {
  if (lineCount <= 1) return 0;
  const last = lineCount - 1;
  const clamped = Math.min(Math.max(cursor, 0), last);
  const lag = last - clamped;
  if (lag <= 0) return clamped;
  if (lag <= 3) return clamped + 1;
  return last - 2;
}
