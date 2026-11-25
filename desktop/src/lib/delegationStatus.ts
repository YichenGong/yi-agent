/**
 * `thread/delegationStatus/updated` 的用户可读文案。
 *
 * 只映射两个 code：`stop_unrecorded`（本回合收尾没报成功，会自动重试）与
 * `stop_unproven`（旧执行没被证明停止，重启也不会好转）。其余一律回落到
 * daemon 给的 reason——它是诊断信息，但至少是准确的。
 */

export interface DelegationFailurePayload {
  code: string;
  reason: string;
}

export function describeDelegationFailure(failure: DelegationFailurePayload): string {
  switch (failure.code) {
    case "stop_unrecorded":
      return "上一轮收尾没能上报成功，下一次派活前会自动重试；若仍失败，这个会话可能暂时不能派活。";
    case "stop_unproven":
      return "这个会话有一个旧执行没有被证明停止，暂时不能派活；重启应用不会清除，需要人工解封。";
    default:
      return failure.reason;
  }
}

export function delegationWarningFor(
  ready: boolean,
  failure: DelegationFailurePayload | null | undefined,
): string | null {
  if (ready || !failure) return null;
  return describeDelegationFailure(failure);
}
