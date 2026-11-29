# 设置界面「模型」页 UI/UX 优化设计

## 背景与目标

当前设置弹窗的「模型」页（`desktop/src/components/SettingsModelsTab.tsx`）存在明显的信息过载与排版凌乱问题：

1. **信息层级倒置**：顶部直接呈现一张 4 列宽表，下方拼接一行超长的「当前生效：model · provider · url · 密钥」，其下才是「全局默认模型 / 子 agent 模型」两个下拉选择器，最底端才是「添加模型」按钮或内联编辑表单。用户进入页面后难以快速确认“当前默认用什么”以及“如何切换/新增”。
2. **窄容器内表格拥挤**：设置弹窗右侧面板实际可用宽度约 600px，4 列表格同时承载模型名、模型标识、provider、完整 URL、`缺 /v1?`、密钥掩码、推理档位胶囊以及三颗操作按钮，单行垂直堆叠 3~4 行文字，信息密度过高且缺乏呼吸感。
3. **编辑表单与列表混排**：点击「编辑」或「添加模型」后表单直接展开在列表最下方，条目较多时需要滚动查找，且 2x3 网格使长 API 地址输入框过窄。

本次优化的目标是在**完全保持既有 RPC 协议与数据语义不变**的前提下，重构「模型」页的信息架构、视觉层次与编辑流，使页面与同弹窗的「运行参数」「MCP」等页面风格统一、清晰整洁，同时桌面端与手机端共用一套简洁的行结构。

## 范围与约束

- **只改前端 UI 与对应测试**：不改动后端 `model/*` JSON-RPC 协议、数据结构或持久化格式。
- **遵循项目既有设计 token**：只使用 `desktop/src/index.css` 已定义的语义颜色（`bg-panel`、`bg-surface`、`bg-raised`、`border-line`、`border-line-strong`、`text-fg`、`text-fg-muted`、`text-fg-subtle` 等），确保深色与浅色主题下对比度达标。
- **保留所有数据与安全不变量**：
  - 写后重读（无乐观更新）：增删改、导入、设默认/子代理成功后重调 `model/list`；失败时内联报错（`role="alert"`）并保留用户输入。
  - 密钥不回填：编辑表单的「API 密钥」输入框始终初始为空，未编辑绝不发送 `api_key`（留空即保留原密钥）；界面上绝不展示明文密钥。
  - 能力探测异步刷新：监听 `onModelCapabilitiesChanged`，探测中禁用对应重测按钮并显示「探测中…」，收到通知后重读清单并恢复按钮。
  - 推理档位选项规则不变：新建时列出全部 7 档；编辑时按草稿当前的 `provider` + `api_style` 取 `supportedEffortsOf`，已保存但当前不支持的档位仍保留在下拉中并标注「（该模型不支持）」。
  - `model/test` 密钥解析规则不变：编辑且未改动密钥时传 `name`，否则传 `api_key`。
- **手机端触控标准不变**：`isMobile` 时操作按钮保持 Apple HIG ~44px 触控高度（`px-3 py-2 text-sm`），且整页无横向溢出。

## 信息架构与视图状态

`SettingsModelsTab` 拆分为两个互斥视图，由 `draft === null` 控制切换：

1. **列表主视图**（`draft === null`）：浏览、切换默认分配、触发重测/删除、进入新增或编辑。
2. **模型表单子视图**（`draft !== null`）：专注于新增或编辑单条模型配置，不与列表同屏混排。

```
SettingsModelsTab
 ├── draft === null ──> ModelListView
 │    ├── 顶栏（标题 + 简短副标题 + 主按钮「添加模型」）
 │    ├── 全局提示条（按需：操作错误 / 未设默认警告 / .env 兜底状态卡）
 │    ├── 区块 1：默认分配（分组圆角框，2 行：全局默认模型 / 子 agent 模型）
 │    └── 区块 2：模型清单（分组圆角框，精简列表行；空态文案）
 └── draft !== null ──> ModelFormView
      ├── 顶栏（「← 返回」按钮 + 「新增模型」/「编辑 <name>」）
      ├── 内联错误提示（保存失败时）
      ├── 分组表单（基础信息 / 连接配置 / 推理与高级）
      └── 底部操作条（左：测试 + 结果；右：取消 + 保存）
```

## 详细设计

### 1. 列表主视图（`draft === null`）

页面容器沿用 `p-5 space-y-6`，与「运行参数」页的纵向节奏一致。

#### 1.1 顶栏
- 左侧：`<h2 className="text-sm font-medium text-fg">模型</h2>` + 精简副标题（`mt-1 text-xs text-fg-subtle`）：`管理本机全局模型清单及默认分配。`
- 右侧：主按钮「添加模型」（`disabled={!rpc}`），置于首屏右上角，无需滚到底部寻找。风格采用高对比主按钮（`rounded-md bg-fg px-3 py-1.5 text-xs font-medium text-surface hover:opacity-90 disabled:opacity-50`），`isMobile` 时 `py-2 text-sm`。

#### 1.2 全局提示区（按需渲染，无内容时不占高度）
- **操作错误**（`actionError !== null`）：圆角提示条，`role="alert"`，琥珀/红色边框与浅底（`rounded-md border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-400`）。
- **未设默认警告**（`catalog.models.length > 0 && catalog.default_model === null`）：`role="status"`，琥珀色提示条，文案「还没有设置默认模型：新建会话会提示「未配置模型」。」+ 右侧/行内按钮「把「{catalog.models[0].name}」设为默认」。
- **`.env` 兜底状态卡**（仅当 `catalog.effective?.source === "env"` 时展示）：
  - 圆角卡片（`rounded-md border border-line bg-raised/40 px-3.5 py-3`），说明当前实际在用 `.env` 的模型（展示 `effective.model`、`effective.provider`、`effective.api_url` 及密钥状态 `effectiveKeyLabel(effective)`），右侧配「导入当前配置」按钮（`disabled={!rpc || busy}`）。
  - 当 `catalog.effective?.source === "catalog"` 时，**不再渲染底部冗长的「当前生效：...」文字行**——当前默认已通过「默认分配区」与列表行上的「默认」角标清晰表达。

#### 1.3 默认分配区
- 标题行：`<h3 className="text-xs font-medium text-fg-muted">默认分配</h3>`
- 分组圆角容器：`mt-2 divide-y divide-line rounded-md border border-line`
- 两行左右结构（窄屏自动纵向堆叠，复用 `@container` 或响应式 flex）：
  1. **全局默认模型**：左侧 `<label htmlFor="models-default-select">` 文案「全局默认模型」+ 辅助说明「用于普通对话」；右侧 `<select id="models-default-select">`（选项：`跟随全局默认` + 清单所有条目名），控件样式与「运行参数」页一致（`rounded border border-line-strong bg-raised px-2.5 py-1.5 text-xs text-fg`）。
  2. **子 agent 模型**：左侧 `<label htmlFor="models-subagent-select">` 文案「子 agent 模型」+ 辅助说明「用于后台子任务，默认跟随全局」；右侧 `<select id="models-subagent-select">`（选项：`跟随全局默认` + 清单所有条目名）。
- 加载中 / 未连接 / 读取失败时仍正常展示页面头与状态提示；默认分配区在已加载且有连接时展示（与清单同在成功态下，或未连接时禁用）。

#### 1.4 模型清单区（精简列表，取消 4 列表格）
- 标题行：`<h3 className="text-xs font-medium text-fg-muted">模型清单</h3>`（有条目时附计数，如 `模型清单（3）`）。
- 空态：
  - `catalog.effective?.source === "env"`：柔和空态框显示「清单里还没有条目」。
  - 否则：柔和空态框显示「还没有配置任何模型」。
- 非空态：桌面端与手机端统一使用 `<ul className="mt-2 divide-y divide-line rounded-md border border-line">`，不再渲染 `<table>`。每条模型是一个 `<li key={entry.name} data-model-row>`（保留 `data-model-card` 属性在 `isMobile` 时或统一保留 `data-model-row` 并按测试约定同步，见测试迁移节）。
- 单行结构（桌面左右分布 `flex items-start justify-between gap-4 px-3.5 py-3`；手机端 `flex-col gap-3 px-3.5 py-3`）：
  - **左侧信息块**（`min-w-0 flex-1`）：
    - **第 1 行（标题 + 状态角标）**：`flex flex-wrap items-center gap-1.5`
      - 模型名称：`<span className="truncate text-sm font-medium text-fg" title={entry.name}>{entry.name}</span>`
      - 状态角标（仅按需出现，统一小巧圆角胶囊 `text-[0.6875rem] leading-tight px-1.5 py-0.5 rounded`）：
        - 若 `catalog.default_model === entry.name`：`默认`（高对比柔和底，如 `bg-raised text-fg border border-line-strong`）
        - 若 `catalog.subagent_model === entry.name`：`子代理`（`bg-raised/60 text-fg-muted border border-line`）
        - 若 `suspectsMissingV1(entry)`：`缺 /v1?`（琥珀色边框与文字，`title="OpenAI 兼容接口地址通常以 /v1 结尾，请确认"`）
        - 若 `!entry.has_key`：`未设密钥`（琥珀色柔和提示）
    - **第 2 行（极简元信息）**：`mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-fg-subtle`
      - 模型标识：`<span className="max-w-[16rem] truncate font-mono text-fg-muted" title={entry.model}>{entry.model}</span>`
      - 分隔点 `·`
      - API 格式：`<span>{entry.provider}</span>`
      - 分隔点 `·`
      - 推理档位摘要：`<EffortSummary entry={entry} />`（沿用现有规则：最多 3 颗胶囊 + `+N`，悬停显示完整列表；或「未探测」「未探测成功」「不支持显式档位」）
  - **右侧操作区**：
    - 桌面：`flex shrink-0 items-center gap-1 whitespace-nowrap`，三颗轻按钮：
      - `编辑`（`aria-label` 或文本 `编辑`，保留可读性；若多条模型并存，可保持按钮文本为「编辑」以兼容已有交互习惯）
      - `重测`（`aria-label={`重新探测 ${entry.name}`}`，探测中显示「探测中…」并禁用）
      - `删除`（`aria-label={`删除 ${entry.name}`}`，hover 时转红色 `hover:text-red-400`）
    - 手机（`isMobile`）：折到信息块下方 `flex items-center gap-2`，每颗按钮加边框与 44px 触控尺寸（`rounded border border-line-strong px-3 py-2 text-sm text-fg-muted hover:text-fg`），重测文案显示「重新探测」。
  - **不在此处展示**：完整 `api_url` 与 `api_key_masked`（全部收进编辑子视图，避免列表视觉噪点）。

### 2. 新增 / 编辑子视图（`draft !== null`）

进入子视图时，整个 `SettingsModelsTab` 面板替换为表单页（不渲染下方的列表与默认分配），让用户聚焦于当前条目的配置。

#### 2.1 顶栏
- 左侧返回按钮：`← 返回`（`type="button"`，点击清空 `draft` 与 `actionError` 回到列表）。
- 标题：`draft.original === null ? "新增模型" : `编辑 ${draft.original}``。

#### 2.2 表单分区
表单控件统一采用「运行参数」页的凸起样式（`w-full rounded border border-line-strong bg-raised px-2.5 py-1.5 text-sm text-fg outline-none focus:border-fg-subtle`），解决原先 `bg-surface` 在 `bg-panel` 上显暗凹的问题。

分 3 个逻辑组（用 `space-y-5` 分隔，每组有简洁小标题或清晰留白）：

1. **基础信息**（桌面 2 列 `grid-cols-2 gap-3`，手机 1 列 `grid-cols-1 gap-3`）：
   - `名称`（文本输入）
   - `模型标识`（文本输入，等宽字体 `font-mono`）
2. **连接配置**（单列全宽，保证长 URL 与密钥输入舒展不截断）：
   - `API 格式`（`<select>`：`anthropic` / `openai`，桌面宽度 `w-48` 或半宽，手机全宽）
   - `API 地址`（整行全宽输入框，`font-mono`；若草稿为 `openai` 且 `looksMissingV1(draft.provider, draft.api_url)` 为真，在输入框下方显示温和提示：`OpenAI 兼容接口地址通常以 /v1 结尾，请确认`）
   - `API 密钥`：
     - 标签行左右排布：左「API 密钥」，右（仅编辑态）显示只读状态提示——若原条目 `has_key` 为真则显示 `已保存 ${existing.api_key_masked}`（等宽小字），否则显示 `当前未设置`。
     - `<input type="password">`，`placeholder={draft.original === null ? "请输入 API 密钥" : "留空则保留原密钥"}`。
     - 保持 `keyEdited` 守卫：只有用户触发 `onChange` 才置 `keyEdited: true` 并在保存时发送 `api_key`。
3. **推理与高级**：
   - `推理档位`（`<select>`：逻辑与 `draftEffortTiers` 完全一致）
   - `▸ 高级` 折叠区（默认收起，`aria-expanded={advancedOpen}`），展开后显示 `API 通道`（`<select>`：`自动` / `responses` / `chat`）。

#### 2.3 底部操作条与测试结果
- 测试结果（`testResult !== null`）：独立一行柔和提示条，成功绿色「连接成功」，失败红色显示原因。
- 操作条（`flex items-center justify-between gap-2 border-t border-line pt-4`）：
  - 左侧：`测试` 按钮（`disabled={testing || !rpc}`，测试中显示「测试中…」）。
  - 右侧：`取消` 按钮 + 主按钮 `保存`（`disabled={busy || !rpc}`，使用高对比主样式 `bg-fg text-surface`）。

## 组件拆分

`SettingsModelsTab.tsx` 目前已超过 930 行，为了避免继续膨胀、保持单元职责单一，拆分为 3 个紧邻文件（均位于 `desktop/src/components/`）：

1. `SettingsModelsTab.tsx`：容器与状态管理（加载、重读、能力变更订阅、RPC 调用、在列表视图与表单视图之间切换）。
2. `SettingsModelList.tsx`：纯展示 + 回调组件，负责渲染精简模型列表行、`EffortSummary`、状态角标及桌面/手机操作区。
3. `SettingsModelForm.tsx`：纯受控表单子视图，负责渲染顶栏返回、三组表单字段、`/v1` 实时提示、密钥掩码状态提示、高级折叠区及底部测试/保存操作条。

共享类型（`ModelDraft`）与小型纯函数（`effectiveKeyLabel`、`saveErrorText`）可放在 `SettingsModelsTab.tsx` 或轻量辅助模块中导出，避免循环依赖。

## 对既有测试与视觉验证的影响

1. **受影响的既有测试**（因为列表不再展示密钥掩码、不再渲染 `<table>`，改为统一精简行 + 子视图表单）：
   - `desktop/src/components/SettingsModelsTab.test.tsx`：
     - 多处测试此前用 `await screen.findByText("••••1234")` 等待首载完成，需改为等待列表中的模型名/模型标识（如 `await screen.findByText("m")` 或按 `[data-model-row]` 查询）；验证掩码展示的用例应点进「编辑」子视图断言 `已保存 ••••1234`（同时断言输入框值仍为空）。
     - 4 列表格相关用例（`columnheader`、`table-fixed`、`w-[30%]`、`keeps the table on the desktop`）应替换为对新精简列表行（`[data-model-row]`、状态角标、无 `<table>`、手机端触控按钮）的断言。
     - 新增对「默认」「子代理」「未设密钥」角标、子视图切换/返回、编辑页显示密钥掩码和 `/v1` 提示、以及 `.env` 兜底卡的测试。
   - `desktop/src/components/SettingsDialog.test.tsx`：
     - 第 348~382 行「passes isMobile to the models panel」此前等待 `••••1234` 并检查 `[data-model-card]`，需同步更新等待条件并验证手机端样式/触控按钮（保留 `data-model-card` 在手机端或验证手机端 44px 按钮文案「重新探测」）。
   - `desktop/src/components/SettingsModelsTab.capabilities.test.tsx`：
     - 现有 6 条能力探测与档位过滤测试均通过文本与 `aria-label` 交互，应全部保持通过，无需大改。
2. **视觉验收（可选 fixture 或本地 `npm run shot`）**：
   - 运行 `cd desktop && npm test` 与 `npm run build` 确认类型与单测全绿。
   - 如有需要可通过浏览器截图验证深色/浅色主题及窄屏布局无溢出、对比度正常。
