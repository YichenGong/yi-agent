/** @vitest-environment jsdom */
import { describe, expect, it, vi } from "vitest";
import { createDragDropRouter } from "./dragDropRouter";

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

describe("createDragDropRouter", () => {
  it("routes hover, leave, and drop exclusively to the matching target", () => {
    const router = createDragDropRouter(() => 1);
    const aHover = vi.fn();
    const aLeave = vi.fn();
    const aDrop = vi.fn();
    const bHover = vi.fn();
    const bLeave = vi.fn();
    const bDrop = vi.fn();

    const elA = box(0, 0, 200, 200);
    const elB = box(300, 0, 200, 200);

    router.register({ id: "a", getElement: () => elA, onHover: aHover, onLeave: aLeave, onDrop: aDrop });
    router.register({ id: "b", getElement: () => elB, onHover: bHover, onLeave: bLeave, onDrop: bDrop });

    router.dispatch({ type: "over", position: { x: 50, y: 50 } });
    expect(aHover).toHaveBeenCalledWith({ x: 50, y: 50 });
    expect(bHover).not.toHaveBeenCalled();

    // Move to B -> A receives leave, B receives hover
    router.dispatch({ type: "over", position: { x: 350, y: 50 } });
    expect(aLeave).toHaveBeenCalledTimes(1);
    expect(bHover).toHaveBeenCalledWith({ x: 350, y: 50 });

    // Drop on B -> B receives paths + cssPos and leave cleanup
    router.dispatch({ type: "drop", paths: ["/tmp/x.txt"], position: { x: 350, y: 50 } });
    expect(bDrop).toHaveBeenCalledWith(["/tmp/x.txt"], { x: 350, y: 50 });
    expect(aDrop).not.toHaveBeenCalled();
    expect(bLeave).toHaveBeenCalledTimes(1);
  });

  it("scales coordinates using provided ratio (Windows DPR)", () => {
    const router = createDragDropRouter(() => 2);
    const onDrop = vi.fn();
    const el = box(100, 100, 100, 100);
    router.register({ id: "t", getElement: () => el, onDrop });

    router.dispatch({ type: "drop", paths: ["C:\\a.txt"], position: { x: 250, y: 250 } });
    expect(onDrop).toHaveBeenCalledWith(["C:\\a.txt"], { x: 125, y: 125 });
  });

  it("stale unregister of a superseded target does not leave or remove the replacement", () => {
    const router = createDragDropRouter(() => 1);
    const el = box(0, 0, 100, 100);
    const oldLeave = vi.fn();
    const oldDrop = vi.fn();
    const newLeave = vi.fn();
    const newDrop = vi.fn();
    const newHover = vi.fn();

    const unregisterOld = router.register({
      id: "same",
      getElement: () => el,
      onLeave: oldLeave,
      onDrop: oldDrop,
    });
    // Replace the registration with another object under the same id.
    router.register({
      id: "same",
      getElement: () => el,
      onHover: newHover,
      onLeave: newLeave,
      onDrop: newDrop,
    });

    router.dispatch({ type: "over", position: { x: 10, y: 10 } });
    expect(newHover).toHaveBeenCalledWith({ x: 10, y: 10 });

    // Stale cleanup fires while the replacement is the active target.
    unregisterOld();
    expect(newLeave).not.toHaveBeenCalled();
    expect(oldLeave).not.toHaveBeenCalled();

    // The replacement is still registered and routing works.
    router.dispatch({ type: "over", position: { x: 20, y: 20 } });
    expect(newHover).toHaveBeenCalledWith({ x: 20, y: 20 });
    router.dispatch({ type: "drop", paths: ["/x"], position: { x: 10, y: 10 } });
    expect(newDrop).toHaveBeenCalledWith(["/x"], { x: 10, y: 10 });
    expect(oldDrop).not.toHaveBeenCalled();
  });

  it("leave event calls onLeave on the active target and clears highlight", () => {
    const router = createDragDropRouter(() => 1);
    const el = box(0, 0, 100, 100);
    const onHover = vi.fn();
    const onLeave = vi.fn();
    router.register({ id: "t", getElement: () => el, onHover, onLeave, onDrop: vi.fn() });

    router.dispatch({ type: "enter", paths: [], position: { x: 5, y: 5 } });
    expect(onHover).toHaveBeenCalledTimes(1);
    router.dispatch({ type: "leave" });
    expect(onLeave).toHaveBeenCalledTimes(1);
    // Already cleared: another leave is a no-op.
    router.dispatch({ type: "leave" });
    expect(onLeave).toHaveBeenCalledTimes(1);
  });

  it("ignores disabled targets and skips drop for empty paths", () => {
    const router = createDragDropRouter(() => 1);
    const el = box(0, 0, 100, 100);
    const onHover = vi.fn();
    const onDrop = vi.fn();
    let enabled = true;
    router.register({
      id: "t",
      getElement: () => el,
      enabled: () => enabled,
      onHover,
      onDrop,
    });

    enabled = false;
    router.dispatch({ type: "over", position: { x: 5, y: 5 } });
    expect(onHover).not.toHaveBeenCalled();

    enabled = true;
    router.dispatch({ type: "over", position: { x: 5, y: 5 } });
    expect(onHover).toHaveBeenCalledTimes(1);

    router.dispatch({ type: "drop", paths: [], position: { x: 5, y: 5 } });
    expect(onDrop).not.toHaveBeenCalled();
  });
});
