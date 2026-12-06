import { useState } from "react";

import { t, useI18n } from "../lib/i18n";

/**
 * 组长头像的精选 emoji（6 列 × 5 行 = 30 个）。覆盖角色、工具、自然与符号，
 * 供选择器网格直接渲染；顺序即视觉顺序。
 */
export const LEAD_AVATAR_PRESETS = [
  "🧭",
  "🦉",
  "🦊",
  "🐙",
  "🦁",
  "🐉",
  "🤖",
  "🧠",
  "👑",
  "🎯",
  "⚡",
  "🔥",
  "🌟",
  "🚀",
  "🛠️",
  "📐",
  "📋",
  "🗂️",
  "🔭",
  "🛰️",
  "⚓",
  "🛡️",
  "♟️",
  "🎭",
  "🪴",
  "🌵",
  "☕",
  "🎧",
  "💎",
  "🪩",
];

/** 未设置自定义头像时的默认外观。 */
export const DEFAULT_LEAD_AVATAR = "🧭";

/** 头像的字节上限，与后端 `AVATAR_MAX_BYTES` 一致。 */
const AVATAR_MAX_BYTES = 16;
/** 扩字形簇上限，与后端 `AVATAR_MAX_SCALARS` 同口径的粗校验。 */
const AVATAR_MAX_SCALARS = 8;

/**
 * 前端侧的单 emoji 预校验：与后端 `normalize_avatar` **同口径**（trim 后非空、
 * 无控制字符、<= 16 字节、1 个扩展字形簇、<= 8 标量）。后端仍是权威；这里只为
 * 「非法输入不白发一次 RPC、直接给内联提示」。
 *
 * 返回 `null` 表示合法（含空串 = 恢复默认，交由调用方决定），否则返回错误文案。
 */
export function validateAvatarInput(raw: string): string | null {
  const trimmed = raw.trim();
  if (trimmed === "") return t("card.leadAvatar.empty");
  if (trimmed.length > AVATAR_MAX_BYTES) return t("card.leadAvatar.tooLong");
  if (/[\u0000-\u001f\u007f]/.test(trimmed)) return t("card.leadAvatar.controlChars");
  if (graphemeLength(trimmed) !== 1) return t("card.leadAvatar.single");
  if (Array.from(trimmed).length > AVATAR_MAX_SCALARS) return t("card.leadAvatar.single");
  return null;
}

/**
 * 粗略的扩展字形簇计数（只用于**拒绝**明显的多 emoji，不是完整 UAX #29 实现）。
 *
 * 先剥掉「附着在基字符上」的部分——变体选择符、keycap、肤色修饰、ZWJ 及其后的
 * 连接字符——剩下的码点数即簇数的上界；再把相邻的国旗区域指示符两两并一。
 * 这样 `👨‍💻`（ZWJ）、`🦊`、`A` 都算 1，`🦊🐶` 算 2。后端 `unicode-segmentation`
 * 仍是权威，这里只为「非法输入不白发一次 RPC」。
 */
export function graphemeLength(value: string): number {
  const stripped = value
    .replace(/[\uFE0F\uFE0E\u20E3]/gu, "")
    .replace(/\p{Emoji_Modifier}/gu, "")
    .replace(/\u200D[\s\S]/gu, "");
  const points = Array.from(stripped).map((c) => c.codePointAt(0) ?? 0);
  let count = 0;
  for (let i = 0; i < points.length; i += 1) {
    const cp = points[i];
    if (cp >= 0x1f1e6 && cp <= 0x1f1ff && i + 1 < points.length) {
      const next = points[i + 1];
      if (next >= 0x1f1e6 && next <= 0x1f1ff) i += 1;
    }
    count += 1;
  }
  return count;
}

/**
 * 组长头像选择浮层：精选网格 + 自定义输入 + 恢复默认。
 *
 * 纯展示/回调组件：不自己发 RPC（由 `App` 的 `handleSetLeadAvatar` 负责），
 * 成功与否由调用方决定是否关闭浮层。故 `onSelect` 为同步回调；失败提示由宿主
 * 承担（面板只管非法**输入**的内联提示）。
 */
export function LeadAvatarPicker({
  current,
  onSelect,
}: {
  /** 当前生效的自定义头像；`null`/缺省 = 使用默认。 */
  current?: string | null;
  onSelect: (avatar: string | null) => void;
}) {
  const { t: tr } = useI18n();
  const applied = current || DEFAULT_LEAD_AVATAR;
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);

  const submitCustom = () => {
    const message = validateAvatarInput(draft);
    if (message) {
      setError(message);
      return;
    }
    setError(null);
    setDraft("");
    onSelect(draft.trim());
  };

  return (
    <div
      data-lead-avatar-picker=""
      className="w-56 rounded-md border border-line-strong bg-raised p-2 shadow-xl"
    >
      <div className="grid grid-cols-6 gap-1">
        {LEAD_AVATAR_PRESETS.map((emoji) => {
          const selected = emoji === applied;
          return (
            <button
              key={emoji}
              type="button"
              aria-label={emoji}
              aria-pressed={selected}
              onClick={() => {
                setError(null);
                onSelect(emoji);
              }}
              className={`flex size-7 items-center justify-center rounded-md text-base leading-none hover:bg-surface focus-visible:outline-none ${
                selected ? "ring-1 ring-fg bg-raised" : ""
              }`}
            >
              {emoji}
            </button>
          );
        })}
      </div>

      <div className="mt-2 flex items-center gap-1">
        <input
          type="text"
          value={draft}
          placeholder={tr("card.leadAvatar.placeholder")}
          onChange={(e) => {
            setDraft(e.target.value);
            setError(null);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              submitCustom();
            }
          }}
          className="min-w-0 flex-1 rounded border border-line px-1.5 py-1 text-xs text-fg outline-none focus:border-line-strong"
        />
        <button
          type="button"
          onClick={submitCustom}
          className="shrink-0 rounded border border-line px-2 py-1 text-xs text-fg-muted hover:bg-surface hover:text-fg"
        >
          {tr("card.leadAvatar.apply")}
        </button>
      </div>

      {error !== null && (
        <p role="alert" className="mt-1 text-xs text-red-400">
          {error}
        </p>
      )}

      <button
        type="button"
        onClick={() => {
          setError(null);
          onSelect(null);
        }}
        className="mt-2 w-full rounded border border-line px-2 py-1 text-xs text-fg-muted hover:bg-surface hover:text-fg"
      >
        {tr("card.leadAvatar.reset")}
      </button>
    </div>
  );
}
