# 从本地服务器拷贝模型配置到远程服务器 — 设计规范

- 日期：2027-01-01
- 状态：Draft（待用户审阅）
- 关联文档：
  - `docs/superpowers/specs/2026-12-02-remote-ssh-server-model-design.md`
  - `docs/superpowers/specs/2026-11-30-settings-models-ui-design.md`
  - `docs/superpowers/specs/2026-10-17-single-source-of-truth-model-config-design.md`

---

## 1. 背景与目标

### 1.1 背景
当前架构下，本机与每台远程 SSH 服务器各自独立维护一份 `~/.yi-agent/models.json`（权限 `0600`），且可选叠加只读文件 `magpie.models.json`。此前远程服务器设计（`2026-12-02-remote-ssh-server-model-design.md` §4.4）明确禁止**自动**把本机 API Key 复制到远端，以防止静默凭据泄露。

在实际使用中，用户每新增一台远程服务器都需要手动逐条重新输入 `provider`、`api_url`、`model`、`api_key` 及默认/子代理/角色模型绑定，配置成本高、易出错。同时，现有 `model/list` RPC 严格脱敏（仅返回 `api_key_masked` 与 `has_key`），前端 JS 无法也不应接触明文密钥。

### 1.2 目标
提供一种**显式、用户主动触发**的「从本机拷贝模型配置到远程服务器」能力：
1. **批量选择拷贝**：用户在弹窗中勾选要拷贝的本地模型条目（默认全选，可取消），并可选择是否同步「默认模型 / 子代理模型 / 按角色覆写模型」绑定。
2. **完整拷贝（含 API Key）且明文不进前端**：始终连同明文 `api_key` 一起拷贝，前端展示清晰的安全提示；明文密钥全程仅在桌面 Rust 宿主进程与已建立的 SSH 加密 stdio 通道中流转，绝不进入 WebView/JS 内存或日志。
3. **冲突可控**：弹窗标出远端已存在的同名条目，提供「跳过同名（默认）」与「覆盖已有」两种冲突策略，同时保护远端只读叠加层（`magpie.models.json`）不被覆盖。
4. **原子落盘与热生效**：远端在单次文件锁内原子合并并落盘（`0600`），同步触发远端活会话热刷新与后台能力探测。

### 1.3 非目标（YAGNI）
- **不做自动/持续双向同步**：仅支持用户手动发起的一次性单向拷贝（本机 → 指定远端服务器）。
- **不做远端 → 本机或远端 A → 远端 B 拷贝**：后续如有需要可复用同一 `model/importBatch` 协议扩展。
- **不拷贝未连接服务器**：目标远端槽位需处于 `Connected` 状态（未连接时引导用户先点击连接）。
- **不透传探测缓存**：`reasoning_capabilities` 与 `limits` 不从本机直接复制，由远端按自身网络/网关环境重新按需探测。

---

## 2. 总体架构与数据流

```
[WebView / React 前端]
  1. 并行调用现有脱敏 RPC：local model/list + remote model/list
  2. 计算同名冲突，渲染 CopyLocalModelsDialog
  3. 用户确认后调用 Tauri 命令：
     invoke("remote_copy_models_from_local", {
       serverId, modelNames, conflictPolicy, syncBindings
     })
     （前端只传模型名列表与选项，全程不接触明文 API Key）
         │
         ▼
[desktop/src-tauri Rust 宿主]
  4. 校验 RemoteGateToken（remote_ssh 闸门）及目标槽位已连接
  5. 读取本机 ~/.yi-agent/models.json（+ 只读 magpie.models.json 叠加层）
  6. 筛选 modelNames 对应的完整 ModelEntry（含明文 api_key）及可选 bindings
  7. 经已建连的远端槽位 SSH stdio 管道，通过 Sidecar::call_slot()
     发送内部 JSON-RPC（id = "host:<uuid>"）：model/importBatch
  8. forward_stdout 拦截 id 命中 host_pending 的响应帧回填 oneshot，
     绝不 emit 给 WebView
         │
         ▼
[远端 yi-agent app-server]
  9. model/importBatch（Scope::Control）全量校验输入
 10. 在 update_catalog_if(.models.json.lock) 单次锁内原子合并与落盘（0600）
 11. 触发活会话 HotRefreshModel 与新增/覆盖条目的后台能力探测
 12. 返回严格脱敏摘要 { imported, overwritten, skipped, bindings_updated, warnings }
         │
         ▼
[WebView / React 前端]
 13. 关闭弹窗，刷新远端 model/list，展示拷贝结果摘要条
```

---

## 3. 后端协议设计：`model/importBatch` RPC

位置：`yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs`、`ops.rs`，响应结构定义于 `protocol_responses.rs`（导出 ts-rs 类型供前端消费）。

### 3.1 权限与路由
- 方法名：`model/importBatch`
- 权限等级：`Scope::Control`（与 `model/upsert`、`model/delete`、`model/setDefault` 等写接口一致）。

### 3.2 请求载荷
```json
{
  "models": [
    {
      "name": "claude-sonnet",
      "provider": "anthropic",
      "api_url": "https://api.anthropic.com",
      "model": "claude-sonnet-4-5",
      "api_key": "sk-ant-...",
      "api_style": "auto",
      "reasoning_effort": "medium",
      "context_length": 200000,
      "max_tokens": 8192
    }
  ],
  "conflict_policy": "skip",
  "bindings": {
    "default_model": "claude-sonnet",
    "subagent_model": "claude-haiku",
    "subagent_role_models": {
      "explore": "claude-haiku",
      "coding": "claude-sonnet"
    }
  }
}
```

字段约束：
- `models`：必填，非空数组。每条均按现有 `model/upsert` 规则做全量校验：
  - `name`、`api_url`、`model` 去除空白后非空；
  - `provider` 必须为 `"anthropic"` 或 `"openai"`；
  - `api_key` 缺失或 `null` 视为空串（无密钥条目），非字符串报错；
  - `api_style`（可选）合法值为 `"auto" | "responses" | "chat"`；
  - `reasoning_effort`（可选）合法值为 `REASONING_TIERS` 七档之一；
  - `context_length`（可选）若给定须在 `1000..=10_000_000` 范围内；
  - `max_tokens`（可选）若给定须为正整数；
  - 同一批次内 `models[*].name` 不得重复。
  - **全有或全无校验**：任意一条校验失败直接返回 `RpcError::invalid_model(...)`，零写盘。
- `conflict_policy`：可选，默认 `"skip"`；仅允许 `"skip" | "overwrite"`，其他值返回 `invalid_model`。
- `bindings`：可选对象（省略或 `null` 表示不修改远端现有绑定）：
  - `default_model?: string | null`
  - `subagent_model?: string | null`
  - `subagent_role_models?: Record<SubagentRole, string>`（role 键必须在 `SubagentRole::ALL` 白名单内，未知角色名直接返回 `invalid_model`）。
- 不接受/不透传 `reasoning_capabilities` 与 `limits`：新导入条目两字段均为 `None`；覆盖已有条目时，若 `provider` / `api_url` / `model` / `api_style` 发生变化则清空旧探测缓存，否则可保留或同样置 `None`（统一置 `None` 并触发后台探测语义最简单明确）。

### 3.3 锁内原子合并规则
全部读写在单次 `update_catalog_if(path, |catalog| { ... })` 文件锁内执行：

1. **条目合并**（按请求数组顺序逐条处理）：
   - 若远端外部叠加层存在同名条目（`has_overlay_model(path, &entry.name)`）：
     - 无论 `conflict_policy` 为 `skip` 还是 `overwrite`，均**不写入主文件**；
     - 记入 `skipped`，并在 `warnings` 追加一条说明（例如 `"模型 <name> 由远端外部托管，已跳过"`）。
   - 否则若 `catalog.models` 中已存在同名条目：
     - `conflict_policy == "skip"`：保持远端原条目不变，记入 `skipped`。
     - `conflict_policy == "overwrite"`：原地替换为新条目（`reasoning_capabilities: None`, `limits: None`），记入 `overwritten`。
   - 否则：追加到 `catalog.models`，记入 `imported`。
2. **绑定同步**（仅当请求携带 `bindings` 时执行）：
   - 定义辅助判定 `exists_on_remote(name)`：`catalog.models`（合并后）存在该名称 **或** `has_overlay_model(path, name)` 为真。
   - 对 `default_model`：仅当传入非空名称且 `exists_on_remote(name)` 为真时更新 `catalog.default_model = Some(name)`；若传入非空名称但远端不存在，保留远端原值并写入 `warnings`。若字段为 `null` 或省略，不清空远端已有绑定（避免用户只勾选部分模型时意外清空远端默认模型）。
   - 对 `subagent_model`：同上。
   - 对 `subagent_role_models`：逐角色检查，仅当目标模型名 `exists_on_remote(name)` 为真时写入/更新该角色映射；目标不存在时保留远端原值并写入 `warnings`。
3. **落盘判定**：
   - 若 `imported.is_empty() && overwritten.is_empty() && !bindings_updated`，无需改写磁盘文件（闭包返回 `None`），直接返回摘要。
   - 否则由 `update_catalog_if` 经临时文件 + rename 原子落盘，并调用 `set_owner_only` 确保 `0600` 权限。
4. **副作用（落盘成功后）**：
   - 触发一次现有活会话 `HotRefreshModel` 广播。
   - 对 `imported` 与 `overwritten` 中的条目按现有 `model/upsert` 机制异步触发后台能力探测（不阻塞 RPC 返回）。

### 3.4 响应载荷（严格脱敏）
```json
{
  "imported": ["claude-sonnet"],
  "overwritten": ["gpt-4o"],
  "skipped": ["local-only-model"],
  "bindings_updated": true,
  "warnings": [
    "子代理默认模型 claude-haiku 未在远端存在，已保留远端原设置"
  ]
}
```
不变量：响应结构体中不包含 `api_key` 或 `api_key_masked` 字段，配单测断言序列化 JSON 不含传入的明文密钥。

---

## 4. 桌面 Rust 宿主设计（`desktop/src-tauri`）

### 4.1 依赖边界
`desktop/src-tauri` 保持不依赖 `yi-agent-runtime` 与 `yi-agent-store`（避免链入 bundled SQLite），仅使用已有的 `yi-agent-paths`、`serde`、`serde_json`、`uuid`、`tokio`。

### 4.2 本地配置读取模块（`desktop/src-tauri/src/remote/model_copy.rs`）
职责：读取本机模型清单并组装 `model/importBatch` 请求载荷（纯函数可单测，支持传入自定义 `home_dir` 路径）。

- 文件定位：
  - 主文件：`home_dir.join("models.json")`（运行时通过 `yi_agent_paths::home_join("models.json")` 获取）
  - 叠加层：`home_dir.join("magpie.models.json")`（若存在则读取，只补充主文件中不存在的同名条目，优先级与 `yi-agent-runtime/src/models.rs` 保持一致）。
- 数据提取：
  - 解析 `models` 数组中每条的 `name`、`provider`、`api_url`、`model`、`api_key`、`api_style`、`reasoning_effort`、`context_length`、`max_tokens`。
  - 解析顶层 `default_model`、`subagent_model`、`subagent_role_models`。
- 筛选与校验：
  - `model_names` 去重后不能为空；
  - 若某个被选中的 `name` 在本机主文件与叠加层中均不存在，返回可读错误（如 `"本机未找到模型：<name>"`）；
  - 若 `sync_bindings == true`，将本机非空绑定组装到 `bindings` 对象中；若为 `false`，省略 `bindings`。
- 安全约束：本模块所有错误消息与日志均只出现模型 `name`，绝不打印 `api_key` 或整份 JSON。

### 4.3 `bridge.rs` 宿主内部 RPC 通道
在 `Sidecar` 结构体中新增一个轻量内部请求表，使 Rust 宿主可直接复用已建连的槽位 stdio 管道发起 JSON-RPC 请求并等待响应：

```rust
struct HostPendingEntry {
    slot: ProfileKey,
    tx: tokio::sync::oneshot::Sender<serde_json::Value>,
}
```
- `Sidecar` 新增字段：`host_pending: Mutex<HashMap<String, HostPendingEntry>>`（默认空表）。
- 内部请求 ID 格式：`"host:" + Uuid::new_v4()`。前端请求一律使用数字 `u64` id，两者命名空间完全隔离。
- 新增 `Sidecar::call_slot(&self, slot: &ProfileKey, method: &str, params: Value, timeout: Duration) -> Result<Value, String>`：
  1. 校验槽位当前状态为 `SlotState::Connected`，否则返回 `"远端服务器未连接，请先连接后再拷贝"`。
  2. 生成 `id`，注册 `oneshot::Sender` 到 `host_pending`，通过现有 `write_line_async` 写入目标槽位 stdin。
  3. 等待 `tokio::time::timeout(timeout, rx)`（默认超时 30s）：
     - 超时：从 `host_pending` 移除该 `id`，返回 `"等待远端服务器响应超时"`；
     - channel 关闭（槽位断开）：返回 `"拷贝过程中与远端服务器断开连接"`；
     - 收到 JSON-RPC response：若有 `error` 字段则提取 `(code, message)` 返回；否则返回 `result`。
- 响应拦截（`forward_stdout`）：
  - 在将 stdout 帧送入前端合批器（`StdoutBatcher`）或 `app.emit` 之前，检查解析后的 JSON 对象是否含有以 `"host:"` 开头的字符串 `id` 且含有 `result` 或 `error` 字段：
    - 若命中 `host_pending`，取出 `tx.send(frame)` 并直接跳过该帧，**不转发给 WebView**。
- 槽位退出清理：
  - 当某个槽位进程退出或被 `disconnect` / `kill` 时，调用 `drain_host_pending_for(&slot)`，移除所有属于该槽位的 pending 条目（drop `Sender` 自动唤醒等待方，避免挂死 30s）。

### 4.4 Tauri 命令：`remote_copy_models_from_local`
注册于 `desktop/src-tauri/src/lib.rs`，实现位于 `desktop/src-tauri/src/bridge.rs`（委托 `remote/model_copy.rs`）：

- 闸门保护：与其他 `remote_*` 命令一致，要求 `remote_enabled_now()` 通过并持有 `RemoteGateToken`；禁止 `server_id == "local"`，并校验 `server_id` 在 `remote.json` 中存在。
- 签名：
  ```rust
  #[tauri::command]
  pub async fn remote_copy_models_from_local(
      app: AppHandle,
      state: State<'_, Sidecar>,
      server_id: String,
      model_names: Vec<String>,
      conflict_policy: String,
      sync_bindings: bool,
  ) -> Result<CopyModelsResult, String>
  ```
- 错误映射：
  - JSON-RPC `-32601`（Method not found）→ `"远端服务器版本过旧，不支持从本机批量拷贝模型配置，请先升级远端 yi-agent 后重试"`；
  - 远端 `-32026` / `invalid_model` → 透传远端具体校验错误信息；
  - 其余连接/IO 错误 → 返回清晰中文错误信息供前端直接展示。

---

## 5. 桌面前端 UI 与交互设计（`desktop/src/`）

### 5.1 入口位置
1. **设置 → 模型页（`desktop/src/components/SettingsModelsTab.tsx`）**
   - 当 `targetSlot !== LOCAL_SLOT` 且远端槽位已连接时：
     - 在顶部操作栏（与「新增模型」按钮并列）展示次级按钮「从本机拷贝…」；
     - 在远端模型列表为空时的引导卡片中同样提供「从本机拷贝…」按钮。
   - 更新 `TargetServerBanner` 文案：调整为「该服务器的模型配置独立于本机，修改仅作用于远端；如需复用本机配置，可点击“从本机拷贝”」。
2. **远端模型首次引导页（`desktop/src/components/OnboardingWizard.tsx`）**
   - 当 `targetServer` 存在（远端无任何模型）时，在引导页提供次级入口按钮「从本机拷贝模型配置…」，打开同一个 `CopyLocalModelsDialog`。
   - 拷贝成功且远端已有可用模型后，触发远端 `model/list` 刷新并完成引导（关闭引导页）。

### 5.2 拷贝弹窗（`desktop/src/components/CopyLocalModelsDialog.tsx`）
纯 diff 逻辑抽离到 `desktop/src/lib/modelCopy.ts`（便于单测与复用）：

- **数据加载**：
  - 打开弹窗时，并行调用本机槽位 `listModels(localRpc)` 与目标远端槽位 `listModels(remoteRpc)`（均为脱敏 `model/list`）。
  - 加载态显示骨架/提示；若加载失败展示错误与重试按钮。
  - 若本机 `models.length === 0`，显示空状态提示（「本机尚未配置任何模型，请先在本机添加模型」）并禁用确认按钮。
- **列表与勾选**：
  - 顶部「全选 / 取消全选」复选框（打开时默认勾选全部本机模型）。
  - 每行展示：
    - 复选框 + 模型名 `name`
    - 元信息：`provider` · `model` · 密钥状态（`has_key ? "含 API Key" : "无密钥"`）
    - 本机绑定标签（如「默认」「子代理」「角色」）
    - 远端冲突徽标：
      - 若远端 `model/list` 中已存在同名条目 → 黄标「远程已存在」（若该远端条目实际由 `magpie.models.json` 外部托管，后端仍会强制跳过并在结果 `warnings` 中提示）。
- **策略与绑定选项**：
  - **冲突策略**（单选组）：
    - `跳过同名`（默认）
    - `覆盖已有`
    - 当已勾选条目中包含至少一个普通同名冲突时，旁边实时显示受影响计数（如「2 个同名模型将跳过」或「2 个同名模型将被覆盖」）。
  - **绑定同步**（复选框）：
    - 「同时同步本机的默认模型、子代理模型及角色模型绑定」
    - 若本机至少配置了上述绑定之一，默认勾选；否则默认不勾选并置灰说明「本机暂无默认/子代理绑定」。
    - 附小字说明：「仅同步指向远端最终存在模型的绑定，未勾选的模型不会覆盖远端原绑定。」
- **安全提示条**：
  - 固定展示提示框：「所选模型的完整配置（含明文 API Key）将通过 SSH 加密通道写入 `<服务器名称>` 的 `~/.yi-agent/models.json`（权限 0600）。」
- **提交与结果反馈**：
  - 主按钮文案：`拷贝到 <服务器名称>（N）`（`N === 0` 或提交中禁用）。
  - 调用 `invoke("remote_copy_models_from_local", { serverId, modelNames, conflictPolicy, syncBindings })`。
  - 成功后：关闭弹窗 → 刷新远端 `model/list` → 在模型页顶部展示可关闭的结果摘要条（例如「已导入 3 个、覆盖 1 个、跳过 1 个」，若 `warnings.length > 0` 展开列出告警）。
  - 失败时：保留弹窗与当前勾选状态，在弹窗底部展示错误消息，方便用户调整或重试。

---

## 6. 改动文件清单

| 层级 | 文件 | 改动性质 |
|---|---|---|
| 后端协议 | `yi-agent-rs/crates/yi-agent-app-server/src/protocol_responses.rs` | 新增 `ModelImportBatchResult`（ts-rs 导出） |
| 后端 RPC | `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/mod.rs` | 注册 `model/importBatch` 路由与 `Scope::Control` 门禁 |
| 后端 RPC | `yi-agent-rs/crates/yi-agent-app-server/src/rpc/model/ops.rs` | 实现 `import_batch` 校验、锁内合并、绑定同步、热刷新与探测触发 |
| 桌面宿主 | `desktop/src-tauri/src/remote/model_copy.rs` | 新建：本机 `models.json` + 叠加层读取、筛选与请求构造 |
| 桌面宿主 | `desktop/src-tauri/src/remote/mod.rs` | 导出 `model_copy` 模块 |
| 桌面宿主 | `desktop/src-tauri/src/bridge.rs` | `Sidecar` 内部 RPC 拦截器（`host_pending` / `call_slot` / 断连清理）+ `remote_copy_models_from_local` 命令 |
| 桌面宿主 | `desktop/src-tauri/src/lib.rs` | 在 `invoke_handler` 注册 `remote_copy_models_from_local` |
| 桌面前端 | `desktop/src/lib/modelCopy.ts` | 新建：冲突 diff 纯逻辑与 Tauri 命令封装 |
| 桌面前端 | `desktop/src/components/CopyLocalModelsDialog.tsx` | 新建：批量选择拷贝弹窗组件 |
| 桌面前端 | `desktop/src/components/SettingsModelsTab.tsx` | 接入「从本机拷贝…」入口、结果摘要条、更新 `TargetServerBanner` 文案 |
| 桌面前端 | `desktop/src/components/OnboardingWizard.tsx` | 远端引导模式接入「从本机拷贝模型配置…」入口 |
| 文案/i18n | `desktop/src/i18n/`（如中英文字典文件） | 补充新弹窗、按钮、提示与错误文案 |

---

## 7. 测试与验收计划

### 7.1 后端单测（`yi-agent-app-server`）
- `import_batch_inserts_new_entries_and_sets_0600`：新条目写入、`0600` 权限验证、返回 `imported`。
- `import_batch_conflict_skip_preserves_existing`：`skip` 模式下保留远端原条目并记入 `skipped`。
- `import_batch_conflict_overwrite_replaces_existing`：`overwrite` 模式下覆盖远端条目、清探测缓存并记入 `overwritten`。
- `import_batch_protects_external_overlay_even_on_overwrite`：远端 `magpie.models.json` 同名条目始终跳过并产生 warning。
- `import_batch_rejects_whole_batch_on_validation_error`：批次中任意一条非法或重名时零写盘。
- `import_batch_bindings_sync_skips_missing_targets_without_dangling`：绑定指向远端不存在的模型时保留原绑定并产生 warning，绝不写悬空引用。
- `import_batch_never_returns_raw_key`：响应 JSON 序列化后不包含任何明文 API Key。

### 7.2 桌面 Rust 宿主单测（`desktop/src-tauri`）
- `model_copy::tests`：主文件 + 叠加层合并优先级、按 `model_names` 筛选、缺失名称报错、`sync_bindings` 开关行为、错误信息不含明文 key。
- `bridge::tests`：
  - `forward_stdout` 拦截 `"host:<uuid>"` 响应回填 `oneshot`，且不向 WebView 发出 `app-server://message/<slot>`；
  - 普通数字 id 帧继续正常转发不受影响；
  - 槽位退出时 `drain_host_pending_for` 立即唤醒等待方，无 30s 挂起。

### 7.3 前端单测与视觉验证（`desktop/`）
- `modelCopy.test.ts`：冲突计算（同名冲突、无冲突）、默认全选与绑定摘要计算。
- `CopyLocalModelsDialog.test.tsx`：弹窗渲染、全选/取消、跳过/覆盖切换、提交成功回调刷新、失败留在弹窗展示错误、空本地清单禁用态。
- 使用 `ui-screenshot` skill 对远端模型设置页与拷贝弹窗做 headless Chrome 截图检查布局与主题对比度。
- 全量门禁：合并前在 `yi-agent-rs/` 跑 `just ci`，在 `desktop/` 跑前端测试与 `cargo test`。
