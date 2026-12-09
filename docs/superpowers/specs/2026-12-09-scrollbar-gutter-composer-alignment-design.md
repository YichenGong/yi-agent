# 修复经典滚动条导致底部对话框相对正文右移设计

- 日期：2026-12-09
- 范围：`desktop/src/components/ChatView.tsx`、`desktop/src/components/ChatView.test.tsx`、`desktop/scripts/browser/composer-alignment-check.mjs`

## 问题与根因

实测复现（headless Chrome `1280x800`，经典 15px 滚动条）：

- **无纵向溢出时**：`[data-transcript-scroller]` 无滚动条（`clientWidth = 1280`），上方 `[data-transcript-content]` 与下方 `[data-testid="composer-card"]` 均落在 `left: 256, right: 1024, width: 768`。
- **有纵向溢出时**：`[data-transcript-scroller]` 右侧出现 15px 经典滚动条（`clientWidth = 1265`），内层 `mx-auto max-w-3xl` 的居中基准随之左移半个滚动条宽，落在 **`left: 248.5, right: 1016.5, width: 768`**；而下方对话框外层没有滚动条，仍落在 **`left: 256, right: 1024, width: 768`**。
- 结果：两者宽度完全一致（都是 768px），但底部对话框相对上方正文整体右移 7.5px（视觉上非常明显）。
- macOS 默认 `AppleShowScrollBars = Automatic`，接外接鼠标或系统设为「始终显示滚动条」时即触发经典占宽滚动条。上一轮浏览器检查脚本只渲染了 5 条短消息、未触发纵向溢出，因此漏掉了该偏移。

## 修复设计

### 1. 对称滚动条槽位（`ChatView.tsx`）

在 `[data-transcript-scroller]` 的类名上增加 `md:[scrollbar-gutter:stable_both-edges]`：

- **桌面宽屏（`>= 768px`）**：
  - 经典占宽滚动条（如 15px）存在时，浏览器在滚动容器左右两侧对称各保留 15px 槽位，使 `mx-auto max-w-3xl` 的中心线与无滚动条的底部对话框中心线严格重合。实测 `1280x800` 溢出态下，`content` 与 `card` 同时落在 `left: 256, right: 1024, width: 768`，0px 偏移。
  - 悬浮滚动条（如 macOS 触控板，占宽 0px）下，`stable both-edges` 占宽为 0，零视觉影响。
- **窄屏 / 手机端（`< 768px`）**：
  - `md:` 前缀不生效，避免窄屏在经典滚动条下被左右 30px 槽位额外挤压。

### 2. 回归测试覆盖

1. **`ChatView.test.tsx`**：在居中内容列测试中增加断言，锁定 `[data-transcript-scroller]` 包含 `md:[scrollbar-gutter:stable_both-edges]`。
2. **`composer-alignment-check.mjs`**：在宽屏（`1280x800`）下增加「强制触发纵向滚动溢出」场景的几何断言，要求溢出态下 `card.left === content.left`、`card.right === content.right`，且 `leftSlack === rightSlack`。

## 验证方案

1. `cd desktop && npm test && npm run build`
2. `cd desktop && npm run test:browser:composer-alignment`（覆盖无溢出 + 有溢出宽屏 + 窄屏）
3. `cd yi-agent-rs && just ci`
