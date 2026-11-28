import { useEffect, useState } from "react";
import type { DelegationWarning } from "../lib/delegationStatus";

export interface DelegationWarningNoticeProps {
  /** 结构化委派警告；`null` 时不渲染。 */
  warning: DelegationWarning | null;
}

/** 委派不可用时的会话级横幅：主文案简短中文，原始诊断默认折叠。 */
export function DelegationWarningNotice({ warning }: DelegationWarningNoticeProps) {
  const [expanded, setExpanded] = useState(false);
  const warningKey = warning ? `${warning.code}\0${warning.detail}` : "";

  useEffect(() => {
    setExpanded(false);
  }, [warningKey]);

  if (!warning) return null;

  return (
    <div className="runtime-startup-notice" role="status" title={warning.detail}>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <span className="runtime-startup-notice__text">{warning.message}</span>
        {expanded && warning.detail && (
          <code className="break-all font-mono text-[11px] opacity-80">{warning.detail}</code>
        )}
      </div>
      {warning.detail && (
        <button
          type="button"
          className="runtime-startup-notice__retry"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          {expanded ? "收起" : "详情"}
        </button>
      )}
    </div>
  );
}
