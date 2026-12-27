# 新建会话草稿态、默认配置记忆与工作区选择气泡设计

- 日期：2026-12-26
- 状态：已确认设计

## 1. 背景与目标

当前桌面端点击左侧侧边栏「+ 新建会话」时存在两个交互痛点：

1. 点击按钮后会先弹出工作区下拉菜单，选中目录后立刻调用 `thread/start` 并在侧栏新增一条空会话；即便用户尚未发出第一条消息，空会话已经占位在某个 workspace 分组里。
2. 新建会话时权限模式（`permission_mode`）、模型选择（`model_ref`）和推理档位（`reasoning_effort`）都重置为全局默认（`normal` + 默认模型 + 默认档位），不会跟随用户最近一次使用的配置。

本次交互更新的目标：

1. **延迟创建（草稿态）**：点击侧边栏「+ 新建会话」（或 `Cmd/Ctrl + N`）直接进入「开始构建你的想法」草稿页，此时会话尚未落盘、不出现在侧栏列表；直到用户发出第一条消息时才真正调用 `thread/start` 创建会话并归入目标 workspace。
2. **默认配置实时记忆**：新建会话的权限模式、模型选择、reasoning effort 默认跟随用户上一次配置；无论在草稿态还是任意已有会话中切换这三项，都实时更新记忆，下次新建会话直接沿用。
3. **输入卡外侧 Workspace 选择气泡**：在草稿态的「开始构建你的想法」首页，输入卡（inbox）顶边外侧左对齐渲染一枚圆角矩形形态的 workspace 选择气泡，默认沿用上一次窗口所在 workspace；从侧栏某个 workspace 文件夹右键点击「新建会话」时，直接进入草稿态并预选该文件夹。

---

## 2. 交互与状态机设计

### 2.1 草稿态（DraftThread）

在前端新增草稿态数据结构，仅存在于客户端内存，不发 RPC、不占侧栏会话行：

```ts
export interface DraftThread {
  /** 目标工作区绝对路径；当前环境无可用工作区时为 null。 */
  cwd: string | null;
  /** 权限模式，默认读取本槽位记忆值，回退 "normal"。 */
  mode: ThreadMode;
  /** 模型清单条目名；null 表示跟随全局默认。 */
  modelRef: string | null;
  /** 推理档位覆盖；null 表示跟随所选模型默认档位。 */
  reasoningEffort: string | null;
  /** 输入框草稿正文。 */
  text: string;
  /** 行内链接状态。 */
  links: DraftLink[];
}
```

- **进入草稿态**：
  - 设置 `draftThread` 为非空对象，同时将 `sess.currentId` 置为 `null`（不选中任何已有会话）。
  - 退出项目看板（`setKanbanProject(null)`）、关闭右侧详情面板（`sess.setPanelOpen(false)`）、关闭 trace 并重置 diff。
  - 主视图 `isHomeEmpty` 为 `true`，挂载 `HomeHero`、输入卡外侧顶边左对齐的 `WorkspaceBubble`、以及可交互的 `MessageInput`（含 `ModeChip`、`ModelPicker` 与附件选择）。
  - 草稿态待发附件暂存在 `pending` map 下的专用键 `__draft__` 中。
- **离开草稿态**：
  - 用户点击侧栏任意已有会话、切换环境槽位（local / remote SSH）或打开项目看板时，清空 `draftThread` 与 `__draft__` 待发附件。
- **提交首条消息（真实创建会话）**：
  1. 若 `draftThread.cwd === null`，先唤起目录选择器（本机槽位弹原生文件夹对话框，远端/纯浏览器槽位弹 `RemoteDirPicker`）；用户取消则留在草稿态，选定目录后加入工作区列表、更新 `draftThread.cwd` 并继续。
  2. 记录/刷新当前槽位默认配置记忆（`cwd`、`mode`、`modelRef`、`reasoningEffort`）。
  3. 调用 `thread/start`，一次性传入：
     ```json
     {
       "cwd": "<selected_cwd>",
       "permissionMode": "normal | yolo",
       "modelRef": "<optional_model_ref>",
       "reasoningEffort": "<optional_effort>"
     }
     ```
     （`modelRef` / `reasoningEffort` 为 `null` 时省略对应字段。）
  4. `thread/start` 成功后：
     - 将 `__draft__` 下的待发附件迁移到新 `thread_id`。
     - 退出草稿态（`draftThread = null`），选中新 `thread_id`，刷新侧栏工作区与会话列表并自动展开所属工作区。
     - 立即沿用现有发送链路把首条消息文本、链接与附件发给新会话。
  5. 若 `thread/start` 失败：保持草稿态与用户输入/附件不丢失，在错误提示条展示错误原因。

### 2.2 所有新建会话入口行为

| 入口 | 行为 | 默认 `cwd` 解析规则 |
|---|---|---|
| 侧栏顶部「+ 新建会话」按钮 | 不再弹目录菜单，点击直接进入草稿态 | 1. 触发前当前活动会话的 `cwd`（若仍存在于 `workspaces`）<br>2. 本槽位记住的 `lastCwd`（若仍存在）<br>3. `workspaces[0].path`（第一个 `exists === true` 的条目）<br>4. 否则 `null` |
| 快捷键 `Cmd/Ctrl + N` | 同侧栏「+ 新建会话」，直接进入草稿态 | 同上 |
| 侧栏 workspace 文件夹右键 →「新建会话」 | 进入草稿态并明确预选该 workspace | 固定预选该右键目标 `g.workspace`（气泡中仍支持下拉改选） |
| 侧栏「添加工作区 +」 / `Cmd/Ctrl + Shift + N` | 唤起目录选择器；选定后 `workspace/add` 并进入预选该目录的草稿态 | 新选中的目录路径 |
| 看板引导「一键安装 Superpowers」 | 自动化发指令场景，保持原逻辑（直接 `newThread(targetProject)` 后发安装提示词） | `kanbanProject ?? current?.info?.cwd` |

### 2.3 默认配置实时记忆与隔离规则

- 存储位置：`localStorage`，按环境槽位分键：`yi-agent.newThreadDefaults:<slot>`（本机为 `local`，远端为对应槽位 id）。
- 数据结构：
  ```ts
  export interface NewThreadDefaults {
    cwd?: string | null;
    mode?: ThreadMode;
    modelRef?: string | null;
    reasoningEffort?: string | null;
  }
  ```
- **实时更新时机**（草稿态与已有会话统一写入当前槽位）：
  - 修改权限模式成功（已有会话 `thread/setPermissionMode` 成功，或草稿态切换 `ModeChip`）→ 更新 `mode`。
  - 修改模型成功（已有会话 `thread/setModel` 成功，或草稿态在 `ModelPicker` 选择模型）→ 更新 `modelRef`；若新模型不支持原记忆的 `reasoningEffort`，同时清理 `reasoningEffort` 为 `null`。
  - 修改推理档位成功（已有会话 `thread/setReasoningEffort` 成功，或草稿态在 `ModelPicker` 选择档位）→ 更新 `reasoningEffort`。
  - 在草稿态选择/切换 workspace，或新建会话提交成功 → 更新 `cwd`。
- **读取与优雅降级**：
  - 读出的 `mode` 仅接受 `"normal" | "yolo"`，否则回退 `"normal"`。
  - 若记住的 `modelRef` 已不在当前槽位 `model/list` 清单中，在 UI 展示与发往服务端时均视为 `null`（跟随全局默认）。
  - 若记住的 `reasoningEffort` 不在当前生效模型支持的档位列表中，视为 `null`（跟随模型默认）。
  - 若记住的 `cwd` 已不在 `workspaces` 或 `exists === false`，按 2.2 的回退链取下一个有效工作区。

---

## 3. UI 与视觉设计：Workspace 选择气泡

### 3.1 位置与布局

气泡仅在草稿态的「开始构建你的想法」首页显示（已有会话即使为空也不再显示可切 workspace 的气泡，避免误导已归属的会话）。

位于**输入卡顶边外侧、左对齐输入卡左缘**，与 `MessageInput` 共用同一居中限宽容器（与 home 态输入卡最大宽度一致）：

```text
                    开始构建你的想法

  [ 📁 yi-agent ▾ ]
  ┌────────────────────────────────────────────────────────┐
  │ 想做什么？                                              │
  │                                                        │
  │ 📎                     Normal ▾   claude-sonnet  高 ▾  ↑│
  └────────────────────────────────────────────────────────┘
```

### 3.2 视觉规范（`WorkspaceBubble.tsx`）

- **触发按钮（圆角矩形气泡）**：
  - 尺寸与圆角：`inline-flex h-7 items-center gap-1.5 rounded-lg px-2.5 text-xs font-medium`，底部间距 `mb-2`（与输入卡保持 8px 呼吸感），圆角与输入卡语言协调（圆角矩形而非全圆胶囊）。
  - 色彩与边框（语义化 CSS 变量，兼容深/浅主题）：
    - 已有工作区：`border border-line/80 bg-raised/70 text-fg shadow-xs transition-colors hover:border-line-strong hover:bg-raised`
    - 未选工作区（`cwd === null`）：`border border-dashed border-accent-soft-border bg-accent-soft/60 text-fg hover:bg-accent-soft`
  - 图标与文本：
    - 左侧 `13px` 细线文件夹 SVG 图标（`text-fg-subtle shrink-0`）。
    - 中间目录名 `basename(cwd)`（无路径时显示 i18n 文案「选择工作区…」），`max-w-[240px] truncate`，原生 `title={cwd}` 展示完整路径。
    - 右侧 `12px` 向下箭头图标，菜单打开时平滑旋转 `rotate-180`。
- **下拉菜单（复用 `Popover`）**：
  - 定位在气泡正下方左对齐（`mt-1.5`），`min-w-[240px] max-w-[340px] rounded-xl border border-line-strong bg-raised p-1 shadow-xl`。
  - 每条工作区选项：
    - 显示目录名（`text-xs font-medium text-fg truncate`）与精简路径（`text-[11px] text-fg-faint truncate`）。
    - 当前选中项在右侧显示对勾图标并带柔和底色 `bg-accent-soft/60`。
    - `exists === false` 的条目置灰禁用（`cursor-not-allowed opacity-50`）。
  - 底部带 `border-t border-line/70` 分隔线 + 「浏览其他文件夹…」动作项（带文件夹加号图标，点击后本机走原生选择器，远端/浏览器走 `RemoteDirPicker`）。

---

## 4. 后端协议扩展（`yi-agent-app-server`）

文件：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs` 及 `server/turn/start.rs`

1. **`thread/start` 新增可选参数**：
   - `permissionMode`（兼容 `permission_mode`）：可选字符串，仅接受 `"normal"` / `"yolo"`；缺省/null 跟随启动配置 `cfg.yolo`（`--yolo` 开启时 Yolo，否则 Normal）；传入其他值或非字符串返回 `-32602` (`mode must be "normal" or "yolo"`).
   - `reasoningEffort`（兼容 `reasoning_effort`）：可选字符串或 `null`；缺省或 `null` 为 `None`；非字符串返回 `-32602`。
2. **安全校验与优雅降级**：
   - 若传入了 `modelRef` 但该条目在当前模型清单中已不存在，回退为 `None`（使用全局默认模型），防止客户端旧记忆导致无法新建会话。（注：显式传入不存在 `modelRef` 时先检查目录是否含该条目；需确认现有测试是否依赖 `thread/start` 传未知 `modelRef` 报错——实现前检查 `model_settings.rs` 测试，如现有测试不测该错误则优雅回退，否则在前端先按清单校验过滤，后端保持严格。）
   - 若传入了 `reasoningEffort`：先校验属于合法 7 档之一（`none|minimal|low|medium|high|xhigh|max`），再按目标模型能力 `supported_efforts` 过滤；若目标模型不支持该档位，回退为 `None`（由模型默认决定），避免因切模型或旧记忆卡死建会话。
3. **生效与持久化**：
   - 将解析后的 `mode` 传给 `build_agent` 与 `start_thread_core`。
   - 将解析后的 `reasoning_effort_override` 经 `with_session_reasoning_effort(override, ...)` 注入 `build_agent`，并在 `start_thread_core` 落盘 `ThreadMeta.reasoning_effort`。
   - 返回体保持原字段不变（`thread_id`, `cwd`, `model`, `model_ref`, `permission_mode`, `reasoning_effort`, `preserve_thinking`），均反映实际生效值。

---

## 5. 测试与验收标准

1. **后端单测（`yi-agent-app-server`）**：
   - `thread/start` 传入 `permissionMode: "yolo"` 时返回 `permission_mode: "yolo"` 且重启/恢复后保持 `yolo`。
   - `thread/start` 传入非法 `permissionMode` 返回 `-32602`。
   - `thread/start` 传入合法 `reasoningEffort` 时生效并落盘；传入当前模型不支持的档位时优雅回退为模型默认档位。
2. **前端单测（`desktop`）**：
   - `newThreadDefaults.test.ts`：按槽位读写、隔离、非法数据容错。
   - `WorkspaceBubble.test.tsx`：正常渲染、空态文案、切换工作区、禁用不存在目录、点击浏览触发回调。
   - `ModelPicker.test.tsx`：草稿态下（无 `threadId` 但启用草稿回调）可直接选模型与 effort 且不发 `thread/setModel` / `thread/setReasoningEffort` RPC。
   - `App.test.tsx` / `ThreadSidebar.test.tsx`：
     - 点击「+ 新建会话」直接进入草稿态，不弹侧栏目录菜单、不立刻调 `thread/start`。
     - 发首条消息时才调 `thread/start`（带齐 `cwd` / `permissionMode` / `modelRef` / `reasoningEffort`）并发送消息。
     - 工作区右键「新建会话」进入草稿态并预选该目录。
     - 在已有会话修改权限/模型/effort 后，再点「+ 新建会话」默认继承刚改的值。
3. **视觉验收**：
   - 使用 `ui-screenshot` 对首页草稿态（含 `WorkspaceBubble`）分别截取浅色与深色主题画面，确认位置、对齐、间距与对比度符合预期。
