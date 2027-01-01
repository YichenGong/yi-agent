import { useEffect, useRef, useState } from "react";

export interface CheckboxProps {
  checked: boolean;
  onChange: (checked: boolean) => void;
  "aria-label"?: string;
  id?: string;
  disabled?: boolean;
  /** 移动端将点击热区扩充到 44x44px，视觉方框仍保持 16x16px。 */
  touchTarget?: boolean;
  className?: string;
}

/**
 * 统一的自定义 Checkbox：保留真实原生 `<input type="checkbox">` 的无障碍语义与
 * 键盘行为，视觉层使用语义 token（极简高对比黑白）搭配「描边绘勾 + 轻弹反馈」动效。
 *
 * 首次挂载时若 `checked` 已为 `true`，直接静态呈现完成态，不触发入场弹跳；
 * 仅在挂载后由 `false -> true` 切换时播放轻弹动画。
 */
export function Checkbox({
  checked,
  onChange,
  "aria-label": ariaLabel,
  id,
  disabled = false,
  touchTarget = false,
  className,
}: CheckboxProps) {
  const prevCheckedRef = useRef(checked);
  const [animatePop, setAnimatePop] = useState(false);

  useEffect(() => {
    if (!prevCheckedRef.current && checked) {
      setAnimatePop(true);
    } else if (!checked) {
      setAnimatePop(false);
    }
    prevCheckedRef.current = checked;
  }, [checked]);

  const wrapperSize = touchTarget ? "size-11" : "size-4";

  return (
    <span
      className={`group/cb relative inline-flex shrink-0 items-center justify-center ${wrapperSize} ${
        disabled ? "cursor-not-allowed opacity-50" : "cursor-pointer"
      } ${className ?? ""}`}
    >
      <input
        id={id}
        type="checkbox"
        aria-label={ariaLabel}
        checked={checked}
        disabled={disabled}
        onChange={(event) => {
          if (disabled) return;
          onChange(event.target.checked);
        }}
        className={`peer absolute inset-0 z-10 m-0 size-full appearance-none opacity-0 ${
          disabled ? "cursor-not-allowed" : "cursor-pointer"
        }`}
      />
      <span
        aria-hidden="true"
        className={`ui-checkbox-box pointer-events-none inline-flex size-4 items-center justify-center rounded-[4px] border-[1.5px] peer-focus-visible:ring-2 peer-focus-visible:ring-fg-subtle/50 peer-focus-visible:ring-offset-1 peer-focus-visible:ring-offset-surface ${
          disabled ? "" : "group-active/cb:scale-[0.92]"
        } ${
          checked
            ? "border-fg bg-fg text-surface"
            : "border-line-strong bg-surface text-surface group-hover/cb:border-fg-subtle"
        } ${animatePop ? "ui-checkbox-pop" : ""}`}
      >
        <svg viewBox="0 0 16 16" fill="none" className="size-3">
          <path
            d="M3.5 8.5L6.5 11.5L12.5 4.5"
            pathLength={1}
            stroke="currentColor"
            strokeWidth="2"
            strokeLinecap="round"
            strokeLinejoin="round"
            data-checked={checked ? "true" : "false"}
            className="ui-checkbox-check"
          />
        </svg>
      </span>
    </span>
  );
}
