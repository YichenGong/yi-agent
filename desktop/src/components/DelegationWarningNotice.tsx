import { useEffect, useState } from "react";
import type { DelegationWarning } from "../lib/delegationStatus";
import { useI18n } from "../lib/i18n";

export interface DelegationWarningNoticeProps {
  /** 结构化委派警告；`null` 时不渲染。 */
  warning: DelegationWarning | null;
}

/** 委派不可用时的会话级横幅：主文案简短中文，原始诊断默认折叠。 */
export function DelegationWarningNotice({ warning }: DelegationWarningNoticeProps) {
  const { t } = useI18n();
  const [expanded, setExpanded] = useState(false);
  const warningKey = warning ? `${warning.code}\0${warning.detail}` : "";

  useEffect(() => {
    setExpanded(false);
  }, [warningKey]);

  if (!warning) return null;

  return (
    <div className="runtime-startup-notice" role="status" title={warning.detail}>
      <span className="runtime-startup-notice__text">{warning.message}</span>
      {warning.detail && (
        <button
          type="button"
          className="runtime-startup-notice__retry"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          {expanded ? t("chat.delegation.hide") : t("chat.delegation.show")}
        </button>
      )}
      {expanded && warning.detail && (
        <code className="block break-all font-mono text-[11px] opacity-80">{warning.detail}</code>
      )}
    </div>
  );
}
