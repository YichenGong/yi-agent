# 浏览器截图 CLI（`npm run shot`）设计

日期：2026-11-23
状态：已确认，待实现

## 背景

调试桌面端的 UI 时，我需要"看到"界面当前的样子：布局是否被 flex 压扁、spacer
渲染高度是否为 0、长会话滚动到中部时视口里到底有没有内容。现有回归脚本
（`desktop/scripts/browser/*-check.mjs`）已经能用真实浏览器把这些量测出来，但
**只能断言数字，看不到画面**。历史上那两张 `native-side.png` 是手工截取的，不可
复现，也不覆盖任何 fixture。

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

`App.tsx` 直接调用 `transportFactory()`，没有可注入 `Transport` 的 props，因此在
纯浏览器里渲染完整 app 外壳需要伪造 sidecar 的 JSON-RPC 流，超出本次范围。所以
截图对象是两类：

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
npm run shot -- --page session-view --probe "probe.select('B')" --viewport 430x932
npm run shot -- --url http://127.0.0.1:5173/ --selector '[data-thread-id]'
npm run shot -- --page transcript-window --viewport 430x932,1280x800 --full-page
```

| 参数 | 含义 |
| --- | --- |
| `--page <name>` | 内置 fixture：`session-view`、`transcript-window`、`stream-live`、`subagent-trace`、`session-completeness`。拼错时列出合法值并以非零码退出。 |
| `--url <url>` | 任意地址。与 `--page` 二选一；都不给则报错退出。 |
| `--probe '<js>'` | 页面 ready 后执行的表达式，用来把界面摆到目标状态（`probe.select('B')`、`probe.replay(40)` 等）。抛异常即失败。 |
| `--selector '<css>'` | 只截该元素，按 `getBoundingClientRect` 裁剪。匹配不到则该尺寸失败。 |
| `--viewport WxH` | 默认 `1280x800`；逗号分隔可一次出多张，文件名带尺寸。 |
| `--full-page` | 截整页（CDP `captureBeyondViewport`），忽略整页高度、但仍按 `--viewport` 的宽度渲染。 |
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
7. `--selector` 时先用 `Runtime.evaluate` 取元素 rect，再以 `Page.getLayoutMetrics`
   换算裁剪框后调 `Page.captureScreenshot({clip})`。
8. 对每个 viewport 重复第 6、7 两步，然后落盘。

## 输出与清理

默认路径 `.artifacts/shots/<page|url>-<WxH>-<HHMMSS>.png`（`--page` 用页名，
`--url` 用 host+path 的 slug）。跑完在 stdout 打印**绝对路径**，便于直接
`view_image`。

`finally` 中：关闭 CDP socket、`kill` 全部子进程、`rm -rf` 临时 profile。这套流程
现有脚本已验证，照抄。

## 失败行为

以下情形全部非零退出、stderr 说明原因、**不留半张图**：

- `CHROME_BIN` / 默认 Chrome 路径不存在
- 端口获取失败，或 Vite / Chrome 启动后 10s 内不可用
- CDP 单条命令超时（10s）
- 页面 10s 内未 ready
- `--probe` 表达式抛异常
- `--selector` 匹配不到元素
- `--page` 名字非法

写文件后校验 PNG 魔数（`89 50 4E 47 0D 0A 1A 0A`）与字节数非零，避免报成功却
产出空文件。

## 自检脚本

新增 `desktop/scripts/browser/shot-check.mjs`（`npm run shot:check`）：

1. `--page session-view --viewport 400x300` → 退出码 0、文件存在、PNG 魔数正确、
   PNG 头里的宽高等于 `400x300`、stdout 打印的路径可读。
2. `--page no-such-page` → 非零退出，且不产生新文件。
3. 结束后 `ps` 中无残留 chrome/vite 子进程。

该脚本**不进 `just ci`**：`desktop` 侧不在 Rust 门禁覆盖范围内，且它依赖本机
Chrome。按需手动跑。

## 风险与取舍

- **端口抖动**：动态取端口消除了与既有脚本抢端口的问题，但也意味着失败信息里要
  打印实际使用端口，否则难以排查。
- **headless 与真实 WKWebView 的差异**：headless Chrome 的布局引擎与 macOS
  WKWebView 不是同一个。截图适合看布局与状态，**不能**当作原生渲染的验收证据。
  现有回归文档已明确记录这条边界，此处沿用。
- **只增不改**：`package.json` 增加两个 script 是唯一触碰既有文件的地方。
