import { describe, expect, it } from "vitest";
import {
  TranscriptScrollCoordinator,
  type ScrollLayout,
} from "./transcriptScroll";
import type { ViewAnchor } from "./viewAnchor";

const OWNER = "host/t/0/width800";

const anchor: ViewAnchor = { itemId: "i-200", offset: -10 };

function layout(over: Partial<ScrollLayout> = {}): ScrollLayout {
  return {
    owner: OWNER,
    generation: 1,
    maxTop: 9000,
    scrollTop: 5000,
    anchor: null,
    anchorTop: null,
    ...over,
  };
}

function atRest(): TranscriptScrollCoordinator {
  const c = new TranscriptScrollCoordinator(OWNER);
  c.releaseFollow();
  c.acknowledgeWrite(5000, 9000);
  return c;
}

describe("TranscriptScrollCoordinator: reading anchor", () => {
  it("下方增高不能移动读者", () => {
    const c = atRest();
    c.requestRestore(anchor);
    // 第一次布局：锚点行真实位置已知，写回它当初的视口偏移。
    expect(
      c.planLayout(layout({ anchor, anchorTop: 4990, target: { itemId: "i-200", top: 4990 } })),
    ).toEqual({ kind: "write", top: 5000, following: false });
    c.acknowledgeWrite(5000, 9000);

    // 内容在锚点**下方**长高 -> maxTop 变大、scrollTop 不变、锚点坐标不变。
    // 这正是「图片迟到把视口顶走」的形状：整体 scrollHeight 差不能当成上方新增。
    expect(
      c.planLayout(layout({ generation: 2, maxTop: 12000, anchor, anchorTop: 4990 })),
    ).toEqual({ kind: "none" });
  });

  it("上方增高时按锚点实际坐标重新对位", () => {
    const c = atRest();
    c.requestRestore(anchor);
    c.planLayout(layout({ anchor, anchorTop: 4990, target: { itemId: "i-200", top: 4990 } }));
    c.acknowledgeWrite(5000, 9000);

    // 锚点上方多出 240px：锚点行下移到 5230，视口必须跟着下移同样的量。
    expect(
      c.planLayout(layout({ generation: 2, maxTop: 9240, anchor, anchorTop: 5230 })),
    ).toEqual({ kind: "write", top: 5240, following: false });
  });

  it("恢复请求在可容纳之前保持 pending，且不冒充已恢复", () => {
    const c = atRest();
    // 保存的偏移是 -7400，但内容还不够高（maxTop 只有 3000）。
    const deep: ViewAnchor = { itemId: "i-500", offset: -7400 };
    c.requestRestore(deep);
    // 目标行已挂载，但内容总高还容纳不下这个偏移：保持 pending。
    expect(
      c.planLayout(
        layout({
          maxTop: 3000,
          scrollTop: 3000,
          anchor: deep,
          anchorTop: 2900,
          target: { itemId: "i-500", top: 2900 },
        }),
      ),
    ).toEqual({ kind: "none" });
    expect(c.pendingRestoreId()).toBe("i-500");
    // 内容补齐后必须还能对位（10300 = 2900 + 7400）。
    expect(
      c.planLayout(
        layout({
          generation: 2,
          maxTop: 12000,
          scrollTop: 3000,
          anchor: deep,
          anchorTop: 2900,
          target: { itemId: "i-500", top: 2900 },
        }),
      ),
    ).toEqual({ kind: "write", top: 10300, following: false });
  });

  it("主动跳转开启 clamp 时，末尾轮次（desired > maxTop）夹紧到 maxTop 并消费 pending", () => {
    const c = atRest();
    const lastTurn: ViewAnchor = { itemId: "user-t12", offset: 12 };
    c.requestRestore(lastTurn, { clamp: true });

    expect(
      c.planLayout(
        layout({
          maxTop: 1626,
          scrollTop: 1070,
          target: { itemId: "user-t12", top: 2200 },
        }),
      ),
    ).toEqual({ kind: "write", top: 1626, following: false });
    expect(c.hasPendingRestore()).toBe(false);
    expect(c.pendingRestoreId()).toBeNull();
  });

  it("主动跳转开启 clamp 时，首条轮次（desired < 0）夹紧到 0 并消费 pending", () => {
    const c = atRest();
    const firstTurn: ViewAnchor = { itemId: "user-t1", offset: 12 };
    c.requestRestore(firstTurn, { clamp: true });

    expect(
      c.planLayout(
        layout({
          maxTop: 1626,
          scrollTop: 800,
          target: { itemId: "user-t1", top: 4 },
        }),
      ),
    ).toEqual({ kind: "write", top: 0, following: false });
    expect(c.hasPendingRestore()).toBe(false);
    expect(c.pendingRestoreId()).toBeNull();
  });

  it("pending 恢复只在写入后消费一次，不每帧重复", () => {
    const c = atRest();
    c.requestRestore(anchor);
    c.planLayout(layout({ anchor, anchorTop: 4990, target: { itemId: "i-200", top: 4990 } }));
    c.acknowledgeWrite(5000, 9000);
    // 用户自己滚到别处：之后即使布局变化也不该把人拽回锚点。
    c.acceptUserScroll(2000, 9000);
    expect(
      c.planLayout(layout({ generation: 2, maxTop: 9240, anchor, anchorTop: 5230 })),
    ).toEqual({ kind: "none" });
  });

  it("空白占位区没有可视消息时不采集远处锚点", () => {
    const c = new TranscriptScrollCoordinator(OWNER);
    c.releaseFollow();
    // 视口在 spacer 里：调用方传 anchor=null。这不能被读成「贴底」。
    c.acceptLayout({
      owner: OWNER,
      generation: 1,
      maxTop: 9000,
      scrollTop: 4000,
      anchor: null,
      anchorTop: null,
    });
    expect(
      c.planLayout(layout({ generation: 2, maxTop: 9400, anchor: null, anchorTop: null })),
    ).toEqual({ kind: "none" });
  });
});

describe("TranscriptScrollCoordinator: intent", () => {
  it("程序化写到 maxTop 不能自动恢复跟随", () => {
    const c = atRest();
    expect(c.isFollowing()).toBe(false);
    // 浏览器把 scrollTop 夹到 maxTop，是布局结果，不是用户意图。
    c.acknowledgeWrite(9000, 9000);
    expect(c.isFollowing()).toBe(false);
  });

  it("用户真实回到底部才恢复跟随", () => {
    const c = atRest();
    c.acceptUserScroll(9000, 9000);
    expect(c.isFollowing()).toBe(true);
  });

  it("跟随时贴底，release 后不再干涉", () => {
    const c = new TranscriptScrollCoordinator(OWNER);
    expect(c.isFollowing()).toBe(true);
    expect(c.planLayout(layout({ maxTop: 12000, scrollTop: 9000 }))).toEqual({
      kind: "write",
      top: 12000,
      following: true,
    });
    c.acknowledgeWrite(12000, 12000);
    c.releaseFollow();
    expect(c.planLayout(layout({ generation: 2, maxTop: 14000, scrollTop: 12000 }))).toEqual({
      kind: "none",
    });
  });

  it("requestLatest 是显式回到最新，会恢复跟随", () => {
    const c = atRest();
    c.requestLatest();
    expect(c.isFollowing()).toBe(true);
    expect(c.planLayout(layout({ maxTop: 12000, scrollTop: 5000 }))).toEqual({
      kind: "write",
      top: 12000,
      following: true,
    });
  });

  it("旧 owner 的布局结果一律忽略", () => {
    const c = new TranscriptScrollCoordinator(OWNER);
    expect(c.planLayout(layout({ owner: "other/t/0/width800", maxTop: 12000 }))).toEqual({
      kind: "none",
    });
  });

  it("锚点恢复优先于贴底：入场锚点与 following 冲突时以锚点为准", () => {
    const c = new TranscriptScrollCoordinator(OWNER);
    c.requestRestore(anchor);
    expect(
      c.planLayout(layout({ anchor, anchorTop: 4990, target: { itemId: "i-200", top: 4990 } })),
    ).toEqual({ kind: "write", top: 5000, following: false });
  });

  it("目标行未挂载时不写位置（不能拿当前可视行冒充目标）", () => {
    const c = atRest();
    c.requestRestore(anchor);
    expect(
      c.planLayout(layout({ anchor: { itemId: "i-100", offset: 0 }, anchorTop: 2000 })),
    ).toEqual({ kind: "none" });
    expect(c.pendingRestoreId()).toBe("i-200");
  });

  it("同一 owner 换 generation 不丢阅读锚点", () => {
    const c = atRest();
    c.requestRestore(anchor);
    c.planLayout(layout({ anchor, anchorTop: 4990, target: { itemId: "i-200", top: 4990 } }));
    c.acknowledgeWrite(5000, 9000);
    expect(
      c.planLayout(layout({ generation: 9, maxTop: 9240, anchor, anchorTop: 5230 })),
    ).toEqual({ kind: "write", top: 5240, following: false });
  });
});

describe("TranscriptScrollCoordinator: 纠正必须用锚点自己的坐标", () => {
  it("内容长在锚点下方时不动（整体 scrollHeight 差不算上方新增）", () => {
    // Spec §4.4 第 4 条。视口顶那条（i-100）没动，持有的锚点（i-200）也没动，
    // 只是下方多了 3000px：绝对不能把 3000 当成上方位移写进 scrollTop。
    const c = atRest();
    c.requestRestore(anchor);
    c.planLayout(
      layout({
        anchor: { itemId: "i-100", offset: 0 },
        anchorTop: 2000,
        positions: { "i-100": 2000, "i-200": 4990 },
        target: { itemId: "i-200", top: 4990 },
      }),
    );
    c.acknowledgeWrite(5000, 9000);

    expect(
      c.planLayout(
        layout({
          generation: 2,
          maxTop: 12_000,
          anchor: { itemId: "i-100", offset: 0 },
          anchorTop: 2000,
          positions: { "i-100": 2000, "i-200": 4990 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("优先用锚点自己的坐标，不用视口顶那条的坐标", () => {
    // 视口顶那条（i-90）在 1900，锚点（i-200）在 5230。用 i-90 的坐标减保存的
    // 偏移会算成 1910（-10 偏移），那是另一条消息的位置；正确落点是 5240。
    const c = atRest();
    c.requestRestore(anchor);
    c.planLayout(
      layout({
        anchor: { itemId: "i-90", offset: 0 },
        anchorTop: 1900,
        positions: { "i-90": 1900, "i-200": 4990 },
        target: { itemId: "i-200", top: 4990 },
      }),
    );
    c.acknowledgeWrite(5000, 9000);

    expect(
      c.planLayout(
        layout({
          generation: 2,
          maxTop: 9240,
          anchor: { itemId: "i-90", offset: 0 },
          anchorTop: 1900,
          positions: { "i-90": 1900, "i-200": 5230 },
        }),
      ),
    ).toEqual({ kind: "write", top: 5240, following: false });
  });

  it("程序化写入的回声不能被读成用户接管", () => {
    // 真实浏览器在程序化写 `scrollTop` 之后也会派发 scroll 事件。若把它读成
    // 用户滚动，`readingAnchor` 会被清空，此后上方内容长高就再也没人纠回。
    // 协调器只认 `acceptUserScroll`（调用方必须已过滤回声）。
    const c = atRest();
    c.requestRestore(anchor);
    c.planLayout(
      layout({ anchor, anchorTop: 4990, positions: { "i-200": 4990 }, target: { itemId: "i-200", top: 4990 } }),
    );
    // 写入回流只是记账，不改意图、不清锚点。
    c.acknowledgeWrite(5000, 9000);
    expect(c.readingAnchorId()).toBe("i-200");

    // 确认锚点仍在生效：上方再加 240，仍然会纠正。
    expect(
      c.planLayout(
        layout({ generation: 2, maxTop: 9240, anchor, anchorTop: 5230, positions: { "i-200": 5230 } }),
      ),
    ).toEqual({ kind: "write", top: 5240, following: false });
  });

  it("用户上滑后触发 planLayout 不能用旧 lastLayout 把视口拽回去", () => {
    // 回归：长历史往上滑时，帧 T 的 planLayout 记下了 lastLayout(scrollTop=5000)，
    // 帧 T+1 用户上滑到 4920 后触发了重渲染/ResizeObserver -> planLayout。
    // 若 acceptUserScroll 只清 readingAnchor 却留着旧 lastLayout，planLayout 会
    // 回退到 lastLayout.anchor 并把用户硬拽回 5000，形成反复颤抖。
    const c = atRest();
    const firstLayout = layout({
      generation: 1,
      scrollTop: 5000,
      anchor: { itemId: "i-200", offset: -10 },
      anchorTop: 4990,
      positions: { "i-200": 4990 },
    });
    c.planLayout(firstLayout);
    c.acceptLayout(firstLayout);

    // 用户向上滚动 80px 到 4920（未传锚点，例如视口在空白区或纯位置滚动）。
    c.acceptUserScroll(4920, 9000);

    // 随后同一帧或下一帧触发 planLayout，内容坐标没有变化。
    expect(
      c.planLayout(
        layout({
          generation: 2,
          scrollTop: 4920,
          anchor: { itemId: "i-200", offset: 70 },
          anchorTop: 4990,
          positions: { "i-200": 4990 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("用户上滑带最新锚点后，翻页只补偿上方真实增高、不回拉用户滚动位移", () => {
    const c = atRest();
    const firstLayout = layout({
      generation: 1,
      scrollTop: 5000,
      anchor: { itemId: "i-200", offset: -10 },
      anchorTop: 4990,
      positions: { "i-200": 4990 },
    });
    c.planLayout(firstLayout);
    c.acceptLayout(firstLayout);

    // 用户向上滚到 4920，此时 i-200 相对视口顶偏移变成 4990 - 4920 = +70。
    c.acceptUserScroll(4920, 9000, { itemId: "i-200", offset: 70 });

    // 1) 无上方位移的 planLayout 不应写 scrollTop。
    expect(
      c.planLayout(
        layout({
          generation: 2,
          scrollTop: 4920,
          anchor: { itemId: "i-200", offset: 70 },
          anchorTop: 4990,
          positions: { "i-200": 4990 },
        }),
      ),
    ).toEqual({ kind: "none" });

    // 2) 向上翻页使上方真实增高 300px（i-200 从 4990 下移到 5290）：
    //    应精确补偿到 4920 + 300 = 5220，而不是回拉到 5000 + 300 = 5300。
    expect(
      c.planLayout(
        layout({
          generation: 3,
          maxTop: 9300,
          scrollTop: 4920,
          anchor: { itemId: "i-200", offset: 70 },
          anchorTop: 5290,
          positions: { "i-200": 5290 },
        }),
      ),
    ).toEqual({ kind: "write", top: 5220, following: false });
  });
});

describe("TranscriptScrollCoordinator: 流式滑动纯内容位移补偿", () => {
  it("路径 A：holdAnchor 后用户触控板滑动（未先收到 scroll 事件），锚点自身坐标未变时绝不回拉", () => {
    const c = atRest();
    const L1 = layout({
      generation: 1,
      scrollTop: 5000,
      anchor: { itemId: "i-200", offset: -10 },
      anchorTop: 4990,
      positions: { "i-199": 4890, "i-200": 4990, "i-201": 5090 },
    });
    c.planLayout(L1);
    c.acceptLayout(L1);

    // capture() 在 scrollTop=4950 时调用 holdAnchor，此时 i-200 的内容坐标是 4990。
    c.holdAnchor({ itemId: "i-200", offset: 40 }, 4990);

    // 触控板惯性继续滑动到 4880，scroll 事件尚未派发前流式 delta 触发 planLayout。
    // i-200 自身内容坐标仍是 4990（上方零位移），绝不能把 scrollTop 拽回 4950。
    expect(
      c.planLayout(
        layout({
          generation: 2,
          maxTop: 9040,
          scrollTop: 4880,
          anchor: { itemId: "i-199", offset: 10 },
          anchorTop: 4890,
          readingAnchorTop: 4990,
          positions: { "i-199": 4890, "i-200": 4990, "i-201": 5090 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("路径 B：流式重绘 acceptLayout 后用户继续滑动（未先收到 scroll 事件），内容未位移时绝不回拉", () => {
    const c = atRest();
    const L1 = layout({
      generation: 1,
      scrollTop: 5000,
      anchor: { itemId: "i-200", offset: -10 },
      anchorTop: 4990,
      positions: { "i-199": 4890, "i-200": 4990 },
    });
    c.planLayout(L1);
    c.acceptLayout(L1);

    // 帧 1：用户滑到 4920，scroll 事件先到，流式 delta 随后触发 planLayout + acceptLayout。
    c.acceptUserScroll(4920, 9000);
    const L2 = layout({
      generation: 2,
      maxTop: 9020,
      scrollTop: 4920,
      anchor: { itemId: "i-199", offset: -30 },
      anchorTop: 4890,
      positions: { "i-198": 4790, "i-199": 4890, "i-200": 4990 },
    });
    expect(c.planLayout(L2)).toEqual({ kind: "none" });
    c.acceptLayout(L2);

    // 帧 2：触控板惯性继续滑到 4840，在 scroll 事件派发前下一个流式 delta 触发 planLayout。
    // 内容坐标未变，绝不能被拽回 4920。
    expect(
      c.planLayout(
        layout({
          generation: 3,
          maxTop: 9060,
          scrollTop: 4840,
          anchor: { itemId: "i-198", offset: -50 },
          anchorTop: 4790,
          positions: { "i-198": 4790, "i-199": 4890, "i-200": 4990 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("滑动竞态期间若上方真的增高 300px，只补偿 +300 且保留用户刚滑出的位移，且不重复补偿", () => {
    const c = atRest();
    c.holdAnchor({ itemId: "i-200", offset: 40 }, 4990);

    // 用户从 4950 滑到 4880，同时上方翻页使 i-200 从 4990 下移到 5290（真实增高 +300）。
    // 正确落点是 4880 + 300 = 5180，而不是回拉到 4950 + 300 = 5250。
    const L2 = layout({
      generation: 2,
      maxTop: 9300,
      scrollTop: 4880,
      anchor: { itemId: "i-199", offset: 310 },
      anchorTop: 5190,
      readingAnchorTop: 5290,
      positions: { "i-199": 5190, "i-200": 5290 },
    });
    expect(c.planLayout(L2)).toEqual({ kind: "write", top: 5180, following: false });
    c.acceptLayout({ ...L2, scrollTop: 5180 });
    c.acknowledgeWrite(5180, 9300);

    // 紧接着下一次无位移 planLayout 不得再次补偿同一笔 300px。
    expect(
      c.planLayout(
        layout({
          generation: 3,
          maxTop: 9320,
          scrollTop: 5180,
          anchor: { itemId: "i-200", offset: 110 },
          anchorTop: 5290,
          readingAnchorTop: 5290,
          positions: { "i-199": 5190, "i-200": 5290 },
        }),
      ),
    ).toEqual({ kind: "none" });
  });

  it("越界被守卫拦住时不提前覆写基线，后续空间足够时仍能补上这笔位移", () => {
    const c = atRest();
    c.holdAnchor({ itemId: "i-200", offset: 40 }, 4990);

    // 上方增高 +300px，但此刻 maxTop 只有 5100，放不下 4880 + 300 = 5180。
    expect(
      c.planLayout(
        layout({
          generation: 2,
          maxTop: 5100,
          scrollTop: 4880,
          readingAnchorTop: 5290,
          positions: { "i-200": 5290 },
        }),
      ),
    ).toEqual({ kind: "none" });

    // 下一帧 maxTop 增长到 9300，空间已足够，必须仍以 4990 为基线补回 +300 -> 5180。
    expect(
      c.planLayout(
        layout({
          generation: 3,
          maxTop: 9300,
          scrollTop: 4880,
          readingAnchorTop: 5290,
          positions: { "i-200": 5290 },
        }),
      ),
    ).toEqual({ kind: "write", top: 5180, following: false });
  });
});
