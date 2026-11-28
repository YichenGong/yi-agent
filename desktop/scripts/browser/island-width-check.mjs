// 一次性验证：岛屿在四种形态下的宽度必须完全由「刘海几何 + 阶段」决定，
// 与内容长短无关。不进 CI（依赖本机 Chrome），跑法与 shot.mjs 相同：
//   cd desktop && node scripts/browser/island-width-check.mjs
//
// 断言的数字全部来自 `lib/island/notch.ts` 的推导，而不是这里另抄一份：
// 本文件把期望值写成字面量，是为了让「改坏了」这件事在 diff 里一眼可见；
// 一旦产品常量调整，这里必须同步改，否则检查会假红。
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

import { openCdp, startChrome, startVite } from "./shot.mjs";

const children = [];
const { base } = await startVite(children);
const profile = await mkdtemp(join(tmpdir(), "island-width-"));
const debugPort = 9452;
const url = `${base}/scripts/browser/island.html`;
await startChrome(children, profile, debugPort, url);

const cdp = await openCdp(debugPort, url);
const evaluate = (expression) => cdp.evaluate(expression);

await delay(1500);

// 量的是内容宽度（减去 padding），因为 fixture 的 #root 带 24px padding 且
// 是 content-box：getBoundingClientRect 含 padding，直接比对会差 48。
const widthOf = () =>
  evaluate(`(() => {
    const root = document.getElementById('root');
    const rect = root.getBoundingClientRect();
    const style = getComputedStyle(root);
    const pad = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
    return Math.round(rect.width - pad);
  })()`);

// 期望宽度（推导见 `lib/island/notch.ts`）：
//   展开    = 岛体 472 + 两侧耳角 10*2 = 492
//   紧凑(刘海 180) = 180 + 两翼 84*2 + 耳角 10*2 = 368
//   紧凑(无刘海)   = 200 + 耳角 10*2 = 220
const EXPECTED = {
  expandedNotch: 492,
  expandedNoNotch: 492,
  compactNotch: 368,
  compactNoNotch: 220,
};

const results = [];
for (const [scene, expected] of Object.entries(EXPECTED)) {
  await evaluate(`window.islandProbe.${scene}()`);
  await delay(300);
  const width = await widthOf();
  results.push({ scene, expected, width, ok: width === expected });
}

// 紧凑态下刘海占位必须真的存在且等于刘海宽：这是「两翼中间空出来给摄像头」
// 的唯一证据。量不到它就是紧凑态退化成了实心黑条，物理上会盖住摄像头。
// 必须先切回紧凑场景再量：上面那轮循环最后停在 expandedNoNotch（展开态没有
// 占位节点），直接 querySelector 只会拿到 null。
await evaluate(`window.islandProbe.compactNotch()`);
await delay(300);
const notchSpacer = await evaluate(`(() => {
  const root = document.getElementById('root');
  const spacer = root.querySelector('[data-testid="island-notch-spacer"]');
  return spacer ? Math.round(spacer.getBoundingClientRect().width) : null;
})()`);

// 同一场景里把三条不同长度的标题轮换成当前标题，宽度必须恒定。
const perTitle = await evaluate(`(async () => {
  const out = [];
  const titles = ["短", "重构登录模块的鉴权分支", "把远端项目的连接池配置与本地默认值对齐并补上回归测试"];
  for (const title of titles) {
    window.islandProbe.runningTitles([title]);
    await new Promise((r) => setTimeout(r, 250));
    const root = document.getElementById('root');
    const rect = root.getBoundingClientRect();
    const style = getComputedStyle(root);
    const pad = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
    out.push({ title, width: Math.round(rect.width - pad) });
  }
  return JSON.stringify(out);
})()`);

const perTitleRows = JSON.parse(perTitle);
console.log(JSON.stringify({ results, notchSpacer, perTitle: perTitleRows }, null, 2));

const allWidthsOk = results.every((r) => r.ok);
// 换标题之后仍是展开态、有刘海：宽度必须还是 492。
const titleWidthsOk = perTitleRows.every((r) => r.width === EXPECTED.expandedNotch);
const spacerOk = notchSpacer === 180;

if (!allWidthsOk || !titleWidthsOk || !spacerOk) {
  console.error(
    "FAIL: " +
      JSON.stringify({
        allWidthsOk,
        titleWidthsOk,
        spacerOk,
        results,
        notchSpacer,
        perTitle: perTitleRows,
      }),
  );
  process.exitCode = 1;
} else {
  console.log(
    "PASS: expanded=492, compact notch=368, compact no-notch=220, notch spacer=180, width invariant across titles",
  );
}

cdp.close();
for (const child of children) child.kill();
