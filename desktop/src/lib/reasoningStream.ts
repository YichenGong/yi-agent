/** 单行最大视觉宽度（ASCII 计 1，CJK 宽字符计 2；64 ≈ 32 个汉字或 64 个英文字符，贴合 38rem 容器）。 */
export const MAX_LINE_UNITS = 64;

/** 折叠态预览视窗最多展示的行数。 */
export const PREVIEW_LINES = 3;

/** 软折行时向前回溯寻找英文单词空格的最大视觉宽度。 */
const WORD_BREAK_LOOKBACK_UNITS = 14;

/** 正常流式单帧最大步长（~480 字/秒）。 */
const MAX_STREAM_STEP = 8;

/** 积压超过此阈值（例如切回后台标签页）时快进到距末尾保留区。 */
const CATCHUP_THRESHOLD = 240;

/** 快进与结束冲刷共同使用的尾部保留字数上限。 */
const TAIL_RESERVE_CHARS = 40;

/** 聚光前沿总宽度（warm 3 字 + bright/fresh 最多 3 字以上）。 */
const SPOTLIGHT_TAIL_CHARS = 6;
const BRIGHT_TAIL_CHARS = 3;

export interface WrappedLine {
  text: string;
  /** 本行首字符在规范化输出流中的码点起始偏移（用于稳定 React key）。 */
  startChar: number;
  /** 本行尾字符之后的码点偏移（`startChar + Array.from(text).length`）。 */
  endChar: number;
}

export interface TailSlices {
  base: string;
  warm: string;
  bright: string;
  fresh: Array<{ ch: string; key: number }>;
}

/** 估算单个字符（码点）的视觉宽度：ASCII 计 1，其余宽字符计 2。 */
export function visualUnits(ch: string): number {
  const cp = ch.codePointAt(0) ?? 0;
  return cp <= 0x7f ? 1 : 2;
}

/**
 * 将 CoT 文本按自然段落与视觉宽度软折行。
 *
 * 规则：
 * 1. 统一 `\r\n` 为 `\n`，按换行分原始段落；
 * 2. 合并段内连续水平空白并跳过空段；
 * 3. 不在句号处提前断行，仅在视觉宽度将超出 `maxUnits` 时折行（优先在末尾
 *    `WORD_BREAK_LOOKBACK_UNITS` 内的空格处断词，避免英文单词腰斩）。
 */
export function wrapReasoningLines(
  text: string,
  maxUnits: number = MAX_LINE_UNITS,
): WrappedLine[] {
  if (!text) return [];
  const paragraphs = text.replace(/\r\n?/g, "\n").split("\n");
  const out: WrappedLine[] = [];
  let charOffset = 0;

  const pushLine = (rawLine: string) => {
    const trimmed = rawLine.trim();
    if (!trimmed) return;
    const len = Array.from(trimmed).length;
    out.push({
      text: trimmed,
      startChar: charOffset,
      endChar: charOffset + len,
    });
    charOffset += len;
  };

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

      if (units + w > maxUnits && buf.length > 0) {
        if (
          lastSpaceIdx > 0 &&
          units - unitsAtLastSpace <= WORD_BREAK_LOOKBACK_UNITS
        ) {
          const head = buf.slice(0, lastSpaceIdx);
          const tail = buf.slice(lastSpaceIdx + 1);
          pushLine(head);
          buf = tail;
          units = 0;
          for (const tc of Array.from(buf)) units += visualUnits(tc);
        } else {
          pushLine(buf);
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
    }

    pushLine(buf);
  }

  return out;
}

/**
 * 计算下一帧 `rAF` 应推进的字符数（码点）。
 *
 * - 正常流式：积压少时 1 字/帧（~60 字/秒），积压多时按 `ceil(backlog / 6)`
 *   平滑提速至最多 8 字/帧；超过 240 字时快进至距末尾 40 字。
 * - 结束冲刷：残余 `<= 40` 字时在 ~60–120ms 内冲刷完；`> 40` 字直接落地到末尾。
 */
export function computeRevealStep(backlog: number, flushing: boolean): number {
  if (backlog <= 0) return 0;
  if (flushing) {
    if (backlog > TAIL_RESERVE_CHARS) return backlog;
    return Math.min(backlog, Math.max(4, Math.ceil(backlog / 4)));
  }
  if (backlog > CATCHUP_THRESHOLD) {
    return backlog - TAIL_RESERVE_CHARS;
  }
  return Math.min(
    backlog,
    Math.min(MAX_STREAM_STEP, Math.max(1, Math.ceil(backlog / 6))),
  );
}

/**
 * 将末行文本切分为四段以渲染聚光前沿与字元微弹入：
 * - `base`：静默正文（`text-fg-faint`）
 * - `warm`：回落过渡（`text-fg-subtle`）
 * - `bright`：次亮尾迹（`text-fg-muted`）
 * - `fresh`：本帧新蹦出的字符（`text-fg` + `.cot-char-pop`，带全局稳定 `key`）
 */
export function sliceHighlightTail(
  line: WrappedLine,
  freshFromGlobalChar: number,
): TailSlices {
  const chars = Array.from(line.text);
  const len = chars.length;
  if (len === 0) {
    return { base: "", warm: "", bright: "", fresh: [] };
  }

  const freshStartLocal = Math.min(
    len,
    Math.max(0, freshFromGlobalChar - line.startChar),
  );
  const brightStartLocal = Math.min(
    freshStartLocal,
    Math.max(0, len - BRIGHT_TAIL_CHARS),
  );
  const warmStartLocal = Math.min(
    brightStartLocal,
    Math.max(0, len - SPOTLIGHT_TAIL_CHARS),
  );

  const fresh: Array<{ ch: string; key: number }> = [];
  for (let i = freshStartLocal; i < len; i += 1) {
    fresh.push({ ch: chars[i], key: line.startChar + i });
  }

  return {
    base: chars.slice(0, warmStartLocal).join(""),
    warm: chars.slice(warmStartLocal, brightStartLocal).join(""),
    bright: chars.slice(brightStartLocal, freshStartLocal).join(""),
    fresh,
  };
}
