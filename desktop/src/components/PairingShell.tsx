/**
 * 配对 / 重配视图（原 `App.tsx` 里的 `shell` 常量）。
 *
 * 只是把两段 `PairingScreen` 的 props 摆出来，不含任何数据派生；抽出来的原因
 * 是它挂在 `App` 里占了 60 多行，而它与主界面没有任何共享状态。
 *
 * 为什么它是组件而不是早退 `return`：`App` 在它之后还有 effect（环境订阅、
 * `switchSlot` 的转发 ref），早退会让两次渲染经历的 hook 数不同，React 会报
 * "Rendered more hooks than during the previous render"。所以它只负责「渲染
 * 哪一个」，由 `App` 在最后统一挑视图。
 */
import { PairingScreen } from "./PairingScreen";
import { storedRemoteConfig, type StorageLike } from "../lib/remoteConfig";
import { defaultRedeem } from "../pairing";

export interface PairingShellProps {
  /** 当前是否处于「重配」（连接失效后回到配对页）。 */
  repairing: boolean;
  /** 重配页的提示文案（为什么被弹回来）。 */
  repairNotice: string | null;
  /** 浏览器首启 `?pair=` 兑换失败时的提示（非重配页也展示）。 */
  pairingNotice?: string;
  /** 配对成功：落盘后重置缓存范围并 bump 版本号，触发重建连接。 */
  onPaired: () => void;
  /** 重配页「取消」：退出重配并记住用户已经答过。 */
  onCancelRepair: () => void;
  /** 重配成功：先清内存串数据再 bump 版本号（见 `App` 的注释）。 */
  onRepaired: () => void;
}

/** 读不到全局 storage 时的空实现（隐私模式等），与 `lib/platform.ts` 同形。 */
const emptyStorageLike: StorageLike = {
  getItem: () => null,
  setItem: () => {},
  removeItem: () => {},
};

export function PairingShell({
  repairing,
  repairNotice,
  pairingNotice,
  onPaired,
  onCancelRepair,
  onRepaired,
}: PairingShellProps) {
  if (!repairing) {
    return (
      <PairingScreen
        notice={pairingNotice}
        onPaired={onPaired}
        redeem={defaultRedeem}
      />
    );
  }
  return (
    <PairingScreen
      // 预填当前已存地址（用户可改可重扫）；读不到时留空，不影响提交。
      initialUrl={
        storedRemoteConfig(
          (globalThis.localStorage as StorageLike | undefined) ??
            emptyStorageLike,
        )?.url
      }
      notice={repairNotice ?? undefined}
      onCancel={onCancelRepair}
      onPaired={onRepaired}
      redeem={defaultRedeem}
    />
  );
}
