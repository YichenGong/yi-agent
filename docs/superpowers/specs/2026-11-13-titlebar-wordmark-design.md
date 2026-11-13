# 顶栏显示 Yi-Agent 字标

日期：2026-11-13
状态：已定稿，待实现

## 问题

桌面端窗口使用 `titleBarStyle: "Overlay"` + `hiddenTitle: true`
（`desktop/src-tauri/tauri.conf.json`），原生标题栏被隐藏、只剩一层透明的
可拖拽区域。前端用 `TitleBar`（`desktop/src/components/TitleBar.tsx`）铺一条
32px 高的整宽空条，用来承接 macOS 红绿灯并作为拖窗热区。

结果是：整个应用**没有任何品牌标识**。窗口标题被隐藏，侧栏顶部直接从
「+ New thread」按钮开始，用户看不出这是什么应用。

## 目标

在常驻顶栏上显示 `Yi-Agent` 文字标（wordmark），让应用在任何页面都有一处
稳定的品牌标识。

## 非目标

- 不做图形 logo（用户已明确选纯文字字标，否决了「图标 + 文字」与「仅图标」）。
- 不恢复原生窗口标题（`hiddenTitle: true` 保持）。
- 不改侧栏、内部标题或任何其它位置的品牌呈现。
- 手机端不显示（见下文）。

## 设计

### 1. 结构

`TitleBar` 由单个自闭合 `div` 变成一个带 `span` 子节点的 `div`：

```tsx
<div data-tauri-drag-region className="app-titlebar ...">
  <span className="pointer-events-none absolute left-1/2 -translate-x-1/2 ...">
    Yi-Agent
  </span>
</div>
```

外层需要 `relative`（当前没有），因为字标用绝对定位居中。

### 2. 居中基准

**以整条顶栏（即窗口宽度）居中**，而不是以主聊天列居中。

理由：顶栏是横跨侧栏与主列的整宽条；以窗口居中得到的是一条恒定不动的轴线，
不随侧栏展开/收起或宽度记忆值左右漂移。以主列居中会让标志每换一次侧栏宽度就
跳动一次，且实现要额外读侧栏宽度，成本与收益不成比例。

实现用 `left-1/2` + `-translate-x-1/2`，天然不依赖父容器宽度。

### 3. 不得破坏拖窗

`data-tauri-drag-region` 上挂的是外层 `div`。文字是它的子节点，若默认接收
指针事件，鼠标落在文字上时按下事件会被 `span` 吃掉，拖窗在该 60px 宽的
小区域里失效。

因此字标必须带 `pointer-events-none`。副作用是文字无法被选中——这与
`select-none` 想要的效果一致，两个类都要写：`pointer-events-none` 保证拖窗，
`select-none` 显式表达「这不是可选中内容」的意图，并在将来有人去掉前者时仍
防止拖窗过程中划选文字。

### 4. 排版与配色

| 属性 | 值 | 理由 |
|---|---|---|
| 字号 | `text-[12px]` | 32px 高的条内，12px 与侧栏 12px 次级文字同档，不抢视线 |
| 字重 | `font-semibold` | 小字号下普通字重在 #171717 上偏细 |
| 字距 | `tracking-[0.08em]` | 拉丁字母标题字标收紧字距更稳；`Yi-Agent` 含连字符，略放字距可避免「丫-Agent」的粘连感 |
| 颜色 | `text-fg-muted`（暗色 #a3a3a3 / 亮色 #525252） | 压在 `--panel`（暗 #171717 / 亮 #f5f5f5）上实测 7.11:1 与 7.17:1，均超 WCAG AA 4.5:1 |
| 行高 | `leading-none` | 绝对定位后不需要行高参与布局，避免基线偏移 |

只用语义 token（`--fg-muted`），不写字面色阶，深/浅主题自动跟随
（`[data-theme="light"]` 已定义该 token）。

### 5. 与外层既有行为的关系

保持不变：

- `h-8 shrink-0 border-b border-line bg-panel`——顶栏的高度、边框与表面色；
- `app-titlebar` 类名——手机端靠 `[data-mobile="true"] .app-titlebar { display: none }`
  （`desktop/src/index.css:303`）隐藏整条，字标因此自动不出现，无需为手机端
  写任何额外分支；
- `data-tauri-drag-region`——拖窗热区。

新增 `relative`，与 `absolute` 子节点配套。

### 6. 与红绿灯的间距

`-webkit-app-region`/Overlay 下 macOS 红绿灯固定在窗口左上角（约 20px 起、
整组约 56px 宽）。字标在窗口中点，窗口最小宽 900px 时距左缘至少 450px，
不可能与红绿灯重叠，故**不加**左侧内缩，也不做平台判断
（`lib/platform.ts` 里没有 macOS 判定，为这一处新增导出不值得）。

## 测试

扩展 `desktop/src/components/TitleBar.test.tsx`（jsdom）：

1. 字标文案为 `Yi-Agent`；
2. 字标带 `pointer-events-none`（拖窗不被吃掉）；
3. 水平居中由 `left-1/2` 与 `-translate-x-1/2` 共同表达，两者都在；
4. 既有三条断言（拖拽区存在、`bg-panel` + `border-b`、`app-titlebar` 类名）继续通过。

不做浏览器截图验收：视觉结果只由一个绝对定位的文本节点决定，jsdom 断言类名
即可覆盖行为与外观的全部可判定部分；而 `scripts/browser/*` 的 CDP 脚本都要
起真实 vite + sidecar 握手，为一行 12px 文字起这套成本不必要。

## 验收

```
cd desktop && npx tsc --noEmit && npx vitest run src/components/TitleBar.test.tsx
```

两者均通过即视为完成。人工确认项：启动桌面端，顶栏中央显示灰白 `Yi-Agent`，
整条任意位置可拖窗，手机端（`data-mobile="true"`）不显示。
