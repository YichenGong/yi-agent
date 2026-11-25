export interface DelegationWarningNoticeProps {
  /** 已格式化的文案；`null` 时不渲染。 */
  warning: string | null;
}

/** 委派不可用时的固定文案横幅。没有重试按钮：恢复要么自动，要么需人工。 */
export function DelegationWarningNotice({ warning }: DelegationWarningNoticeProps) {
  if (!warning) return null;
  return (
    <div className="runtime-startup-notice" role="status">
      <span className="runtime-startup-notice__text">{warning}</span>
    </div>
  );
}
