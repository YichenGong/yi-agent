import { describe, expect, it } from "vitest";
import { collectIslandInputs } from "./islandBridge";
import { ThreadStore } from "./threadStore";
import type { ApprovalRequest, ThreadSummary, WorkspaceGroup } from "./protocol";

/** 造一条最小审批请求。`kind` 的合法值是一组枚举，别手写成别的字符串。 */
const approval = (id: string, threadId: string): ApprovalRequest => ({
  id,
  params: {
    thread_id: threadId,
    turn_id: "u1",
    request_id: 1,
    tool_name: "bash",
    tool_input: {},
    prefix_suggestion: null,
    kind: "Normal",
  },
});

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
      slot: "local",
      threadId: "a",
      title: "重构登录",
      status: "running",
      unread: false,
      outcome: null,
      completedAt: 0,
      // 没有审批请求在等，故为 null。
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

  it("carries awaitingSince through from the store", () => {
    const store = new ThreadStore();
    store.setApproval(approval("perm-1", "a"));
    const inputs = collectIslandInputs([group([summary("a", "重构登录")])], [], store);
    // 必须与 store 里的值相等，而不是「不为 null」：后者分不出真透传与本函数
    // 就地造的 `Date.now()`。造出来的值每帧都变，`islandModelsEqual` 的去抖
    // 就永不生效，等于每帧上报一次并让岛上排序抖动。
    const since = store.peek("a")!.awaitingSince;
    expect(since).not.toBeNull();
    expect(inputs[0].awaitingSince).toBe(since);
  });

  it("reports null when no approval is waiting", () => {
    const store = new ThreadStore();
    store.view("a").status = "running";
    const inputs = collectIslandInputs([group([summary("a", "重构登录")])], [], store);
    expect(inputs[0].awaitingSince).toBeNull();
  });
});
