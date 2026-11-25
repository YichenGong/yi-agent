/**
 * 灵动岛的浏览器 fixture。
 *
 * 渲染**真实**的 `DynamicIsland` 与项目自己的 `index.css`，所以截图里的
 * 高度、圆角、截断行为就是用户看到的。场景切换由 `window.islandProbe`
 * 同步驱动，不带定时器 —— 轮播自己有空转的 interval，但那不影响静态布局。
 *
 * 边界：headless Chrome 不是 WKWebView。截图能看布局与配色，**不能**证明
 * 透明窗口、置顶、鼠标行为。
 */
import { useState } from "react";
import { createRoot } from "react-dom/client";

import { DynamicIsland } from "../../src/components/DynamicIsland";
import type { IslandModel } from "../../src/lib/island/model";
import "../../src/index.css";

const NOW = 1_700_000_000_000;
const MINUTE = 60_000;

const IDLE: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

const RUNNING: IslandModel = {
  running: [
    { threadId: "r1", title: "重构登录模块的鉴权分支" },
    { threadId: "r2", title: "修复打包脚本的路径推断" },
    { threadId: "r3", title: "补全会话恢复的边界测试" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const MIXED: IslandModel = {
  running: [
    { threadId: "r1", title: "重构登录模块的鉴权分支" },
    { threadId: "r2", title: "修复打包脚本的路径推断" },
  ],
  finished: [
    { threadId: "f1", title: "迁移数据库到新 schema", outcome: "failed", completedAt: NOW - 3 * MINUTE },
    { threadId: "f2", title: "补全会话恢复的边界测试", outcome: "completed", completedAt: NOW - 8 * MINUTE },
    // 故意写一个很长的标题：验证 truncate 而不是把岛撑宽。
    {
      threadId: "f3",
      title: "把远端项目的连接池配置与本地默认值对齐并补上回归测试",
      outcome: "interrupted",
      completedAt: NOW - 22 * MINUTE,
    },
  ],
  finishedOverflow: 2,
};

function Fixture() {
  const [model, setModel] = useState<IslandModel>(MIXED);
  (window as unknown as { islandProbe: unknown }).islandProbe = {
    idle: () => setModel(IDLE),
    running: () => setModel(RUNNING),
    mixed: () => setModel(MIXED),
    // 宽度验证用：同一场景里换不同长度的标题，宽度必须恒定。
    runningTitles: (titles: string[]) =>
      setModel({
        running: titles.map((title, i) => ({ threadId: `w${i}`, title })),
        finished: [],
        finishedOverflow: 0,
      }),
  };
  return <DynamicIsland model={model} now={NOW} onOpen={() => {}} />;
}

createRoot(document.getElementById("root")!).render(<Fixture />);
