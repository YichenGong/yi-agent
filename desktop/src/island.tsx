/**
 * 浮窗入口。刻意不 import App：那个模块会建 RPC 客户端、拉会话列表、连 sidecar，
 * 全部是不该出现在浮窗里的东西（设计文档 §3.2「浮窗是哑终端」）。
 *
 * 数据只有两条来路：Rust 推来的 `island://model`（要显示什么）与 `island://screen`
 * （主屏物理刘海几何）。点击只有一条去路：`invoke` 告诉 Rust 要打开哪条会话。
 *
 * 本文件承担三件互相牵制的事，改任何一件都要同时看另外两件（设计文档 §4）：
 * 1. **状态机**：`hovered || peeking` → 展开；两者都假 → 收起。防抖与自动
 *    peek 的时长全部来自 `lib/island/stateMachine.ts`，这里不另造常数。
 * 2. **窗口错峰**：展开时先把原生窗口撑到展开尺寸再让 CSS 过渡跑；收起时反过来，
 *    窗口要等 CSS 过渡结束（`transitionend` 或 260ms 兜底）才缩，否则动画会被
 *    窗口裁掉，看起来是「闪一下」。
 * 3. **尺寸上报**：`#root` 贴内容，`ResizeObserver` 把实测尺寸交给 Rust。
 *    错峰期间必须**暂停上报**，不然观察器会在动画中途量到过渡中的宽度，
 *    把正撑开的窗口又缩回去。
 */
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { DynamicIsland } from "./components/DynamicIsland";
import { I18nProvider } from "./lib/i18n";
import { readCachedLanguage, type Language } from "./lib/language";
import type { IslandModel } from "./lib/island/model";
import { islandModelIsEmpty } from "./lib/island/model";
import {
  applyCachedAppearance,
  reconcileAppearance,
  watchAppearance,
} from "./lib/island/appearance";
import {
  DEFAULT_SCREEN_NOTCH,
  ISLAND_EXPANDED_WIDTH_PX,
  computeCompactSize,
  type ScreenNotchInfo,
} from "./lib/island/notch";
import {
  AUTO_PEEK_DURATION_MS,
  COLLAPSE_FALLBACK_MS,
  HOVER_LEAVE_DEBOUNCE_MS,
  detectPeekTrigger,
  nextIslandPhase,
  type IslandPhase,
} from "./lib/island/stateMachine";
import { prefersReducedMotion } from "./lib/prefersReducedMotion";
import "./index.css";

// 外观必须在首帧前对齐主窗口：晚一步会先看到一闪的深色/标准字号。
applyCachedAppearance();

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

/** 清掉一个定时器并把槽位复位。`null` 表示当前没有挂着的定时器。 */
function clearTimer(slot: { current: number | null }): void {
  if (slot.current === null) return;
  window.clearTimeout(slot.current);
  slot.current = null;
}

export function IslandRoot() {
  const [model, setModel] = useState<IslandModel>(EMPTY);
  // 界面语言偏好：首帧直接读主窗口缓存，避免先画一帧中文再跳英文。主窗口切换
  // 语言时靠下面的 appearance 订阅（storage 事件 + 每秒对账）把新偏好推进来。
  const [language, setLanguage] = useState<Language>(() => readCachedLanguage() ?? "auto");
  // 主屏物理刘海几何。默认「无刘海」：AppKit 探测回来之前按无刘海排布（220px
  // 药丸），比先猜一个 180px 的空洞要稳——猜错会先闪出一条假的刘海占位。
  const [screen, setScreen] = useState<ScreenNotchInfo>(DEFAULT_SCREEN_NOTCH);
  // 相对时间要自己走：不推进的话「刚刚」会永远停在「刚刚」。
  const [now, setNow] = useState(() => Date.now());
  // 鼠标在岛上（移入立即为真，移出经 250ms 防抖）。
  const [hovered, setHovered] = useState(false);
  // 新等审批 / 新完成触发的自动展开，持续 4000ms。
  const [peeking, setPeeking] = useState(false);
  const [phase, setPhase] = useState<IslandPhase>("hidden");

  // 上一次的模型。初始是空模型：首次收到已有的 awaiting / finished 也算「新增」，
  // 因此会触发一次 peek（设计文档 §4.1）。
  const prevModelRef = useRef<IslandModel>(EMPTY);
  const leaveTimer = useRef<number | null>(null);
  const peekTimer = useRef<number | null>(null);
  const collapseTimer = useRef<number | null>(null);
  // `ResizeObserver` 的回调闭包里要看到**最新**阶段，但观察器只该挂一次。
  // 用 ref 转一手，避免每次阶段变化都重建观察器（重建会丢一帧的观测）。
  //
  // 为什么放 `useLayoutEffect` 而不是渲染期直接赋值：渲染期写 ref 在并发渲染下
  // 不安全（一次被放弃的渲染也可能已经把 ref 改掉，观察器随后会读到那个没提交
  // 的阶段）。layout effect 只在提交后运行，读到的值一定与 DOM 一致。
  const phaseRef = useRef<IslandPhase>("hidden");
  const screenRef = useRef<ScreenNotchInfo>(DEFAULT_SCREEN_NOTCH);
  useLayoutEffect(() => {
    phaseRef.current = phase;
    screenRef.current = screen;
  }, [phase, screen]);

  const empty = islandModelIsEmpty(model);
  // 两个展开驱动源取并集：悬停或自动 peek，任一为真就展开。
  const wantExpanded = !empty && (hovered || peeking);

  const clearAllTimers = useCallback(() => {
    clearTimer(leaveTimer);
    clearTimer(peekTimer);
    clearTimer(collapseTimer);
  }, []);

  // ── 订阅：模型 + 屏幕几何 ────────────────────────────────────────────────
  useEffect(() => {
    let disposed = false;
    let modelPushed = false;
    let screenPushed = false;
    const stops: Array<() => void> = [];
    void (async () => {
      const unlistenModel = await listen<IslandModel>("island://model", (event) => {
        modelPushed = true;
        setModel(event.payload);
      });
      const unlistenScreen = await listen<ScreenNotchInfo>("island://screen", (event) => {
        screenPushed = true;
        // 屏幕变化（外接屏插拔/切主屏）后即便宽高不变（如展开态 492px 或两块无刘海屏），
        // 也要放行下一次尺寸上报以协同 Rust 重定位；隐藏态（"0x0"）保持静默不发多余 IPC。
        if (lastSize !== "0x0") lastSize = "";
        setScreen(event.payload);
      });
      if (disposed) {
        unlistenModel();
        unlistenScreen();
        return;
      }
      stops.push(unlistenModel, unlistenScreen);

      // 订阅建立后再补拉一次：窗口可能在本页 JS 跑起来之前就已经收到过推送，
      // 那一帧落在空处。只靠推送会有「开了开关岛不出现、直到下次模型变化」的
      // 空窗期——这正是用户最容易撞上的第一次。
      //
      // 若拉取在途期间已经收到更新的推送（`modelPushed` / `screenPushed`），
      // 必须丢弃较旧的快照结果，避免回写覆盖最新状态。
      //
      // 两条拉取各自 try/catch：屏幕几何拉不到不该挡住模型（反之亦然），
      // 它们来自两份互不依赖的状态。
      try {
        const initialModel = await invoke<IslandModel>("island_state");
        if (!disposed && !modelPushed) setModel(initialModel);
      } catch {
        // 拉不到就继续等推送，不要因为这一次失败挡住后续。
      }
      try {
        const initialScreen = await invoke<ScreenNotchInfo>("island_screen_info");
        if (!disposed && !screenPushed) setScreen(initialScreen);
      } catch {
        // 同上：拿不到刘海信息就按无刘海排布，等 `island://screen` 补上。
      }
    })();
    return () => {
      disposed = true;
      for (const stop of stops) stop();
    };
  }, []);

  // ── 时间 + 外观对账 ─────────────────────────────────────────────────────
  // 隐藏态（`phase === "hidden"`）停表：空闲时岛的 `#root` 什么都不渲染，
  // 每秒醒一次只是白耗电（spec §2.3「隐藏态降耗」）。进入可见态时先立刻跑
  // 一次（相对时间可能已经停了几分钟，不能等第一个 1s tick 才刷新），再挂
  // 1000ms 定时器持续推进相对时间并顺带和主窗口的外观对账。
  useEffect(() => {
    if (phase === "hidden") return;
    // 这一秒一跳同时承担两件事：推进相对时间，以及顺带和主窗口的外观对账。
    // 后者不能只靠 `storage` 事件（跨 WebView 是否派发不可靠），见 appearance.ts。
    setNow(Date.now());
    reconcileAppearance(setLanguage);
    const timer = setInterval(() => {
      setNow(Date.now());
      reconcileAppearance(setLanguage);
    }, 1000);
    return () => clearInterval(timer);
  }, [phase]);

  // 字号与界面语言跟随主窗口；主题由 appearance.ts 锁成纯黑，这里不用管。
  useEffect(() => watchAppearance(setLanguage), []);

  // ── 模型变化：短路 / peek 判定 ───────────────────────────────────────────
  //
  // 放在 effect 而不是 `setModel` 里：`prevModelRef` 的推进必须和 React 的提交
  // 顺序一致，否则同一帧里的两次模型更新会把「新增」吃掉。
  useEffect(() => {
    const prev = prevModelRef.current;
    prevModelRef.current = model;

    if (islandModelIsEmpty(model)) {
      // 空闲 = 完全隐藏（设计文档 §2）。所有计时器一起清掉：否则 4 秒后
      // 一个已经没用的 peek 定时器会把隐藏的岛重新拉出来。
      clearAllTimers();
      setHovered(false);
      setPeeking(false);
      setPhase("hidden");
      return;
    }

    if (detectPeekTrigger(prev, model)) {
      setPeeking(true);
      // 4000ms 内再次触发就重置：连续来两条完成通知，用户只需要看一次，
      // 但计时要从最后一条开始算，否则第二条还没看清就收回去了。
      clearTimer(peekTimer);
      peekTimer.current = window.setTimeout(() => {
        peekTimer.current = null;
        setPeeking(false);
      }, AUTO_PEEK_DURATION_MS);
    }
  }, [model, clearAllTimers]);

  // 卸载时不许留定时器：浮窗被销毁后一次迟到的 `setPeeking` 会打在已卸载的
  // 组件上（React 18 不报错，但计时器本身会一直活着）。
  useEffect(() => clearAllTimers, [clearAllTimers]);

  // ── 状态转移 ────────────────────────────────────────────────────────────
  useEffect(() => {
    const reduced = prefersReducedMotion();
    const target = nextIslandPhase(phase, empty, wantExpanded, reduced);
    if (target === phase) return;

    // 离开 collapsing 就必须撤掉兜底定时器：用户回心转意重新悬停时，那个
    // 260ms 的定时器会在动画刚展开到一半时把阶段改成 compact。
    if (target !== "collapsing") clearTimer(collapseTimer);

    if (target === "collapsing") {
      // 先只切样式，窗口冻结（下面的 `ResizeObserver` 会跳过上报）。
      setPhase("collapsing");
      collapseTimer.current = window.setTimeout(() => {
        collapseTimer.current = null;
        setPhase("compact");
      }, COLLAPSE_FALLBACK_MS);
      return;
    }

    // `expanding` / `expanded` / `compact` / `hidden` 直接落位。
    // `expanding` 不是终态：下面的 layout effect 量完高度、撑好窗口后把它推到
    // `expanded`（那一步没有视觉变化，只是宣告「过渡已经在跑」）。
    setPhase(target);
  }, [phase, empty, wantExpanded]);

  // ── 窗口错峰 ────────────────────────────────────────────────────────────
  //
  // 为什么用 `useLayoutEffect`：它在本帧绘制**之前**跑，拿到的是刚提交的 DOM。
  // 展开时必须在这一刻把窗口撑到展开尺寸，否则 webview 视口只有紧凑态那么高，
  // 过渡中的内容会被裁掉。
  //
  // 为什么每个阶段都要显式量一次，而不是只靠 `ResizeObserver`：观察器只在
  // **尺寸变化**时回调。收起结束（`collapsing` → `compact`）与隐藏（→ `hidden`）
  // 这两步的 DOM 尺寸在错峰期间就已经到位了，进入新阶段时尺寸不再变化，
  // 观察器不会再响一次；不在这里补量，原生窗口就会停在展开尺寸或干脆不隐藏。
  useLayoutEffect(() => {
    // 隐藏：`DynamicIsland` 返回 null，量出来是 0，交给 Rust 收窗口。
    // 这一步必须显式做，不能指望观察器（见上）。
    if (empty || phase === "hidden") {
      void reportSize(0, 0);
      return;
    }
    // 过渡中不归这里管：窗口冻结，尺寸由两端阶段负责。
    if (phase === "collapsing") return;

    if (phase !== "expanding") {
      // `expanded` / `compact`：宽高都按当前阶段定，量高度即可。
      void reportSize(widthForPhase(phase, screen), measureHeight());
      return;
    }

    // `expanding`：先等原生窗口真正撑到展开尺寸，再在下一帧宣告进入 `expanded`，
    // 保证扩窗完成前 `ResizeObserver` 保持静音，且浏览器有完整视口进行重排。
    let cancelled = false;
    let frame: number | null = null;
    void reportSize(widthForPhase(phase, screen), measureHeight()).finally(() => {
      if (cancelled) return;
      frame = window.requestAnimationFrame(() => {
        frame = null;
        setPhase("expanded");
      });
    });
    return () => {
      cancelled = true;
      if (frame !== null) window.cancelAnimationFrame(frame);
    };
    // `screen` 进依赖：切主屏/插拔外接屏会改紧凑态宽度（368 ↔ 220），
    // 不重新上报窗口就会停在旧尺寸。
  }, [phase, empty, screen]);

  // ── 尺寸上报 ────────────────────────────────────────────────────────────
  //
  // 用 ResizeObserver 而不是 `useEffect(..., [model])`：后者只在模型变化后量，
  // 漏掉「模型没变但布局变了」的情况 —— 标题换行、字体加载完成、系统缩放变化
  // 都会改高度。而且 `setModel` 之后同步量到的是**上一帧**的 DOM，那一次必然
  // 量错。观察器在布局真正变化之后才回调，两种问题一起消失。
  useEffect(() => {
    const root = document.getElementById("root");
    if (!root) return;
    // 同一渲染帧内的多次尺寸回调（多个元素变化、浏览器把多批 observation
    // 合在一帧里交付）只报一次：先记下一帧的 id，已有挂起帧就不再排队。
    // 阶段切换的 `useLayoutEffect` 不走这条路径，仍同步直报（首帧无延迟）。
    let pendingFrame: number | null = null;
    const observer = new ResizeObserver(() => {
      if (pendingFrame !== null) return;
      pendingFrame = window.requestAnimationFrame(() => {
        pendingFrame = null;
        // 错峰期间一个字都不许报：窗口由上面那个 layout effect 与
        // `onCollapseTransitionEnd` 显式负责，不归观察器管。
        // （宽度本身也是插值的，所以宽度一律按阶段推导，见 `widthForPhase`。）
        const current = phaseRef.current;
        if (current === "expanding" || current === "collapsing") return;
        void reportSize(widthForPhase(current, screenRef.current), measureHeight());
      });
    });
    observer.observe(root);
    // 观察器只在变化时回调，首帧没有变化就不会触发，所以这里补量一次。
    void reportSize(widthForPhase(phaseRef.current, screenRef.current), measureHeight());
    return () => {
      observer.disconnect();
      if (pendingFrame !== null) {
        window.cancelAnimationFrame(pendingFrame);
        pendingFrame = null;
      }
    };
  }, []);

  // ── 交互 ────────────────────────────────────────────────────────────────
  const handleMouseEnter = useCallback(() => {
    // 移回来就撤销待定的「移出」：250ms 防抖的意义是容忍鼠标掠过边缘，
    // 不是真的等用户离开。
    clearTimer(leaveTimer);
    setHovered(true);
  }, []);

  const handleMouseLeave = useCallback(() => {
    clearTimer(leaveTimer);
    leaveTimer.current = window.setTimeout(() => {
      leaveTimer.current = null;
      setHovered(false);
    }, HOVER_LEAVE_DEBOUNCE_MS);
  }, []);

  const handleCompactClick = useCallback(() => {
    // 收起态点一下就展开。鼠标本来就在岛上，所以直接置真，不必等 mouseenter。
    clearTimer(leaveTimer);
    setHovered(true);
  }, []);

  const open = useCallback(
    (threadId: string, slot: string) => {
      // 必须带上 `slot`：Rust 侧按 (slot, threadId) 校验快照，缺了就按
      // "local" 兜底——远端环境那一行会被判为不存在，然后被这里的 `.catch`
      // 静默吞掉，表现为「远端行点了没反应」。
      //
      // 失败仍然吃掉：主窗口侧的校验会拒绝「已不在当前模型里的 id」，那是一个
      // 正常的竞态（用户点得比新模型到达更快），不是要弹给用户的错误。
      void invoke("island_open_thread", { threadId, slot }).catch(() => {});
      // 点完立刻收起：主窗口刚被前置，岛再挡在上面就正好糊住要看的内容
      // （设计文档 §4.1「点击行为」）。计时器一起清，避免 4 秒后又弹开。
      clearAllTimers();
      setHovered(false);
      setPeeking(false);
    },
    [clearAllTimers],
  );

  const handleCollapseTransitionEnd = useCallback(() => {
    // `DynamicIsland` 已经在 collapsing 之外不回调了，这里再判一次是双保险：
    // 阶段被别处提前改掉时，一个迟到的 transitionend 不该再动阶段。
    if (phase !== "collapsing") return;
    clearTimer(collapseTimer);
    setPhase("compact");
  }, [phase]);

  return (
    <I18nProvider language={language}>
      <DynamicIsland
        model={model}
        now={now}
        onOpen={open}
        screen={screen}
        phase={phase}
        onMouseEnter={handleMouseEnter}
        onMouseLeave={handleMouseLeave}
        onCompactClick={handleCompactClick}
        onCollapseTransitionEnd={handleCollapseTransitionEnd}
      />
    </I18nProvider>
  );
}

/**
 * 上一次真正发出去的尺寸。
 *
 * 必须有这个守卫，否则会成环：ResizeObserver 报告新高度 → 调 `island_resize`
 * → 窗口变大 → 内容重排 → 观察器再报 → 再 IPC。而 `Math.ceil` 还会把亚像素
 * 抖动放大成连续的 1px 变化。相同整数尺寸直接跳过，环就断了。
 */
let lastSize = "";

/**
 * 当前阶段下 `#root` 应有的**宽度**。
 *
 * 为什么宽度按阶段推导而不去量 DOM：`#root` 的宽度本身带 CSS 过渡
 * （`width 220ms/180ms`），在 `expanding` / `collapsing` 里量到的是插值中的
 * 中间宽度。实测紧凑态 416 → 展开态 540，过渡第一帧读到的仍是 416——拿这个
 * 值去 `island_resize` 会把刚撑开的窗口立刻缩回紧凑宽，展开动画被裁成一条。
 * 宽度是确定值（`DynamicIsland` 的 inline style 就是这几条常量），直接算即可，
 * 不必量。
 *
 * 高度相反：它随内容行数变化，宽度在过渡中却与行高无关（标题 `truncate`，
 * 行高恒定——已用 220/300/400/560/800 五个视口实测同为 244），所以高度可以
 * 放心量，且必须量。
 */
function widthForPhase(phase: IslandPhase, screen: ScreenNotchInfo): number {
  // 与 `DynamicIsland` 的 `collapsed` 判定保持一致：这两个阶段按紧凑宽度排布。
  const collapsed = phase === "compact" || phase === "collapsing";
  return collapsed ? computeCompactSize(screen).totalWidth : ISLAND_EXPANDED_WIDTH_PX;
}

/** 量根节点高度。节点尚未挂载（首帧 / 空模型）时为 0。 */
function measureHeight(): number {
  const root = document.getElementById("root");
  return root ? Math.ceil(root.getBoundingClientRect().height) : 0;
}

/** 上报窗口尺寸给 Rust。宽或高为 0 时 Rust 会把窗口藏起来。 */
async function reportSize(width: number, height: number): Promise<void> {
  const key = `${width}x${height}`;
  if (key === lastSize) return;
  lastSize = key;

  try {
    await invoke("island_resize", { width, height });
  } catch {
    // 尺寸没设上不该让浮窗崩：下次尺寸变化会再试。同时清掉记录，让同一个
    // 尺寸在下一次回调时还能重试。
    lastSize = "";
  }
}

const container = document.getElementById("root");
if (container) createRoot(container).render(<IslandRoot />);
