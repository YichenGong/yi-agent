/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 * 直接展示后端返回的诊断 reason。
 */

export interface DelegationFailurePayload {
  code: string;
  reason: string;
}

export function describeDelegationFailure(failure: DelegationFailurePayload): string {
  return failure.reason;
}

export function delegationWarningFor(
  ready: boolean,
  failure: DelegationFailurePayload | null | undefined,
): string | null {
  if (ready || !failure) return null;
  return describeDelegationFailure(failure);
}
