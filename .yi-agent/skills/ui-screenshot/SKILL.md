---
name: ui-screenshot
description: Use when debugging or verifying the desktop UI's visual state - layout, scroll geometry, flex collapse, theming, or any "does this actually render" question. Captures the real component in headless Chrome and returns a PNG path you can view.
---

# 桌面 UI 截图

## 何时用

改动了 `desktop/src/` 下的组件、CSS 或布局，需要**看到**界面当前的样子时。
典型信号：

- 怀疑 flex 把某个 spacer 压成 0 高度，或滚动区几何不对
- 改了主题色、字号缩放，想知道实际对比度与排版
- 长会话/侧栏/审批卡片这类"只有真实浏览器才看得出对不对"的结构
- 想确认某段 JSX 到底渲染成什么样，而不是只靠 jsdom 的断言

**不适用**：jsdom 能测的逻辑、Rust 侧行为、以及需要原生 WKWebView 保真度的验收
（headless Chrome 的布局引擎不是 WebKit，截图不能当作原生渲染的证据）。

## 怎么用

```sh
cd desktop
npm run shot -- --page session-view
npm run shot -- --page session-view --probe "probe.select('B')" --viewport 700x932
npm run shot -- --url http://127.0.0.1:5173/ --selector '[data-thread-id]'
```

**`--viewport` 必须不小于 fixture 宽度，否则整屏空白。** 这些 fixture 是固定宽度的
组件：`session-view` / `stream-live` 650 宽，`transcript-window` /
`session-completeness` 900 宽。消息气泡右对齐，视口比 fixture 窄时内容整个落在
视口右侧之外，只剩白底加滚动条。产物仍有 9 种颜色（98% 是纯白，其余来自滚动条
与边框），单色空白守卫拦不住，**但 CLI 会打一条 `warning: content is Npx wider
than ...`** 指向这个
问题。遇到它就加宽 `--viewport` 或加 `--full-page`（后者会滚到内容，产出图宽度
变成内容宽度）。想看「窄视口下组件如何塌陷」是另一回事，那时警告正是预期。

命令会打印 PNG 的**绝对路径**，直接用图片查看工具或 `view_image` 看。产物落在
仓库根的 `.artifacts/shots/`，已被 gitignore。

完整参数见 `cd desktop && node scripts/browser/shot.mjs --help`（`--probe` / `--selector` /
`--viewport` / `--full-page` / `--wait-for` / `--settle` / `--out` / `--allow-blank`），
背景见 `desktop/scripts/browser/SHOT.md`。

## 五个 fixture 的钩子名不一样（既有现状，不是笔误）

| fixture | 钩子 |
| --- | --- |
| `session-view` | `window.probe` |
| `stream-live` | `window.probe` |
| `transcript-window` | `window.probe` |
| `session-completeness` | `window.displayProbe` |
| `subagent-trace` | `window.traceProbe` |

用 `--probe` 摆状态前先确认名字，否则会得到一整串
`shot: evaluate failed: {"exceptionDetails":…}`（里层是 `ReferenceError: probe is not defined` 之类）。

## 两个坑

1. **`--selector` 的裁剪必须带 `captureBeyondViewport`。** 不带的话，落在视口外的
   部分不绘制，产出尺寸正确、PNG 头正确、**内容纯白**的图。CLI 已修好这两处。

   `shot.mjs` 落盘前还有一道"颜色数 > 1"的守卫，但它**挡不住**这一种：缺陷图有
   9 色（残留滚动条与边框），不是单色；合法空状态同样是 9 色。调阈值会误伤正常图。
   真正的防线是自检里的元素截图断言，见「自检」。
2. **`--full-page` 的宽度取内容宽度，不是 `--viewport` 宽度。**（实现上只是给
   `Page.captureScreenshot` 加 `captureBeyondViewport`，内容尺寸由 CDP 自己算；
   实测 400x300 视口下产出 650x500。）

## 完整 app 外壳截不到

`App` 组件不接受 props，transport 在内部装配，纯浏览器里渲染完整外壳需要伪造
sidecar 的 JSON-RPC 流。要看外壳就把 `--url` 指向正在跑的 dev server（它没有
内容就绪门，只等 `readyState === "complete"`，所以对 dev server 截图时用
`--wait-for '<选择器>'` 等目标元素，否则可能截到部分渲染的中间态），由调用方
保证那个页面可用。UI 调试绝大多数时候要看的组件本体，fixture 页已经覆盖。

## 自检

改了 `shot.mjs` 之后跑：

```sh
cd desktop
npm run shot:check
```

它会覆盖视口/元素/整页三种形态，并强制验证空白图陷阱不会复发。元素那条特意用
`--viewport 400x300`（小于元素），否则陷阱测不出来。
