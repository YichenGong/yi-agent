/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 * 按稳定 `code` 映射简短中文提示，保留原始 `code + reason` 供悬停与展开排查。
 */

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
      return "当前会话暂无法委派子 agent";
    case "authority_denied":
    case "session_identity_required":
      return "运行环境拒绝了当前会话的委派权限";
    case "session_closed":
    case "admission_closed":
      return "当前会话已关闭，无法委派子 agent";
    case "owner_conflict":
    case "stale_generation":
    case "stale_binding":
    case "stale_turn":
      return "当前会话的委派连接已失效，将在下一回合重试";
    default:
      return "子 agent 委派状态异常";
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
