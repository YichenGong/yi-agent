import { toCssDropPosition, type DragDropPayload, type DragDropPosition } from "../hooks/useDragDropPaths";
import { isWindows } from "./platform";

/**
 * 窗口级拖放事件的多目标分发器（纯逻辑，无 React / Tauri 依赖）。
 *
 * 为什么要有这一层：Tauri 的 `onDragDropEvent` 是窗口级的，而落点可能不止一个
 * （底部输入框、右侧文件树）。每个目标各订阅一次会与「全局唯一一次订阅」的约束
 * 冲突，也会让 `leave` 一类的边界事件难以协调。这里订阅一次、按当前指针命中的
 * 矩形把 `hover` / `leave` / `drop` 排他地转发给一个目标，且同一时刻至多有一个
 * `activeId`，切走时保证上一目标收到 `onLeave`，高亮不会残留。
 */
export interface DropTargetRegistration {
  id: string;
  getElement: () => HTMLElement | null;
  /** 返回 false 时跳过该目标（例如当前无可落点的会话）。 */
  enabled?: () => boolean;
  onHover?: (cssPos: DragDropPosition) => void;
  onLeave?: () => void;
  onDrop: (paths: string[], cssPos: DragDropPosition) => void;
}

export interface DragDropRouter {
  register(target: DropTargetRegistration): () => void;
  dispatch(event: DragDropPayload): void;
}

/** 默认比例：仅 Windows 的物理像素需除以 `devicePixelRatio`（与 `dragHitsTarget` 同规则）。 */
function defaultRatio(): number {
  return isWindows() ? globalThis.devicePixelRatio || 1 : 1;
}

/**
 * 创建路由。`getRatio` 可注入，便于单测直接覆盖 Windows 高 DPI 的换算。
 *
 * 命中语义与 `dragHitsTarget` 一致：左闭右开，按注册顺序取第一个命中的目标。
 */
export function createDragDropRouter(getRatio: () => number = defaultRatio): DragDropRouter {
  const targets = new Map<string, DropTargetRegistration>();
  let activeId: string | null = null;

  function hitTest(cssPos: DragDropPosition): DropTargetRegistration | null {
    for (const target of targets.values()) {
      if (target.enabled && !target.enabled()) continue;
      const el = target.getElement();
      if (el === null) continue;
      const r = el.getBoundingClientRect();
      if (cssPos.x >= r.left && cssPos.x < r.right && cssPos.y >= r.top && cssPos.y < r.bottom) {
        return target;
      }
    }
    return null;
  }

  /** 清掉当前高亮并通知其 `onLeave`；没有活动目标时是空操作。 */
  function leaveActive(): void {
    if (activeId === null) return;
    const prev = targets.get(activeId);
    activeId = null;
    prev?.onLeave?.();
  }

  function hover(cssPos: DragDropPosition): void {
    const hit = hitTest(cssPos);
    const nextId = hit?.id ?? null;
    if (nextId !== activeId) {
      leaveActive();
      activeId = nextId;
    }
    hit?.onHover?.(cssPos);
  }

  return {
    register(target) {
      if (activeId === target.id) leaveActive();
      targets.set(target.id, target);
      return () => {
        // 同 id 被新注册覆盖时，旧注册的清理不得影响新目标：既不能摘掉它，
        // 也不能因为 id 相同就对它触发 onLeave。
        if (targets.get(target.id) !== target) return;
        if (activeId === target.id) leaveActive();
        targets.delete(target.id);
      };
    },

    dispatch(event) {
      if (event.type === "enter" || event.type === "over") {
        hover(toCssDropPosition(event.position, getRatio()));
        return;
      }
      if (event.type === "leave") {
        leaveActive();
        return;
      }
      // drop：先做命中判定再清高亮——清高亮会触发上一目标的 onLeave，但不得影响
      // 这次落点判定（两个目标相邻时尤其如此）。
      const cssPos = toCssDropPosition(event.position, getRatio());
      const hit = hitTest(cssPos);
      leaveActive();
      if (hit && event.paths.length > 0) hit.onDrop(event.paths, cssPos);
    },
  };
}
