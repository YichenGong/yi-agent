/**
 * 模型切换后清理「已记住但不再受支持」的 reasoning effort。
 *
 * 规格 §2.3：在已有会话或草稿态切模型成功后，若新模型不支持当前记忆的
 * `reasoningEffort`，同时把它清成 `null`（跟随模型默认）。能力数据只在
 * `model/list` 清单里，故这里读一次清单再判断；清单读不到或能力未知时**不清理**
 * （能力未知按「七档都可用」的既有口径处理，不能凭未知把用户设置抹掉）。
 */
import { listModels, type ModelRpc } from "./models";
import { entrySupportedEfforts } from "./modelPicker";
import { patchNewThreadDefaults, readNewThreadDefaults } from "./newThreadDefaults";
import type { Slot } from "./slots";

export interface ClearRememberedEffortResult {
  /** 是否真的把记忆值清成了 `null`。 */
  cleared: boolean;
  /** 清理前的记忆值（或读取时的值）。 */
  previous: string | null;
  /** 清理后的记忆值。 */
  next: string | null;
}

export async function clearUnsupportedRememberedEffort(
  call: ModelRpc,
  slot: Slot,
  modelRef: string | null,
): Promise<ClearRememberedEffortResult> {
  const initial = readNewThreadDefaults(slot);
  const previous = initial.reasoningEffort ?? null;
  if (previous === null) return { cleared: false, previous, next: null };

  let supported: string[] | null;
  try {
    const catalog = await listModels(call);
    supported = entrySupportedEfforts(catalog, modelRef);
  } catch {
    return {
      cleared: false,
      previous,
      next: readNewThreadDefaults(slot).reasoningEffort ?? null,
    };
  }
  if (supported === null) return { cleared: false, previous, next: previous };

  // 异步读清单期间用户可能又改了模型或 effort：只在记忆仍指向本次选择的模型、
  // 且 effort 没被改动过时才清理，免得把更新的设置覆盖掉。
  const now = readNewThreadDefaults(slot);
  const current = now.reasoningEffort ?? null;
  if (current === null) return { cleared: false, previous, next: null };
  if ((now.modelRef ?? null) !== modelRef) return { cleared: false, previous, next: current };
  if (current !== previous) return { cleared: false, previous, next: current };
  if (supported.includes(current)) return { cleared: false, previous, next: current };

  patchNewThreadDefaults(slot, { reasoningEffort: null });
  return { cleared: true, previous, next: null };
}
