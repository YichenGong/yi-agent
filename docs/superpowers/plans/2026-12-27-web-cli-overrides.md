# `yi-agent web` 命令行配置覆写生效 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让 `yi-agent ... web` 启动时的整包模型注入、`--yolo` 和 `--workdir` 三个命令行参数在 Web UI 场景下按预期生效，同时保持历史会话与桌面端既有行为不变。

**Architecture:** 在 `yi-agent-runtime` 新增 `onboarding::assess_with_config` 统一处理「整包注入 vs 清单默认」的就绪判定；在 `yi-agent-app-server` 将 `onboarding/status`、`missing_model_error` 接入该函数，并让 `thread/start` 从 `state.cfg.yolo` 派生新会话默认 `ThreadMode`（不改 `thread/resume`）；在 `yi-agent` 的 `web::serve` 启动阶段将显式 `--workdir` 规范化并注册进 `WorkspaceIndex`。

**Tech Stack:** Rust, `yi-agent-runtime`, `yi-agent-app-server`, `yi-agent`, `cargo nextest`, `just ci`

## Global Constraints

- 严禁在 `main` 分支直接修改或提交；必须在独立 worktree 上开发、测试、提交，合并到 `main` 后再跑一次 `just ci`。
- 遵循 TDD：每个任务先写失败测试并观察其因缺失功能而失败，再写最小实现使其通过。
- 不新增第三方依赖，不改动 `rust-version`。
- 提交前在 `yi-agent-rs/` 下执行 `cargo fmt --all` 和 `just ci` 全绿。
- Commit message 使用 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By: Claude ...`。

---

### Task 1: `onboarding::assess_with_config` 与 `app-server` 引导/缺模型判定接入

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs`

**Interfaces:**
- Consumes: `yi_agent_runtime::config::RuntimeConfig` (`model_injected`, `provider`, `model`, `api_key`, `api_url`), `yi_agent_runtime::models::ModelProvider::parse`, `yi_agent_runtime::onboarding::is_valid_api_url`
- Produces: `pub fn assess_with_config(catalog: Option<&ModelCatalog>, cfg: Option<&RuntimeConfig>) -> Assessment`

- [ ] **Step 1: 在 `yi-agent-runtime/src/onboarding.rs` 编写失败单测**

在 `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs` 的 `#[cfg(test)] mod tests` 末尾新增测试：

```rust
    fn injected_cfg(provider: &str, api_url: &str, api_key: &str, model: &str) -> crate::config::RuntimeConfig {
        let mut cfg = crate::config::RuntimeConfig::load_from_with_env(
            &crate::config::ConfigOverrides {
                provider: Some(provider.to_string()),
                api_url: Some(api_url.to_string()),
                api_key: Some(api_key.to_string()),
                model: if model.is_empty() {
                    None
                } else {
                    Some(model.to_string())
                },
                ..Default::default()
            },
            &crate::config::EnvSource::empty(),
            &crate::settings::Settings::default(),
        )
        .expect("injected test config must load");
        cfg.model_injected = true;
        cfg
    }

    #[test]
    fn assess_with_config_is_ready_when_model_injected_and_complete_even_with_empty_catalog() {
        let cfg = injected_cfg("openai", "http://127.0.0.1:8081/v1", "sk-1", "deepseek-v4");
        assert_eq!(
            assess_with_config(Some(&ModelCatalog::default()), Some(&cfg)),
            Assessment::Ready
        );
    }

    #[test]
    fn assess_with_config_reports_only_missing_model_when_injected_without_model() {
        let cfg = injected_cfg("openai", "http://127.0.0.1:8081/v1", "sk-1", "");
        assert_eq!(
            assess_with_config(Some(&ModelCatalog::default()), Some(&cfg)),
            Assessment::Needed {
                reasons: vec![Missing::Model]
            }
        );
    }

    #[test]
    fn assess_with_config_reports_invalid_api_url_when_injected_url_is_malformed() {
        let cfg = injected_cfg("openai", "not-a-url", "sk-1", "deepseek-v4");
        assert_eq!(
            assess_with_config(Some(&ModelCatalog::default()), Some(&cfg)),
            Assessment::Needed {
                reasons: vec![Missing::ApiUrl]
            }
        );
    }

    #[test]
    fn assess_with_config_falls_back_to_catalog_when_not_injected() {
        let mut cfg = injected_cfg("openai", "http://127.0.0.1:8081/v1", "sk-1", "deepseek-v4");
        cfg.model_injected = false;
        assert_eq!(
            assess_with_config(Some(&ModelCatalog::default()), Some(&cfg)),
            Assessment::Needed {
                reasons: vec![Missing::Provider, Missing::Model, Missing::ApiKey]
            }
        );
    }
```

> 注意：编写前检查 `yi-agent-runtime/src/config.rs` 中是否已有 `test_config()` 或 `RuntimeConfig` 构造辅助方法；若 `load_from_with_env` / `EnvSource` 非 `pub(crate)`，直接在测试里用结构体字面量构造 `RuntimeConfig`（参照 `yi-agent-runtime/src/models.rs` 第 2390 行附近的测试 helper）。

- [ ] **Step 2: 运行测试验证编译失败（函数尚不存在）**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(assess_with_config)'`
Expected: FAIL（`cannot find function assess_with_config`）

- [ ] **Step 3: 在 `yi-agent-runtime/src/onboarding.rs` 实现 `assess_with_config`**

紧接 `pub fn assess(catalog: Option<&ModelCatalog>) -> Assessment` 之后添加：

```rust
/// 结合进程运行配置判定是否足以跑起一次对话。
///
/// 当进程以整包注入方式启动（`cfg.model_injected == true`）时，注入配置本身压过
/// `models.json` 默认条目，因此直接校验注入的四个字段；未注入时委托给 [`assess`]，
/// 保持「无注入时以 `models.json` 为唯一真相源」的既有语义。
pub fn assess_with_config(
    catalog: Option<&ModelCatalog>,
    cfg: Option<&crate::config::RuntimeConfig>,
) -> Assessment {
    if let Some(cfg) = cfg
        && cfg.model_injected
    {
        let mut reasons = Vec::new();
        if crate::models::ModelProvider::parse(cfg.provider.as_str()).is_none() {
            reasons.push(Missing::Provider);
        }
        if cfg.model.trim().is_empty() {
            reasons.push(Missing::Model);
        }
        if cfg.api_key.trim().is_empty() {
            reasons.push(Missing::ApiKey);
        }
        if !cfg.api_url.trim().is_empty() && !is_valid_api_url(cfg.api_url.trim()) {
            reasons.push(Missing::ApiUrl);
        }
        return if reasons.is_empty() {
            Assessment::Ready
        } else {
            Assessment::Needed { reasons }
        };
    }
    assess(catalog)
}
```

- [ ] **Step 4: 运行 `yi-agent-runtime` 测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-runtime -E 'test(assess_with_config)'`
Expected: PASS（4 passed）

- [ ] **Step 5: 在 `yi-agent-app-server/src/rpc/onboarding.rs` 编写失败单测**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs` 的 `#[cfg(test)] mod tests` 末尾新增测试：

```rust
    #[test]
    fn status_reports_ready_on_blank_machine_when_model_is_injected() {
        let p = paths();
        let mut cfg = fallback();
        cfg.provider = "openai".to_string();
        cfg.api_url = "http://192.168.111.79:8081/v1".to_string();
        cfg.api_key = "1".to_string();
        cfg.model = "DeepSeek-V4.1".to_string();
        cfg.model_injected = true;

        let out = handle_onboarding_request_at(&p.prefs, &p.models, "onboarding/status", &json!({}), &cfg)
            .unwrap();
        assert_eq!(out["needed"], false);
        assert_eq!(out["reasons"], json!([]));
    }

    #[test]
    fn status_reports_only_model_missing_when_injected_config_omits_model() {
        let p = paths();
        let mut cfg = fallback();
        cfg.provider = "openai".to_string();
        cfg.api_url = "http://192.168.111.79:8081/v1".to_string();
        cfg.api_key = "1".to_string();
        cfg.model = String::new();
        cfg.model_injected = true;

        let out = handle_onboarding_request_at(&p.prefs, &p.models, "onboarding/status", &json!({}), &cfg)
            .unwrap();
        assert_eq!(out["needed"], true);
        assert_eq!(out["reasons"], json!(["model"]));
    }
```

- [ ] **Step 6: 运行 `app-server` 单测确认失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(status_reports_ready_on_blank_machine_when_model_is_injected|status_reports_only_model_missing_when_injected_config_omits_model)'`
Expected: FAIL（`needed` 返回 `true` 而非 `false`）

- [ ] **Step 7: 接入 `assess_with_config` 到 `rpc/onboarding.rs` 与 `rpc/thread/lifecycle/mod.rs`**

1. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs` 第 129 行：
   ```rust
   let assessment =
       yi_agent_runtime::onboarding::assess_with_config(Some(&catalog), Some(fallback));
   ```
2. 在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs` 第 235 行：
   ```rust
   let reasons =
       match yi_agent_runtime::onboarding::assess_with_config(Some(&catalog), Some(state.cfg)) {
   ```

- [ ] **Step 8: 运行测试确认通过并提交**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(onboarding)'`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/onboarding.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs
git commit -m "fix(onboarding): recognize injected model config in onboarding status"
```

---

### Task 2: `thread/start` 遵循 `state.cfg.yolo` 作为新会话默认权限模式

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs:56-59`
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs`

**Interfaces:**
- Consumes: `state.cfg.yolo: bool`, `crate::thread_store::ThreadMode::{Normal, Yolo}`
- Produces: `thread/start` RPC 响应中 `permission_mode` 在 `cfg.yolo == true` 时为 `"yolo"`、在 `cfg.yolo == false` 时为 `"normal"`；`thread/resume` 维持历史 meta 的 `permission_mode`。

- [ ] **Step 1: 在 `yi-agent-app-server/src/server/tests/turn.rs` 编写失败测试**

在 `yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs` 中参照现有 `thread/setPermissionMode` 测试（第 3060-3130 行附近），新增两个测试：
1. `thread_start_defaults_to_yolo_when_config_yolo_is_true_and_can_switch_back_to_normal`：
   - 构造 `cfg.yolo = true` 的测试 harness，工厂捕获 `mode` 并把它写进 `built.yolo = YoloSwitch::new(mode == ThreadMode::Yolo)`（与 `production_factory_with_binding` 一致）。
   - 发送 `thread/start`，断言：
     - 响应 `result.permission_mode == "yolo"`；
     - 运行期 `YoloSwitch::get() == true`；
     - 磁盘 `meta.permission_mode == ThreadMode::Yolo`。
   - 发送 `thread/setPermissionMode` 将该会话切为 `"normal"`，断言：
     - 响应成功；
     - 运行期 `YoloSwitch::get() == false`；
     - 磁盘 `meta.permission_mode == ThreadMode::Normal`。
2. `thread_resume_preserves_normal_mode_even_when_config_yolo_is_true`：
   - 在临时目录预先用 `ThreadStore::create` 写入一条 `permission_mode: ThreadMode::Normal` 的冷会话 meta。
   - 用 `cfg.yolo = true` 启动测试 harness 并发送 `thread/resume`，断言：
     - 响应 `result.permission_mode == "normal"`；
     - 运行期 `YoloSwitch::get() == false`（历史会话不被强行提权）。

- [ ] **Step 2: 运行测试验证失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_start_defaults_to_yolo_when_config_yolo_is_true|thread_resume_preserves_normal_mode_even_when_config_yolo_is_true)'`
Expected: `thread_start_defaults_to_yolo_...` FAIL（收到 `"normal"` 而非 `"yolo"`）；`thread_resume_preserves_normal_...` PASS

- [ ] **Step 3: 修改 `rpc/thread/lifecycle/mod.rs` 中的 `thread/start` 初始模式**

在 `yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs` 第 56-59 行，将：

```rust
            // 新线程一律以 Normal 起步;同一值既用于建 agent,也落盘 meta,
            // 抽成局部量避免两处字面量漂移。
            let mode = crate::thread_store::ThreadMode::Normal;
```

修改为：

```rust
            // 新线程默认权限模式跟随启动配置（`--yolo` 开启时以 Yolo 起步，否则 Normal）;
            // 同一值既用于建 agent,也落盘 meta,抽成局部量避免两处字面量漂移。
            // 历史会话在 `thread/resume` 仍按各自落盘的 `permission_mode` 恢复,不受此影响。
            let mode = if state.cfg.yolo {
                crate::thread_store::ThreadMode::Yolo
            } else {
                crate::thread_store::ThreadMode::Normal
            };
```

- [ ] **Step 4: 运行测试确认全部通过并提交**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-app-server -E 'test(thread_start_defaults_to_yolo_when_config_yolo_is_true|thread_resume_preserves_normal_mode_even_when_config_yolo_is_true|set_permission_mode)'`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/thread/lifecycle/mod.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/server/tests/turn.rs
git commit -m "fix(app-server): inherit cfg.yolo as default permission mode on thread/start"
```

---

### Task 3: `yi-agent web` 启动时将显式 `--workdir` 注册进 `WorkspaceIndex`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/web/mod.rs`

**Interfaces:**
- Consumes: `cli.workdir: Option<PathBuf>`, `yi_agent_app_server::workspace_index::WorkspaceIndex::add`
- Produces: `fn register_explicit_workdir(workspaces: &workspace_index::WorkspaceIndex, explicit_workdir: Option<&std::path::Path>)`

- [ ] **Step 1: 在 `yi-agent/src/web/mod.rs` 编写失败单测**

在 `yi-agent-rs/crates/yi-agent/src/web/mod.rs` 的 `#[cfg(test)] mod tests` 末尾新增测试：

```rust
    #[test]
    fn register_explicit_workdir_adds_and_promotes_canonical_path_only_when_specified() {
        let tmp = tempfile::tempdir().unwrap();
        let index_path = tmp.path().join("workspaces.json");
        let existing = tmp.path().join("existing");
        let target = tmp.path().join("target");
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::create_dir_all(&target).unwrap();

        let workspaces = yi_agent_app_server::workspace_index::WorkspaceIndex::new(index_path);
        let existing_canon = std::fs::canonicalize(&existing).unwrap();
        workspaces.add(&existing_canon).unwrap();

        // 未显式传 `--workdir`：不改写既有工作区列表。
        super::register_explicit_workdir(&workspaces, None);
        assert_eq!(
            workspaces.list(),
            vec![existing_canon.to_string_lossy().to_string()]
        );

        // 显式传 `--workdir`：规范化并置顶写入工作区列表。
        super::register_explicit_workdir(&workspaces, Some(&target));
        let target_canon = std::fs::canonicalize(&target).unwrap();
        assert_eq!(
            workspaces.list(),
            vec![
                target_canon.to_string_lossy().to_string(),
                existing_canon.to_string_lossy().to_string(),
            ]
        );
    }
```

- [ ] **Step 2: 运行测试验证编译失败**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(register_explicit_workdir)'`
Expected: FAIL（`cannot find function register_explicit_workdir`）

- [ ] **Step 3: 实现 `register_explicit_workdir` 并在 `web::serve` 中调用**

在 `yi-agent-rs/crates/yi-agent/src/web/mod.rs`：

1. 新增辅助函数：
```rust
/// 命令行显式指定了 `--workdir` 时，将该目录规范化并置顶登记到全局工作区索引，
/// 令浏览器 Web UI 打开后即可在侧栏/目录列表中直接看到它；未显式指定时不动索引。
fn register_explicit_workdir(
    workspaces: &workspace_index::WorkspaceIndex,
    explicit_workdir: Option<&std::path::Path>,
) {
    let Some(dir) = explicit_workdir else {
        return;
    };
    let canonical = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if let Err(error) = workspaces.add(&canonical) {
        tracing::warn!(
            %error,
            workdir = %canonical.display(),
            "failed to register explicit --workdir into workspace index"
        );
    }
}
```

2. 在 `web::serve` 构造 `workspaces` 后（约第 56 行）调用：
```rust
    register_explicit_workdir(&workspaces, cli.workdir.as_deref());
```

- [ ] **Step 4: 运行测试确认通过并提交**

Run: `cd yi-agent-rs && cargo nextest run --all-features -p yi-agent -E 'test(register_explicit_workdir)'`
Expected: PASS

```bash
git add yi-agent-rs/crates/yi-agent/src/web/mod.rs
git commit -m "fix(web): register explicit --workdir into workspace index on startup"
```

---

### Task 4: 格式化与完整 CI 门禁验证

**Files:**
- Verify only (no new edits unless `cargo fmt --all` or `just ci` flags an issue)

- [ ] **Step 1: 格式化并运行完整 CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: 全部检查与测试 PASS，无 warning/error。

- [ ] **Step 2: 确认工作区干净**

Run: `git status --short`
Expected: 无未提交改动（若 `cargo fmt` 产生改动则追加提交）。
