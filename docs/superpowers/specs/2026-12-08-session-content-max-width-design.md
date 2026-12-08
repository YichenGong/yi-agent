# 会话主内容区居中限宽（max-w-3xl）设计

- 日期：2026-12-08
- 范围：`desktop/src/`（会话转录区与底部输入区）

## 目标

桌面宽屏下，会话消息流与底部输入卡铺满整列导致单行过长、阅读松散。将两者统一收窄到 `max-w-3xl`（768px）居中对齐，与空会话首页的输入卡宽度保持一致，让阅读体验更克制、典雅；同时保持滚动条贴边、窄屏/手机端无额外挤压。

## 布局与组件边界

### 1. 会话消息流（`ChatView.tsx`）

- 外层滚动容器 `[data-transcript-scroller]` 保持全宽铺满主列：`flex min-w-0 flex-1 flex-col overflow-x-hidden overflow-y-auto px-4 py-3`。
  - 滚动条继续停留在窗口最右侧，两侧空白区域可正常触发滚轮滚动。
- 在滚动容器内部新增一层居中列容器：
  - `data-transcript-content=""`
  - `className="mx-auto flex w-full max-w-3xl flex-col"`
  - 包裹转录占位、更早历史入口、顶部 spacer、`HistoryWindow`、`LiveTail`、底部 spacer、重试提示与错误提示。
- 虚拟滚动与几何测量兼容性：
  - `measureTranscript` 与 `ChatView` 的高度/锚点测量均通过 `scroller.querySelectorAll("[data-item-id]")` 读取相对 `scroller` 的纵坐标，不依赖直接子节点层级。
  - `spacerTop` / `spacerBottom` 保留 `shrink-0`，且内层容器是 `flex-col`，高度不会被 flex 压缩，消息气泡的 `self-start` / `self-end` / `self-center` 对齐保持不变。

### 2. 底部输入区（`App.tsx`、`MessageInput.tsx`、`SessionErrorBanner.tsx`）

- 对话态下，`App.tsx` 中 `composer` 包裹层从无类改为：
  - 空会话首页：`w-full max-w-3xl`（维持不变）
  - 对话态：`mx-auto w-full max-w-3xl`
- 对齐细节：
  - `MessageInput` 对话态容器已有 `px-4 pb-3 pt-2`。
  - `SessionErrorBanner` 外层水平内边距由 `px-3` 调整为 `px-4`，与 `MessageInput`、反馈行（`px-4`）以及上方 `ChatView`（`px-4`）的左右边缘严格对齐。
- 从空会话首页发送首条消息进入对话态时，输入卡宽度前后一致（均为 `max-w-3xl`），视觉切换无跳变。

### 3. 不受影响的范围

- 窄屏与手机端：当主列宽度 <= 768px 时，`w-full` 自然占满可用空间，仅保留 `px-4`（16px）最小安全边距，不被额外挤压。
- 顶部通栏与其它视图：`StatusBar`、`CacheNotice`、`ApprovalBanner`、`SideBackBar`、审批弹窗与 `ProjectKanban` 保持通栏布局不变。

## 验证方案

1. 前端单测：`cd desktop && npm test`，并补充针对 `ChatView` 居中内容列、`App` 对话态 composer 居中容器、以及 `SessionErrorBanner` 水平对齐的断言。
2. 视觉验证：使用 `ui-screenshot` 分别在宽视口（如 `1280x800`）与常规视口下截图，确认消息流居中对齐、滚动条贴右且无横向溢出。
