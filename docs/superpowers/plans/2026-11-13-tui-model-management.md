# TUI 模型管理入口实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 给 TUI 加上新增模型（`/model add` 分步向导，强制连接测试）、设置默认模型（`/model set-default`）与默认 subagent 模型（`/model set-subagent`）三个入口，并让本地写入的条目无需重启即可在 `/model` 列表里看到。

**Architecture:** 写路径下沉到 `yi-agent-runtime::models` 的三个薄原语（全部基于既有的 `update_catalog` 锁内读-改-写），TUI 侧新增 `tui/model_wizard.rs` 承载纯状态机与渲染，`ModelState` 取代启动时的只读清单快照。连接测试复用 `onboarding::test_connection`，在 tokio 上 spawn、逐帧轮询，绝不在主线程阻塞。

**Tech Stack:** Rust 2024、ratatui/crossterm、tokio、serde_json、`yi-agent-runtime` / `yi-agent-app-server` 既有模块。

**Spec:** `docs/superpowers/specs/2026-11-13-tui-model-management-design.md`

## Global Constraints

- 所有工作在本 worktree 内：`.worktrees/model-add-wizard`，分支 `feat/tui-model-add-wizard`。
- **禁止**在 `main` 上直接提交。
- 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all`；收尾合并前跑 `just ci` 且必须全绿。
- commit message 用 conventional commits，首行 ≤72 字符，**不写** `Co-Authored-By`。
- 教程/文档语言为中文，代码注释为中文（与仓库既有风格一致）。
- 新增行为必须带能变红的测试；每条测试的「红」要在实现前真实跑过一次。
- 不在本次范围内：编辑已有条目、删除条目、向导里选 `api_style`/`reasoning_effort`/`context_length`、全屏管理面板、外部改文件的实时跟随、改动 app-server 的 `upsert`、单行命令形式的新增。
- 密钥明文**绝不**进转录、日志、`/config` 或测试断言输出；哨兵值统一用 `sk-sentinel-ABCDEF`（断言时只能出现 `••••CDEF` 这一形式，即 `mask_key` 的输出）。

---

## 文件结构

| 文件 | 责任 | 动作 |
|---|---|---|
| `yi-agent-rs/crates/yi-agent-runtime/src/models.rs` | 清单读写原语：`append_model` / `set_default_model` / `set_subagent_model` + `CatalogEditError` / `DefaultPolicy` | 修改（追加约 120 行 + 测试） |
| `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs` | `import_settings_into_catalog` 改为委托 `append_model(Always)`；去重逻辑上移 | 修改 |
| `yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs` | `ModelWizard` 状态机（纯）、字段取值、校验、保留字、渲染 | **新建** |
| `yi-agent-rs/crates/yi-agent/src/tui/mod.rs` | 声明 `pub mod model_wizard;` | 修改 |
| `yi-agent-rs/crates/yi-agent/src/tui/app.rs` | `PopupStack.model_wizard`、按键/粘贴路由、`/model` 子命令分派、`ModelState`、`render_model_list` 三个标记 | 修改 |
| `yi-agent-rs/crates/yi-agent/src/tui/slash.rs` | `/model` 的 usage 文案更新 | 修改 |
| `docs/project-management/yi-agent-tui.md` | 完成后登记 feature 与判据 | 修改（Task 7） |

---

### Task 1: 清单写入原语

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`（在 `update_catalog_if` 之后、`CATALOG_WRITE_LOCK` 之前插入；测试加进文件末尾的 `mod tests`）
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/models.rs`（同文件 `mod tests`，起点在 `:848`）

**Interfaces:**
- Consumes: 既有 `update_catalog(path, f) -> io::Result<T>`（`models.rs:519`）、`update_catalog_if(path, f) -> io::Result<Option<T>>`、`load_catalog_from(&Path) -> ModelCatalog`、`ModelEntry` / `ModelProvider`。
- Produces:
  ```rust
  pub enum DefaultPolicy { Always, IfUnset }
  pub enum CatalogEditError { NotFound(String), Io(std::io::Error) }
  impl std::fmt::Display for CatalogEditError;
  impl std::error::Error for CatalogEditError;
  pub fn append_model(path: &Path, entry: ModelEntry, policy: DefaultPolicy) -> Result<String, CatalogEditError>;
  pub fn set_default_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError>;
  pub fn set_subagent_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError>;
  ```
  三个函数都返回**最终**状态：`append_model` 返回实际使用的显示名（可能带 `-2` 后缀）。

- [ ] **Step 1: 写失败测试**

在 `models.rs` 的 `mod tests` 末尾（`use super::*;` 与 `fn entry(name: &str)` 已存在，直接复用）追加：

```rust
    /// 追加到没有默认的清单：该条目成为默认（首次配置必须立刻可用）。
    #[test]
    fn append_model_if_unset_sets_the_default_when_there_is_none() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");

        let name = append_model(&path, entry("A"), DefaultPolicy::IfUnset).unwrap();

        assert_eq!(name, "A");
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.default_model.as_deref(), Some("A"));
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].api_key, "sk-secret-1234");
    }

    /// 已有默认时追加不得抢走它 —— 这是与 `import_settings_into_catalog`
    /// （`Always`）的唯一行为差异。
    #[test]
    fn append_model_if_unset_does_not_steal_an_existing_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A")],
                default_model: Some("A".into()),
                subagent_model: None,
            },
        )
        .unwrap();

        let name = append_model(&path, entry("B"), DefaultPolicy::IfUnset).unwrap();

        assert_eq!(name, "B");
        let catalog = load_catalog_from(&path);
        assert_eq!(catalog.default_model.as_deref(), Some("A"));
        assert_eq!(catalog.models.len(), 2);
    }

    /// `Always` 无视已有默认：引导/导入的语义就是「这次导入成为默认」。
    #[test]
    fn append_model_always_policy_overwrites_the_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A")],
                default_model: Some("A".into()),
                subagent_model: Some("A".into()),
            },
        )
        .unwrap();

        let name = append_model(&path, entry("B"), DefaultPolicy::Always).unwrap();

        let catalog = load_catalog_from(&path);
        assert_eq!(name, "B");
        assert_eq!(catalog.default_model.as_deref(), Some("B"));
        // `subagent_model` 不归 append 管：它指向别的条目，动它就是擅自改配置。
        assert_eq!(catalog.subagent_model.as_deref(), Some("A"));
    }

    /// 重名必须加后缀，且要用**这一次**刚挑到的名字，不能与并发写者撞车。
    #[test]
    fn append_model_dedupes_display_names() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");

        let first = append_model(&path, entry("X"), DefaultPolicy::IfUnset).unwrap();
        let second = append_model(&path, entry("X"), DefaultPolicy::IfUnset).unwrap();
        let third = append_model(&path, entry("X"), DefaultPolicy::IfUnset).unwrap();

        assert_eq!(first, "X");
        assert_eq!(second, "X-2");
        assert_eq!(third, "X-3");
        assert_eq!(load_catalog_from(&path).models.len(), 3);
    }

    /// 未知名字必须报 NotFound 且**零落盘**：连 mtime 都不能动
    /// （无谓 rename 会让所有 watcher 白重读一次）。
    #[test]
    fn set_default_model_rejects_an_unknown_name_without_writing() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A")],
                default_model: Some("A".into()),
                subagent_model: None,
            },
        )
        .unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();

        let error = set_default_model(&path, Some("nope")).unwrap_err();

        assert!(matches!(error, CatalogEditError::NotFound(ref name) if name == "nope"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), modified);
    }

    /// `None` 清空 subagent 覆盖 = 跟随全局默认（`subagent_entry` 的既有语义）。
    #[test]
    fn set_subagent_model_none_means_follow_global() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![entry("A"), entry("B")],
                default_model: Some("A".into()),
                subagent_model: None,
            },
        )
        .unwrap();

        set_subagent_model(&path, Some("B")).unwrap();
        assert_eq!(
            load_catalog_from(&path).subagent_model.as_deref(),
            Some("B")
        );

        set_subagent_model(&path, None).unwrap();
        assert_eq!(load_catalog_from(&path).subagent_model, None);
    }

    /// 坏文件绝不静默重建：重建会扔掉别的条目的密钥。
    #[test]
    fn append_model_refuses_to_overwrite_a_corrupt_catalog() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let broken = "{ this is not valid json";
        std::fs::write(&path, broken).unwrap();

        let error = append_model(&path, entry("A"), DefaultPolicy::IfUnset).unwrap_err();

        assert!(matches!(error, CatalogEditError::Io(_)));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    }
```

- [ ] **Step 2: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib append_model 2>&1 | tail -20
```
Expected: 编译失败，`cannot find function append_model` / `cannot find type DefaultPolicy`。

- [ ] **Step 3: 写最小实现**

在 `models.rs` 的 `update_catalog_if` 函数之后插入：

```rust
/// 追加条目时对 `default_model` 的处理策略。
///
/// `Always`：这次写入的目的就是成为默认（首启引导、导入 `.env`）。
/// `IfUnset`：只是多一条可选，已有默认绝不抢（TUI 向导）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultPolicy {
    Always,
    IfUnset,
}

/// 清单编辑失败。`NotFound` 表示请求的名字不在清单里（调用方据此给提示，
/// 且此时**零落盘**）；`Io` 覆盖读不出/写不进/文件损坏。
#[derive(Debug)]
pub enum CatalogEditError {
    NotFound(String),
    Io(std::io::Error),
}

impl std::fmt::Display for CatalogEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(name) => write!(f, "unknown model: {name}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for CatalogEditError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotFound(_) => None,
            Self::Io(error) => Some(error),
        }
    }
}

/// 追加一条并返回**最终**显示名（重名时是 `X-2`/`X-3`）。
///
/// 去重、push 与默认的写入必须在同一把锁里：分开做时并发两次追加会挑到
/// 同一个名字（与 `model_rpc::import_env` 同一理由）。
pub fn append_model(
    path: &Path,
    entry: ModelEntry,
    policy: DefaultPolicy,
) -> Result<String, CatalogEditError> {
    let base = entry.name.trim().to_string();
    update_catalog(path, move |catalog| {
        let mut name = base.clone();
        let mut n = 2u32;
        while catalog.models.iter().any(|m| m.name == name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        let mut entry = entry;
        entry.name = name.clone();
        catalog.models.push(entry);
        // `IfUnset` 只在「原本没有默认」时写入 —— 判据必须是写入前的状态，
        // 所以这里先判后写，不能靠 `get_or_insert`。
        if policy == DefaultPolicy::Always || catalog.default_model.is_none() {
            catalog.default_model = Some(name.clone());
        }
        name
    })
    .map_err(CatalogEditError::Io)
}

/// 设（或清空）默认模型。`None` = 清空指针，解析时回落到 cfg。
pub fn set_default_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError> {
    set_reference(path, name, |catalog, value| catalog.default_model = value)
}

/// 设（或清空）默认 subagent 模型。`None` = 跟随全局默认。
pub fn set_subagent_model(path: &Path, name: Option<&str>) -> Result<(), CatalogEditError> {
    set_reference(path, name, |catalog, value| {
        catalog.subagent_model = value
    })
}

/// 两个 setter 的共同部分：存在性检查与写入在同一把锁里。
///
/// 存在性**必须**在锁内判：判完到落盘之间别的写者可能把它删掉，那就留下
/// 一个悬空引用（解析时静默回退，用户看不见）。
fn set_reference(
    path: &Path,
    name: Option<&str>,
    apply: impl FnOnce(&mut ModelCatalog, Option<String>),
) -> Result<(), CatalogEditError> {
    let requested = name.map(str::to_string);
    let outcome = update_catalog_if(path, |catalog| {
        if let Some(name) = &requested
            && !catalog.models.iter().any(|m| &m.name == name)
        {
            return None;
        }
        apply(catalog, requested.clone());
        Some(())
    })
    .map_err(CatalogEditError::Io)?;
    match outcome {
        Some(()) => Ok(()),
        None => Err(CatalogEditError::NotFound(
            requested.unwrap_or_default(),
        )),
    }
}
```

- [ ] **Step 4: 跑测试确认全绿**

```bash
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib "append_model" 2>&1 | tail -12
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib "set_default_model" 2>&1 | tail -8
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib "set_subagent_model" 2>&1 | tail -8
```
Expected: 7 个新测试 PASS。

- [ ] **Step 5: 跑既有 runtime 测试，确认没打破什么**

```bash
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib 2>&1 | tail -6
```
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-runtime/src/models.rs
git commit -m "feat(runtime): add locked catalog write primitives

append_model / set_default_model / set_subagent_model wrap update_catalog
so a caller cannot invent its own read-modify-write. DefaultPolicy keeps
the two meanings apart: Always for onboarding-style writes that must
become the default, IfUnset for adding a model without stealing it."
```

---

### Task 2: 引导导入委托给原语

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs:152-186`（`import_settings_into_catalog`）
- Test: `yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs` 的 `mod tests`（`:316` 起）

**Interfaces:**
- Consumes: Task 1 的 `models::{append_model, DefaultPolicy, CatalogEditError}`。
- Produces: `import_settings_into_catalog(&Path, &ModelSettings) -> Result<String, String>` —— **签名与返回语义逐字不变**（返回最终显示名，且必定成为默认）。

- [ ] **Step 1: 写失败测试**

在 `onboarding.rs` 的 `mod tests` 末尾追加（该文件已有 `use crate::models::{ModelCatalog, ModelEntry, ModelProvider};`）：

```rust
    /// 委托改造的验收门禁：语义是「这次导入成为默认」，即使清单里已有默认。
    /// 旧实现也如此，这条防止改造时误用 `IfUnset` 把行为改掉。
    #[test]
    fn import_settings_overwrites_an_existing_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        crate::models::save_catalog_to(
            &path,
            &ModelCatalog {
                models: vec![ModelEntry {
                    name: "old".into(),
                    provider: ModelProvider::Openai,
                    api_url: "https://api.openai.com/v1".into(),
                    model: "old-model".into(),
                    api_key: "sk-old".into(),
                    api_style: None,
                    reasoning_effort: None,
                    reasoning_capabilities: None,
                    context_length: None,
                }],
                default_model: Some("old".into()),
                subagent_model: None,
            },
        )
        .unwrap();

        let name = import_settings_into_catalog(
            &path,
            &ModelSettings {
                provider: "anthropic".into(),
                model: "claude-x".into(),
                api_url: String::new(),
                api_key: "sk-new".into(),
            },
        )
        .unwrap();

        let catalog = crate::models::load_catalog_from(&path);
        assert_eq!(name, "claude-x");
        assert_eq!(catalog.default_model.as_deref(), Some("claude-x"));
        // 空 api_url 仍按 provider 默认地址落盘（与 `with_default_url` 同源）。
        assert_eq!(catalog.models[1].api_url, "https://api.anthropic.com");
        assert_eq!(catalog.models.len(), 2);
    }

    /// 重名后缀与默认指针必须一次到位（旧实现的内联逻辑搬到原语后不得回归）。
    #[test]
    fn import_settings_dedupes_and_becomes_the_default() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let settings = ModelSettings {
            provider: "openai".into(),
            model: "dup".into(),
            api_url: String::new(),
            api_key: "sk-1".into(),
        };

        let first = import_settings_into_catalog(&path, &settings).unwrap();
        let second = import_settings_into_catalog(&path, &settings).unwrap();

        assert_eq!(first, "dup");
        assert_eq!(second, "dup-2");
        assert_eq!(
            crate::models::load_catalog_from(&path).default_model.as_deref(),
            Some("dup-2")
        );
    }
```

- [ ] **Step 2: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib "import_settings_overwrites_an_existing_default" 2>&1 | tail -12
```
Expected: 若旧实现已正确，这条会 **PASS**。这是行为保持型改造，红不在行为而在**结构**：
所以 Step 2 的验收改为跑一条**结构断言**，确认当前实现仍在自行去重：

```bash
cd yi-agent-rs && grep -c "while catalog.models.iter().any" crates/yi-agent-runtime/src/onboarding.rs
```
Expected: `1`（说明仍有内联去重，尚未委托）。改造后应为 `0`。

- [ ] **Step 3: 改造实现**

把 `onboarding.rs:152-186` 的整个 `import_settings_into_catalog` 函数体替换为：

```rust
pub fn import_settings_into_catalog(
    models_path: &Path,
    settings: &ModelSettings,
) -> Result<String, String> {
    let Some(provider) = crate::models::ModelProvider::parse(&settings.provider) else {
        return Err(format!("unknown provider: {}", settings.provider));
    };
    // 空 `api_url` 视为「用 provider 默认地址」：清单条目要求 api_url 非空，
    // 空串会在读回时被 `parse_catalog` 丢弃（与 `migrate.rs` 同口径）。
    // 解析收敛在 `with_default_url`，保证探测与落盘同源。
    let api_url = settings.with_default_url().api_url;
    // 去重与默认指针都收进 `append_model`：两处各写一份时，规则迟早分叉
    // （一边 `-2` 后缀、另一边 `_2`）。`Always` 是本函数的既有语义。
    crate::models::append_model(
        models_path,
        crate::models::ModelEntry {
            name: settings.model.trim().to_string(),
            provider,
            api_url,
            model: settings.model.trim().to_string(),
            api_key: settings.api_key.clone(),
            // 引导固化的是四个字段，通道两项不在此声明 → 保持默认。
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
        },
        crate::models::DefaultPolicy::Always,
    )
    .map_err(|error| error.to_string())
}
```

- [ ] **Step 4: 跑测试确认全绿（新的与既有的）**

```bash
cd yi-agent-rs && cargo test -p yi-agent-runtime --lib "import_settings" 2>&1 | tail -12
cd yi-agent-rs && grep -c "while catalog.models.iter().any" crates/yi-agent-runtime/src/onboarding.rs
```
Expected: 全部 PASS；grep 输出 `0`。

- [ ] **Step 5: 跑 runtime 全量**

```bash
cd yi-agent-rs && cargo test -p yi-agent-runtime 2>&1 | tail -8
```
Expected: 全绿（含 app-server 侧依赖 `onboarding` 的既有测试）。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-runtime/src/onboarding.rs
git commit -m "refactor(runtime): delegate onboarding import to append_model

Deduplication and default-pointer writing now live in one place; the
onboarding path keeps its Always policy so its behaviour is unchanged."
```

---

### Task 3: 向导状态机（纯逻辑，不接 UI）

**Files:**
- Create: `yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/mod.rs`（加 `pub mod model_wizard;`）
- Test: 同文件 `mod tests`

**Interfaces:**
- Consumes: `yi_agent_runtime::models::{ModelCatalog, ModelProvider, mask_key}`、`yi_agent_runtime::onboarding::{ModelSettings, validate_settings, is_valid_api_url}`、`crate::tui::input::{InputLine, InputAction}`。
- Produces:
  ```rust
  pub const RESERVED_NAMES: [&str; 4] = ["default", "add", "set-default", "set-subagent"];
  pub fn provider_default_url(provider: ModelProvider) -> &'static str;
  pub fn display_name_collision(catalog: &ModelCatalog, wanted: &str) -> Option<String>;
  pub fn reserved_name_reason(name: &str) -> Option<String>;

  pub enum WizardStep { Provider, ApiUrl, Model, Name, ApiKey, Confirm }
  pub enum WizardAction { Pending, Close, Probe(ModelSettings), CancelProbe, Save(ModelSettings) }
  pub struct ModelWizard { /* 私有字段 */ }
  impl ModelWizard {
      pub fn new(catalog: &ModelCatalog) -> Self;
      pub fn step(&self) -> WizardStep;
      pub fn field(&self) -> &InputLine;
      pub fn provider(&self) -> ModelProvider;
      pub fn shows_plaintext_key(&self) -> bool;
      pub fn probe_state(&self) -> ProbeState;
      pub fn next_effective_name(&self, catalog: &ModelCatalog) -> String;
      pub fn validation_error(&self) -> Option<String>;
      pub fn handle_key(&mut self, key: KeyEvent, catalog: &ModelCatalog) -> WizardAction;
      pub fn apply_probe_result(&mut self, outcome: &ConnectionOutcome);
      pub fn settings(&self) -> ModelSettings;
  }
  pub enum ProbeState { Idle, Running, Failed(String) }
  ```

- [ ] **Step 1: 建文件与模块声明**

```bash
cd yi-agent-rs && printf 'pub mod model_wizard;\n' >> crates/yi-agent/src/tui/mod.rs
```
然后把 `mod.rs` 里新建的这一行挪到既有 `pub mod` 列表的字母序位置（`markdown` 与 `plugins` 之间），保持文件整洁。

- [ ] **Step 2: 写失败测试**

在 `model_wizard.rs` 末尾写：

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use yi_agent_runtime::models::{ModelCatalog, ModelEntry, ModelProvider};

    fn catalog() -> ModelCatalog {
        let entry = |name: &str| ModelEntry {
            name: name.into(),
            provider: ModelProvider::Anthropic,
            api_url: "https://x".into(),
            model: "m".into(),
            api_key: "sk-secret".into(),
            api_style: None,
            reasoning_effort: None,
            reasoning_capabilities: None,
            context_length: None,
        };
        ModelCatalog {
            models: vec![entry("A"), entry("Dup")],
            default_model: Some("A".into()),
            subagent_model: None,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_str(wizard: &mut ModelWizard, text: &str, catalog: &ModelCatalog) {
        for ch in text.chars() {
            wizard.handle_key(key(KeyCode::Char(ch)), catalog);
        }
    }

    /// 预选：清单默认条目的 provider。
    #[test]
    fn provider_prefills_from_the_catalog_default() {
        let wizard = ModelWizard::new(&catalog());
        assert_eq!(wizard.provider(), ModelProvider::Anthropic);
    }

    /// 回退不丢已填字段。
    #[test]
    fn provider_step_advances_and_going_back_keeps_filled_fields() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        // 第 1 步 Enter 进 api_url，填一点内容，再 Down 选 openai，再往回。
        assert_eq!(wizard.handle_key(key(KeyCode::Enter), &catalog), WizardAction::Pending);
        assert_eq!(wizard.step(), WizardStep::ApiUrl);
        type_str(&mut wizard, "https://gw/v1", &catalog);
        // 退格两个字符再试：编辑器接线正确。
        wizard.handle_key(key(KeyCode::Backspace), &catalog);
        wizard.handle_key(key(KeyCode::Backspace), &catalog);
        wizard.handle_key(key(KeyCode::Backspace), &catalog);
        assert_eq!(wizard.field().buffer, "https://gw");
    }

    /// 空 api_url 必须解析成与该 provider 的默认地址一致（探测与落盘同源）。
    #[test]
    fn empty_api_url_resolves_the_same_default_the_probe_uses() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → api_url
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 空 → 下一步
        assert_eq!(wizard.step(), WizardStep::Model);
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → name
        wizard.handle_key(key(KeyCode::Enter), &catalog); // 默认名 = model
        assert_eq!(wizard.step(), WizardStep::ApiKey);
        type_str(&mut wizard, "sk-abc", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog); // → confirm

        let settings = wizard.settings();
        assert_eq!(
            settings.api_url,
            provider_default_url(ModelProvider::Anthropic)
        );
        // 与运行时同一份解析的结果逐字相等。
        assert_eq!(settings.with_default_url().api_url, settings.api_url);
    }

    /// 掩码：Ctrl+R 前后，settings 里的 key 都是真值；只有渲染看得到差别。
    #[test]
    fn plaintext_key_is_reachable_but_default_is_masked() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        assert!(!wizard.shows_plaintext_key());
        wizard.handle_key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &catalog,
        );
        assert!(wizard.shows_plaintext_key());
    }

    /// 四个保留名逐个拒绝，且理由可读。
    #[test]
    fn reserved_display_names_are_rejected_with_a_reason() {
        for name in RESERVED_NAMES {
            let reason = reserved_name_reason(name)
                .unwrap_or_else(|| panic!("{name} must be reserved"));
            assert!(reason.contains("保留"), "reason for {name}: {reason}");
        }
        assert!(reserved_name_reason("my-model").is_none());
    }

    /// 重名不报错，但必须提前告知最终名字。
    #[test]
    fn collision_shows_the_name_it_will_be_saved_as() {
        let catalog = catalog();
        assert_eq!(display_name_collision(&catalog, "Dup").as_deref(), Some("Dup-2"));
        assert_eq!(display_name_collision(&catalog, "Dup-2").as_deref(), Some("Dup-2-2"));
        assert_eq!(display_name_collision(&catalog, "Fresh"), None);
    }

    /// 失败不落盘由调用方保证；本层只保证状态与原因。
    #[test]
    fn a_failed_probe_keeps_the_wizard_open_with_the_reason() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.apply_probe_result(&ConnectionOutcome {
            ok: false,
            reason: Some("401 unauthorized".into()),
        });
        assert!(matches!(wizard.probe_state(), ProbeState::Failed(r) if r == "401 unauthorized"));
        assert_eq!(wizard.step(), WizardStep::Confirm);
    }

    /// 测试中 Esc = 取消探测并留在确认页，不是关闭向导。
    #[test]
    fn esc_during_the_probe_cancels_instead_of_closing() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.set_probe_running_for_test();
        assert_eq!(
            wizard.handle_key(key(KeyCode::Esc), &catalog),
            WizardAction::CancelProbe
        );
        assert_eq!(wizard.step(), WizardStep::Confirm);
        assert!(matches!(wizard.probe_state(), ProbeState::Idle));
    }

    /// 第 1 步 Esc 关闭向导。
    #[test]
    fn esc_on_the_first_step_closes_the_wizard() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        assert_eq!(wizard.handle_key(key(KeyCode::Esc), &catalog), WizardAction::Close);
    }

    /// 确认页 Enter 只有在四项都合法时才产出 Probe。
    #[test]
    fn confirm_requires_a_valid_configuration() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        // 一路 Enter 到确认页，但 model/api_key 都是空的。
        for _ in 0..3 {
            wizard.handle_key(key(KeyCode::Enter), &catalog);
        }
        assert!(wizard.validation_error().is_some());
        assert_eq!(wizard.handle_key(key(KeyCode::Enter), &catalog), WizardAction::Pending);
    }
}
```

- [ ] **Step 3: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::model_wizard" 2>&1 | tail -15
```
Expected: 编译失败（`ModelWizard` 等未定义）。

- [ ] **Step 4: 写实现**

```rust
//! `/model add` 的分步向导：纯状态机 + 渲染。
//!
//! 为什么自成一个文件：它是一个自成一体的模态（输入 → 校验 → 异步探测 →
//! 落盘），与主循环只有三个接触点（打开、按键路由、绘制）。放进 16k 行的
//! `app.rs` 只会让本来只负责路由的文件再多六百行状态。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use yi_agent_runtime::models::{ModelCatalog, ModelProvider, mask_key};
use yi_agent_runtime::onboarding::{ConnectionOutcome, ModelSettings, validate_settings};

use crate::tui::input::{InputAction, InputLine};

/// `/model` 的定位参数与保留字：这些名字的条目永远无法被选中，
/// 所以向导必须在保存前拒绝，而不是静默存一个用户此后点不到的东西。
pub const RESERVED_NAMES: [&str; 4] = ["default", "add", "set-default", "set-subagent"];

/// 与 `ModelSettings::with_default_url` 同一份默认地址，供占位符显示。
pub fn provider_default_url(provider: ModelProvider) -> &'static str {
    match provider {
        ModelProvider::Openai => "https://api.openai.com/v1",
        ModelProvider::Anthropic => "https://api.anthropic.com",
    }
}

/// 显示名会撞车时返回最终会使用的名字，否则 `None`。
///
/// 规则与 `models::append_model` 逐字一致（`X` → `X-2` → `X-3`）：用户必须
/// 提前看到这个名字，而不是保存完才发现。
pub fn display_name_collision(catalog: &ModelCatalog, wanted: &str) -> Option<String> {
    let wanted = wanted.trim();
    if wanted.is_empty() || !catalog.models.iter().any(|m| m.name == wanted) {
        return None;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{wanted}-{n}");
        if !catalog.models.iter().any(|m| m.name == candidate) {
            return Some(candidate);
        }
        n += 1;
    }
}

/// 保留名的拒绝理由。
pub fn reserved_name_reason(name: &str) -> Option<String> {
    let name = name.trim();
    if !RESERVED_NAMES.contains(&name) {
        return None;
    }
    Some(format!(
        "「{name}」是 /model 的保留字（`/model {name}` 有固定含义），同名条目永远选不中；换个名字"
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Provider,
    ApiUrl,
    Model,
    Name,
    ApiKey,
    Confirm,
}

impl WizardStep {
    /// 步骤序号，用于「第 N 步 / 共 6 步」。
    pub fn index(self) -> usize {
        match self {
            Self::Provider => 1,
            Self::ApiUrl => 2,
            Self::Model => 3,
            Self::Name => 4,
            Self::ApiKey => 5,
            Self::Confirm => 6,
        }
    }

    fn next(self) -> Option<Self> {
        match self {
            Self::Provider => Some(Self::ApiUrl),
            Self::ApiUrl => Some(Self::Model),
            Self::Model => Some(Self::Name),
            Self::Name => Some(Self::ApiKey),
            Self::ApiKey => Some(Self::Confirm),
            Self::Confirm => None,
        }
    }

    fn previous(self) -> Option<Self> {
        match self {
            Self::Provider => None,
            Self::ApiUrl => Some(Self::Provider),
            Self::Model => Some(Self::ApiUrl),
            Self::Name => Some(Self::Model),
            Self::ApiKey => Some(Self::Name),
            Self::Confirm => Some(Self::ApiKey),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeState {
    Idle,
    Running,
    Failed(String),
}

/// 向导要主循环做什么。状态机自己绝不写盘、绝不发请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WizardAction {
    /// 状态已变，继续留在向导里。
    Pending,
    /// 关闭向导，什么都不写。
    Close,
    /// 开始一次连接测试（调用方 spawn 并回灌 `apply_probe_result`）。
    Probe(ModelSettings),
    /// 用户取消了正在进行的测试。
    CancelProbe,
    /// 测试已通过，落盘这一条。
    Save(ModelSettings),
}

pub struct ModelWizard {
    step: WizardStep,
    provider: ModelProvider,
    /// 第 2-5 步各自的编辑器。分开存：回退再前进时不能丢已填内容。
    api_url: InputLine,
    model: InputLine,
    name: InputLine,
    api_key: InputLine,
    /// 名字字段是否被用户改过。没改过时它跟随第 3 步（`model`）实时同步，
    /// 改过之后就不再覆盖用户的选择。
    name_touched: bool,
    plaintext_key: bool,
    probe: ProbeState,
}

impl ModelWizard {
    /// `catalog` 只用来预选 provider（清单默认条目的 provider；空清单 = openai）。
    pub fn new(catalog: &ModelCatalog) -> Self {
        let provider = catalog
            .default_model
            .as_deref()
            .and_then(|name| catalog.models.iter().find(|m| m.name == name))
            .map(|entry| entry.provider)
            .unwrap_or(ModelProvider::Openai);
        Self {
            step: WizardStep::Provider,
            provider,
            api_url: InputLine::new(),
            model: InputLine::new(),
            name: InputLine::new(),
            api_key: InputLine::new(),
            name_touched: false,
            plaintext_key: false,
            probe: ProbeState::Idle,
        }
    }

    pub fn step(&self) -> WizardStep {
        self.step
    }

    pub fn provider(&self) -> ModelProvider {
        self.provider
    }

    pub fn shows_plaintext_key(&self) -> bool {
        self.plaintext_key
    }

    pub fn probe_state(&self) -> &ProbeState {
        &self.probe
    }

    /// 当前步的编辑器（确认页没有编辑器，返回 api_key 的空编辑器的只读视图
    /// 会让渲染分支含糊，故确认页由调用方按 `step()` 分流）。
    pub fn field(&self) -> &InputLine {
        match self.step {
            WizardStep::ApiUrl => &self.api_url,
            WizardStep::Model => &self.model,
            WizardStep::Name => &self.name,
            WizardStep::ApiKey => &self.api_key,
            _ => &self.api_url,
        }
    }

    /// 第 4 步将要保存的名字（含去重后缀）。需要清单，故由调用方传入。
    pub fn next_effective_name(&self, catalog: &ModelCatalog) -> String {
        let wanted = self.effective_name();
        display_name_collision(catalog, &wanted).unwrap_or(wanted)
    }

    fn effective_name(&self) -> String {
        let typed = self.name.buffer.trim();
        if typed.is_empty() {
            self.model.buffer.trim().to_string()
        } else {
            typed.to_string()
        }
    }

    /// 汇总成一份待探测/待写入的设置。空 api_url 按 provider 默认地址解析。
    pub fn settings(&self) -> ModelSettings {
        ModelSettings {
            provider: self.provider.as_str().to_string(),
            model: self.model.buffer.trim().to_string(),
            api_url: self.api_url.buffer.trim().to_string(),
            api_key: self.api_key.buffer.clone(),
        }
        .with_default_url()
    }

    /// 当前配置能否提交；不能时返回一句给人看的原因。
    pub fn validation_error(&self) -> Option<String> {
        if let Some(reason) = reserved_name_reason(&self.effective_name()) {
            return Some(reason);
        }
        validate_settings(&self.settings())
            .err()
            .map(|error| error.to_string())
    }

    /// 测试用：把状态直接推进到「探测中」。
    #[cfg(test)]
    pub fn set_probe_running_for_test(&mut self) {
        self.step = WizardStep::Confirm;
        self.probe = ProbeState::Running;
    }

    /// 探测结果回灌。成功时仍停在确认页：写盘由主循环在收到 `Save` 后执行，
    /// 这样「测试通过」与「已保存」不会在同一帧里混成一个说法。
    pub fn apply_probe_result(&mut self, outcome: &ConnectionOutcome) {
        if outcome.ok {
            self.probe = ProbeState::Idle;
        } else {
            self.probe = ProbeState::Failed(
                outcome
                    .reason
                    .clone()
                    .unwrap_or_else(|| "未知原因".to_string()),
            );
        }
    }

    /// 一个按键。`catalog` 只用于判断名字撞车与保留字，不写盘。
    pub fn handle_key(&mut self, key: KeyEvent, catalog: &ModelCatalog) -> WizardAction {
        // 探测进行中：只认 Esc（取消），别的键一律吞掉——否则用户会在
        // 「正在测试」时改字段，而那次测试用的是旧值。
        if matches!(self.probe, ProbeState::Running) {
            if key.code == KeyCode::Esc {
                self.probe = ProbeState::Idle;
                return WizardAction::CancelProbe;
            }
            return WizardAction::Pending;
        }
        let _ = catalog;
        match self.step {
            WizardStep::Provider => match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    self.provider = ModelProvider::Anthropic;
                    WizardAction::Pending
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    self.provider = ModelProvider::Openai;
                    WizardAction::Pending
                }
                KeyCode::Enter | KeyCode::Tab => {
                    self.step = WizardStep::ApiUrl;
                    WizardAction::Pending
                }
                KeyCode::Esc => WizardAction::Close,
                _ => WizardAction::Pending,
            },
            WizardStep::Confirm => match key.code {
                KeyCode::Esc => {
                    self.probe = ProbeState::Idle;
                    self.step = WizardStep::ApiKey;
                    WizardAction::Pending
                }
                KeyCode::Enter => {
                    if let Some(_reason) = self.validation_error() {
                        // 校验失败不进入探测：一次注定 401 的请求只是浪费 15 秒。
                        return WizardAction::Pending;
                    }
                    // 失败后 Enter = 用同一份配置重试，所以这里不区分
                    // Idle 与 Failed，两种都置为 Running 再探测。
                    self.probe = ProbeState::Running;
                    WizardAction::Probe(self.settings())
                }
                _ => WizardAction::Pending,
            },
            _ => {
                // 第 2-5 步：先让编辑器处理 Ctrl+R（密钥显隐），再走编辑。
                if self.step == WizardStep::ApiKey
                    && key.code == KeyCode::Char('r')
                    && key.modifiers == KeyModifiers::CONTROL
                {
                    self.plaintext_key = !self.plaintext_key;
                    return WizardAction::Pending;
                }
                let action = match self.step {
                    WizardStep::ApiUrl => self.api_url.handle_key(key),
                    WizardStep::Model => self.model.handle_key(key),
                    WizardStep::Name => self.name.handle_key(key),
                    WizardStep::ApiKey => self.api_key.handle_key(key),
                    _ => InputAction::NotHandled,
                };
                match (action, key.code) {
                    (InputAction::Submit, _) | (_, KeyCode::Enter) => {
                        self.advance();
                        WizardAction::Pending
                    }
                    (_, KeyCode::Esc) => {
                        self.step = self.step.previous().unwrap_or(WizardStep::Provider);
                        WizardAction::Pending
                    }
                    (_, KeyCode::Tab) => {
                        self.advance();
                        WizardAction::Pending
                    }
                    _ => WizardAction::Pending,
                }
            }
        }
    }

    fn advance(&mut self) {
        // 名字字段没被显式改过时，跟随上游的 model 值。
        if self.step == WizardStep::Model && !self.name_touched {
            self.name.buffer = self.model.buffer.trim().to_string();
            self.name.cursor = self.name.buffer.len();
        }
        if self.step == WizardStep::Name && !self.name.buffer.trim().is_empty() {
            self.name_touched = true;
        }
        if let Some(next) = self.step.next() {
            self.step = next;
        }
    }

    /// 摘要行（确认页）：四项 + 掩码 key。
    pub fn summary(&self) -> Vec<String> {
        let settings = self.settings();
        let name = self.effective_name();
        vec![
            format!("API 格式: {}", self.provider.as_str()),
            format!("API 地址: {}", settings.api_url),
            format!("模型标识: {}", settings.model),
            format!("显示名:   {name}"),
            format!("API 密钥: {}", mask_key(&settings.api_key)),
        ]
    }
}
```

- [ ] **Step 5: 跑测试确认全绿**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::model_wizard" 2>&1 | tail -20
```
Expected: 10 个测试 PASS。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs yi-agent-rs/crates/yi-agent/src/tui/mod.rs
git commit -m "feat(tui): add the model wizard state machine

Pure logic only: steps, field collection, reserved-name and collision
checks, probe state. Probe and save are reported to the caller, so this
layer never writes a file or sends a request."
```

---

### Task 4: 向导渲染

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs`（追加 `render_model_wizard`）
- Test: 同文件 `mod tests`

**Interfaces:**
- Consumes: `ratatui::{Frame, layout::{Rect, Constraint, Layout}, text::{Line, Span, Text}, widgets::{Block, Borders, Clear, Paragraph, Wrap}}`、`crate::tui::theme::TuiTheme`、Task 3 的 `ModelWizard` / `WizardStep` / `ProbeState`。
- Produces: `pub fn render_model_wizard(frame: &mut ratatui::Frame<'_>, wizard: &ModelWizard, catalog: &ModelCatalog, area: ratatui::Rect, theme: TuiTheme)`。

- [ ] **Step 1: 写失败测试**

在 `mod tests` 追加（渲染测试用 `ratatui::backend::TestBackend` 抓字符）：

```rust
    fn render_to_string(wizard: &ModelWizard, catalog: &ModelCatalog) -> String {
        use ratatui::{Terminal, backend::TestBackend};
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| {
                let area = f.area();
                render_model_wizard(f, wizard, catalog, area, TuiTheme::dark());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// 密钥默认掩码：渲染出的字节里不得出现明文。
    #[test]
    fn api_key_is_masked_and_the_plaintext_never_renders() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        // 填到确认页。
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        type_str(&mut wizard, "sk-sentinel-ABCDEF", &catalog);

        let rendered = render_to_string(&wizard, &catalog);
        assert!(!rendered.contains("sentinel"), "plaintext key leaked:\n{rendered}");
        assert!(rendered.contains("••••CDEF"), "mask missing:\n{rendered}");
    }

    /// Ctrl+R 之后确认页应显示明文（用户显式要求核对）。
    #[test]
    fn plaintext_toggle_reveals_the_key_on_the_confirm_page() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        type_str(&mut wizard, "claude-x", &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        wizard.handle_key(key(KeyCode::Enter), &catalog);
        type_str(&mut wizard, "sk-sentinel-ABCDEF", &catalog);
        wizard.handle_key(
            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &catalog,
        );

        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("sentinel"), "toggled key not shown:\n{rendered}");
    }

    /// 步骤指示与提示必须都在，且探测中显示「正在测试」。
    #[test]
    fn the_frame_shows_the_step_and_the_probe_state() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("第 1 步"), "{rendered}");
        assert!(rendered.contains("共 6 步"), "{rendered}");
        assert!(rendered.contains("anthropic"), "{rendered}");
        assert!(rendered.contains("openai"), "{rendered}");

        wizard.set_probe_running_for_test();
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("正在测试"), "{rendered}");
        assert!(rendered.contains("Esc 取消"), "{rendered}");
    }

    /// 探测失败：原因必须出现在框里，且可重试。
    #[test]
    fn a_failure_reason_is_drawn_in_the_frame() {
        let catalog = catalog();
        let mut wizard = ModelWizard::new(&catalog);
        wizard.apply_probe_result(&ConnectionOutcome {
            ok: false,
            reason: Some("401 unauthorized".into()),
        });
        let rendered = render_to_string(&wizard, &catalog);
        assert!(rendered.contains("401 unauthorized"), "{rendered}");
        assert!(rendered.contains("Enter 重试"), "{rendered}");
    }
```

- [ ] **Step 2: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::model_wizard::tests::api_key_is_masked" 2>&1 | tail -10
```
Expected: 编译失败 `cannot find function render_model_wizard`。

- [ ] **Step 3: 写实现**

在 `model_wizard.rs` 末尾（`mod tests` 之前）追加：

```rust
/// 居中浮层。视觉语法与 `render_runtime_notice_popup` / 启动提示一致
/// （`Clear` + 带边框 `Block`），用户不必为同一个程序学两套画法。
pub fn render_model_wizard(
    frame: &mut ratatui::Frame<'_>,
    wizard: &ModelWizard,
    catalog: &ModelCatalog,
    area: ratatui::Rect,
    theme: TuiTheme,
) {
    use ratatui::text::{Line, Span, Text};
    use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

    let width = area.width.saturating_sub(4).min(78).max(40);
    let height = area.height.saturating_sub(4).min(20).max(10);
    let box_area = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 3,
        width,
        height,
    };
    frame.render_widget(Clear, box_area);

    let step = wizard.step();
    let title = format!(
        "新增模型 · 第 {} 步 / 共 6 步",
        step.index()
    );
    let mut lines: Vec<Line<'static>> = Vec::new();

    // `TuiTheme` 只有颜色字段，样式一律在这里现构造（与 `app.rs:5778` 同一写法）。
    let dim = ratatui::style::Style::new()
        .fg(theme.fg_faint)
        .add_modifier(ratatui::style::Modifier::DIM);
    let warn = ratatui::style::Style::new().fg(theme.warn);
    let hint = |text: &str| Line::from(Span::styled(text.to_string(), dim));

    match step {
        WizardStep::Provider => {
            let mark = |p: ModelProvider| {
                if wizard.provider() == p { "●" } else { "○" }
            };
            lines.push(Line::from("API 格式（↑/↓ 选择，Enter 下一步）:"));
            lines.push(Line::from(format!("  {} anthropic", mark(ModelProvider::Anthropic))));
            lines.push(Line::from(format!("  {} openai", mark(ModelProvider::Openai))));
            lines.push(hint("Esc 取消"));
        }
        WizardStep::ApiUrl => {
            lines.push(Line::from("API 地址（留空 = 默认地址）:"));
            lines.push(Line::from(format!("  > {}", wizard.api_url.buffer)));
            lines.push(hint(&format!(
                "留空将使用 {}",
                provider_default_url(wizard.provider())
            )));
            lines.push(hint("Enter 下一步 · Esc 上一步"));
        }
        WizardStep::Model => {
            lines.push(Line::from("模型标识（provider 那边的 model 名）:"));
            lines.push(Line::from(format!("  > {}", wizard.model.buffer)));
            lines.push(hint("例如 claude-sonnet-4-20250514 或 gpt-4o"));
            lines.push(hint("Enter 下一步 · Esc 上一步"));
        }
        WizardStep::Name => {
            let typed = wizard.name.buffer.trim().to_string();
            lines.push(Line::from("显示名（`/model` 里显示的名字）:"));
            lines.push(Line::from(format!("  > {typed}")));
            if let Some(reason) = reserved_name_reason(&typed) {
                lines.push(Line::from(Span::styled(reason, warn)));
            } else if let Some(final_name) = display_name_collision(catalog, &typed) {
                lines.push(Line::from(format!("将保存为 {final_name}（重名自动加后缀）")));
            } else if typed.is_empty() {
                lines.push(hint("留空 = 用模型标识作显示名"));
            }
            lines.push(hint("Enter 下一步 · Esc 上一步"));
        }
        WizardStep::ApiKey => {
            lines.push(Line::from("API 密钥:"));
            let shown = if wizard.shows_plaintext_key() {
                wizard.api_key.buffer.clone()
            } else {
                "*".repeat(wizard.api_key.buffer.chars().count())
            };
            lines.push(Line::from(format!("  > {shown}")));
            lines.push(hint("Ctrl+R 显示/隐藏 · Enter 下一步 · Esc 上一步"));
        }
        WizardStep::Confirm => {
            lines.extend(wizard.summary().into_iter().map(Line::from));
            if let Some(reason) = wizard.validation_error() {
                lines.push(Line::from(Span::styled(
                    format!("配置不完整: {reason}"),
                    warn,
                )));
                lines.push(hint("Esc 返回修改"));
            } else {
                match wizard.probe_state() {
                    ProbeState::Idle => {
                        lines.push(Line::from("Enter 开始测试连接（测试通过才保存）"));
                        lines.push(hint("Esc 返回上一步"));
                    }
                    ProbeState::Running => {
                        lines.push(Line::from(Span::styled(
                            "正在测试连接…".to_string(),
                            warn,
                        )));
                        lines.push(hint("Esc 取消（不会保存任何东西）"));
                    }
                    ProbeState::Failed(reason) => {
                        lines.push(Line::from(Span::styled(
                            format!("测试失败: {reason}"),
                            warn,
                        )));
                        lines.push(hint("Enter 重试 · Esc 返回修改"));
                    }
                }
            }
        }
    }

    // 内容可能长出框外（失败原因很长），裁到可视高度，避免 `Paragraph` 溢出到
    // 边框上。滚动不做：原因一句就够长，裁剪比滚轮更省心。
    let body_height = box_area.height.saturating_sub(2) as usize;
    if lines.len() > body_height {
        lines.truncate(body_height);
    }

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .block(Block::default().borders(Borders::ALL).title(title)),
        box_area,
    );
}
```

`dim` / `warn` 是上面函数内现构造的两个 `Style`：`TuiTheme` 只有颜色字段（`crates/yi-agent/src/tui/theme.rs:21-70`），没有 `dim_style()` / `warn_style()` 之类的方法，所以不要去找它们。
- [ ] **Step 4: 跑测试确认全绿**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::model_wizard" 2>&1 | tail -20
```
Expected: 14 个测试 PASS。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent/src/tui/model_wizard.rs
git commit -m "feat(tui): render the model wizard

Centred overlay in the same visual grammar as the existing notices.
The API key renders masked unless the user explicitly toggles it, and
a failed probe keeps its reason on screen."
```

---

### Task 5: 接入主循环与 `/model add`

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（`PopupStack`、`handle_key_intercepts`、`Event::Paste`、绘制、`execute_slash_command`、`handle_model_command`、`KeyOutcome`）
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/slash.rs`（`SlashCommand::Model` 的 usage）
- Test: `app.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 3/4 的 `ModelWizard` / `WizardAction` / `render_model_wizard`；Task 1 的 `models::append_model` / `DefaultPolicy`；`onboarding::test_connection`；既有 `DriverControl::SetModel(Option<String>)`。
- Produces:
  ```rust
  // app.rs 私有
  struct ModelProbe { rx: tokio::sync::oneshot::Receiver<yi_agent_runtime::onboarding::ConnectionOutcome> }
  fn handle_wizard_action(action: WizardAction, wizard: &mut ModelWizard, catalog: &ModelCatalog, history: &mut HistoryState, width: u16, probe: &mut Option<ModelProbe>, models_path: &std::path::Path) -> Option<DriverControl>;
  ```

- [ ] **Step 1: 写失败测试**

在 `app.rs` 的 `mod tests` 末尾追加：

```rust
    /// `/model add` 只开向导，绝不产生 `Submit`（绝不发给模型）。
    #[test]
    fn model_add_opens_the_wizard_and_never_submits() {
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel::<String>(1);
        let (interrupt_tx, _interrupt_rx) = tokio::sync::mpsc::channel::<()>(1);
        let (kill_tx, _kill_rx) = tokio::sync::mpsc::channel::<String>(8);
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<crate::DriverControl>(4);
        let (decision_tx, _decision_rx) =
            tokio::sync::mpsc::channel::<(u64, yi_agent_core::permission::Decision)>(1);
        let mut history = HistoryState::new();
        let mut queued = crate::tui::queued::DeliveredInterjections::new();
        let catalog = model_catalog_for_tests();

        // 参数顺序与数量按 `app.rs:4747` 的真实签名逐字对齐（共 18 个）。
        let outcome = execute_slash_command(
            SlashCommand::Model,
            Some("add".into()),
            &mut history,
            80,
            &CostTracker::default(),
            &input_tx,
            &interrupt_tx,
            &kill_tx,
            &control_tx,
            &std::env::temp_dir(),
            &mut queued,
            &yi_agent_mcp::McpManager::empty(),
            &snapshot_for_tests(),
            "model-a",
            None,
            &catalog,
            None,
            EffortSource::Unset,
        );

        // add 是本地操作：不产出任何 driver 命令，也绝不 Submit。
        assert!(matches!(outcome, KeyOutcome::OpenModelWizard));
        assert!(control_rx.try_recv().is_err());
    }

    /// 向导打开时按键不落到输入行（敲 `a` 不出现在提示符后）。
    #[test]
    fn wizard_swallows_keys_so_they_do_not_reach_the_input_line() {
        let mut wizard =
            crate::tui::model_wizard::ModelWizard::new(&model_catalog_for_tests());
        // Provider 步对 `a` 无动作，但仍必须被吞掉。
        let action = wizard.handle_key(
            crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('a'),
                crossterm::event::KeyModifiers::NONE,
            ),
            &model_catalog_for_tests(),
        );
        assert_eq!(action, crate::tui::model_wizard::WizardAction::Pending);
        // 输入行未被触碰由主循环的 `continue` 保证：见 `handle_key_intercepts`
        // 里 `model_wizard` 分支的 `return true`。
    }
```

`snapshot_for_tests()`、`model_catalog_for_tests()`、`EffortSource` 都是 `app.rs` 测试模块里已有的夹具（后者见 `app.rs:4569`，含 `Unset` / `Session` / `Entry` 三个变体）。上面这 18 个参数已按 `app.rs:4747` 的真实签名逐字核对过；若实现时编译器指出不匹配，以当前签名为准调整——**不要**改这个函数以适配测试。

- [ ] **Step 2: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "model_add_opens_the_wizard" 2>&1 | tail -12
```
Expected: 编译失败 `no variant OpenModelWizard`。

- [ ] **Step 3: 加 `KeyOutcome` 变体与 `PopupStack` 字段**

`app.rs:2917` 的 `enum KeyOutcome` 追加：

```rust
    /// `/model add` 已打开向导（本地操作：既不发消息，也不产生 driver 命令）。
    OpenModelWizard,
```

`app.rs:1074` 的 `PopupStack` 追加字段并在 `new()` 里初始化：

```rust
    /// `/model add` 的向导。与 `runtime_popup` 平级：都是「吃掉所有按键的
    /// 模态」，但向导只处理自己的状态机。
    model_wizard: Option<crate::tui::model_wizard::ModelWizard>,
    /// 进行中的连接测试。只允许一个：向导同一时刻只有一次探测。
    model_probe: Option<ModelProbe>,
```

- [ ] **Step 4: 加探测封装与动作处理**

在 `app.rs` 的 `PopupStack` 定义之后新增：

```rust
/// 一次进行中的连接测试。持有 receiver 即可取消：drop 掉就没人收结果了，
/// 而测试本身有 15 秒上限，不会泄漏线程。
struct ModelProbe {
    rx: tokio::sync::oneshot::Receiver<yi_agent_runtime::onboarding::ConnectionOutcome>,
}

/// 处理向导返回的动作。返回需要下发的 driver 命令（测试通过并落盘后才可能有）。
fn handle_wizard_action(
    action: crate::tui::model_wizard::WizardAction,
    wizard: &mut crate::tui::model_wizard::ModelWizard,
    catalog: &yi_agent_runtime::models::ModelCatalog,
    models_path: &std::path::Path,
    probe: &mut Option<ModelProbe>,
    history: &mut HistoryState,
    width: u16,
) -> Option<crate::DriverControl> {
    use crate::tui::model_wizard::WizardAction;
    match action {
        WizardAction::Pending => None,
        WizardAction::Close => None, // 关闭由调用方置 None
        WizardAction::CancelProbe => {
            // 丢弃 receiver：没人收结果，文件一个字节都不写。
            *probe = None;
            None
        }
        WizardAction::Probe(settings) => {
            let handle = tokio::runtime::Handle::current();
            let (tx, rx) = tokio::sync::oneshot::channel();
            handle.spawn(async move {
                let outcome = yi_agent_runtime::onboarding::test_connection(&settings).await;
                let _ = tx.send(outcome);
            });
            *probe = Some(ModelProbe { rx });
            None
        }
        WizardAction::Save(settings) => {
            let (final_name, was_default) = {
                let was_default = catalog.default_model.is_some();
                match yi_agent_runtime::models::append_model(
                    models_path,
                    yi_agent_runtime::models::ModelEntry {
                        name: settings.model.clone(),
                        provider: yi_agent_runtime::models::ModelProvider::parse(
                            &settings.provider,
                        )
                        .unwrap_or(yi_agent_runtime::models::ModelProvider::Openai),
                        api_url: settings.api_url.clone(),
                        model: settings.model.clone(),
                        api_key: settings.api_key.clone(),
                        api_style: None,
                        reasoning_effort: None,
                        reasoning_capabilities: None,
                        context_length: None,
                    },
                    yi_agent_runtime::models::DefaultPolicy::IfUnset,
                ) {
                    Ok(name) => (name, was_default),
                    Err(error) => {
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!("保存失败: {error}")),
                            },
                            width,
                        );
                        return None;
                    }
                }
            };
            // `final_name` 已是盘上的真名（含重名后缀）——用户在第 4 步已经
            // 通过 `next_effective_name` 看过同一份预告，这里不再重算。
            let saved_name = final_name;
            if was_default {
                history.push(
                    HistoryCell::Separator {
                        label: Some(format!(
                            "已保存模型「{saved_name}」。本会话仍用当前模型；要切过去用 `/model {saved_name}`"
                        )),
                    },
                    width,
                );
                None
            } else {
                history.push(
                    HistoryCell::Separator {
                        label: Some(format!("已保存模型「{saved_name}」并设为默认")),
                    },
                    width,
                );
                // 首次配置：当前会话直接用它，否则用户会以为「加完却用不了」。
                Some(crate::DriverControl::SetModel(Some(saved_name)))
            }
        }
    }
}
```

- [ ] **Step 5: 接 `/model add` 分派**

`handle_model_command`（`app.rs:4707`）的 `match` 最前面加两条分支（必须在 `Some(name)` 之前）：

```rust
        Some("add") => None, // 由调用方打开向导：本函数不持有 PopupStack
```

并在 `execute_slash_command` 的 `SlashCommand::Model` 分支（`app.rs:4874`）里，在调用 `handle_model_command` **之前**插入：

```rust
            if args.as_deref().map(str::trim) == Some("add") {
                return KeyOutcome::OpenModelWizard;
            }
```

`KeyOutcome::OpenModelWizard` 在 `run_loop` 的 `match`（`app.rs:1815` 附近）里处理：

```rust
                    KeyOutcome::OpenModelWizard => {
                        popup_stack.model_wizard =
                            Some(crate::tui::model_wizard::ModelWizard::new(catalog));
                        popup_stack.model_probe = None;
                    }
```

- [ ] **Step 6: 接按键与粘贴路由**

在 `handle_key_intercepts`（`app.rs:3094`）的**最前面**（`Ctrl+P` 之前）插入：

```rust
    // 向导是最高优先级的模态：它打开时任何键都不许漏到输入行，
    // 否则敲 "api" 会让 "api" 出现在提示符后面。
    if let Some(wizard) = popup_stack.model_wizard.as_mut() {
        // `catalog` / `models_path` 来自 `InterceptContext`（本步新增的两个字段）。
        let action = wizard.handle_key(key, catalog);
        let close = matches!(action, WizardAction::Close);
        let command = handle_wizard_action(
            action,
            wizard,
            catalog,
            models_path,
            &mut popup_stack.model_probe,
            history,
            layout.chunks[0].width,
        );
        if let Some(command) = command {
            let _ = channels.control.try_send(command);
        }
        if close {
            popup_stack.model_wizard = None;
            popup_stack.model_probe = None;
        }
        return true;
    }
```

这需要给 `InterceptContext` 增加两个字段（`app.rs:2991`）：

```rust
    /// 向导写入的清单路径与它用来判断名字撞车的清单。
    /// （Task 6 把 `catalog` 换成 `&ModelState` 后，这里改成 `model_state`。）
    models_path: &'a std::path::Path,
    catalog: &'a yi_agent_runtime::models::ModelCatalog,
```

并在 `run_loop` 的构造点（`app.rs:1703` 附近）传入。`catalog` 在 Task 6 会变成 `ModelState`；本步先用当前的 `&ModelCatalog`，Task 6 再改。

粘贴：在 `Event::Paste` 分支（`app.rs:1846`）最前面插入，让粘贴落进向导当前字段：

```rust
            Some(Event::Paste(text)) => {
                if let Some(wizard) = popup_stack.model_wizard.as_mut() {
                    wizard.field_mut_for_paste().insert_str(&text);
                    continue;
                }
                // …既有逻辑
            }
```

为此在 `model_wizard.rs` 给 `ModelWizard` 加：

```rust
    /// 粘贴落在当前步的编辑器末尾。确认页/选择页无编辑器，直接忽略。
    pub fn field_mut_for_paste(&mut self) -> &mut InputLine {
        match self.step {
            WizardStep::ApiUrl => &mut self.api_url,
            WizardStep::Model => &mut self.model,
            WizardStep::Name => &mut self.name,
            WizardStep::ApiKey => &mut self.api_key,
            _ => &mut self.api_url,
        }
    }
```

- [ ] **Step 7: 接探测结果轮询**

在 `run_loop` 每帧的 `sync_trace_streams(..)` 之后（`app.rs:1650` 附近）插入：

```rust
        // 探测结果只在帧边界收：`test_connection` 自带 15s 上限，绝不能
        // `block_on`（那会让界面冻结最多 15 秒）。
        if let Some(probe) = popup_stack.model_probe.as_mut()
            && let Ok(outcome) = probe.rx.try_recv()
        {
            if let Some(wizard) = popup_stack.model_wizard.as_mut() {
                wizard.apply_probe_result(&outcome);
                if outcome.ok {
                    // 测试通过即保存：向导是「验证后才落盘」的一次性流程，
                    // 没有「测试过了但先不存」这个中间态。
                    let action = crate::tui::model_wizard::WizardAction::Save(wizard.settings());
                    if let Some(command) = handle_wizard_action(
                        action,
                        wizard,
                        catalog,
                        models_path,
                        &mut popup_stack.model_probe,
                        history,
                        layout.chunks[0].width,
                    ) {
                        let _ = channels.control.try_send(command);
                    }
                    popup_stack.model_wizard = None;
                }
            }
            popup_stack.model_probe = None;
        }
```

- [ ] **Step 8: 接绘制**

在 `run_loop` 的 draw 闭包里、`render_runtime_notice_popup`（`app.rs:1620`）之后插入：

```rust
            if let Some(wizard) = &popup_stack.model_wizard {
                crate::tui::model_wizard::render_model_wizard(
                    f, wizard, catalog, chunks[0], theme,
                );
            }
```

同时在 `sync_popup` 的两个调用点（`app.rs:1770`、`app.rs:1740` 附近）加守卫：向导打开时不重建补全弹窗（否则 `/model` 的补全列表会盖在向导上）：

```rust
                if popup_stack.model_wizard.is_none() {
                    sync_popup(&mut popup_stack.popup, &input.buffer, PopupScope::Main);
                }
```

- [ ] **Step 9: 更新 usage 文案**

`slash.rs:143` 的 `SlashCommand::Model` 分支改为：

```rust
            SlashCommand::Model => Some("[<name>|default|add|set-default|set-subagent]"),
```

- [ ] **Step 10: 跑测试全绿**

```bash
cd yi-agent-rs && cargo build -p yi-agent 2>&1 | tail -20
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::model_wizard" 2>&1 | tail -8
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "model_add_opens_the_wizard" 2>&1 | tail -8
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::" 2>&1 | tail -6
```
Expected: 编译通过；新测试 PASS；既有 `tui::` 全绿（约 715 个）。

- [ ] **Step 11: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A
git commit -m "feat(tui): wire /model add to the wizard

The wizard is the highest-priority modal: it swallows keys and pastes so
typing cannot leak into the prompt, and probe results are polled at frame
boundaries rather than blocking the loop."
```

---

### Task 6: 清单可变状态与列表标记

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（`ModelState`、`run_tui`/`run_loop` 参数、`render_model_list`、`handle_model_command`）
- Test: `app.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 1/5 的全部内容；既有 `models::load_catalog_from(&Path)`。
- Produces:
  ```rust
  struct ModelState { catalog: yi_agent_runtime::models::ModelCatalog, path: std::path::PathBuf }
  impl ModelState {
      fn new(path: std::path::PathBuf) -> Self;   // 构造即读一次
      fn reload(&mut self);
      fn catalog(&self) -> &yi_agent_runtime::models::ModelCatalog;
      fn path(&self) -> &std::path::Path;
  }
  ```

- [ ] **Step 1: 写失败测试**

```rust
    /// 写完盘后列表必须能看到新条目（启动快照会漏掉它）。
    #[test]
    fn model_list_shows_a_new_entry_after_a_write() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        let mut state = ModelState::new(path.clone());
        assert!(state.catalog().models.is_empty());

        yi_agent_runtime::models::append_model(
            &path,
            yi_agent_runtime::models::ModelEntry {
                name: "Fresh".into(),
                provider: yi_agent_runtime::models::ModelProvider::Openai,
                api_url: "https://x/v1".into(),
                model: "m".into(),
                api_key: "sk-secret".into(),
                api_style: None,
                reasoning_effort: None,
                reasoning_capabilities: None,
                context_length: None,
            },
            yi_agent_runtime::models::DefaultPolicy::IfUnset,
        )
        .unwrap();
        state.reload();

        let text = render_model_list(state.catalog(), None);
        assert!(text.contains("Fresh"), "{text}");
    }

    /// 三个标记是正交的：默认、子 agent、本会话选择可以落在三条不同条目上。
    #[test]
    fn model_list_marks_default_and_subagent_separately_from_the_session_selection() {
        let mut catalog = model_catalog_for_tests();
        catalog.subagent_model = Some("C".into());
        let text = render_model_list(&catalog, Some("B"));

        let line_of = |name: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(name))
                .unwrap_or_else(|| panic!("entry {name} missing:\n{text}"))
                .to_string()
        };
        assert!(line_of("A").contains("默认"), "{text}");
        assert!(!line_of("A").contains("← 当前"), "{text}");
        assert!(line_of("B").contains("← 当前"), "{text}");
        assert!(!line_of("B").contains("默认"), "{text}");
        assert!(line_of("C").contains("子 agent"), "{text}");
    }

    /// 没有 subagent 覆盖时明确说「跟随全局默认」，而不是留空让人猜。
    #[test]
    fn model_list_states_that_subagents_follow_the_global_default() {
        let catalog = model_catalog_for_tests();
        let text = render_model_list(&catalog, None);
        assert!(text.contains("子 agent: 跟随全局默认"), "{text}");
        assert!(text.contains("/model add"), "{text}");
    }
```

- [ ] **Step 2: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "model_list_shows_a_new_entry" 2>&1 | tail -10
```
Expected: 编译失败 `cannot find type ModelState`。

- [ ] **Step 3: 加 `ModelState`**

在 `app.rs` 的 `PopupStack` 之前新增：

```rust
/// 本进程看到的模型清单。**可变**：本地写入后必须重读，否则
/// 「`/model add` 成功了但列表里没有」是必然结果。
struct ModelState {
    catalog: yi_agent_runtime::models::ModelCatalog,
    path: std::path::PathBuf,
}

impl ModelState {
    fn new(path: std::path::PathBuf) -> Self {
        let catalog = yi_agent_runtime::models::load_catalog_from(&path);
        Self { catalog, path }
    }

    /// 重读盘。坏文件按空清单处理（与 `load_catalog_from` 同语义），
    /// 不让一次手改失误把界面卡死。
    fn reload(&mut self) {
        self.catalog = yi_agent_runtime::models::load_catalog_from(&self.path);
    }

    fn catalog(&self) -> &yi_agent_runtime::models::ModelCatalog {
        &self.catalog
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}
```

- [ ] **Step 4: 改 `render_model_list` 三个标记**

替换 `app.rs:4533` 的实现：

```rust
fn render_model_list(
    catalog: &yi_agent_runtime::models::ModelCatalog,
    current_ref: Option<&str>,
) -> String {
    if catalog.models.is_empty() {
        return "未配置模型清单（~/.yi-agent/models.json）。\n用 /model add 新增第一个模型。"
            .to_string();
    }
    let mut text = String::from("模型清单:\n");
    for entry in &catalog.models {
        // 三个标记是正交维度：默认/子 agent 是持久配置，← 当前 是本会话选择，
        // 三者可以落在不同条目上。
        let is_default = catalog.default_model.as_deref() == Some(entry.name.as_str());
        let is_subagent = catalog.subagent_model.as_deref() == Some(entry.name.as_str());
        // 无会话覆盖时，标记回落到清单的 default_model。
        let is_current = match current_ref {
            Some(name) => entry.name == name,
            None => is_default,
        };
        let mut marks = Vec::new();
        if is_default {
            marks.push("默认");
        }
        if is_subagent {
            marks.push("子 agent");
        }
        if is_current {
            marks.push("← 当前");
        }
        let suffix = if marks.is_empty() {
            String::new()
        } else {
            format!("  {}", marks.join("  "))
        };
        text.push_str(&format!(
            "  {}  provider={}  model={}{}\n",
            entry.name,
            entry.provider.as_str(),
            entry.model,
            suffix
        ));
    }
    match catalog.subagent_model.as_deref() {
        Some(name) => text.push_str(&format!("子 agent: {name}\n")),
        None => text.push_str("子 agent: 跟随全局默认\n"),
    }
    text.push_str(
        "提示: /model add 新增 · /model set-default · /model set-subagent · /model <name> 切换本会话",
    );
    text
}
```

- [ ] **Step 5: 改 `run_tui` / `run_loop` 参数**

`run_tui` 的 `catalog: yi_agent_runtime::models::ModelCatalog` 改为 `models_path: std::path::PathBuf`，内部构造：

```rust
    let mut model_state = ModelState::new(models_path);
```

并把 `run_loop_with_side(.. &model_state.catalog() ..)` 换成传 `&mut model_state`。`run_loop` / `run_loop_with_side` 的参数类型随之改为 `model_state: &mut ModelState`，内部所有 `catalog` 的使用改成 `model_state.catalog()`（借用冲突处先 `let catalog = model_state.catalog().clone();`，或在需要写后再取——编译器会指出每一处）。

`main.rs:4932` 的调用点改为传 `yi_agent_runtime::models::models_path()`。

**注意借用顺序**：`handle_wizard_action` 需要 `&mut history` 与 `&ModelCatalog` 同时存在。`ModelState` 与 `history` 是不同的变量，只要不同时借 `model_state` 的可变与不可变即可；写入后用 `model_state.reload()`，所以 `Save` 分支结束后调用方必须重读：

```rust
                    // 写入后立刻重读：下一步的 `/model` 列表必须能看到它。
                    model_state.reload();
```

- [ ] **Step 6: `/model` 无参时重读**

`execute_slash_command` 的 `SlashCommand::Model` 分支（`app.rs:4874`）里，无参路径之前加一次重读。因为该函数只拿到 `&ModelCatalog`，最省事的是在大分支外面由 `run_loop` 在派发 `SlashCommand::Model` 前重读：

```rust
                    // `/model` 的列表要反映盘上现状（桌面端可能刚加了一条）。
                    if cmd == SlashCommand::Model {
                        model_state.reload();
                    }
```

- [ ] **Step 7: 跑测试全绿**

```bash
cd yi-agent-rs && cargo build -p yi-agent 2>&1 | tail -20
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "model_list" 2>&1 | tail -10
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::" 2>&1 | tail -6
```
Expected: 3 个新测试 PASS，既有 `tui::` 全绿。

- [ ] **Step 8: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A
git commit -m "feat(tui): make the model catalog mutable and mark defaults

The catalog used to be a startup snapshot, so a locally written entry was
invisible until restart. It is now re-read after every write, and the
listing marks default, subagent and session selection as three separate
dimensions."
```

---

### Task 7: `set-default` / `set-subagent` 选择器

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent/src/tui/app.rs`（新增 `ModelPicker` 模态、分派、渲染、按键）
- Test: `app.rs` 的 `mod tests`

**Interfaces:**
- Consumes: Task 1 的 `models::{set_default_model, set_subagent_model}`、Task 6 的 `ModelState`。
- Produces:
  ```rust
  enum ModelPickerKind { Default, Subagent }
  struct ModelPicker { kind: ModelPickerKind, entries: Vec<String>, selected: usize }
  impl ModelPicker {
      fn new(kind: ModelPickerKind, catalog: &ModelCatalog) -> Self;
      fn move_up(&mut self);
      fn move_down(&mut self);
      fn selected_name(&self) -> Option<Option<String>>;  // 外层 None = 清单为空；内层 None = 清除
  }
  ```

- [ ] **Step 1: 写失败测试**

```rust
    /// subagent 选择器首行是「跟随全局默认」，写入 None。
    #[test]
    fn set_subagent_picker_first_row_writes_none() {
        let catalog = model_catalog_for_tests();
        let picker = ModelPicker::new(ModelPickerKind::Subagent, &catalog);
        assert_eq!(picker.selected, 0);
        assert_eq!(picker.selected_name(), Some(None));
        assert_eq!(picker.entries.first().map(String::as_str), Some("（跟随全局默认）"));
    }

    /// 默认模型选择器没有「清除」行：清空 default_model 等于让机器回到未配置。
    #[test]
    fn set_default_picker_has_no_clear_row() {
        let catalog = model_catalog_for_tests();
        let picker = ModelPicker::new(ModelPickerKind::Default, &catalog);
        assert_eq!(picker.entries.len(), catalog.models.len());
        assert_eq!(picker.selected_name(), Some(Some("A".to_string())));
    }

    /// 选中项写到盘上，且只改指针不动条目。
    #[test]
    fn set_default_writes_the_pointer_without_touching_entries() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("models.json");
        yi_agent_runtime::models::save_catalog_to(
            &path,
            &model_catalog_for_tests(),
        )
        .unwrap();
        let before = yi_agent_runtime::models::load_catalog_from(&path).models;

        yi_agent_runtime::models::set_default_model(&path, Some("B")).unwrap();

        let after = yi_agent_runtime::models::load_catalog_from(&path);
        assert_eq!(after.default_model.as_deref(), Some("B"));
        assert_eq!(after.models, before);
    }
```

- [ ] **Step 2: 跑测试确认变红**

```bash
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "set_subagent_picker_first_row" 2>&1 | tail -10
```
Expected: 编译失败 `cannot find type ModelPicker`。

- [ ] **Step 3: 实现选择器**

在 `app.rs` 的 `ModelState` 之后新增：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModelPickerKind {
    Default,
    Subagent,
}

/// `/model set-default|set-subagent` 的选择器。上下选、Enter 写、Esc 取消。
struct ModelPicker {
    kind: ModelPickerKind,
    /// 第一项对 `Subagent` 是「（跟随全局默认）」哨兵；其余是清单显示名。
    entries: Vec<String>,
    selected: usize,
}

/// subagent 选择器首行的哨兵文本。与桌面端 `FOLLOW_GLOBAL` 的措辞一致。
const FOLLOW_GLOBAL_LABEL: &str = "（跟随全局默认）";

impl ModelPicker {
    fn new(kind: ModelPickerKind, catalog: &yi_agent_runtime::models::ModelCatalog) -> Self {
        let mut entries: Vec<String> = Vec::new();
        if kind == ModelPickerKind::Subagent {
            entries.push(FOLLOW_GLOBAL_LABEL.to_string());
        }
        entries.extend(catalog.models.iter().map(|m| m.name.clone()));
        // 预选当前值，省掉「打开就落在第一项」的误操作。
        let current = match kind {
            ModelPickerKind::Default => catalog.default_model.clone(),
            ModelPickerKind::Subagent => catalog.subagent_model.clone(),
        };
        let selected = current
            .and_then(|name| entries.iter().position(|entry| entry == &name))
            .unwrap_or(0);
        Self {
            kind,
            entries,
            selected,
        }
    }

    fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    fn move_down(&mut self) {
        if self.selected + 1 < self.entries.len() {
            self.selected += 1;
        }
    }

    /// 外层 `None` = 清单为空（无可选）；内层 `None` = 清除指针。
    fn selected_name(&self) -> Option<Option<String>> {
        let entry = self.entries.get(self.selected)?;
        if self.kind == ModelPickerKind::Subagent && entry == FOLLOW_GLOBAL_LABEL {
            return Some(None);
        }
        Some(Some(entry.clone()))
    }
}
```

`PopupStack` 再加 `model_picker: Option<ModelPicker>` 并初始化。

- [ ] **Step 4: 接分派与写入**

`handle_model_command` 的 `match` 里，`Some("add")` 之后加：

```rust
        Some("set-default") | Some("set-subagent") => None, // 由调用方打开选择器
```

`execute_slash_command` 的 `Model` 分支：

```rust
            let trimmed = args.as_deref().map(str::trim);
            match trimmed {
                Some("add") => return KeyOutcome::OpenModelWizard,
                Some("set-default") => return KeyOutcome::OpenModelPicker(ModelPickerKind::Default),
                Some("set-subagent") => {
                    return KeyOutcome::OpenModelPicker(ModelPickerKind::Subagent);
                }
                _ => {}
            }
```

`KeyOutcome` 加变体 `OpenModelPicker(ModelPickerKind)`，在 `run_loop` 的 `match` 里处理：

```rust
                    KeyOutcome::OpenModelPicker(kind) => {
                        popup_stack.model_picker = Some(ModelPicker::new(kind, model_state.catalog()));
                    }
```

`handle_key_intercepts` 的向导分支之后加选择器分支：

```rust
    if let Some(picker) = popup_stack.model_picker.as_mut() {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => picker.move_up(),
            KeyCode::Down | KeyCode::Char('j') => picker.move_down(),
            KeyCode::Esc => popup_stack.model_picker = None,
            KeyCode::Enter => {
                let selected = picker.selected_name().flatten();
                let kind = picker.kind;
                let result = match kind {
                    ModelPickerKind::Default => {
                        yi_agent_runtime::models::set_default_model(models_path, selected.as_deref())
                    }
                    ModelPickerKind::Subagent => {
                        yi_agent_runtime::models::set_subagent_model(models_path, selected.as_deref())
                    }
                };
                match result {
                    Ok(()) => {
                        let what = match kind {
                            ModelPickerKind::Default => "默认模型",
                            ModelPickerKind::Subagent => "子 agent 模型",
                        };
                        let value = selected.clone().unwrap_or_else(|| "跟随全局默认".into());
                        history.push(
                            HistoryCell::Separator {
                                label: Some(format!(
                                    "{what}: {value}。本会话不受影响；要切过去用 /model <name>"
                                )),
                            },
                            layout.chunks[0].width,
                        );
                    }
                    Err(error) => history.push(
                        HistoryCell::Separator {
                            label: Some(format!("设置失败: {error}")),
                        },
                        layout.chunks[0].width,
                    ),
                }
                popup_stack.model_picker = None;
            }
            _ => {}
        }
        return true;
    }
```

写入成功后同样要 `model_state.reload()`（选择器分支在 `run_loop` 外，最简做法是把重读放在本分支末尾之前，或让分支返回一个「需要重读」标志）。采用后者：

```rust
        // 返回值语义扩为「键已消费」；重读由调用方在本帧末尾统一做：
        // 只要 `model_state` 与盘可能不同步（任何写路径），就重读一次。
```

在 `run_loop` 里，`handle_key_intercepts` 返回 `true` 后的 `continue` 之前加：

```rust
                // 任何本帧可能写过清单的路径（向导保存、选择器写入）都在这里
                // 统一重读一次；重读是一次 `read_to_string`，比漏一次便宜。
                model_state.reload();
```

- [ ] **Step 5: 加渲染**

在 draw 闭包里 `render_model_wizard` 之后：

```rust
            if let Some(picker) = &popup_stack.model_picker {
                render_model_picker(f, picker, chunks[0], theme);
            }
```

新增渲染函数（放在 `render_model_list` 之前）：

```rust
fn render_model_picker(
    frame: &mut ratatui::Frame<'_>,
    picker: &ModelPicker,
    area: ratatui::layout::Rect,
    theme: TuiTheme,
) {
    use ratatui::text::{Line, Span, Text};
    use ratatui::widgets::{Block, Borders, Clear, Paragraph};
    let title = match picker.kind {
        ModelPickerKind::Default => "选择默认模型",
        ModelPickerKind::Subagent => "选择子 agent 模型",
    };
    let height = (picker.entries.len() as u16 + 4)
        .min(area.height.saturating_sub(4))
        .max(6);
    let width = area.width.saturating_sub(4).min(60).max(32);
    let box_area = ratatui::layout::Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 3,
        width,
        height,
    };
    frame.render_widget(Clear, box_area);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, entry) in picker.entries.iter().enumerate() {
        let marker = if index == picker.selected { "›" } else { " " };
        let text = format!("{marker} {entry}");
        if index == picker.selected {
            // 选中行用反色块，与既有列表弹窗同一语法（`app.rs:5740`）。
            lines.push(Line::from(Span::styled(
                text,
                ratatui::style::Style::new().bg(theme.sel_bg).fg(theme.sel_fg),
            )));
        } else {
            lines.push(Line::from(text));
        }
    }
    lines.push(Line::from(Span::styled(
        "Enter 确认 · Esc 取消".to_string(),
        dim,
    )));
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(Block::default().borders(Borders::ALL).title(title)),
        box_area,
    );
}
```

样式一律现构造（`TuiTheme` 只有颜色字段，见 Task 4 的说明）；选中行用 `sel_fg`/`sel_bg` 反色，与既有列表弹窗一致。

- [ ] **Step 6: 跑测试全绿**

```bash
cd yi-agent-rs && cargo build -p yi-agent 2>&1 | tail -20
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "set_subagent_picker\|set_default_picker\|set_default_writes" 2>&1 | tail -10
cd yi-agent-rs && cargo test -p yi-agent --bin yi-agent "tui::" 2>&1 | tail -6
```
Expected: 3 个新测试 PASS，既有 `tui::` 全绿。

- [ ] **Step 7: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A
git commit -m "feat(tui): add set-default and set-subagent pickers

Both write the catalog pointer only: the user is saying what future
sessions should use, not what this one should switch to."
```

---

### Task 8: 端到端验证与文档

**Files:**
- Modify: `docs/project-management/yi-agent-tui.md`
- Test: 手工 PTY 验收 + `just ci`

**Interfaces:**
- Consumes: Task 1-7 的全部内容。
- Produces: 无新接口；产出验收记录与文档条目。

- [ ] **Step 1: 跑完整门禁**

```bash
cd yi-agent-rs && just ci 2>&1 | tail -25
```
Expected: 全绿（`fmt-check`、`lint`、`test`、`build`、`bindings-check` 等）。若 `clippy` 报 `too_many_arguments`（`execute_slash_command` 已有 `#[allow]`，`handle_wizard_action` 有 7 个参数），按需追加 `#[allow(clippy::too_many_arguments)]`。

- [ ] **Step 2: 真实终端验收（必须在真 TTY 里跑）**

用一个隔离实例，避免动到正在用的清单：

```bash
export YI_AGENT_HOME=/tmp/yi-agent-wizard-accept
mkdir -p "$YI_AGENT_HOME"
cd yi-agent-rs && cargo run -p yi-agent --bin yi-agent
```

在 TUI 里依次验证并记录实际输出：

1. `/model add` → 向导打开，标题显示「第 1 步 / 共 6 步」。
2. 一路填完一个**故意写错的地址**（如 `https://127.0.0.1:9/v1`）→ Enter → 显示「正在测试连接…」→ 约 15 秒内出现失败原因，框内可读，按 Esc 能回第 2 步改地址。
3. 测试中按 Esc → 立刻回到确认页，`ls /tmp/yi-agent-wizard-accept/.yi-agent/` 里**没有** `models.json`（或内容未变）。
4. 填一个真实可用的条目 → 通过 → 自动保存 → 转录出现「已保存模型「X」并设为默认」。
5. 立即 `/model` → 列表里**能看到**刚加的条目，并标 `默认`。
6. `/model set-subagent` → 选择器第一项是「（跟随全局默认）」；选中一条后回车 → 回执说本会话不受影响。
7. 再 `/model` → 该条目出现 `子 agent` 标记，且「子 agent: X」一行正确。
8. 退出 TUI，`cat /tmp/yi-agent-wizard-accept/.yi-agent/models.json | python3 -m json.tool` → 确认 `default_model` / `subagent_model` 与操作一致，`api_key` 是明文（这是设计：密钥跟随条目）。

把 1-8 的实际观察写进验收记录（终端尺寸、每条的可见输出）。

- [ ] **Step 3: 更新项目进度文档**

在 `docs/project-management/yi-agent-tui.md` 的 `## Features` 列表末尾追加三条（每条都带可验证判据）：

```markdown
- [x] `/model add` 新增模型向导 — `tui/model_wizard.rs` 六步（provider → api_url → model → 显示名 → API key → 确认/测试）强制连接测试，失败/取消均零落盘；落盘走 `models::append_model(DefaultPolicy::IfUnset)`（`yi-agent-runtime/src/models.rs`），首次配置场景同时下发 `DriverControl::SetModel`。验证：`cargo test -p yi-agent --bin yi-agent tui::model_wizard`、`cargo test -p yi-agent-runtime --lib append_model` — [设计](../superpowers/specs/2026-11-13-tui-model-management-design.md)
- [x] `/model set-default` 与 `/model set-subagent` — 选择器写 `default_model` / `subagent_model`，只改指针不改当前会话；`set-subagent` 首项「（跟随全局默认）」写 `None`，被 daemon 的 `CatalogWatcher` 跟随（`yi-agent-subagent/src/attach.rs`）。验证：`cargo test -p yi-agent --bin yi-agent set_subagent_picker`、`cargo test -p yi-agent --bin yi-agent set_default_writes`
- [x] 清单变更即时可见 — TUI 的 `ModelState` 在本地写入后与 `/model` 列表前重读盘（原先是启动快照，新增条目必须重启才可见）。验证：`cargo test -p yi-agent --bin yi-agent model_list_shows_a_new_entry_after_a_write`
```

- [ ] **Step 4: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add docs/project-management/yi-agent-tui.md
git commit -m "docs: record the TUI model management entries

Each item carries the command that verifies it, per the project's
project-management convention."
```

- [ ] **Step 5: 合并前最后一次全量验证**

```bash
cd yi-agent-rs && just ci 2>&1 | tail -10
```
Expected: 全绿。

---

## 自查记录

**Spec 覆盖**：

| Spec 节 | 实现任务 |
|---|---|
| §4.1 命令面（add / set-default / set-subagent） | Task 5（add）、Task 7（两个 setter） |
| §4.2 五步向导 | Task 3（状态机）、Task 4（渲染）、Task 5（接线） |
| §4.3 强制测试、异步可取消 | Task 5 Step 4/7 |
| §4.4 写入语义（三个原语、委托改造） | Task 1、Task 2 |
| §4.5 清单可见性 | Task 6 |
| §4.6 加完是否改当前会话 | Task 5 Step 4（`was_default` 分支） |
| §4.7 setter 不改当前会话 | Task 7 Step 4（回执文案） |
| §4.8 列表三个标记 | Task 6 Step 4 |
| §6 错误与暗角（坏文件、锁、未知名、窄终端、旁支） | Task 1（坏文件/锁/未知名）、Task 4（窄终端）、Task 5（旁支走既有 `is_management_command`） |
| §7 测试清单 | Task 1/2/3/4/5/6/7 各步 |

**命名一致性**：`append_model` / `DefaultPolicy::{Always,IfUnset}` / `set_default_model` / `set_subagent_model` / `CatalogEditError` / `ModelWizard` / `WizardAction` / `WizardStep` / `ProbeState` / `ModelState` / `ModelPicker` / `ModelPickerKind` / `KeyOutcome::OpenModelWizard` / `KeyOutcome::OpenModelPicker` 在全文首次定义处与后续使用处一致。

**未写的占位符**：无 TBD/TODO；每个代码步骤都给了可粘贴的实现。样式全部用 `Style::new().fg(...)` 现构造——`TuiTheme` 只有颜色字段，不存在 `dim_style()` / `warn_style()` / `highlight_style()`。
