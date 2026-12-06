/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 * 按稳定 `code` 映射简短中文提示，保留原始 `code + reason` 供悬停与展开排查。
 */

import { t } from "./i18n";

export interface DelegationFailurePayload {
  code: string;
  reason: string;
}

export interface DelegationWarning {
  code: string;
  message: string;
  detail: string;
}

function messageForCode(code: string): string {
  switch (code) {
    case "unavailable":
      return t("common.misc.delegation.unavailable");
    case "authority_denied":
    case "session_identity_required":
      return t("common.misc.delegation.authorityDenied");
    case "session_closed":
    case "admission_closed":
      return t("common.misc.delegation.sessionClosed");
    case "owner_conflict":
    case "stale_generation":
    case "stale_binding":
    case "stale_turn":
      return t("common.misc.delegation.stale");
    default:
      return t("common.misc.delegation.unknown");
  }
}

export function describeDelegationFailure(failure: DelegationFailurePayload): DelegationWarning {
  const trimmed = failure.reason.trim();
  return {
    code: failure.code,
    message: messageForCode(failure.code),
    detail: trimmed ? `${failure.code}: ${trimmed}` : failure.code,
  };
}

export function delegationWarningFor(
  ready: boolean,
  failure: DelegationFailurePayload | null | undefined,
): DelegationWarning | null {
  if (ready || !failure) return null;
  return describeDelegationFailure(failure);
}
