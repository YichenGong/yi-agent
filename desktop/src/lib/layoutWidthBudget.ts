import { MIN_SIDEBAR_WIDTH } from "./sidebarWidth";
import { MIN_PANEL_WIDTH } from "./panelWidth";

/** 桌面端主会话列的保底宽度（px），防止左右两栏同时展开时把正文挤碎或归零。 */
export const MIN_MAIN_WIDTH = 360;

/** 右侧详情栏占整个视口宽度的最大比例（与历史单栏上限保持一致）。 */
export const DETAIL_VIEWPORT_SAFETY_RATIO = 0.6;

export interface DesktopLayoutBudgetInput {
  /** 当前窗口视口宽度（px）；非有限数或 <= 0 时视为未知，原样返回期望宽度。 */
  viewportWidth: number;
  sidebarOpen: boolean;
  desiredSidebarWidth: number;
  detailOpen: boolean;
  desiredDetailWidth: number;
}

export interface DesktopLayoutBudgetResult {
  sidebarWidth: number;
  detailWidth: number;
  mainWidth: number;
}

/**
 * 统一分配桌面端水平三栏（左侧栏 + 主会话区 + 右侧详情栏）的展示宽度。
 *
 * - 优先保障主会话区至少获得 `MIN_MAIN_WIDTH`（若视口本身小于该值，则侧栏退让为 0）。
 * - 仅返回临时展示宽度，绝不修改用户持久化在 localStorage 的期望宽度。
 */
export function computeDesktopLayoutWidths(
  input: DesktopLayoutBudgetInput,
): DesktopLayoutBudgetResult {
  const desiredLeft = input.sidebarOpen ? Math.max(0, input.desiredSidebarWidth) : 0;
  const desiredRight = input.detailOpen ? Math.max(0, input.desiredDetailWidth) : 0;

  if (!Number.isFinite(input.viewportWidth) || input.viewportWidth <= 0) {
    return {
      sidebarWidth: desiredLeft,
      detailWidth: desiredRight,
      mainWidth: 0,
    };
  }

  const viewportWidth = Math.floor(input.viewportWidth);
  const railBudget = Math.max(0, viewportWidth - MIN_MAIN_WIDTH);
  const detailHardCap = Math.floor(viewportWidth * DETAIL_VIEWPORT_SAFETY_RATIO);

  if (!input.sidebarOpen && !input.detailOpen) {
    return { sidebarWidth: 0, detailWidth: 0, mainWidth: viewportWidth };
  }

  if (input.sidebarOpen && !input.detailOpen) {
    const sidebarWidth = Math.min(desiredLeft, railBudget);
    return {
      sidebarWidth,
      detailWidth: 0,
      mainWidth: viewportWidth - sidebarWidth,
    };
  }

  if (!input.sidebarOpen && input.detailOpen) {
    const detailWidth = Math.min(desiredRight, detailHardCap, railBudget);
    return {
      sidebarWidth: 0,
      detailWidth,
      mainWidth: viewportWidth - detailWidth,
    };
  }

  // 左右双栏同时打开
  const cappedDetail = Math.min(desiredRight, detailHardCap);
  if (desiredLeft + cappedDetail <= railBudget) {
    return {
      sidebarWidth: desiredLeft,
      detailWidth: cappedDetail,
      mainWidth: viewportWidth - desiredLeft - cappedDetail,
    };
  }

  const minSum = MIN_SIDEBAR_WIDTH + MIN_PANEL_WIDTH;
  if (railBudget >= minSum) {
    const extra = railBudget - minSum;
    const leftNeed = Math.max(0, desiredLeft - MIN_SIDEBAR_WIDTH);
    const rightNeed = Math.max(0, cappedDetail - MIN_PANEL_WIDTH);
    const totalNeed = leftNeed + rightNeed;

    if (totalNeed === 0) {
      return {
        sidebarWidth: MIN_SIDEBAR_WIDTH,
        detailWidth: MIN_PANEL_WIDTH,
        mainWidth: viewportWidth - minSum,
      };
    }

    const leftExtra = Math.min(leftNeed, Math.round((extra * leftNeed) / totalNeed));
    const rightExtra = Math.min(rightNeed, extra - leftExtra);
    const sidebarWidth = MIN_SIDEBAR_WIDTH + leftExtra;
    const detailWidth = MIN_PANEL_WIDTH + rightExtra;
    return {
      sidebarWidth,
      detailWidth,
      mainWidth: viewportWidth - sidebarWidth - detailWidth,
    };
  }

  // 极端窄桌面窗口（768..819px）：按最小宽度比例缩减两栏，仍保住主区
  const sidebarWidth = Math.floor((railBudget * MIN_SIDEBAR_WIDTH) / minSum);
  const detailWidth = railBudget - sidebarWidth;
  return {
    sidebarWidth,
    detailWidth,
    mainWidth: viewportWidth - sidebarWidth - detailWidth,
  };
}
