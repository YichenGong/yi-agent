import { useI18n } from "../lib/i18n";

/**
 * 空会话首页居中标语。
 *
 * 无业务状态：仅在主视图处于空会话态时由 `App` 挂载，发出首条消息或切到
 * 有历史会话后自然卸载。
 */
export function HomeHero() {
  const { t } = useI18n();
  return (
    <div data-testid="home-hero" className="mt-auto mb-7 shrink-0 text-center select-none">
      <h1 className="text-[28px] leading-tight font-medium tracking-tight text-fg max-md:text-2xl @max-[480px]/main:text-2xl">
        {t("home.headline")}
      </h1>
    </div>
  );
}
