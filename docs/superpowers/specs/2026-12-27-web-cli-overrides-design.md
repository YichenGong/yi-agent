# `yi-agent web` 命令行配置覆写生效设计

- **日期**：2026-12-27
- **状态**：Approved（用户已确认免审批策略采用选项 A）
- **背景**：用户使用完整 CLI 参数启动网页版，例如：
  ```bash
  yi-agent --provider openai --api-url http://192.168.111.79:8081/v1 --api-key 1 \
    --model DeepSeek-V4.1-Flash-Q2-ThinkFast-V11.1 --model-context-length 262144 \
    --workdir ~/my_q2_demo --yolo web --open
  ```
  实测中多项参数在网页版里未按预期生效。

---

## 1. 问题分析

`yi-agent web` 底层复用 `yi-agent-app-server`（面向桌面端的多项目、多会话架构），而顶层 CLI 参数最初面向单会话 CLI/TUI 设计。两者衔接时存在三处明确断层：

1. **首次引导误拦截（`onboarding/status` 忽略整包注入）**
   - 当同时提供 `--provider` 与 `--api-key` 时，`RuntimeConfig.model_injected == true`，运行时 `resolve_effective` 会跳过 `models.json` 默认条目直接使用命令行注入配置。
   - 但 `onboarding/status` 调用 `yi_agent_runtime::onboarding::assess(Some(&catalog))`，内部仅通过 `effective_entry`（不感知 `model_injected`）检查 `models.json`。在无历史配置的新机器上，网页打开后仍会弹出首次配置向导，令用户以为 `--provider`/`--api-url`/`--api-key`/`--model` 全部未生效。
   - 同理，`thread/start` 与 `thread/resume` 中的 `missing_model_error` 在拼接缺失原因列表时也调用了 `assess(Some(&catalog))`，在「注入了 provider+key 但漏传 `--model`」时会误报 `["provider", "model", "api_key"]`。

2. **`--yolo` 在新建会话时被覆盖为 `Normal`**
   - `RuntimeConfig::load_lenient` 已将 `--yolo` 解析为 `cfg.yolo = true`（并在未显式指定 `--sandbox` 时将 `cfg.sandbox` 设为 `DangerFullAccess`）。
   - 但 `app-server` 的 `thread/start` 处理器硬编码 `let mode = ThreadMode::Normal;`，随后 `production_factory_with_binding` 用 `thread_cfg.yolo = mode == ThreadMode::Yolo` 覆盖了启动期的 `cfg.yolo`。
   - 结果：网页版新建的会话一律以 `Normal` 模式运行，工具调用仍弹审批确认。

3. **`--workdir` 未进入 Web UI 的工作区列表**
   - `yi-agent web` 加载了 `cfg.workdir`，但没有将其写入 `WorkspaceIndex`（`~/.yi-agent/workspaces.json`）。
   - 浏览器前端新建会话的入口依赖 `workspace/list` 展示可选目录，未选目录则弹出目录选择器，不会回落后端 `cfg.workdir`。因此命令行显式指定的 `--workdir` 在网页侧栏中不可见，用户仍需手动翻目录。

---

## 2. 设计目标与非目标

### 目标

1. **首次引导感知整包注入**：只要进程以有效的整包注入配置启动（`cfg.model_injected == true` 且 provider/model/api_key/api_url 校验通过），`onboarding/status` 直接返回 `needed: false`、`reasons: []`，不弹配置向导，也不向 `models.json` 写入临时数据。
2. **`--yolo` 作为新建会话的默认权限模式（选项 A）**：
   - 启动时 `cfg.yolo == true` ⇒ `thread/start` 创建的新会话以 `ThreadMode::Yolo` 起步（落盘 `meta.permission_mode = Yolo`，运行期 `YoloSwitch` 为 `true`，响应体 `permission_mode: "yolo"`）。
   - 启动时 `cfg.yolo == false` ⇒ 保持现有行为，以 `ThreadMode::Normal` 起步。
   - 单个会话内仍可随时通过 `thread/setPermissionMode` 切换 `normal` / `yolo`。
   - 已有历史会话在 `thread/resume` 时严格保留各自落盘的 `meta.permission_mode`，不被启动期 `--yolo` 强行提权。
3. **显式 `--workdir` 自动登记并置顶**：
   - 仅当用户在命令行显式传入 `--workdir <dir>`（即 `cli.workdir.is_some()`）时，`yi-agent web` 在启动阶段将该目录规范化（`canonicalize`，失败回退原路径）后调用 `workspaces.add(...)` 注册并置顶。
   - 未显式传 `--workdir` 时，不自动把当前进程 cwd 写入全局 `workspaces.json`，避免污染用户原有工作区列表。

### 非目标（明确不改）

- **不改变历史会话的模型覆盖优先级**：保持 `会话 model_ref > 命令行整包注入 > models.json 默认`。带 `model_ref` 的旧会话仍使用其自身绑定的模型。
- **不改变上下文窗口合并规则**：继续由 `combine_context_length(max_context_length, model_context_length)` 取两者较小值；命令行 `--model-context-length` 在命中注入配置时已生效，不做额外特例。
- **不修改桌面端前端协议形状**：`thread/start` 响应已返回 `permission_mode` 且前端 `useThreadMutations.ts` 已按服务端回包 `permissionModeFromResponse(t)` 赋值，无需改前端协议。

---

## 3. 详细设计

### 3.1 `yi-agent-runtime`：引导就绪评估支持 `RuntimeConfig`

在 `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs` 新增函数：

```rust
pub fn assess_with_config(
    catalog: Option<&ModelCatalog>,
    cfg: Option<&RuntimeConfig>,
) -> Assessment
```

判定规则：
- 若 `cfg` 为 `Some(cfg)` 且 `cfg.model_injected` 为 `true`：
  - 不读取 `catalog`，直接校验 `cfg` 本身：
    - `ModelProvider::parse(cfg.provider.as_str()).is_none()` → 加入 `Missing::Provider`
    - `cfg.model.trim().is_empty()` → 加入 `Missing::Model`
    - `cfg.api_key.trim().is_empty()` → 加入 `Missing::ApiKey`
    - `!cfg.api_url.trim().is_empty() && !is_valid_api_url(cfg.api_url.trim())` → 加入 `Missing::ApiUrl`
  - 若 `reasons` 为空返回 `Assessment::Ready`，否则返回 `Assessment::Needed { reasons }`。
- 否则（`cfg` 为 `None` 或 `!cfg.model_injected`）：
  - 直接返回 `assess(catalog)`，与现有语义完全一致。

保留 `pub fn assess(catalog: Option<&ModelCatalog>) -> Assessment` 不变，避免破坏外部调用方与既有测试。

### 3.2 `yi-agent-app-server`：`onboarding/status` 与 `missing_model_error` 接入 `assess_with_config`

- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs`：
  - `handle_onboarding_request_at` 的 `"onboarding/status"` 分支将 `assess(Some(&catalog))` 替换为 `assess_with_config(Some(&catalog), Some(fallback))`。
- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`：
  - `missing_model_error` 将 `assess(Some(&catalog))` 替换为 `assess_with_config(Some(&catalog), Some(state.cfg))`。

### 3.3 `yi-agent-app-server`：`thread/start` 继承 `state.cfg.yolo`

- `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`：
  - `"thread/start"` 分支中将：
    ```rust
    let mode = crate::thread_store::ThreadMode::Normal;
    ```
    改为：
    ```rust
    let mode = if state.cfg.yolo {
        crate::thread_store::ThreadMode::Yolo
    } else {
        crate::thread_store::ThreadMode::Normal
    };
    ```
  - 同一 `mode` 继续用于：
    1. 传给 `(state.build_agent)(None, Path::new(&cwd), mode)`；
    2. 传给 `start_thread_core(..., mode, ...)` 落盘 `ThreadMeta.permission_mode`；
    3. 写入 RPC 响应的 `"permission_mode": mode`。
  - `thread/resume`（`resume.rs`）不改动，继续使用 `loaded.meta.permission_mode`。

### 3.4 `yi-agent`：`web::serve` 注册显式 `--workdir`

- `yi-agent-rs/crates/yi-agent/src/web/mod.rs`：
  - 抽出辅助函数：
    ```rust
    fn register_explicit_workdir(
        workspaces: &workspace_index::WorkspaceIndex,
        explicit_workdir: Option<&std::path::Path>,
    )
    ```
    当 `explicit_workdir` 为 `Some(dir)` 时，计算 `std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())` 并调用 `workspaces.add(&canonical)`；若写入失败，打印 `tracing::warn!` 而不中止 Web 服务启动。
  - 在 `web::serve` 构造 `workspaces` 之后、`serve_ws_with_fallback` 之前，调用：
    ```rust
    register_explicit_workdir(&workspaces, cli.workdir.as_deref());
    ```

---

## 4. 风险与约束

- **全局约束**：
  - 严禁在 `main` 上直接提交，走 worktree + `git merge --no-ff`。
  - 提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿，合入 `main` 后再跑一次 `just ci`。
  - 不引入新依赖，不改动 `rust-version`。
- **安全边界**：
  - 若用户在非回环地址（如 `--host 0.0.0.0`）上同时显式传入 `--yolo`，新建会话将默认处于免审批模式；这是用户显式传参的预期行为，`web::serve` 既有非回环安全警告仍照常打印。
  - 已有历史会话不会因启动期 `--yolo` 被提权，避免越权风险。

---

## 5. 验收标准

1. 空白 `models.json` + 整包注入（`model_injected = true`、`provider`/`model`/`api_key` 齐全）时，`onboarding/status` 返回 `needed: false, reasons: []`；若注入缺少 `model`，返回 `needed: true, reasons: ["model"]`。
2. `cfg.yolo = true` 时，`thread/start` 返回 `permission_mode: "yolo"`，运行期 `YoloSwitch` 为 `true`，落盘 `meta.permission_mode` 为 `Yolo`；随后通过 `thread/setPermissionMode` 可切回 `normal`；同一进程下 `thread/resume` 打开既有的 `Normal` 会话时仍保持 `Normal`。
3. `yi-agent web` 显式传入 `--workdir <dir>` 时，该目录被规范化并置顶写入 `WorkspaceIndex`；未传 `--workdir` 时不改写 `WorkspaceIndex`。
4. `yi-agent-rs/` 下 `cargo fmt --all` 与 `just ci` 全绿。
