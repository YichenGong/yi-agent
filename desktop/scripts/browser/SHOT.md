# 截图 CLI（`npm run shot`）

调试 UI 时用。不需要 puppeteer，不需要系统截图权限，不需要 Tauri 或 sidecar：
它起一个 headless Chrome，用 CDP 把画面存成 PNG。

```sh
cd desktop
npm run shot -- --page session-view
npm run shot -- --page session-view --probe "probe.select('B')" --viewport 700x932
npm run shot -- --url http://127.0.0.1:5173/ --selector '[data-thread-id]'
npm run shot -- --page transcript-window --viewport 900x932,1280x800 --full-page
```

产物默认落在仓库根的 `.artifacts/shots/`（已 gitignore），命令会打印绝对路径。

完整选项（`--probe` / `--selector` / `--viewport` / `--full-page` / `--wait-for` /
`--settle` / `--out` / `--allow-blank` 及默认值）以 `node scripts/browser/shot.mjs --help`
为准。

## `--out` 与中断

`--out` 指到还不存在的目录也能用：CLI 在启动 Chrome 之前就把父目录建好，所以
`--out /tmp/new/dir/x.png` 不会白跑一整轮浏览器。

运行中 Ctrl-C 会杀掉整棵 Chrome / Vite 进程树并删掉临时 profile 目录，退出码
130；不会留下后台 Chrome、残留 Vite 或 `$TMPDIR/yi-shot-*`。

## 各 fixture 的状态钩子名不一样

这是既有 fixture 的现状，不是笔误：

| fixture | 钩子 |
| --- | --- |
| `session-view` | `window.probe` |
| `stream-live` | `window.probe` |
| `transcript-window` | `window.probe` |
| `session-completeness` | `window.displayProbe` |
| `subagent-trace` | `window.traceProbe` |
| `process-panel` | `window.processProbe` |
| `live-stage` | `window.liveStageProbe` |
| `turn-milestone-rail` | `window.railProbe` |
| `workspace` | `window.workspaceProbe` |
| `settings-dialog` | `window.probe` |

`settings-dialog` 的 `probe`：`select(id)`（切设置分类：`general` / `features` /
`runtime` / `remote` / `models` / `skills` / `mcp` / `websearch` / `kanban` / `tags` /
`flags`）、`mobile(true|false)`（同时切 `isMobile` 与 `<html data-mobile>`）、
`page("settings"|"pairing")`（独立配对页）、`scenario("servers"|"empty")`（SSH 列表为空
且自动展开新增表单）、`pairing("repair"|"fresh")`、`mint()`（点「生成配对码」并等到
二维码 `<img>` 出现）、`focus(selector)`（截输入框聚焦态）、`scrollTo(selector)`（把面板
滚到目标卡片）、`align(selectors)`（断言若干卡片左边缘对齐，偏差 >1px 抛错）、
`measure(selectors)`（抛出各卡片实测盒模型 JSON）、`state()`。
主题不用探针：`--theme` 写的 `<html data-theme>` 会被 fixture 镜像进 `theme` prop。

`turn-milestone-rail` 的 `railProbe`：`open()`（聚焦首个刻度触发 `onFocus` 展开浮层）、
`close()`（失焦收起）、`click(id)`（点击浮层里某条里程碑，走真实的 `onJump` + 自动收起）、
`jumpCalls()` / `lastJump()`、`state()`（rail / popover 可见性、`leftSlack` 与几何）。
宽屏 1280 下 `leftSlack` 约 256px（rail 可见），420 宽下约 16px（`< 48`，rail 不渲染）。

## 主题：`--theme dark|light`

`--theme` 由 CLI 自己设 `document.documentElement.dataset.theme`，所以任何 fixture 都能用，
不需要页面自带你切主题的钩子。输出名会自动带上主题（`<page>-<theme>-<WxH>.png`），否则
同一页同一视口的深浅两张图会写到同一个路径、后一张静默覆盖前一张。

```sh
npm run shot -- --page process-panel --theme dark  --viewport 1200x760
npm run shot -- --page process-panel --theme light --viewport 1200x760
```

## 两个容易踩的坑

1. **`--selector` 的裁剪必须带 `captureBeyondViewport`。** 不带的话，落在视口外的
   部分不绘制，你会得到一张尺寸正确、PNG 头正确、内容纯白的图。`shot.mjs` 已经修好
   这两处。

   注意运行时那个"颜色数 > 1"守卫**挡不住**这一种：缺陷图不是单色（残留滚动条和
   边框，实测 9 色），而合法的空状态界面同样只有 9 色。靠颜色统计调阈值只会误伤
   正常图。真正的防线是 `npm run shot:check` 里那条元素截图断言。
2. **`--full-page` 的宽度取内容宽度，不是 `--viewport` 宽度。**（实现上只是给
   `Page.captureScreenshot` 加 `captureBeyondViewport`，内容尺寸由 CDP 自己算；
   实测 400x300 视口下产出 650x500。）

## 边界

headless Chrome 的布局引擎不是 WKWebView。截图能看布局和状态，**不能**作为原生
渲染的验收证据。完整 app 外壳（`App.tsx`）不接受注入 transport，所以纯浏览器里
渲染不出来；要看外壳就把 `--url` 指向正在跑的 dev server。

`--url` 目标**没有内容就绪门**：CLI 只等 `document.readyState === "complete"`，
不等你的页面把内容渲染出来。SPA 在 React 挂载前被截，整张图是单一背景色，空白
守卫会以 `blank image` 报错（这是好事）；但**部分渲染**的中间态可能悄悄通过。
对 dev server 截图时用 `--wait-for '<内容选择器>'` 明确等你要的那个元素。

## 自检

```sh
cd desktop
npm run shot:check
```
