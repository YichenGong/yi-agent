import {
  createContext,
  useContext,
  useEffect,
  useRef,
  useState,
  type ReactElement,
  type ReactNode,
  type RefObject,
} from "react";

import type {
  DragDropPosition,
  DragDropSubscribe,
} from "../hooks/useDragDropPaths";
import { createDragDropRouter, type DragDropRouter } from "../lib/dragDropRouter";

/**
 * 窗口级拖放路由的上下文。
 *
 * 全局只允许**一次** `getCurrentWebview().onDragDropEvent` 订阅，而落点可能有
 * 多个（底部输入框、右侧文件树）。Provider 持有这一份订阅并喂给
 * `DragDropRouter`，各落点用 `useDragDropTarget` 向同一个 router 注册。
 *
 * router 可由外部传入：`App` 自己既渲染 Provider 又要以 `composerCardRef`
 * 注册目标，而 Context 只能被 Provider **内部**的子树读到——故 App 在顶层
 * `createDragDropRouter()` 并交给 Provider，再把这个同一实例显式传给
 * `useDragDropTarget`，两边共用一份路由。
 */
const DragDropRouterContext = createContext<DragDropRouter | null>(null);

/** 取当前窗口的拖放路由；不在 Provider 内返回 `null`。 */
export function useOptionalDragDropRouter(): DragDropRouter | null {
  return useContext(DragDropRouterContext);
}

/**
 * 安装窗口级拖放订阅，把事件分发给注册在该 Provider 下的所有目标。
 *
 * `isRemote` 为真（iOS/远端）时**完全不订阅**，与旧的 `useDragDropPaths` 一致：
 * 那条路没有 Tauri webview API。订阅的清理与错误处理照搬 `useDragDropPaths`
 * （解析回来时组件可能已卸载要立刻摘掉；被拒只记一笔，不留未处理 rejection）。
 */
export function DragDropProvider({
  subscribe,
  isRemote,
  router,
  children,
}: {
  subscribe: DragDropSubscribe;
  isRemote: boolean;
  /** 外部创建的 router；缺省时 Provider 自己建一个并持有。 */
  router?: DragDropRouter;
  children: ReactNode;
}): ReactElement {
  const ownRef = useRef<DragDropRouter | null>(null);
  if (ownRef.current === null) ownRef.current = createDragDropRouter();
  const activeRouter = router ?? ownRef.current;

  const subscribeRef = useRef(subscribe);
  useEffect(() => {
    subscribeRef.current = subscribe;
  }, [subscribe]);

  useEffect(() => {
    if (isRemote) return;
    let alive = true;
    let unlisten: (() => void) | null = null;

    void subscribeRef
      .current((event) => {
        activeRouter.dispatch(event);
      })
      .then((fn) => {
        // 订阅解析回来时组件可能已经卸载；那样直接摘掉，别把监听留在窗口上。
        if (alive) unlisten = fn;
        else fn();
      })
      .catch((error) => {
        console.error("拖放订阅失败，本窗口的拖入路径功能将不可用", error);
      });

    return () => {
      alive = false;
      unlisten?.();
    };
  }, [isRemote, activeRouter]);

  return (
    <DragDropRouterContext.Provider value={activeRouter}>
      {children}
    </DragDropRouterContext.Provider>
  );
}

/**
 * 把一个 DOM 区域注册为窗口拖放目标。
 *
 * 回调经 ref 读取，登记只随 `router` / `id` / `enabled` 变化——组件每帧重渲染
 * 不会反复注销重登，否则 `activeId` 会被抖掉、高亮闪烁。
 * `active` 由路由的 `onHover` / `onLeave` / `onDrop` 驱动：同一时刻至多一个目标
 * 高亮（router 保证切走必调上一目标的 `onLeave`）。
 *
 * `router` 可显式传入以绕开 Context（`App` 注册自己的输入框目标就是这种），
 * 缺省读 `<DragDropProvider>`。
 */
export function useDragDropTarget({
  id,
  elementRef,
  enabled = true,
  onHover,
  onLeave,
  onDrop,
  router: explicitRouter,
}: {
  id: string;
  elementRef: RefObject<HTMLElement | null>;
  enabled?: boolean;
  onHover?: (cssPos: DragDropPosition) => void;
  onLeave?: () => void;
  onDrop: (paths: string[], cssPos: DragDropPosition) => void;
  router?: DragDropRouter;
}): { active: boolean } {
  const contextRouter = useContext(DragDropRouterContext);
  const router = explicitRouter ?? contextRouter;
  const [active, setActive] = useState(false);

  const onHoverRef = useRef(onHover);
  const onLeaveRef = useRef(onLeave);
  const onDropRef = useRef(onDrop);
  useEffect(() => {
    onHoverRef.current = onHover;
    onLeaveRef.current = onLeave;
    onDropRef.current = onDrop;
  }, [onHover, onLeave, onDrop]);

  useEffect(() => {
    if (router === null || !enabled) {
      setActive(false);
      return;
    }
    const unregister = router.register({
      id,
      getElement: () => elementRef.current,
      onHover: (cssPos) => {
        setActive(true);
        onHoverRef.current?.(cssPos);
      },
      onLeave: () => {
        setActive(false);
        onLeaveRef.current?.();
      },
      onDrop: (paths, cssPos) => {
        setActive(false);
        onDropRef.current(paths, cssPos);
      },
    });
    return () => {
      unregister();
      setActive(false);
    };
  }, [router, id, enabled, elementRef]);

  return { active };
}
