# 浏览器截图 CLI（`npm run shot`）设计

日期：2026-11-23
状态：已确认，待实现

## 背景

调试桌面端的 UI 时，我需要"看到"界面当前的样子：布局是否被 flex 压扁、spacer
渲染高度是否为 0、长会话滚动到中部时视口里到底有没有内容。现有回归脚本
（`desktop/scripts/browser/*-check.mjs`）已经能用真实浏览器把这些量测出来，但
**只能断言数字，看不到画面**。`.artifacts/side-feedback/native-side.png` 那两张是从**隔离的原生 app 实例**
（WKWebView）里截的，依赖一次性的原生验收流程，不可随手复现，也不覆盖任何
fixture。

现有 5 个 `*-check.mjs` 已经解决了最难的部分：不依赖 puppeteer，用
`node:child_process` 起 Vite，起 headless Chrome，再用原生 `WebSocket` 走 CDP
（Chrome DevTools Protocol）在页面里执行 `Runtime.evaluate`，退出时清理子进程与
临时 profile。它们只是从未调用 `Page.captureScreenshot`——全仓库无一处调用。

所以这不是一个"要不要引系统能力"的问题：整条链路不碰 `screencapture`，不碰
Tauri，不碰真实 app 窗口。缺的只是把已有的 CDP 会话多接一条命令。

## 目标

一条命令产出界面截图，供我自己在调试时用 `view_image` 直接看。

非目标：

- 不做 GIF 录制、不做多状态矩阵配置、不做 CSS 像素级 diff。
- 不截真实 Tauri app 窗口（那需要 macOS `screencapture`，是明确要避开的系统能力；
  且代价是必须拉起完整 sidecar）。
- 不改动现有 5 个 `*-check.mjs`。它们承担回归断言职责，截图逻辑塞进去会让
  "测试红了"与"截图坏了"混成一个信号。

## 可达范围（这里必须诚实）

`App` 组件不接受任何 props（`export default function App()`），transport 在内部
经 `createConnectionLifecycle({ transportFactory, ... })` 装配，没有对外暴露的注入
缝。在纯浏览器里渲染完整 app 外壳需要伪造 sidecar 的 JSON-RPC 流，超出本次范围。
所以截图对象是两类：

1. 五个内置 fixture 页（真实组件 + 真实 CSS + 真实浏览器几何）
2. 任意 `--url`（例如正在跑的 `vite` dev server）

UI 调试绝大多数要看的是组件本体（对话区、侧栏、气泡、滚动几何），fixture 页恰好
覆盖这些。要看完整外壳时用 `--url` 指向 dev server，由调用方负责让那个页面处于
可用状态。

## 命令行界面

新增文件 `desktop/scripts/browser/shot.mjs`，`desktop/package.json` 增加
`"shot": "node scripts/browser/shot.mjs"` 与
`"shot:check": "node scripts/browser/shot-check.mjs"`。

```sh
npm run shot -- --page session-view
npm run shot -- --page session-view --probe "probe.select('B')" --viewport 700x932
npm run shot -- --url http://127.0.0.1:5173/ --selector '[data-thread-id]'
npm run shot -- --page transcript-window --viewport 900x932,1280x800 --full-page
```

| 参数 | 含义 |
| --- | --- |
| `--page <name>` | 内置 fixture：`session-view`、`transcript-window`、`stream-live`、`subagent-trace`、`session-completeness`。拼错时列出合法值并以非零码退出。 |
| `--url <url>` | 任意地址。与 `--page` 二选一；都不给则报错退出。 |
| `--probe '<js>'` | 页面 ready 后执行的表达式，用来把界面摆到目标状态。抛异常即失败。**各 fixture 的钩子名不同**（实测）：`session-view` / `stream-live` / `transcript-window` 用 `window.probe`，`session-completeness` 用 `window.displayProbe`，`subagent-trace` 用 `window.traceProbe`。 |
| `--selector '<css>'` | 只截该元素，按 `getBoundingClientRect` 裁剪。匹配不到则该尺寸失败。 |
| `--viewport WxH` | 默认 `1280x800`；逗号分隔可一次出多张，文件名带尺寸。 |
| `--full-page` | 截整页（CDP `captureBeyondViewport`）。**实测：输出尺寸取内容的 `cssContentSize`，不是 `--viewport` 宽度**（视口 400 宽、内容 650 宽时，产出的图是 650x500）。 |
| `--wait-for <css>` | ready 判定额外要求该选择器出现。 |
| `--settle <ms>` | ready 后额外等待，默认 `250`，给 React 提交与 CSS 过渡留时间。 |
| `--out <path>` | 覆盖默认输出路径。 |

## 执行链路

1. 用 `net.createServer().listen(0)` 取一个空闲端口后立刻关闭，作为 Vite 端口；
   调试端口同法另取一个。**不硬编码端口**，避免与现有脚本的 1438/9341-9351 区间
   冲突。
2. `spawn(node, [node_modules/vite/bin/vite.js, --port N, --host 127.0.0.1])`。
3. 轮询 fixture URL 直到 200。
4. `spawn(chrome, [--headless=new, --remote-debugging-port=M, --user-data-dir=<临时目录>, url])`，
   其中 `url` 对 `--page` 是 fixture 页，对 `--url` 是用户给的地址。
5. 轮询 `/json/list`，选出 `type === "page"` 且 url 匹配的 target（现有脚本踩过
   "抓到扩展后台 target"的坑，此处沿用同一过滤）。
6. 连 CDP，`Runtime.enable` + `Page.enable` 后：
   `Emulation.setDeviceMetricsOverride` → 轮询 ready
   （`document.readyState === 'complete'` 且满足 `--wait-for`）→ 执行 `--probe`
   → 等待 `--settle` → `Page.captureScreenshot`。
7. `--selector` 时先用 `Runtime.evaluate` 取元素 `getBoundingClientRect()`，加上
   `scrollX/scrollY` 换成页面坐标，再调
   `Page.captureScreenshot({ clip, captureBeyondViewport: true })`。
   **`captureBeyondViewport: true` 不可省**——实测省略它时，裁剪框落在当前视口
   之外的部分不会被绘制，产出一张「尺寸正确、PNG 魔数正确、内容纯白」的图。
8. 对每个 viewport 重复第 6、7 两步，然后落盘。

## 输出与清理

默认路径 `.artifacts/shots/<page|url>-<WxH>.png`（`--page` 用页名，
`--url` 用 host+path 的 slug）。**文件名没有时间戳**：同一页 + 同一视口重复跑会
覆盖同名文件，想保留多份用 `--out` 指定路径。跑完在 stdout 打印**绝对路径**，
便于直接 `view_image`。

`finally` 中：关闭 CDP socket、按进程组 `kill` 全部子进程、`rm -rf` 临时 profile。
SIGINT / SIGTERM 会单独走一遍「杀进程树 + 删 profile」再以 130 退出——`process.exit`
不会执行 `finally`，不这样做会遗留 Chrome 与临时 profile。这套流程
现有脚本已验证，照抄。

## 失败行为

全部非零退出、stderr 说明原因、**不留半张图**。分两组，第一组在启动 Chrome
之前就拒绝，因而不浪费一次浏览器会话。

**参数校验（`parseArgs`，不碰 Chrome）**

- 缺少 target：`--page` 与 `--url` 都不给
- `--page` 名字不在 `PAGES` 里
- `--page` 与 `--url` 同时给出（此前是后者静默覆盖前者，改命令行时最容易踩）
- `--out` 与多个 `--viewport` 同时给出（写哪个文件有歧义）
- `--viewport` 格式不是 `WxH`、含非正数、或超过 8192x8192
- `--settle` 不是非负数
- 任何以 `--` 开头的未知参数，或需要值的参数后面没跟值

**运行期（已启动 Vite / Chrome 之后）**

- `CHROME_BIN` / 默认 Chrome 路径不存在
- 端口获取失败，或 Vite / Chrome 启动后 10s 内不可用
- CDP 单条命令超时（10s）或返回 `error`
- `evaluate` 抛异常（`--probe` 表达式、`distinctColours` 取色）
- 目标 URL 不可达（连接异常或非 2xx）
- 页面 10s 内未 ready（未出现 `#root` 且有可见内容）
- `--selector` 匹配不到元素，或命中零尺寸元素
- 截图返回的不是 PNG、字节为空、或整图只有一种颜色（除非 `--allow-blank`）
- `--out` 指向已存在的目录

**只警告不失败的一种情形：内容比视口宽。** 这些 fixture 是固定宽度的组件
（650 / 900），气泡右对齐。视口比 fixture 窄且没给 `--selector` / `--full-page` 时，
正文整个落在视口右侧之外，图里只剩白底加滚动条。单色空白守卫**抓不到**：实测
`430x932` 的产物有 9 种颜色（98.39% 纯白，另 8 种来自滚动条与边框），
`distinctColours` > 1 所以放行；四个定宽 fixture（两个 650、两个 900）在该视口下
都恰好是 2787 字节、退出 0。同一 fixture 在 `700x932` 下是 175 种颜色、15745 字节。因此在颜色守卫之后补一条：比较
`document.documentElement.scrollWidth` 与 `window.innerWidth`，溢出时向 stderr 打
`shot: warning: content is <N>px wider than the <W>px viewport ...`，并提示加宽视口
或加 `--full-page`。

**为什么是警告不是错误**：自检故意用 400x300 视口截 650 宽的元素来证明空白帧陷阱，
报了错就会打断它；`--selector` 与 `--full-page` 下窄视口本就是合法用法（前者裁到
元素，后者滚到内容），所以这两种情况不检查。

写文件后校验 PNG 魔数（`89 50 4E 47 0D 0A 1A 0A`）与字节数非零，避免报成功却
产出空文件。

## 空白截图防护（实测得出的硬约束）

`--selector` 漏掉 `captureBeyondViewport` 时，落在视口外的区域不绘制：产物尺寸
正确、PNG 魔数正确、字节数非零，只有人眼能看出内容是空的。这类假阳性必须被自动化
挡住，否则截图 CLI 会在最需要它的时候骗人。

`shot.mjs` 在**每张图落盘前**、CDP 会话尚未关闭时，做一次非纯色校验：

1. 把刚拿到的 PNG 字节转成 base64 data URL。
2. `Runtime.evaluate` 一段脚本：`createImageBitmap` 画进 `OffscreenCanvas`，
   `getImageData` 后统计不同 RGB 三元组的数量。
3. 颜色数 `<= 1` 即视为空白图，**非零退出并指出是哪张图**。

提供 `--allow-blank` 跳过该校验。

### 这条守卫的边界：它挡不住上面那个 bug（实测）

必须写清楚，否则读者会以为生成路径已经安全：

| 图 | 颜色数 | 主导色占比 | 深色像素占比 |
| --- | --- | --- | --- |
| 缺陷白图（`--selector` 无 flag，视口 400x300） | 9 | 96.84% 白 | 0.00% |
| 合法空状态（`session-view` 视口 400x300） | 9 | 91.44% 白 | 0.00% |

缺陷白图**不是单色**（残留滚动条与边框），所以 `colours <= 1` 不触发，CLI 会以
`rc=0` 把它落盘。而合法空状态的颜色指纹几乎一样，**任何能抓住 96.84% 的阈值都会
误伤 91.44%**。结论：颜色统计无法区分「丢内容的假空白」与「合法的空界面」，不能靠
调阈值解决。

真正的回归防线是 `shot-check.mjs` 的元素截图断言（`--viewport 400x300` + 650x500
+ 字节地板），以及 `shot.mjs` 源码里那两处 `captureBeyondViewport: true`。运行时
守卫只负责挡「整张图完全单色」这一类（例如视口错位截到空白页），它是有用的廉价
兜底，不是这个 bug 的解药。

这条校验放在 `shot.mjs` 而不是自检脚本里，是因为它需要活着的 CDP 会话。

## 自检脚本

新增 `desktop/scripts/browser/shot-check.mjs`（`npm run shot:check`）：

1. `--page session-view --viewport 400x300` → 退出码 0、文件存在、PNG 魔数正确、
   PNG 头里的宽高等于 `400x300`。
2. `--page session-view --selector '[data-thread-id]' --viewport 400x300` → 宽高等于
   元素的 `getBoundingClientRect()`（实测 650x500），**且字节数 > 4000**。这条专防
   `captureBeyondViewport` 被漏掉后"尺寸对但内容白"的回归。
   **视口必须小于元素**：元素是 650x500，在默认 1280x800 视口下完全落在视口内，
   flag 有无都一样（实测都是 13240 字节），这条断言就退化成永远通过。只有视口
   小于元素时，视口外那条带才画白（400x300 实测 2357 字节 vs 正常 13263 字节）。
   尺寸断言与字节断言互补：flag 缺失时尺寸仍是 650x500，只有字节地板能抓住。
3. `--page session-view --viewport 400x300 --full-page` → 产出图宽度等于内容宽度
   而非视口宽度（见上文实测，650 > 400）。
4. `--page no-such-page` → 非零退出，且不产生新文件。
5. `--selector '#definitely-not-here'` → 非零退出。
6. `--out` 指向不存在的多级目录 → 成功建目录并落盘（父目录在启动 Chrome 前创建）。
7. `--viewport 0x0` → 非零退出（Chrome 会把零维度钳制成默认窗口，落一张错图却
   报成功，所以必须在参数层拒绝）。
8. `--selector` 命中零尺寸元素（如 `display:none`）→ 非零退出并指名选择器。
   Chrome 本来就会以 CDP 错误 `Cannot take screenshot with 0 width` 拒绝，但那是
   跑到最后才报的、不含选择器的信息，所以在构造 clip 前先拦。
9. 同时传 `--page` 与 `--url` → 非零退出（此前是后者静默覆盖前者）。
10. `--page session-view --viewport 430x932`（窄于 650 宽的 fixture）→ 退出 0、
    stderr 含 `wider than the 430px viewport`，且文件照常写出（警告不阻断）。
11. 同上视口加 `--full-page` → 不打该警告（合法绕法不能被噪音淹没）。

该脚本**不进 `just ci`**：`desktop` 侧不在 Rust 门禁覆盖范围内，且它依赖本机
Chrome。按需手动跑。

## 实测记录（2026-11-23）

这些结论来自一次真实探测，不是纸面推演。探测脚本刻意与将来的 `shot.mjs` 走同一条
链路：动态取端口 → Vite → headless Chrome → CDP → `Page.captureScreenshot`。

| 实测项 | 结果 |
| --- | --- |
| 动态端口 | 拿到 63679 / 63680，与现有五个脚本的固定端口无冲突 |
| 视口截图 `400x300` | 产出 400x300，1319 字节（该 fixture 顶部留白较多） |
| 整页截图 | 产出 **650x500**，即 `cssContentSize`，而非视口宽度 400 |
| 元素裁剪，**无** `captureBeyondViewport` | 650x500 / 2357 字节，画面**纯白**——只有滚动条 |
| 元素裁剪，**有** `captureBeyondViewport` | 650x500 / 13263 字节，正常渲染出消息气泡 |
| 元素 rect | `{x:0, y:0, w:650, h:500}`，`scrollX/scrollY` 均为 0 |

两条从实测里才浮出来的教训，已分别写进「执行链路」与「空白截图防护」：

1. `--selector` 的 `captureBeyondViewport: true` 不是优化开关，是正确性开关。
2. "PNG 魔数 + 尺寸 + 非零字节"这一套校验**挡不住**这种白图。加颜色数校验也只是
   部分缓解：缺陷图有 9 色（残留滚动条与边框），不是单色，`colours <= 1` 不触发；
   而合法空状态同样只有 9 色、白底占比相近，调阈值必然误伤。真正的防线是自检里那条
   元素截图断言，见「空白截图防护」。

## 风险与取舍

- **端口抖动**：动态取端口消除了与既有脚本抢端口的问题，但也意味着失败信息里要
  打印实际使用端口，否则难以排查。
- **headless 与真实 WKWebView 的差异**：headless Chrome 的布局引擎与 macOS
  WKWebView 不是同一个。截图适合看布局与状态，**不能**当作原生渲染的验收证据。
  现有回归文档已明确记录这条边界，此处沿用。
- **只增不改**：`package.json` 增加两个 script 是唯一触碰既有文件的地方。
