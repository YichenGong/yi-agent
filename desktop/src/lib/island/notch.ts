import { islandModelIsEmpty, type IslandModel } from "./model";

export interface ScreenNotchInfo {
  hasNotch: boolean;
  notchWidth: number;
  notchHeight: number;
  screenWidth: number;
}

export const DEFAULT_SCREEN_NOTCH: ScreenNotchInfo = {
  hasNotch: false,
  notchWidth: 0,
  notchHeight: 0,
  screenWidth: 0,
};

export const ISLAND_EAR_WIDTH_PX = 10;
export const ISLAND_BODY_WIDTH_PX = 472;
export const ISLAND_EXPANDED_WIDTH_PX = ISLAND_BODY_WIDTH_PX + ISLAND_EAR_WIDTH_PX * 2;
export const COMPACT_WING_WIDTH_PX = 84;
export const COMPACT_NO_NOTCH_BODY_WIDTH_PX = 200;
export const COMPACT_MIN_HEIGHT_PX = 32;
export const EXPANDED_NO_NOTCH_TOP_PADDING_PX = 10;

export interface CompactSize {
  bodyWidth: number;
  totalWidth: number;
  height: number;
  notchSpacerWidth: number;
}

export function computeCompactSize(screen: ScreenNotchInfo): CompactSize {
  if (screen.hasNotch && screen.notchWidth > 0) {
    const notchSpacerWidth = Math.round(screen.notchWidth);
    const bodyWidth = notchSpacerWidth + COMPACT_WING_WIDTH_PX * 2;
    const height = Math.max(COMPACT_MIN_HEIGHT_PX, Math.round(screen.notchHeight));
    return {
      bodyWidth,
      totalWidth: bodyWidth + ISLAND_EAR_WIDTH_PX * 2,
      height,
      notchSpacerWidth,
    };
  }
  return {
    bodyWidth: COMPACT_NO_NOTCH_BODY_WIDTH_PX,
    totalWidth: COMPACT_NO_NOTCH_BODY_WIDTH_PX + ISLAND_EAR_WIDTH_PX * 2,
    height: COMPACT_MIN_HEIGHT_PX,
    notchSpacerWidth: 0,
  };
}

export function computeExpandedHeaderHeight(screen: ScreenNotchInfo): number {
  if (screen.hasNotch && screen.notchHeight > 0) {
    return Math.max(COMPACT_MIN_HEIGHT_PX, Math.round(screen.notchHeight));
  }
  return EXPANDED_NO_NOTCH_TOP_PADDING_PX;
}

export type WingTone = "neutral" | "warning" | "danger" | "success";

export interface CompactWingContent {
  kind: "spinner" | "icon";
  icon?: string;
  label?: string;
  tone: WingTone;
}

export interface CompactWings {
  left: CompactWingContent;
  right: CompactWingContent;
  ariaLabel: string;
}

export function buildCompactWings(model: IslandModel): CompactWings | null {
  if (islandModelIsEmpty(model)) return null;

  const runningCount = model.running.length;
  const awaitingCount = model.awaiting.length;
  const finishedCount = model.finished.length + model.finishedOverflow;
  const hasFailed = model.finished.some((item) => item.outcome === "failed");

  if (runningCount > 0 && (awaitingCount > 0 || finishedCount > 0)) {
    if (awaitingCount > 0) {
      return {
        left: { kind: "spinner", label: String(runningCount), tone: "neutral" },
        right: { kind: "icon", icon: "⏸", label: String(awaitingCount), tone: "warning" },
        ariaLabel: `${runningCount} 个运行中，${awaitingCount} 个待审批`,
      };
    }
    const tone: WingTone = hasFailed ? "danger" : "success";
    const icon = hasFailed ? "✗" : "✓";
    return {
      left: { kind: "spinner", label: String(runningCount), tone: "neutral" },
      right: { kind: "icon", icon, label: String(finishedCount), tone },
      ariaLabel: hasFailed
        ? `${runningCount} 个运行中，${finishedCount} 个已完成（含失败）`
        : `${runningCount} 个运行中，${finishedCount} 个已完成`,
    };
  }

  if (runningCount > 0) {
    return {
      left: { kind: "spinner", tone: "neutral" },
      right: { kind: "icon", label: `${runningCount} 运行`, tone: "neutral" },
      ariaLabel: `${runningCount} 个运行中`,
    };
  }

  if (awaitingCount > 0) {
    return {
      left: { kind: "icon", icon: "⏸", tone: "warning" },
      right: { kind: "icon", label: `${awaitingCount} 待审`, tone: "warning" },
      ariaLabel: `${awaitingCount} 个待审批`,
    };
  }

  const tone: WingTone = hasFailed ? "danger" : "success";
  const icon = hasFailed ? "✗" : "✓";
  return {
    left: { kind: "icon", icon, tone },
    right: { kind: "icon", label: `${finishedCount} 完成`, tone },
    ariaLabel: hasFailed ? `${finishedCount} 个已完成（含失败）` : `${finishedCount} 个已完成`,
  };
}
