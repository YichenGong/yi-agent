/** @vitest-environment jsdom */
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useRef } from "react";
import {
  DragDropProvider,
  useDragDropTarget,
  useOptionalDragDropRouter,
} from "./DragDropContext";
import { createDragDropRouter } from "../lib/dragDropRouter";
import type { DragDropPayload, DragDropSubscribe } from "../hooks/useDragDropPaths";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function box(left: number, top: number, width: number, height: number): HTMLElement {
  const el = document.createElement("div");
  el.getBoundingClientRect = () =>
    ({
      left,
      top,
      right: left + width,
      bottom: top + height,
      width,
      height,
      x: left,
      y: top,
      toJSON: () => ({}),
    }) as DOMRect;
  return el;
}

function fakeSubscribe() {
  const handlerBox: { fn: ((e: DragDropPayload) => void) | null } = { fn: null };
  const subscribe: DragDropSubscribe = async (handler) => {
    handlerBox.fn = handler;
    return () => {};
  };
  return { subscribe, handlerBox };
}

/** 一个暴露 active 文本的测试目标，便于断言高亮状态。 */
function Target({
  id,
  el,
  enabled = true,
  onDrop,
}: {
  id: string;
  el: HTMLElement;
  enabled?: boolean;
  onDrop?: (paths: string[], cssPos: { x: number; y: number }) => void;
}) {
  const ref = useRef<HTMLElement | null>(el);
  const { active } = useDragDropTarget({
    id,
    elementRef: ref,
    enabled,
    onDrop: onDrop ?? (() => {}),
  });
  return <span data-testid={`active-${id}`}>{String(active)}</span>;
}

describe("DragDropProvider", () => {
  it("subscribes once and dispatches to the hit target, toggling active", async () => {
    const { subscribe, handlerBox } = fakeSubscribe();
    const el = box(0, 0, 100, 100);
    const onDrop = vi.fn();
    const view = render(
      <DragDropProvider subscribe={subscribe} isRemote={false}>
        <Target id="t" el={el} onDrop={onDrop} />
      </DragDropProvider>,
    );
    await act(async () => {});
    act(() => handlerBox.fn!({ type: "over", position: { x: 50, y: 50 } }));
    expect(view.getByTestId("active-t").textContent).toBe("true");
    act(() => handlerBox.fn!({ type: "over", position: { x: 200, y: 200 } }));
    expect(view.getByTestId("active-t").textContent).toBe("false");
    act(() => handlerBox.fn!({ type: "drop", paths: ["/a"], position: { x: 50, y: 50 } }));
    expect(onDrop).toHaveBeenCalledWith(["/a"], { x: 50, y: 50 });
  });

  it("does not subscribe when isRemote", async () => {
    const { subscribe, handlerBox } = fakeSubscribe();
    const el = box(0, 0, 100, 100);
    render(
      <DragDropProvider subscribe={subscribe} isRemote>
        <Target id="t" el={el} />
      </DragDropProvider>,
    );
    await act(async () => {});
    expect(handlerBox.fn).toBeNull();
  });

  it("an explicit router works outside a provider", async () => {
    const router = createDragDropRouter(() => 1);
    const el = box(0, 0, 100, 100);
    const onDrop = vi.fn();
    render(
      <DragDropProvider subscribe={fakeSubscribe().subscribe} isRemote={false} router={router}>
        <ExternalTarget el={el} onDrop={onDrop} router={router} />
      </DragDropProvider>,
    );
    act(() => router.dispatch({ type: "drop", paths: ["/b"], position: { x: 10, y: 10 } }));
    expect(onDrop).toHaveBeenCalledWith(["/b"], { x: 10, y: 10 });
  });

  it("exposes the router through context", () => {
    let seen: unknown = null;
    function Probe() {
      seen = useOptionalDragDropRouter();
      return null;
    }
    render(
      <DragDropProvider subscribe={fakeSubscribe().subscribe} isRemote={false}>
        <Probe />
      </DragDropProvider>,
    );
    expect(seen).not.toBeNull();
  });
});

function ExternalTarget({
  el,
  onDrop,
  router,
}: {
  el: HTMLElement;
  onDrop: (paths: string[], cssPos: { x: number; y: number }) => void;
  router: ReturnType<typeof createDragDropRouter>;
}) {
  const ref = useRef<HTMLElement | null>(el);
  useDragDropTarget({ id: "ext", elementRef: ref, onDrop, router });
  return null;
}
