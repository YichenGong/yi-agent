# 修复会话底部输入框与上方消息流未对齐设计

- 日期：2026-12-09
- 范围：`desktop/src/`（`App.tsx`、`MessageInput.tsx`、`SessionErrorBanner.tsx`）

## 问题与根因

上一轮将 `ChatView` 与对话态输入区都收窄到了 `max-w-3xl`（768px），但两者的水平 `padding` 所在层级相反，导致底部输入卡片与上方消息流左右错位 16px（总宽差 32px）：

1. **上方消息流（`ChatView.tsx`）**：
   - 外层滚动容器 `[data-transcript-scroller]` 铺满整列并带 `px-4`（左右各 16px 安全边距）。
   - 内层内容列 `[data-transcript-content]` 是 `mx-auto flex w-full max-w-3xl flex-col`，自身**不带**水平 padding。
   - 结果：宽屏下内容实际宽 **768px**；窄屏（`<= 800px`）下内容实际宽 `100% - 32px`。

2. **底部输入区（`App.tsx` + `MessageInput.tsx` + `SessionErrorBanner.tsx`）**：
   - 外层 `<div key="composer">` 直接限宽 `mx-auto w-full max-w-3xl`（768px）。
   - 内部的 `MessageInput`（chat 态 `px-4`）、`SessionErrorBanner`（`px-4`）、反馈行（`px-4`）又在 768px 内部二次缩进了 16px。
   - 结果：宽屏下输入卡片实际只有 **736px**，左右边缘比上方消息流各向内缩 16px，也比空会话首页的输入卡片（768px）窄 32px。

## 修复设计

让底部对话态输入区采用与 `ChatView` **完全镜像的盒模型**：外层全宽承接 `px-4` 安全边距，内层 `mx-auto w-full max-w-3xl` 承接居中限宽，内部子组件不再重复加水平 padding。

### 1. `App.tsx`

- 对话态下，`<div key="composer">` 与内层容器保持稳定结构（保证 `isHomeEmpty` 切换时 React 依然复用同一份 `MessageInput` DOM，不丢草稿、光标和输入法状态）：
  - 外层 `<div key="composer" className={isHomeEmpty ? "w-full max-w-3xl" : "w-full px-4"}>`
  - 内层 `<div data-composer-inner="" className={isHomeEmpty ? "w-full" : "mx-auto w-full max-w-3xl"}>{composerSection}</div>`
- 反馈行（`composerFeedback`）去掉水平 `px-4`，改为 `flex items-center gap-2 pt-2 text-xs ...`，使其与输入卡片左缘对齐（在空会话首页和对话态下都一致）。

### 2. `MessageInput.tsx`

- 对话态根容器 `[data-composer-variant="chat"]` 去掉水平 `px-4`，改为 `relative bg-surface pb-3 pt-2`（水平安全边距统一由外层 `composer` 的 `px-4` 承担）。
- 空会话首页 `[data-composer-variant="home"]` 保持 `relative w-full` 不变。

### 3. `SessionErrorBanner.tsx`

- 外层容器 `[data-testid="session-error-banner"]` 去掉水平 `px-4`，改为 `shrink-0 pt-2.5`，使其左右边缘与 `MessageInput` 卡片严格齐平（在空会话首页和对话态下都一致）。

## 对齐结果核对

| 区域 | 宽屏（主列 > 800px） | 窄屏 / 手机端（主列 <= 800px） |
| --- | --- | --- |
| 上方消息流（`ChatView`） | 居中 **768px** | `100% - 32px`（左右各 16px） |
| 底部输入卡（`MessageInput` chat 态） | 居中 **768px** | `100% - 32px`（左右各 16px） |
| 错误条 / 反馈行 | 居中 **768px** | `100% - 32px`（左右各 16px） |
| 空会话首页输入卡（`home` 态） | 居中 **768px** | `100% - 48px`（外层 `px-6`） |

## 验证方案

1. 前端单测：`cd desktop && npm test`，更新并新增 `App.test.tsx`、`MessageInput.test.tsx`、`SessionErrorBanner.test.tsx` 中对两层盒模型与水平 padding 归属的断言，确保不回归二次缩进。
2. 浏览器几何验证：在真实浏览器 fixture 或 dev server 下校验 `[data-transcript-content]` 与 `[data-testid="composer-card"]` 的 `getBoundingClientRect().left` 和 `.right` 在宽屏（`1280x800`）与窄屏（`420x800`）下严格一致，并截屏确认。
3. CI 门禁：`cd yi-agent-rs && just ci` 全绿。
