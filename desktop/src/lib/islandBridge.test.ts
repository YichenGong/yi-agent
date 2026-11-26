import { describe, expect, it } from "vitest";
import { collectIslandInputs } from "./islandBridge";
import { ThreadStore } from "./threadStore";
import type { ThreadSummary, WorkspaceGroup } from "./protocol";

/** 造一条最小 ThreadSummary：只填必填字段，可选字段留空即「旧服务端」。 */
function summary(id: string, title: string): ThreadSummary {
  return {
    thread_id: id,
    cwd: "/tmp",
    model: "m",
    created_at: 0,
    updated_at: 0,
    title,
  };
}

/** 注意字段名是 `workspace` 而不是 `cwd`（`protocol.ts:278-284`）。 */
function group(threads: ThreadSummary[]): WorkspaceGroup {
  return { workspace: "/tmp", exists: true, threads };
}

describe("collectIslandInputs", () => {
  it("returns nothing for an empty store", () => {
    const store = new ThreadStore();
    expect(collectIslandInputs([], [], store)).toEqual([]);
  });

  it("reads status and unread from the store, title from the list", () => {
    const store = new ThreadStore();
    store.view("a").status = "running";
    const inputs = collectIslandInputs([group([summary("a", "重构登录")])], [], store);
    expect(inputs).toHaveLength(1);
    expect(inputs[0]).toEqual({
      threadId: "a",
      title: "重构登录",
      status: "running",
      unread: false,
      outcome: null,
      completedAt: 0,
      // Task 2 让 `awaitingSince` 成为必填字段；本分支还没接上真实来源
      // （那是 Task 4），故此处恒为 null。
      awaitingSince: null,
    });
  });

  // 刚改名的会话只在一个列表里更新过，另一份还是旧标题。两份都要查。
  it("prefers the pinned copy's title when the thread is pinned", () => {
    const store = new ThreadStore();
    store.view("a");
    const inputs = collectIslandInputs(
      [group([summary("a", "旧标题")])],
      [summary("a", "新标题")],
      store,
    );
    expect(inputs[0].title).toBe("新标题");
  });

  it("does not emit duplicates for a pinned thread", () => {
    const store = new ThreadStore();
    store.view("a");
    const inputs = collectIslandInputs([group([summary("a", "A")])], [summary("a", "A")], store);
    expect(inputs).toHaveLength(1);
  });

  it("skips threads the store has never seen", () => {
    // 列表里有、store 里没有 = 还没来得及建视图，此时没有权威状态可报。
    const store = new ThreadStore();
    const inputs = collectIslandInputs([group([summary("ghost", "G")])], [], store);
    expect(inputs).toEqual([]);
  });

  it("carries the outcome from the session", () => {
    const store = new ThreadStore();
    const view = store.view("a");
    view.session.lastStatus = "failed";
    const inputs = collectIslandInputs([group([summary("a", "A")])], [], store);
    expect(inputs[0].outcome).toBe("failed");
  });

  it("carries the completion watermark", () => {
    const store = new ThreadStore();
    const view = store.view("a");
    view.unread = true;
    view.lastCompletedAt = 12345;
    const inputs = collectIslandInputs([group([summary("a", "A")])], [], store);
    expect(inputs[0].completedAt).toBe(12345);
    expect(inputs[0].unread).toBe(true);
  });
});
