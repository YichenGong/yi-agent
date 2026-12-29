import { useEffect, useRef, useState, type RefObject } from "react";
import { isWindows } from "../lib/platform";

/**
 * Tauri 拖放事件的形状（`@tauri-apps/api/webview` 的 `DragDropEvent`）。
 *
 * 这里自己声明一份而不是 import 那个类型：远端（iOS）构建不该因为类型引用而把
 * `@tauri-apps/api` 拉进静态图（本仓库一律**动态** import 它，见 `App.tsx`）。
 * 结构上与真类型一致，`App` 里那一层 subscribe 直接把它转发进来。
 */
export type DragDropPosition = { x: number; y: number };

export type DragDropPayload =
  | { type: "enter"; paths: string[]; position: DragDropPosition }
  | { type: "over"; position: DragDropPosition }
  | { type: "drop"; paths: string[]; position: DragDropPosition }
  | { type: "leave" };

/** 注入的订阅接缝：返回的 Promise 解析为 `unlisten`。 */
export type DragDropSubscribe = (handler: (event: DragDropPayload) => void) => Promise<() => void>;

/**
 * 把 Tauri 交来的拖拽坐标换算成 CSS 像素。
 *
 * `position` 来自 Tauri 的 `DragDropEvent`，类型标注为 `PhysicalPosition`，但实际单位因平台而异
 * （已核对 `wry 0.55.1` 与 `tauri-runtime-wry 2.11.4` 源码，升级 Tauri / wry 时需复核）：
 * - Windows（`wry/src/webview2/drag_drop.rs`）：经 Win32 `ScreenToClient` 产出**物理像素**，需除以 `devicePixelRatio`。
 * - macOS（`wry/src/wkwebview/drag_drop.rs`）：用 AppKit `draggingLocation()` / `NSView::frame()` 产出**逻辑点（CSS 像素）**；
 *   Linux（`wry/src/webkitgtk/drag_drop.rs`）：GTK 回调同样给逻辑像素。
 *   `tauri-runtime-wry 2.11.4`（`src/lib.rs`）直接把 `(x, y)` 装进 `PhysicalPosition` 而未乘 `scale_factor`，
 *   因此在 macOS / Linux Retina/HiDPI 屏上不能再除以 `devicePixelRatio`，否则坐标减半导致落点完全偏移。
 *
 * 端到端只有这一处做除法：`dragHitsTarget` 与窗口级路由都调用它，保证平台规则一致。
 * `ratio` 非正（坏值）时退回 1。
 */
export function toCssDropPosition(
  position: DragDropPosition,
  ratio: number = isWindows() ? (globalThis.devicePixelRatio || 1) : 1,
): DragDropPosition {
  const scale = ratio > 0 ? ratio : 1;
  return { x: position.x / scale, y: position.y / scale };
}

/**
 * 拖拽点是否落在 `el` 的矩形内（坐标先经 `toCssDropPosition` 换算）。
 *
 * 边界取「左闭右开」：与 `elementFromPoint` 一类的命中语义一致，且矩形相邻时
 * 不会出现一个点同时命中两个框。
 */
export function dragHitsTarget(
  el: HTMLElement | null,
  position: DragDropPosition,
  ratio: number = isWindows() ? (globalThis.devicePixelRatio || 1) : 1,
): boolean {
  if (el === null) return false;
  const { x, y } = toCssDropPosition(position, ratio);
  const r = el.getBoundingClientRect();
  return x >= r.left && x < r.right && y >= r.top && y < r.bottom;
}

/**
 * 订阅窗口级拖放事件，判定落点是否在 `targetRef` 上，并给出高亮状态。
 *
 * 为什么挂在窗口级而不是把监听装在输入框上：拖放事件是窗口级的，而输入框在
 * 看板视图/无会话时不渲染——监听随组件装卸会漏掉 `leave` 一类的边界。这里订阅
 * 一次、整窗口有效，落点仍由 `targetRef` 的矩形决定。
 *
 * `isRemote` 为真（iOS/远端）时**完全不订阅**：那条路没有 Tauri webview API。
 * `subscribe` / `onDrop` / `targetRef` 都经 ref 读取，故调用方不必为每次渲染
 * 重建订阅（重建会漏事件）。
 */
export function useDragDropPaths({
  subscribe,
  isRemote,
  targetRef,
  onDrop,
}: {
  subscribe: DragDropSubscribe;
  isRemote: boolean;
  targetRef: RefObject<HTMLElement | null>;
  onDrop: (paths: string[]) => void;
}): { active: boolean } {
  const [active, setActive] = useState(false);
  const subscribeRef = useRef(subscribe);
  const onDropRef = useRef(onDrop);
  useEffect(() => {
    subscribeRef.current = subscribe;
    onDropRef.current = onDrop;
  }, [subscribe, onDrop]);

  useEffect(() => {
    if (isRemote) return;
    let alive = true;
    let unlisten: (() => void) | null = null;

    void subscribeRef
      .current((event) => {
        if (event.type === "enter" || event.type === "over") {
          setActive(dragHitsTarget(targetRef.current, event.position));
          return;
        }
        if (event.type === "leave") {
          setActive(false);
          return;
        }
        const hit = dragHitsTarget(targetRef.current, event.position);
        setActive(false);
        if (hit && event.paths.length > 0) onDropRef.current(event.paths);
      })
      .then((fn) => {
        // 订阅解析回来时组件可能已经卸载：那时直接摘掉，别把监听留在窗口上。
        if (alive) unlisten = fn;
        else fn();
      })
      .catch((error) => {
        // 真实通路上这里会拒：动态 import 取不到 chunk（升级后常见），或
        // `listen` 因权限/能力回归被拒。不接住就成了未处理的 rejection，
        // 拖放会静默失效且不留任何痕迹——正是本仓库吃过亏的那一类。
        // 远端路径压根不会走到这里（上面已 return），故不必再判 `isRemote`。
        console.error("拖放订阅失败，本窗口的拖入路径功能将不可用", error);
      });

    return () => {
      alive = false;
      unlisten?.();
    };
  }, [isRemote, targetRef]);

  return { active };
}
