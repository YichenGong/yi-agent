// 一次性验证：固定宽度之后，#root 的内容宽度必须与场景无关、与标题长短无关。
// 不进 CI（依赖本机 Chrome），跑法与 shot.mjs 相同：
//   cd desktop && node scripts/browser/island-width-check.mjs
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
// 是 content-box：getBoundingClientRect 含 padding，直接比对 472 会错 48。
const widthOf = () =>
  evaluate(`(() => {
    const root = document.getElementById('root');
    const rect = root.getBoundingClientRect();
    const style = getComputedStyle(root);
    const pad = parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
    return Math.round(rect.width - pad);
  })()`);

const results = [];
for (const scene of ["idle", "running", "mixed"]) {
  await evaluate(`window.islandProbe.${scene}()`);
  await delay(300);
  results.push({ scene, width: await widthOf() });
}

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
console.log(JSON.stringify({ results, perTitle: perTitleRows }, null, 2));

const widths = new Set(results.map((r) => r.width));
const titleWidths = new Set(perTitleRows.map((r) => r.width));
const ok = widths.size === 1 && [...widths][0] === 472 && titleWidths.size === 1;
if (!ok) {
  console.error(`FAIL: island content width must be 472 everywhere, got ${JSON.stringify({ results, perTitle: perTitleRows })}`);
  process.exitCode = 1;
} else {
  console.log("PASS: island content width is 472 for every scene and every title length");
}

cdp.close();
for (const child of children) child.kill();
