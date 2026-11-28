# 看板页委派报错泄露修复与委派自愈设计

**日期**：2026-11-28
**状态**：待评审
**关联问题**：在项目看板（`ProjectKanban`）页面底部出现 `this conversation has no delegation root` 横幅，且部分降级会话在运行环境恢复后无法自愈。

---

## 1. 背景与根因

通过前后端与设计文档联动排查，确认该现象由三个相互独立但叠加在一起的问题共同造成：

1. **前端布局作用域错位（直接原因）**
   - 设计上项目看板是**项目级、独立于当前会话**的主区域页面，与会话页在 `desktop/src/App.tsx` 中通过 `kanbanProject !== null ? <ProjectKanban ... /> : <conversation ... />` 互斥渲染。
   - 然而，属于“当前选中会话”的 `DelegationWarningNotice` 与 `RuntimeActivationNotice` 渲染在该三元表达式**之外**（紧贴 `StatusBar` 上方）。因此当后台选中会话处于委派降级状态时，切到任意项目的看板页，该会话的报错横幅仍悬停在看板底部，造成“看板报错”的假象。
   - `RuntimeStartupNotice` 同样位于三元之外，且在没有显式 `blockedStartupProject` 时会回退到 `leaseActiveProject`（当前选中会话的 cwd），导致后台无关会话的项目启动告警也会泄露到看板页。

2. **前端原样透传后端英文诊断（体验问题）**
   - `desktop/src/lib/delegationStatus.ts` 中的 `describeDelegationFailure` 直接返回 `failure.reason` 原文，不区分错误码、不做中文化，也不隐藏内部实现术语（如 `this conversation has no delegation root`）。

3. **后端委派状态在两类失败下无法自愈（深层根因）**
   - **D1：权威拒绝永久粘滞**。`yi-agent-subagent/src/foreground.rs` 中 `ForegroundDispatch::authority` 会把 `ForegroundAuthority::Refused` 写入 `self.refused` 缓存且永不清除；`yi-agent-subagent/src/delegation.rs` 中 `ThreadDelegation::set_authority` 一旦写入 `Refused` 也因 `if self.authority.is_some() { return; }` 永久锁死，`turn_driver.rs` 的 `driver.authority().is_none()` 分支此后永不再问。启动竞态导致的单次拒绝会让该会话在驱动存活期内永久丧失委派能力。
   - **D2：装配期降级无根不重试**。`thread/start` 或 `thread/resume` 装配阶段若 `attach_delegation` 失败，会话按解耦策略降级打开，`pending_activation` 存入 `None`，`turn_driver` 里的 `foreground_root` 永久为 `None`。此后即使 daemon 或桌面壳租约恢复正常，后续回合也不会重新尝试挂载 `ThreadRoot`，每回合都广播 `DelegationFailure::Unavailable("this conversation has no delegation root")`。

---

## 2. 目标与非目标

### 目标

1. **看板页与会话级横幅严格隔离**：打开项目看板时，不显示任何来自后台会话的委派警告或激活提示。
2. **委派警告中文化且可排查**：前端按稳定 `code` 映射简短中文提示，保留原始 `code + reason` 作为悬停提示及可折叠诊断详情。
3. **后端双路自愈**：
   - 启动竞态或临时拒绝后，下一回合允许重新询问权威；恢复后自动清除警告。
   - 装配期降级无根的会话，在后续回合自动尝试重新挂载 `ThreadRoot`；成功即恢复委派工具与 `ready: true`，失败则上报本次真实原因而非笼统的 `this conversation has no delegation root`。
4. **保持既有安全与解耦不变量**：
   - 权威被拒绝不静默降级为 embedded resume secret。
   - `--naked` 或显式禁用委派的会话不尝试重挂、不安装委派工具。
   - `thread/start` / `thread/resume` 仍不因委派装配失败而阻塞打开会话；看板 merge 路径带 `extra_session_env` 时的严格失败语义保持不变。
   - 不改 `thread/delegationStatus/updated` 的线协议结构（复用现有 `{ thread_id, turn_id, ready, failure?: { code, reason } }`）。

### 非目标

- 不改动 `kanban/board` RPC 与看板 runner 协议（看板本身不参与委派树）。
- 不新增独立全局通知中心或重做 `StatusBar` / `ApprovalBanner`。
- 不修改 `AttachSessionContainer` 的身份校验模型或历史数据库迁移逻辑（另开专项处理）。

---

## 3. 详细设计

### 3.1 前端布局隔离（`desktop/src/App.tsx`）

将主区域底部横幅按作用域划分为**会话级**与**窗口级**：

| 组件 | 作用域 | 放置位置 | 看板页可见性 |
|---|---|---|---|
| `DelegationWarningNotice` | 当前会话 | 会话页分支内部（三元 `else` 块末尾） | 不可见 |
| `RuntimeActivationNotice` | 当前会话 | 会话页分支内部（三元 `else` 块末尾） | 不可见 |
| `RuntimeStartupNotice` | 显式阻塞项目 / 当前会话项目 | 留在分支外，但 `project` 参数按模式收敛：`kanbanProject !== null ? blockedStartupProject : (blockedStartupProject ?? leaseActiveProject)` | 仅显式新建失败阻塞时可见，不回退到后台会话项目 |
| `RuntimeVersionBanner` | 窗口 / 本地运行时 | 留在分支外 | 保持现状 |
| `ApprovalBanner` | 跨会话待审批队列 | 留在分支外 | 保持现状 |
| `StatusBar` | 窗口级状态栏 | 留在分支外 | 保持现状 |

**说明**：
- 会话页分支本身是垂直 flex 列，将 `DelegationWarningNotice` 与 `RuntimeActivationNotice` 放在会话分支底部（输入框下方或同层紧邻位置，维持与原 `runtime-startup-notice` 相同的视觉层级与样式），切到看板页时随会话分支整体卸载，切回会话页时立即恢复显示。
- 不清空 `threadStore` 中对应线程的 `delegationWarning`，确保用户从看板切回该会话时仍能看到真实状态。

---

### 3.2 前端提示中文化与可折叠诊断（`desktop/src/lib/delegationStatus.ts`、`threadStore.ts`、`DelegationWarningNotice.tsx`）

#### 3.2.1 数据结构

在 `desktop/src/lib/delegationStatus.ts` 中定义结构化警告对象：

```ts
export interface DelegationWarning {
  /** 后端稳定错误码，如 "unavailable" / "authority_denied"。 */
  code: string;
  /** 面向用户的简短中文说明。 */
  message: string;
  /** 后端原始诊断信息（用于悬停提示与可折叠详情）。 */
  detail: string;
}
```

- `threadStore.ts` 中线程状态的 `delegationWarning` 类型由 `string | null` 改为 `DelegationWarning | null`。
- `delegationWarningFor(ready, failure)` 在 `ready || !failure` 时返回 `null`，否则返回 `DelegationWarning`。

#### 3.2.2 错误码到中文文案映射表

依据 `yi-agent-lifecycle/src/session_delegation.rs` 的 `SessionFailureCode` 与 `DelegationFailure::Unavailable`（`unavailable`）：

| `failure.code` | 中文主文案（`message`） |
|---|---|
| `unavailable` | 当前会话暂无法委派子 agent |
| `authority_denied`、`session_identity_required` | 运行环境拒绝了当前会话的委派权限 |
| `session_closed`、`admission_closed` | 当前会话已关闭，无法委派子 agent |
| `owner_conflict`、`stale_generation`、`stale_binding`、`stale_turn` | 当前会话的委派连接已失效，将在下一回合重试 |
| `stop_unproven`、`protocol_mismatch`、`corrupt_attachment` 及其他未知码 | 子 agent 委派状态异常 |

`detail` 统一格式化为：`failure.reason.trim() ? `${failure.code}: ${failure.reason.trim()}` : failure.code`。

#### 3.2.3 组件渲染（`DelegationWarningNotice.tsx`）

- 接收 `warning: DelegationWarning | null`；为 `null` 时返回 `null`。
- 主横幅仅展示 `warning.message`，外层容器带 `title={warning.detail}` 供鼠标悬停快速查看。
- 提供轻量切换按钮（「详情」/「收起」，默认折叠，仅在 `warning.detail` 非空时展示），展开后在横幅下方以等宽弱样式展示 `warning.detail`。
- 当 `warning` 切换为不同 `code + detail` 或清空时，折叠态自动重置为收起。

---

### 3.3 后端委派双路自愈

#### 3.3.1 解除权威拒绝的永久粘滞（D1）

涉及文件：
- `yi-agent-rs/crates/yi-agent-subagent/src/foreground.rs`
- `yi-agent-rs/crates/yi-agent-subagent/src/delegation.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`

变更点：

1. **`ForegroundDispatch::authority`（`foreground.rs`）**：
   - 不再将 `ForegroundAuthority::Refused` 缓存在 `self.refused` 中（移除 `refused` 缓存字段或不再对其读写），仅缓存已授权的 `authorized`。
   - 这样当 guardian 在启动竞态期间拒绝一次后，后续回合再次调用 `authority(...)` 会真正重新向 guardian 询问；若策略仍拒绝，仍返回 `Ok(ForegroundAuthority::Refused(reason))`。
   - 注意：本修改只影响 embedded/guardian 路径；managed 路径本身从 `root.managed_root_authorization()` 读取最新 broker 凭证，不走 `self.refused`。

2. **`ThreadDelegation::set_authority` 与查询条件（`delegation.rs` + `turn_driver.rs`）**：
   - 在 `ThreadDelegation` 上新增状态判断（例如 `pub fn needs_authority_resolution(&self) -> bool`）：当 `self.authority` 为 `None` 或 `Some(ForegroundAuthority::Refused(_))` 时返回 `true`；已拿到 `Managed(_)` 或 `Embedded` 时返回 `false`。
   - `set_authority` 的幂等锁定从“任意 `Some` 锁死”改为“仅已授权（`Managed` / `Embedded`）锁死”：
     - 当前为 `None` 或 `Refused` 时，允许新结果覆写 `self.authority`；
     - 覆写为 `Managed(auth)` 时设置 `self.managed_run_id = Some(auth.client_run_id)` 并清空 `self.refused = None`；
     - 覆写为 `Embedded` 时清空 `self.refused = None`；
     - 覆写为 `Refused(reason)` 时更新 `self.refused = Some(reason)`。
   - `turn_driver.rs` 中将 `Some(driver) if driver.authority().is_none()` 改为 `Some(driver) if driver.needs_authority_resolution()`。
   - **安全不变量校验**：若本回合 `resolve_authority` 返回 `Refused(reason)`，`prepare_turn` 立即命中 `if let Some(reason) = self.refused.as_deref()` 并返回 `DelegationFailure::Refused(AuthorityDenied, ...)`，绝不会落入 `SessionIdentity::Embedded(secret)` 分支。

#### 3.3.2 装配期降级无根的按回合重挂（D2）

涉及文件：
- `yi-agent-rs/crates/yi-agent-app-server/src/server/thread_index.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/turn_driver.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/start.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/resume.rs`
- `yi-agent-rs/crates/yi-agent-app-server/src/server/driver_resume.rs`

设计思路：区分「**显式禁用委派**（如 `--naked` / 无 runtime 的裸测试装配）」与「**期望委派但装配期降级**」，仅对后者注入一个轻量重挂器 `DelegationReattacher`。

1. **定义 `DelegationReattacher`**：
   持有重新构造并挂载 `ThreadRoot` 所需的最小共享句柄（均为 `Arc` 或值拷贝，不持有 `threads` 锁）：
   - `runtimes: ProjectRuntimes`
   - `thread_roots: ThreadRoots`
   - `managed: crate::server::ManagedSlot`（每次重挂时通过 `managed_snapshot(&managed)` 取最新壳授权）
   - `models_path: PathBuf`
   - `bringup: yi_agent_subagent::binding::BringUpChoice`
   - `runtime_dir: PathBuf`
   - `cwd: String`
   - `thread_id: String`
   - `extra_roots: Vec<PathBuf>`
   - `live_settings: Option<yi_agent_runtime::live_settings::binding::RuntimeSettingsBinding>`

   提供单一同步方法 `pub(crate) fn try_attach_root(&self) -> Result<Arc<ThreadRoot>, String>`：
   - 调用与 `attach_delegation` 相同的 runtime 获取（`attach_cwd_runtime`）+ `ThreadRoot::managed` / `ThreadRoot::new` 构造 + `root.attach()`（抽成共享辅助函数，避免两套逻辑分叉）。
   - `root.attach()` 成功后，将 `root` 写入 `self.thread_roots`（供 `agent/children` 监听与后续查询使用），并返回 `Ok(Arc::new(root))`。
   - 失败时返回具体错误文本 `Err(cause)`（如 `subagent runtime unavailable: ...` 或 `subagent root could not attach: ...`）。

2. **在 `turn_driver` 中按回合触发重挂**：
   - `turn_driver` 接收 `reattacher: Option<DelegationReattacher>`。正常走 `start_thread_core` / `resume` / `driver_resume` 且未禁用委派的会话传入 `Some(reattacher)`；`--naked` 或裸测试装配传入 `None`。
   - 每回合在 `activation_attempted` 之前：
     - 若 `foreground_root.is_none()` 且 `activate.is_none()` 且 `let Some(reattacher) = reattacher.as_ref()`：
       - 在 `tokio::task::spawn_blocking` 中调用 `reattacher.try_attach_root()`。
       - **成功 `Ok(root)`**：将 `activate = Some(Arc::clone(&root))`，记一条 info 日志，然后自然流过既有逻辑：`activate(&objective)` → `foreground_root = Some(root)` → `ThreadDelegation::for_thread` → `prepare_turn` → `install_turn_tools` → 广播 `DelegationStatusUpdated { ready: true, failure: None }`。
       - **失败 `Err(cause)`**：记录 `reattach_error = Some(cause)` 并打 warn 日志；本回合不安装委派工具（沿用 `strip_turn_tools`），上报 `DelegationFailure::Unavailable(cause)`，下一回合继续重试。
     - 若 `foreground_root.is_none()` 且 `reattacher.is_none()`（即 `--naked` / 显式无委派）：保持原样，不重挂、不装工具，上报 `DelegationFailure::Unavailable("this conversation has no delegation root")`。
   - **避免冗余重挂**：一旦某回合重挂成功，`foreground_root` 变为 `Some(root)`，后续回合直接跳过重挂逻辑，零额外开销。

3. **与现有工具集的关系**：
   - `turn_driver` 每回合都会克隆 `agent.tools()` 并经由 `install_turn_tools` 把委派工具（`spawn_agent`、`wait_agent`、`inspect_agent`、`cancel_agent`、`send_message`）重新装进本回合的 `registry`，再调用 `agent.set_tools_for_next_run(Arc::new(registry))`。
   - 因此，装配期降级打开的会话只要在后续回合成功拿到 `foreground_root`，`install_turn_tools` 会完整补装委派工具，无需重建 `Agent` 或重启会话。

---

## 4. 错误处理与边界条件

| 场景 | 预期行为 |
|---|---|
| 用户处于项目看板页，后台选中会话处于委派降级态 | 看板页不显示 `DelegationWarningNotice` 与 `RuntimeActivationNotice`；切回该会话后立即显示中文警告条 |
| 看板页内从侧栏为某项目新建会话，本地 runtime 启动阻塞 | 仅当 `blockedStartupProject` 非空时显示 `RuntimeStartupNotice`，绝不把后台无关会话的启动告警带到看板页 |
| 桌面壳启动竞态导致首回合权威被拒，第二回合租约已就绪 | 第二回合重新询问权威成功，清除 `refused`，安装委派工具并广播 `ready: true`，前端横幅自动消失 |
| Guardian 策略持续拒绝当前宿主 | 每回合重问仍被拒，返回 `authority_denied`，不回退到 embedded secret，前端持续显示「运行环境拒绝了当前会话的委派权限」 |
| 装配期 daemon 未起导致会话降级打开，随后 daemon 就绪并发送下一回合 | `reattacher.try_attach_root()` 成功写入 `thread_roots` 并激活，本回合即具备委派能力并广播 `ready: true` |
| 装配期降级打开后，daemon 仍不可用并发送下一回合 | 重挂失败不阻塞对话，继续以无委派工具运行，横幅显示中文「当前会话暂无法委派子 agent」，详情里是本次真实失败原因而非笼统的 `no delegation root` |
| `--naked` 会话 | `reattacher` 为 `None`，不尝试重挂、不装委派工具，行为与改造前一致 |

---

## 5. 测试计划

### 前端（`desktop/`，Vitest）

1. **`desktop/src/lib/delegationStatus.test.ts`**：
   - 覆盖所有 `SessionFailureCode` 与 `unavailable`、未知错误码的中文映射与 `detail` 拼接。
   - 覆盖 `ready: true` / `failure: null` 返回 `null`。
2. **`desktop/src/lib/threadStore.test.ts`**：
   - 验证 `thread/delegationStatus/updated` 将结构化 `DelegationWarning` 写入对应线程，并在收到 `ready: true` 时清空。
3. **`desktop/src/components/DelegationWarningNotice.test.tsx`**（新增）：
   - 验证默认仅展示中文 `message`、`title` 携带 `detail`、点击「详情」后展示原始诊断、点击「收起」隐藏、切换 `warning` 时自动收起。
4. **`desktop/src/App.test.tsx`**：
   - 新增「项目看板隔离会话级提示条」用例：构造当前会话存在 `delegationWarning` 与 `activationError`，断言会话页可见；切到项目看板页后两条提示均不在 DOM 中；切回会话页后恢复可见。
   - 验证 `RuntimeStartupNotice` 在看板页不会因后台会话的 `leaseActiveProject` 而误显示。

### 后端（`yi-agent-rs/`，Rust 单测 + 集成测试）

1. **`yi-agent-subagent` 单测（`delegation.rs` / `foreground.rs`）**：
   - `set_authority(Refused)` 后 `needs_authority_resolution()` 仍为 `true`，再次 `set_authority(Managed(...))` 可清除 `refused` 并让后续 `prepare_turn` 恢复 `Ready`。
   - `set_authority(Managed(...))` 后再次 `set_authority(Refused(...))` 仍保持幂等不覆写。
   - 持续 `Refused` 时 `prepare_turn` 返回 `AuthorityDenied`，不回退 embedded。
2. **`yi-agent-app-server` 集成测试**：
   - 装配期 `attach_delegation` 降级打开的会话（初始广播 `ready: false`），待 runtime 可用后发送下一回合 → 自动重挂成功、写入 `thread_roots`、广播 `ready: true` 且 `spawn_agent` 等工具已安装。
   - 装配期降级后 runtime 仍不可用 → 回合继续完成，广播 `ready: false` 且 `reason` 包含真实 attach 失败原因而非笼统的 `this conversation has no delegation root`。
   - `--naked` 会话回归：不触发重挂，保持原有行为。

### 全量门禁

实施阶段合入前：
- `desktop/`：`npm test` + `npm run build`
- `yi-agent-rs/`：`cargo fmt --all` + `just ci`（23 项门禁全绿）

---

## 6. 实施拆分建议

本设计天然可拆为三个小步 commit（同一条功能分支或按序合入）：

1. **前端布局隔离 + 回归测试**（最小止血，立即可见效果）
2. **前端提示中文化 + 可折叠详情**（纯前端，零后端依赖）
3. **后端 D1（解除粘滞拒绝）+ D2（装配期降级按回合重挂）+ 回归测试**
