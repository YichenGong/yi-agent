import { Fragment, useEffect, useMemo, useRef, useState } from "react";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import {
  STRIP_BASE,
  type Direction,
  digitDelayMs,
  digitDurationMs,
  digitMove,
  splitDigits,
  stripY,
} from "../lib/rollingDigits";

/** 数字带：三份 0-9。位置从中段起算，上下各留 9 步余量。 */
const STRIP = "0123456789".repeat(3);

const EASING = "cubic-bezier(0.16, 1, 0.3, 1)";

type DigitState = { pos: number; ms: number; delay: number };

/** 数字 `digit` 在数字带中段的索引。 */
function facePos(digit: number): number {
  return STRIP_BASE + digit;
}

function initialState(digits: number[]): DigitState[] {
  return digits.map((digit) => ({ pos: facePos(digit), ms: 0, delay: 0 }));
}

/**
 * 逐位竖向翻滚的数字。
 *
 * 每位是一条数字带，外面套一行高的裁切窗口。位置作为状态保存，迁移交给 CSS
 * `transition`——新数据在动画途中到达时，浏览器会从当前实际位置走向新目标，
 * 因此不会跳回起点重播。
 *
 * `usageKey` 变化（切换会话）时不播动画：那是换成另一份数据，不是同一个数在变。
 */
export function RollingNumber({
  value,
  usageKey,
  fractionDigits = 0,
  unit = "",
  groupThousands = false,
}: {
  value: number;
  usageKey?: string | null;
  /** 末几位是小数；`0` 表示整数（默认，与改造前完全一致）。 */
  fractionDigits?: number;
  /** 数字后面的单位（`k` / `M` / …），不参与滚动。 */
  unit?: string;
  /** 视觉上按千分位插入逗号（默认关，状态栏等紧凑读数不受影响）。 */
  groupThousands?: boolean;
}) {
  const prev = useRef({ value, usageKey });
  // `digits` 进依赖数组，必须在值不变时保持同一身份，否则每次渲染都会空转一次 effect。
  // 不足 `fractionDigits + 1` 位时补前导零：`0.05` 不能渲染成 `.05`。
  const digits = useMemo(() => {
    const raw = splitDigits(value);
    const need = fractionDigits + 1;
    return raw.length >= need ? raw : [...new Array(need - raw.length).fill(0), ...raw];
  }, [value, fractionDigits]);
  // 初始状态也用补零后的位数：否则首帧的位状态与 `digits` 错位（`0.05` 会显示成 `5.00`）。
  const [states, setStates] = useState<DigitState[]>(() => initialState(digits));

  useEffect(() => {
    const previous = prev.current;
    prev.current = { value, usageKey };
    if (previous.value === value && previous.usageKey === usageKey) return;

    const keyChanged = previous.usageKey !== usageKey;
    const direction: Direction = value > previous.value ? 1 : value < previous.value ? -1 : 0;
    const reduced = prefersReducedMotion();
    const rawPrevious = splitDigits(previous.value);
    const need = fractionDigits + 1;
    const previousDigits =
      rawPrevious.length >= need
        ? rawPrevious
        : [...new Array(need - rawPrevious.length).fill(0), ...rawPrevious];
    const width = digits.length;

    setStates((old) =>
      digits.map((to, index) => {
        const indexFromRight = width - 1 - index;
        const oldIndex = old.length - 1 - indexFromRight;
        const fromIndex = previousDigits.length - 1 - indexFromRight;
        const from = fromIndex >= 0 ? previousDigits[fromIndex] : 0;
        const current = old[oldIndex];

        if (keyChanged || reduced) {
          return { pos: facePos(to), ms: 0, delay: 0 };
        }
        // 新增的高位：元素刚挂载，直接出现在终值上。
        if (!current) return { pos: facePos(to), ms: 0, delay: 0 };

        const move = digitMove(from, to, direction);
        // 这一位没变：原样保留既有状态。把它改成 `ms: 0` 会让内联的
        // `transition: none` 取消正在进行的滚动，数字被瞬间吸到终点——
        // 而每次用量推送都只有一部分位在变，其余位正处于滚动中途。
        if (move.steps === 0) return current;

        const target = current.pos + move.steps * move.direction;
        // 数字带只有三份：目标越界时直接落在终值上，不冒着露边的风险滚。
        if (target < 0 || target >= STRIP.length) {
          return { pos: facePos(to), ms: 0, delay: 0 };
        }
        return {
          pos: target,
          ms: digitDurationMs(move.steps),
          delay: digitDelayMs(indexFromRight),
        };
      }),
    );
  }, [value, usageKey, digits, fractionDigits]);

  /**
   * 过渡结束后把位置归一回中段（同一字符，视觉零变化）。不做这一步，位置会在
   * 长时间运行后漂到数字带边缘，下一次滚动就只能靠「直接跳」兜底了。
   *
   * 顺便把 `ms` 归零：它同时是「动画结束」的唯一信号。`willChange` 与内联
   * `transition` 都看它，若只在中段归位时清零，落在中段的那些位会永远停在
   * `ms > 0`——合成层不释放，却再也没有 `transitionend` 来收尾。
   */
  function settle(index: number) {
    setStates((old) =>
      old.map((state, i) => {
        if (i !== index) return state;
        const face = ((state.pos % 10) + 10) % 10;
        const normalized = facePos(face);
        return state.ms === 0 && state.pos === normalized
          ? state
          : { pos: normalized, ms: 0, delay: 0 };
      }),
    );
  }

  // 小数点插在「整数位」与「小数位」之间。`fractionDigits === 0` 时不产生这个
  // 节点，DOM 与改造前逐字节一致。
  const pointBefore = digits.length - fractionDigits;

  return (
    <span className="rolling-number" aria-hidden="true">
      {digits.map((digit, index) => {
        const state = states[index] ?? { pos: facePos(digit), ms: 0, delay: 0 };
        return (
          <Fragment key={index}>
            {fractionDigits > 0 && index === pointBefore && (
              <span className="rolling-point">.</span>
            )}
            {groupThousands && index > 0 && index < pointBefore && (pointBefore - index) % 3 === 0 && (
              <span className="rolling-comma">,</span>
            )}
            <span className="rolling-digit">
              <span
                className="rolling-strip"
                onTransitionEnd={(e) => {
                  // 忽略子节点冒泡上来的过渡，也忽略非 transform 的过渡（jsdom
                  // 合成事件缺 propertyName，空串/undefined 时仍放行）。
                  if (e.target !== e.currentTarget) return;
                  if (e.propertyName && e.propertyName !== "transform") return;
                  settle(index);
                }}
                style={{
                  transform: stripY(state.pos),
                  // 只在滚动期间提升为合成层；静止时 `auto` 让 WebKit 释放这层。
                  // 换成常驻的 `will-change: transform` 会让状态栏每位数字都长期
                  // 占一个独立 GPU 层（见 `index.css` 的 `.rolling-strip` 注释）。
                  willChange: state.ms > 0 ? "transform" : "auto",
                  transition:
                    state.ms > 0 ? `transform ${state.ms}ms ${EASING} ${state.delay}ms` : "none",
                }}
              >
                {STRIP.split("").map((char, charIndex) => (
                  <span key={charIndex}>{char}</span>
                ))}
              </span>
            </span>
          </Fragment>
        );
      })}
      {unit && <span className="rolling-unit">{unit}</span>}
    </span>
  );
}
