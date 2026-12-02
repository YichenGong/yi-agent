import { DEFAULT_LEAD_AVATAR } from "./LeadAvatarPicker";

/**
 * 组长的 IM 式头像。**纯 CSS**：不引入图片资源（避免二进制资源与打包路径问题，
 * 见 spec §7.2）。默认渲染 🧭，设置了自定义 emoji 时直接渲染它；`data-lead-avatar`
 * 保留为测试与后续样式的挂钩。
 *
 * 配色用 `bg-raised ring-1 ring-line`（侧栏的抬升底色 + 细边）而非强调色：本项目
 * 主题只有 surface/panel/raised/line/fg 几档灰阶，没有 accent 系列；抬升底色在
 * 深浅两套主题下都柔和协调，也让组长行与普通会话行区分得开。
 */
export function LeadAvatar({
  avatar,
  size = 22,
}: {
  /** 自定义 emoji；缺省/空串/`null` = 默认 🧭。 */
  avatar?: string | null;
  size?: number;
}) {
  const glyph = avatar && avatar.trim() !== "" ? avatar : DEFAULT_LEAD_AVATAR;
  return (
    <span
      data-lead-avatar=""
      aria-hidden="true"
      className="inline-flex shrink-0 items-center justify-center overflow-hidden rounded-full bg-raised ring-1 ring-line leading-none select-none"
      style={{ width: size, height: size, fontSize: Math.round(size * 0.6) }}
    >
      {glyph}
    </span>
  );
}
