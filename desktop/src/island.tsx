/**
 * 浮窗入口。刻意不 import App：那个模块会建 RPC 客户端、拉会话列表、连 sidecar，
 * 全部是不该出现在浮窗里的东西（设计文档 §3.2「浮窗是哑终端」）。
 *
 * 数据只有一条来路：Rust 推来的 `island://model`。点击只有一条去路：`invoke`
 * 告诉 Rust 要打开哪条会话。
 */
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

import { DynamicIsland } from "./components/DynamicIsland";
import type { IslandModel } from "./lib/island/model";
import {
  applyCachedAppearance,
  reconcileAppearance,
  watchAppearance,
} from "./lib/island/appearance";
import "./index.css";

// 外观必须在首帧前对齐主窗口：晚一步会先看到一闪的深色/标准字号。
applyCachedAppearance();

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

function IslandRoot() {
  const [model, setModel] = useState<IslandModel>(EMPTY);
  // 相对时间要自己走：不推进的话「刚刚」会永远停在「刚刚」。
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    let disposed = false;
    let stop: (() => void) | null = null;
    void (async () => {
      const unlisten = await listen<IslandModel>("island://model", (event) => {
        setModel(event.payload);
      });
      if (disposed) {
        unlisten();
        return;
      }
      stop = unlisten;
      // 订阅建立后再补拉一次：窗口可能在本页 JS 跑起来之前就已经收到过推送，
      // 那一帧落在空处。只靠推送会有「开了开关岛不出现、直到下次模型变化」的
      // 空窗期——这正是用户最容易撞上的第一次。
      try {
        setModel(await invoke<IslandModel>("island_state"));
      } catch {
        // 拉不到就继续等推送，不要因为这一次失败挡住后续。
      }
    })();
    return () => {
      disposed = true;
      stop?.();
    };
  }, []);

  useEffect(() => {
    // 这一秒一跳同时承担两件事：推进相对时间，以及顺带和主窗口的外观对账。
    // 后者不能只靠 `storage` 事件（跨 WebView 是否派发不可靠），见 appearance.ts。
    const timer = setInterval(() => {
      setNow(Date.now());
      reconcileAppearance();
    }, 1000);
    return () => clearInterval(timer);
  }, []);

  // 主题/字号跟着主窗口走。两个 WebView 各一份 JS，主窗口改值只会写 localStorage，
  // 「storage」事件是唯一能把它叫醒的通道（设计文档验收第 10 条）。
  useEffect(() => watchAppearance(), []);

  // 尺寸由 DOM 决定、由 Rust 设置：窗口大小必须贴着胶囊，否则透明窗口会
  // 挡住下面一片点击（设计文档 §6.3）。
  //
  // 用 ResizeObserver 而不是 `useEffect(..., [model])`：后者只在模型变化后量，
  // 漏掉「模型没变但布局变了」的情况 —— 标题换行、字体加载完成、系统缩放变化
  // 都会改高度。而且 `setModel` 之后同步量到的是**上一帧**的 DOM，那一次必然
  // 量错。观察器在布局真正变化之后才回调，两种问题一起消失。
  useEffect(() => {
    const root = document.getElementById("root");
    if (!root) return;
    const observer = new ResizeObserver(() => {
      void reportSize();
    });
    observer.observe(root);
    // 观察器只在变化时回调，首帧没有变化就不会触发，所以这里补量一次。
    void reportSize();
    return () => observer.disconnect();
  }, []);

  const open = (threadId: string) => {
    // 失败必须吃掉：主窗口侧的校验会拒绝「已不在当前模型里的 id」，那是一个
    // 正常的竞态（用户点得比新模型到达更快），不是要弹给用户的错误。
    void invoke("island_open_thread", { threadId }).catch(() => {});
  };

  return <DynamicIsland model={model} now={now} onOpen={open} />;
}

/**
 * 上一次真正发出去的尺寸。
 *
 * 必须有这个守卫，否则会成环：ResizeObserver 报告新高度 → 调 `island_resize`
 * → 窗口变大 → 内容重排 → 观察器再报 → 再 IPC。而 `Math.ceil` 还会把亚像素
 * 抖动放大成连续的 1px 变化。相同整数尺寸直接跳过，环就断了。
 */
let lastSize = "";

/** 量出根节点尺寸交给 Rust。空模型时给 0，让 Rust 把窗口藏起来。 */
async function reportSize(): Promise<void> {
  const root = document.getElementById("root");
  const width = root ? Math.ceil(root.getBoundingClientRect().width) : 0;
  const height = root ? Math.ceil(root.getBoundingClientRect().height) : 0;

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
