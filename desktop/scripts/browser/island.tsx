/**
 * 灵动岛的浏览器 fixture。
 *
 * 渲染**真实**的 `DynamicIsland` 与项目自己的 `index.css`，所以截图里的
 * 高度、圆角、截断行为就是用户看到的。场景切换由 `window.islandProbe`
 * 同步驱动，不带定时器 —— 轮播自己有空转的 interval，但那不影响静态布局。
 *
 * 刘海几何与阶段都是显式注入的：`DynamicIsland` 的形态完全由 `screen` + `phase`
 * 推出（紧凑/展开、有无刘海占位），fixture 必须能把四种组合都摆出来，否则截图
 * 只能覆盖其中一种，另外三种的布局坏了也看不出来。
 *
 * 边界：headless Chrome 不是 WKWebView。截图能看布局与配色，**不能**证明
 * 透明窗口、置顶、鼠标行为。
 */
import { useState } from "react";
import { createRoot } from "react-dom/client";

import { DynamicIsland } from "../../src/components/DynamicIsland";
import type { IslandModel } from "../../src/lib/island/model";
import { DEFAULT_SCREEN_NOTCH, type ScreenNotchInfo } from "../../src/lib/island/notch";
import type { IslandPhase } from "../../src/lib/island/stateMachine";
import "../../src/index.css";

const NOW = 1_700_000_000_000;
const MINUTE = 60_000;

/**
 * MacBook Pro 14" 的物理刘海：约 180x38。取真机量级而不是随便写个数，因为
 * 紧凑态宽度 = 刘海宽 + 两翼（84*2），刘海宽写错会让截图里的两翼比例失真，
 * 看不出「中间空出来给摄像头、两边各一块」这个关键形态。
 */
const NOTCH_SCREEN: ScreenNotchInfo = {
  hasNotch: true,
  notchWidth: 180,
  notchHeight: 38,
  screenWidth: 1512,
};

const IDLE: IslandModel = {
  awaiting: [],
  running: [],
  finished: [],
  finishedOverflow: 0,
};

const RUNNING: IslandModel = {
  awaiting: [],
  running: [
    { threadId: "r1", title: "重构登录模块的鉴权分支" },
    { threadId: "r2", title: "修复打包脚本的路径推断" },
    { threadId: "r3", title: "补全会话恢复的边界测试" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const MIXED: IslandModel = {
  awaiting: [{ threadId: "a1", title: "确认迁移脚本的灰度批次", awaitingSince: NOW - 6 * MINUTE }],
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

/** 一个场景 = 模型 + 刘海几何 + 阶段。三者共同决定最终像素。 */
interface Scene {
  model: IslandModel;
  screen: ScreenNotchInfo;
  phase: IslandPhase;
}

const SCENES = {
  // 默认场景 = 有刘海 + 展开 + 混合内容：这是信息最全、也最容易看出几何错的形态
  // （顶部要留出 38px 刘海安全区，两侧 10px 耳角，岛体 472）。
  expandedNotch: { model: MIXED, screen: NOTCH_SCREEN, phase: "expanded" },
  compactNotch: { model: MIXED, screen: NOTCH_SCREEN, phase: "compact" },
  compactNoNotch: { model: MIXED, screen: DEFAULT_SCREEN_NOTCH, phase: "compact" },
  expandedNoNotch: { model: MIXED, screen: DEFAULT_SCREEN_NOTCH, phase: "expanded" },
  // 下面三个是窄场景：没有待确认、只有运行中、以及空模型。
  idle: { model: IDLE, screen: NOTCH_SCREEN, phase: "expanded" },
  running: { model: RUNNING, screen: NOTCH_SCREEN, phase: "expanded" },
  mixed: { model: MIXED, screen: NOTCH_SCREEN, phase: "expanded" },
} satisfies Record<string, Scene>;

type SceneName = keyof typeof SCENES;

function Fixture() {
  const [scene, setScene] = useState<Scene>(SCENES.expandedNotch);

  // 探针只做「切到某个场景」，不接受外部模型/几何：让探针能任意拼装会让检查
  // 脚本写出真实产品永远不会出现的组合，那样的宽度断言没有意义。
  (window as unknown as { islandProbe: unknown }).islandProbe = {
    ...(Object.fromEntries(
      (Object.keys(SCENES) as SceneName[]).map((name) => [name, () => setScene(SCENES[name])]),
    ) as Record<SceneName, () => void>),

    // 宽度验证用：同一场景里换不同长度的标题，宽度必须恒定。
    //
    // 这是「宽度不随内容变」的唯一直接证据。长标题必须靠 truncate 消化，
    // 一旦某个容器忘了 `min-w-0`，它会撑开祖先，这个探针就会先抓到。
    runningTitles: (titles: string[]) =>
      setScene({
        model: {
          awaiting: [],
          running: titles.map((title, i) => ({ threadId: `w${i}`, title })),
          finished: [],
          finishedOverflow: 0,
        },
        screen: NOTCH_SCREEN,
        phase: "expanded",
      }),
  };

  return (
    <DynamicIsland
      model={scene.model}
      now={NOW}
      onOpen={() => {}}
      screen={scene.screen}
      phase={scene.phase}
    />
  );
}

createRoot(document.getElementById("root")!).render(<Fixture />);
