# 看板按项目显式添加 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把看板从「全局开关一开、所有已登记项目都有」改成「用户右键逐个项目添加，只为该项目起后台进程」，并修掉「打开项目看板后点会话切不走」。

**Architecture:** 新增 `<项目>/.yi-agent/superpowers-kanban/added.json` 作为「这个项目装过看板」的唯一权威事实，只由显式添加/移除写入。添加时只给该项目部署监督清单，移除时删清单停进程但保留数据。删除 `flags/set` 里「遍历所有项目部署清单」的路径。界面上删除会话页折叠栏，把切换会话关闭看板的职责收进 `selectThread` 这个唯一入口。

**Tech Stack:** Rust（`yi-agent-app-server` RPC 层、`yi-agent-kanban-core`、`yi-agent-kanban-runner`、`yi-agent-supervisors`）；TypeScript + React + vitest（`desktop/`）。

## Global Constraints

- 设计依据：`docs/superpowers/specs/2026-11-26-kanban-per-project-add-design.md`，任何与本计划冲突之处以 spec 为准。
- **绝不删数据**：移除只看板不删 `board.json` / `inbox/` / 卡片。
- **绝不为未添加项目写清单**：这是本需求的核心不变量，每个相关任务都要有断言钉住它。
- 新 RPC 只在 `build_kind == "dev"` 存在；stable 构建返回 `-32601`。
- 读方法（`kanban/installed`）用 `Scope::Observe`；写方法（`kanban/add`、`kanban/remove`）用 `Scope::Control`。
- `added.json` 与既有 `.yi-agent/` 内容一样被 gitignore（`.gitignore:52` 的 `.yi-agent/*`），不需要改 gitignore。
- Rust 提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all`。
- 前端文案用中文，与现有界面一致。
- 不改看板业务逻辑（派发、租约、合并、限流、卡片状态机）。
- 不动移动端布局与 Relay 行为。

## File Structure

**新建**

| 文件 | 职责 |
|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/kanban_install.rs` | 「已添加」事实的读写：`added.json` 的路径、读、写、删、判定。纯文件操作，不认识进程也不认识 RPC。 |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban_install.rs`（可选，若 `rpc/kanban.rs` 超 250 行则拆） | 三个新方法的 RPC 臂。 |

**修改**

| 文件 | 改动 |
|---|---|
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs` | 新增三个方法臂；`handle` 里按 `client_scope` 做写方法门禁。 |
| `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs` | 删除 `deploy_for_switch_in_projects` 的调用与函数本体（连同其测试）。 |
| `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs` | 新增 `remove_supervisor_manifest`。 |
| `desktop/src/App.tsx` | 入口改造、`selectThread` 关看板、删除 `KanbanPanel` 渲染、新增 `kanbanInstalled` 状态与三个动作。 |
| `desktop/src/components/ThreadSidebar.tsx` | 右键菜单按状态分项；常驻行按「已添加」门控。 |
| `desktop/src/hooks/useKanbanBoard.ts` | 去掉 `expanded`/`toggle`，改为 enabled 即定时重读。 |
| `desktop/src/components/ProjectKanban.tsx` | 适配 hook 的新返回形状。 |

**删除**

| 文件 | 原因 |
|---|---|
| `desktop/src/components/KanbanPanel.tsx` | 会话页折叠栏，与需求冲突。 |
| `desktop/src/components/KanbanPanel.test.tsx` | 同上。 |

---

### Task 1: 「已添加」事实的读写

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_install.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`（注册模块，若模块列表在此）
- Test: 同文件内 `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: `yi_agent_supervisors::supervisor::Layout::for_workdir(root)` 的 `state_dir(name)`（`state_dir("superpowers-kanban")` → `<root>/.yi-agent/superpowers-kanban`）。
- Produces:
  - `pub(crate) fn added_path(project: &Path) -> PathBuf`
  - `pub(crate) fn is_added(project: &Path) -> bool`
  - `pub(crate) fn mark_added(project: &Path, switch_at_add: bool) -> Result<(), String>`
  - `pub(crate) fn unmark_added(project: &Path) -> Result<(), String>`
  - `pub(crate) fn installed_among(projects: &[PathBuf]) -> Vec<String>`

- [ ] **Step 1: 写失败测试**

在 `kanban_install.rs` 末尾写：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_project_is_not_added() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_added(dir.path()));
        assert!(!added_path(dir.path()).exists());
    }

    #[test]
    fn marking_creates_the_record_and_only_that_project() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        mark_added(&a, true).unwrap();

        assert!(is_added(&a));
        // 核心不变量：另一个项目一个字节都不该被创建。
        assert!(!is_added(&b));
        assert!(!b.join(".yi-agent").exists());
    }

    #[test]
    fn the_record_carries_the_switch_state_for_diagnosis() {
        let dir = tempfile::tempdir().unwrap();
        mark_added(dir.path(), false).unwrap();
        let text = std::fs::read_to_string(added_path(dir.path())).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["switch_at_add"], false);
        assert!(value["added_at"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn unmarking_removes_the_record_but_keeps_board_data() {
        let dir = tempfile::tempdir().unwrap();
        mark_added(dir.path(), true).unwrap();
        let board = added_path(dir.path()).parent().unwrap().join("board.json");
        std::fs::write(&board, r#"{"cards":[],"next_order":0}"#).unwrap();

        unmark_added(dir.path()).unwrap();

        assert!(!is_added(dir.path()));
        // 数据必须原地保留——移除只停服务。
        assert!(board.exists());
    }

    #[test]
    fn unmarking_a_project_that_was_never_added_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(unmark_added(dir.path()).is_ok());
    }

    #[test]
    fn installed_among_reports_only_projects_with_the_record() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        mark_added(&a, true).unwrap();

        let got = installed_among(&[a.clone(), b.clone()]);
        assert_eq!(got, vec![a.to_string_lossy().to_string()]);
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_install`
Expected: 编译失败，`cannot find function is_added` 等。

- [ ] **Step 3: 写实现**

```rust
//! 「这个项目装过看板」的权威事实。
//!
//! 存成 `<project>/.yi-agent/superpowers-kanban/added.json`，判据只是**文件在不在**。
//!
//! # 为什么不复用监督清单
//!
//! 清单是「怎么启动进程」的技术配置：随二进制升级被 `refresh` 重写、随开关拨动
//! 被删/写、随 `.yi-agent/supervisors/` 被清理而消失。若把「用户装过看板」也放在
//! 清单里，清单丢失时用户的看板就凭空消失——那正是这次要消灭的行为。
//!
//! 本模块只被两个显式动作调用：添加、移除。没有任何自动流程会创建或删除它。

use std::path::{Path, PathBuf};

/// 看板的状态目录名。与看板二进制、清单 `name`、`switch_key` 同一套约定。
const PLUGIN_NAME: &str = "superpowers-kanban";

/// `<project>/.yi-agent/superpowers-kanban`。
fn state_dir(project: &Path) -> PathBuf {
    yi_agent_supervisors::supervisor::Layout::for_workdir(project).state_dir(PLUGIN_NAME)
}

/// `<project>/.yi-agent/superpowers-kanban/added.json`。
pub(crate) fn added_path(project: &Path) -> PathBuf {
    state_dir(project).join("added.json")
}

/// 这个项目添加过看板吗。**只看文件在不在**，不解析内容。
pub(crate) fn is_added(project: &Path) -> bool {
    added_path(project).is_file()
}

/// 记下「这个项目添加了看板」。
///
/// `switch_at_add` 只写进文件供排查（用户报「我添加了却没生效」时能分清是全局
/// 开关关着还是别的原因），**不参与任何自动决策**。
pub(crate) fn mark_added(project: &Path, switch_at_add: bool) -> Result<(), String> {
    let path = added_path(project);
    let dir = path.parent().expect("added.json always has a parent");
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let value = serde_json::json!({
        "added_at": chrono::Local::now().to_rfc3339(),
        "switch_at_add": switch_at_add,
    });
    let text = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("cannot encode the record: {error}"))?;
    std::fs::write(&path, format!("{text}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// 抹掉「已添加」记录。**不碰任何看板数据**。本来就没有记录也不算错误（幂等）。
pub(crate) fn unmark_added(project: &Path) -> Result<(), String> {
    let path = added_path(project);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

/// 在给定项目里挑出添加过看板的那些（保持传入顺序）。
pub(crate) fn installed_among(projects: &[PathBuf]) -> Vec<String> {
    projects
        .iter()
        .filter(|project| is_added(project))
        .map(|project| project.to_string_lossy().to_string())
        .collect()
}
```

若 `lib.rs` 用显式模块清单，加上 `mod kanban_install;`。若用 `pub mod` 列表，按同一风格加。

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_install`
Expected: 6 passed。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/src/kanban_install.rs yi-agent-rs/crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(kanban): 用 added.json 记录「该项目装了看板」"
```

---

### Task 2: 删除「开关一开就给所有项目部署清单」

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs:56-95`（`flags/set` 臂里那段部署）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs:100-160`（`deploy_for_switch` / `deploy_for_switch_in_projects` 本体）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs` 的 `mod tests`

**Interfaces:**
- Consumes: 无（这是删除）。
- Produces: `flags/set` 打开 `superpowers_kanban` 后**不写任何项目清单**。后续任务依赖这条不变量。

- [ ] **Step 1: 写失败测试**

在 `flags.rs` 的 `mod tests` 里**替换**掉 `enabling_the_kanban_switch_deploys_its_manifest`、
`disabling_the_kanban_switch_leaves_the_manifest_alone`、
`enabling_the_kanban_switch_deploys_to_every_registered_project`
（它们断言的行为正是要删掉的），换成：

```rust
/// 打开看板开关**不再**给任何项目部署清单。
///
/// 这是「看板默认就有」的回归测试：清单只能由用户显式添加某项目时写入。
#[test]
fn enabling_the_kanban_switch_deploys_no_manifest_anywhere() {
    let workdir = tempfile::tempdir().unwrap();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();

    deploy_for_switch_in_projects(
        workdir.path(),
        [a.path().to_path_buf(), b.path().to_path_buf()].iter().map(|p| p.as_path()),
        "superpowers_kanban",
        true,
        Some(Path::new("/opt/kanban/superpowers-kanban")),
    );

    for root in [workdir.path(), a.path(), b.path()] {
        let dir = yi_agent_supervisors::supervisor::Layout::for_workdir(root).manifests_dir();
        assert!(
            !dir.join("superpowers-kanban.json").exists(),
            "打开开关不该部署清单: {}",
            dir.display()
        );
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib flags::tests::enabling_the_kanban_switch_deploys_no_manifest_anywhere`
Expected: FAIL——清单确实被写了。

- [ ] **Step 3: 改实现**

3a. 把 `deploy_for_switch_in_projects` 改成空实现并说明理由，保留函数名以免改动调用点以外的代码：

```rust
/// 看板开关**不再**部署任何监督清单。
///
/// 历史行为是「开关一打开，就给宿主目录与每个已登记项目写清单」，于是关掉再打开
/// 时所有项目一起长出看板——那正是「看板默认就有」的根因。
///
/// 现在清单只能由 `kanban/add` 针对**单个项目**写入（见 `kanban_install` 与
/// `rpc/kanban.rs`）。本函数保留为空壳，是为了让「打开开关」与「装配看板」这两件
/// 事在代码里保持分离：读到这里的人不该以为开关还能顺手装点什么。
pub(crate) fn deploy_for_switch_in_projects<'a>(
    _workdir: &'a Path,
    _projects: impl IntoIterator<Item = &'a Path>,
    _name: &str,
    _enabled: bool,
    _kanban_bin: Option<&Path>,
) {
}
```

3b. 删掉 `flags/set` 臂里计算 `bin`、`projects`、调用 `deploy_for_switch_in_projects` 的那一段（保留对 `turns_side_conversation_off` 的处理）。删完后该臂应当只剩：校验 scope、写 flags、必要时关旁支、回包。

3c. 删掉 `deploy_for_switch`（`#[cfg(test)]` 那个转发函数）与已删测试里的引用。

- [ ] **Step 4: 跑测试确认通过，并确认没有编译残留**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib flags`
Expected: 全绿。

Run: `cd yi-agent-rs && cargo clippy -p yi-agent-app-server --all-targets --all-features -- -D warnings`
Expected: 无警告（确保没有留下未使用的 import / 变量）。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add -A yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs
git commit -m "feat(kanban): 打开开关不再给所有项目部署看板清单"
```

---

### Task 3: 新增 `remove_supervisor_manifest` 与清理孤儿清单

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`（在 `ensure_supervisor_manifest` 之后新增函数）
- Test: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs` 的 `mod tests`

**Interfaces:**
- Consumes: `yi_agent_supervisors::supervisor::Layout::for_workdir(root).manifests_dir()`。
- Produces:
  - `pub(crate) fn remove_supervisor_manifest(workdir: &Path) -> Result<bool, String>`（返回「真的删掉了」还是「本来就没有」）
  - `pub(crate) fn sweep_orphan_manifests(projects: &[PathBuf]) -> Vec<String>`（返回被清理的项目路径）

- [ ] **Step 1: 写失败测试**

```rust
/// 移除看板要能删掉清单；本来没有则不算错误（幂等）。
#[test]
fn removing_a_manifest_is_idempotent() {
    let workdir = tempfile::tempdir().unwrap();
    let bin = Path::new("/opt/kanban/superpowers-kanban");
    ensure_supervisor_manifest(workdir.path(), bin).unwrap();

    assert!(remove_supervisor_manifest(workdir.path()).unwrap());
    assert!(!remove_supervisor_manifest(workdir.path()).unwrap());
}

/// 清单在、`added.json` 不在 = 改造前的残留。要清掉清单，且**不碰任何数据**。
#[test]
fn sweeping_removes_manifests_without_an_added_record() {
    let workdir = tempfile::tempdir().unwrap();
    let bin = Path::new("/opt/kanban/superpowers-kanban");
    ensure_supervisor_manifest(workdir.path(), bin).unwrap();
    let board = crate::kanban_install::added_path(workdir.path())
        .parent()
        .unwrap()
        .join("board.json");
    std::fs::write(&board, r#"{"cards":[],"next_order":0}"#).unwrap();

    let swept = sweep_orphan_manifests(&[workdir.path().to_path_buf()]);

    assert_eq!(swept, vec![workdir.path().to_string_lossy().to_string()]);
    // 数据必须还在：清理只针对清单。
    assert!(board.exists());
    let manifest = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
        .manifests_dir()
        .join("superpowers-kanban.json");
    assert!(!manifest.exists());
}

/// 有 `added.json` 的项目，清单不能被动。
#[test]
fn sweeping_leaves_properly_added_projects_alone() {
    let workdir = tempfile::tempdir().unwrap();
    let bin = Path::new("/opt/kanban/superpowers-kanban");
    ensure_supervisor_manifest(workdir.path(), bin).unwrap();
    crate::kanban_install::mark_added(workdir.path(), true).unwrap();

    let swept = sweep_orphan_manifests(&[workdir.path().to_path_buf()]);

    assert!(swept.is_empty());
    let manifest = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
        .manifests_dir()
        .join("superpowers-kanban.json");
    assert!(manifest.exists());
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_rpc`
Expected: 编译失败，找不到 `remove_supervisor_manifest` / `sweep_orphan_manifests`。

- [ ] **Step 3: 写实现**

```rust
/// 删掉一个项目的看板监督清单。进程由监督器的对账循环在下一次 tick 停掉
/// （`supervisor.rs` 的 `manifest removed` 分支）。
///
/// 返回 `Ok(true)` 表示真的删了，`Ok(false)` 表示本来就没有——调用方据此决定
/// 要不要把「移除」当成功。**不删任何看板数据。**
pub(crate) fn remove_supervisor_manifest(workdir: &Path) -> Result<bool, String> {
    let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir)
        .manifests_dir()
        .join(format!("{MANIFEST_NAME}.json"));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

/// 清理「清单在、`added.json` 不在」的残留。
///
/// 这类项目的看板是本次改造前由 `flags/set` 批量部署出来的，没有用户的显式添加
/// 记录。按新规则它们必须表现为「未添加」，于是清单要清掉（进程随之被停）。
///
/// **只删清单**：`board.json`、`inbox/`、卡片一律不动，用户重新添加就全回来。
/// 返回被清理的项目路径，供实施记录与用户核对。
pub(crate) fn sweep_orphan_manifests(projects: &[std::path::PathBuf]) -> Vec<String> {
    let mut swept = Vec::new();
    for project in projects {
        if crate::kanban_install::is_added(project) {
            continue;
        }
        match remove_supervisor_manifest(project) {
            Ok(true) => swept.push(project.to_string_lossy().to_string()),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    %error,
                    project = %project.display(),
                    "cannot sweep an orphan kanban manifest"
                );
            }
        }
    }
    swept
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban_rpc`
Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs
git commit -m "feat(kanban): 支持删清单并清理无添加记录的残留清单"
```

---

### Task 4: `kanban/installed` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`（新增臂与测试）

**Interfaces:**
- Consumes: `crate::kanban_install::installed_among(&[PathBuf]) -> Vec<String>`。
- Produces: RPC `kanban/installed`，入参 `{ projects: string[] }`，出参 `{ installed: string[] }`。

- [ ] **Step 1: 写失败测试**

在 `rpc/kanban.rs` 的 `mod tests` 里加：

```rust
/// `kanban/installed` 只回有 `added.json` 的项目，保持传入顺序。
#[test]
fn installed_reports_only_projects_with_the_record() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    crate::kanban_install::mark_added(&a, true).unwrap();

    let out = crate::kanban_install::installed_among(&[a.clone(), b.clone()]);

    assert_eq!(out, vec![a.to_string_lossy().to_string()]);
    assert!(!out.contains(&b.to_string_lossy().to_string()));
}
```

（这条覆盖的是底层函数；RPC 臂的接线由 Task 9 的端到端前端测试与 Task 4 Step 3 的分支代码共同保证。）

- [ ] **Step 2: 跑测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban`
Expected: PASS（Task 1 已实现该函数）。

- [ ] **Step 3: 加 RPC 臂**

先把文件顶部的 import 补全（当前只有 `ok_response, write_response`）：

```rust
use crate::server::{err_response, ok_response, write_response};
```

然后在 `handle` 的 `match req.method.as_str()` 里，`"kanban/board"` 分支**之前**插入：

```rust
// 哪些项目装了看板。纯只读盘，不碰进程、不碰清单。
//
// 为什么让前端传项目列表：侧栏可能只展示了一部分（分组折叠、附属根），
// 宿主不知道该画哪些行。传上来最简单，也避免宿主与侧栏各维护一份列表。
"kanban/installed" => {
    let projects: Vec<PathBuf> = req
        .params
        .get("projects")
        .and_then(|value| value.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str())
                .map(PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    let installed = crate::kanban_install::installed_among(&projects);
    write_response(
        state.hub,
        state.client,
        ok_response(id, serde_json::json!({ "installed": installed })),
    )
    .await?;
}
```

- [ ] **Step 4: 跑测试与 clippy**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban && cargo clippy -p yi-agent-app-server --all-targets --all-features -- -D warnings`
Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs
git commit -m "feat(kanban): 新增 kanban/installed 查询已添加项目"
```

---

### Task 5: `kanban/add` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`

**Interfaces:**
- Consumes: `crate::kanban_install::mark_added`、`crate::kanban_rpc::ensure_supervisor_manifest`、`crate::kanban_rpc::resolve_kanban_binary`、`state.workspaces.list()`、`state.client_scope`。
- Produces: RPC `kanban/add`，入参 `{ project: string }`，出参 `{ ok: true }`；失败返回错误。

- [ ] **Step 1: 写失败测试**

```rust
/// 添加只影响指定项目：另一个项目连目录都不该被创建。
#[test]
fn adding_a_project_touches_only_that_project() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    // `install_project` 会校验二进制存在，所以这里造一个真实文件当替身。
    let bin = dir.path().join("fake-kanban");
    std::fs::write(&bin, "#!/bin/sh
").unwrap();

    let outcome = crate::rpc::kanban::install_project(&a, &bin);
    assert!(outcome.is_ok(), "{outcome:?}");

    assert!(crate::kanban_install::is_added(&a));
    assert!(
        yi_agent_supervisors::supervisor::Layout::for_workdir(&a)
            .manifests_dir()
            .join("superpowers-kanban.json")
            .exists()
    );
    // 核心不变量。
    assert!(!crate::kanban_install::is_added(&b));
    assert!(!b.join(".yi-agent").exists());
}

/// 二进制不存在时不留半装状态：`added.json` 不能写。
#[test]
fn a_failed_install_leaves_no_record() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("x");
    std::fs::create_dir_all(&project).unwrap();

    let outcome =
        crate::rpc::kanban::install_project(&project, std::path::Path::new("/nonexistent/kanban"));

    assert!(outcome.is_err());
    assert!(!crate::kanban_install::is_added(&project));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban`
Expected: 编译失败，找不到 `install_project`。

- [ ] **Step 3: 写实现**

在 `rpc/kanban.rs` 里、`handle` 之外加：

```rust
/// 给**单个项目**装配看板：写监督清单，再记下「已添加」。
///
/// 顺序是刻意的：先写清单、后写记录。反过来的话，清单写失败会留下一条
/// 「已添加但没有清单」的记录，用户看到「装好了」却起不来进程。现在反过来失败
/// 时最多留一份没人读的清单（无记录 = 未添加，界面不显示），无害且可重试。
///
/// **不**校验项目是否在 `workspaces.list()` 里——校验放在 RPC 臂，便于本函数
/// 在测试里直接对临时目录调用。
pub(crate) fn install_project(project: &Path, kanban_bin: &Path) -> Result<(), String> {
    if !kanban_bin.is_file() {
        return Err(format!(
            "看板二进制不存在：{}。请确认这是 dev 构建，或重新安装。",
            kanban_bin.display()
        ));
    }
    crate::kanban_rpc::ensure_supervisor_manifest(project, kanban_bin)?;
    crate::kanban_install::mark_added(project, kanban_switch_on())
}

/// 全局开关当前是否打开。只写进 `added.json` 供排查，不参与决策。
fn kanban_switch_on() -> bool {
    yi_agent_flags::store::flags_path()
        .map(|path| {
            yi_agent_flags::store::status_for_switch_at(
                &path,
                "superpowers_kanban",
                yi_agent_flags::build_kind(),
                None,
            )
            .0
        })
        .unwrap_or(false)
}
```

然后在 `handle` 里加臂（放在 `"kanban/board"` 之前）：

```rust
"kanban/add" => {
    if state.client_scope < crate::protocol::Scope::Control {
        write_response(
            state.hub,
            state.client,
            err_response(
                id,
                crate::protocol::RpcError::insufficient_scope(crate::protocol::Scope::Control),
            ),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    if yi_agent_flags::build_kind() != "dev" {
        write_response(
            state.hub,
            state.client,
            err_response(id, crate::protocol::RpcError::method_not_found("kanban/add")),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    let Some(project) = req.params.get("project").and_then(|v| v.as_str()) else {
        write_response(
            state.hub,
            state.client,
            err_response(id, crate::protocol::RpcError::invalid_params("`project` is required")),
        )
        .await?;
        return Ok(Flow::Continue);
    };
    // 只认已登记项目：一个拼错的路径不该在那里凭空长出一个 .yi-agent。
    if !state.workspaces.list().iter().any(|known| known == project) {
        write_response(
            state.hub,
            state.client,
            err_response(
                id,
                crate::protocol::RpcError::invalid_params(format!("未知项目：{project}")),
            ),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    let Some(bin) = crate::kanban_rpc::resolve_kanban_binary() else {
        write_response(
            state.hub,
            state.client,
            err_response(
                id,
                crate::protocol::RpcError::internal("找不到看板二进制，无法装配看板"),
            ),
        )
        .await?;
        return Ok(Flow::Continue);
    };
    match install_project(Path::new(project), &bin) {
        Ok(()) => {
            write_response(state.hub, state.client, ok_response(id, serde_json::json!({ "ok": true })))
                .await?
        }
        Err(error) => {
            write_response(state.hub, state.client, err_response(id, crate::protocol::RpcError::internal(error)))
                .await?
        }
    }
}
```

- [ ] **Step 4: 跑测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban && cargo clippy -p yi-agent-app-server --all-targets --all-features -- -D warnings`
Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs
git commit -m "feat(kanban): 新增 kanban/add，只给单个项目装配看板"
```

---

### Task 6: `kanban/remove` RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`

**Interfaces:**
- Consumes: `crate::kanban_install::{is_added, unmark_added}`、`crate::kanban_rpc::remove_supervisor_manifest`、`crate::kanban_rpc::board_payload_for`。
- Produces:
  - `pub(crate) fn running_card_titles(board: &serde_json::Value) -> Vec<String>`
  - `pub(crate) fn uninstall_project(project: &Path, board: Option<&serde_json::Value>) -> Result<(), String>`
  - RPC `kanban/remove`，入参 `{ project: string }`，出参 `{ ok: true }`；有卡在跑时错误里带卡名。

- [ ] **Step 1: 写失败测试**

先给 `mod tests` 加 `use super::*;`（现有测试只用全路径调用，新增用例直接调本模块函数），然后写：

```rust
/// 板面里有 running 卡时，取出它们的标题（`title` 缺省时退回 `id`）。
#[test]
fn running_cards_are_reported_by_title() {
    let board = serde_json::json!({
        "cards": [
            { "id": "c1", "title": "写文档", "state": "running" },
            { "id": "c2", "title": "排队中", "state": "queued" },
            { "id": "c3", "state": "running" },
        ]
    });
    assert_eq!(running_card_titles(&board), vec!["写文档".to_string(), "c3".to_string()]);
}

/// 有卡在跑 → 拒绝移除，且清单与记录都还在。
#[test]
fn removing_with_a_running_card_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("fake-kanban");
    std::fs::write(&bin, "#!/bin/sh\n").unwrap();
    crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();
    let board = serde_json::json!({
        "cards": [{ "id": "c1", "title": "正在跑", "state": "running" }]
    });

    let error = uninstall_project(dir.path(), Some(&board)).unwrap_err();

    assert!(error.contains("正在跑"), "错误里必须点名卡：{error}");
    assert!(crate::kanban_install::is_added(dir.path()));
    assert!(
        yi_agent_supervisors::supervisor::Layout::for_workdir(dir.path())
            .manifests_dir()
            .join("superpowers-kanban.json")
            .exists()
    );
}

/// 没有 running 卡 → 成功移除，且看板数据逐字节不变。
#[test]
fn removing_without_running_cards_keeps_the_board_data() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("fake-kanban");
    std::fs::write(&bin, "#!/bin/sh\n").unwrap();
    crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();
    let board_path = crate::kanban_install::added_path(dir.path())
        .parent()
        .unwrap()
        .join("board.json");
    let original = br#"{"cards":[{"id":"c1","title":"已完成","state":"done"}],"next_order":1}"#;
    std::fs::write(&board_path, original).unwrap();
    let board = serde_json::json!({
        "cards": [{ "id": "c1", "title": "已完成", "state": "done" }]
    });

    uninstall_project(dir.path(), Some(&board)).unwrap();

    assert!(!crate::kanban_install::is_added(dir.path()));
    assert_eq!(std::fs::read(&board_path).unwrap(), original);
}

/// 看板进程没起来（查询不到板面）时要能移除——它不可能有卡在跑。
#[test]
fn removing_works_when_the_board_is_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("fake-kanban");
    std::fs::write(&bin, "#!/bin/sh\n").unwrap();
    crate::rpc::kanban::install_project(dir.path(), &bin).unwrap();

    uninstall_project(dir.path(), None).unwrap();

    assert!(!crate::kanban_install::is_added(dir.path()));
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban`
Expected: 编译失败，找不到 `running_card_titles` / `uninstall_project`。

- [ ] **Step 3: 写实现**

```rust
/// 板面里 `state == "running"` 的卡的展示名：优先 `title`，缺省退回 `id`。
///
/// 判据刻意只取 `Running`：`Queued` 的卡没占并发槽位，移除后它们随数据留着、
/// 重新添加时继续排队，不会丢任何工作。只有 `Running` 意味着有会话正在这个项目
/// 里干活，中断它就是真的打断产出。
pub(crate) fn running_card_titles(board: &serde_json::Value) -> Vec<String> {
    board
        .get("cards")
        .and_then(|value| value.as_array())
        .map(|cards| {
            cards
                .iter()
                .filter(|card| card.get("state").and_then(|v| v.as_str()) == Some("running"))
                .map(|card| {
                    card.get("title")
                        .and_then(|v| v.as_str())
                        .filter(|title| !title.trim().is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            card.get("id").and_then(|v| v.as_str()).map(str::to_string)
                        })
                        .unwrap_or_else(|| "(未命名卡)".to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 移除一个项目的看板。`board` 为 `None` 表示查不到板面（进程没在跑）。
///
/// 有 `Running` 卡时**拒绝**并返回点名它们的错误，不落任何盘；否则删清单、
/// 删记录，**不碰** `board.json` 与卡片。
pub(crate) fn uninstall_project(
    project: &Path,
    board: Option<&serde_json::Value>,
) -> Result<(), String> {
    if let Some(board) = board {
        let running = running_card_titles(board);
        if !running.is_empty() {
            return Err(format!(
                "还有 {} 张卡在运行：{}。请先让它们结束再移除看板。",
                running.len(),
                running.join("、")
            ));
        }
    }
    crate::kanban_rpc::remove_supervisor_manifest(project)?;
    crate::kanban_install::unmark_added(project)
}
```

然后加 RPC 臂（`"kanban/add"` 之后、`"kanban/board"` 之前）：

```rust
"kanban/remove" => {
    if state.client_scope < crate::protocol::Scope::Control {
        write_response(
            state.hub,
            state.client,
            err_response(
                id,
                crate::protocol::RpcError::insufficient_scope(crate::protocol::Scope::Control),
            ),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    if yi_agent_flags::build_kind() != "dev" {
        write_response(
            state.hub,
            state.client,
            err_response(id, crate::protocol::RpcError::method_not_found("kanban/remove")),
        )
        .await?;
        return Ok(Flow::Continue);
    }
    let Some(project) = req.params.get("project").and_then(|v| v.as_str()) else {
        write_response(
            state.hub,
            state.client,
            err_response(id, crate::protocol::RpcError::invalid_params("`project` is required")),
        )
        .await?;
        return Ok(Flow::Continue);
    };
    // 查一次板面：只有查得到才需要判断「有没有卡在跑」。
    // 查不到有两种原因（进程没起 / 清单已不在），两者都意味着此刻不可能有卡
    // 在这个项目里被推进——看板进程是唯一的推进者。
    let payload = crate::kanban_rpc::board_payload_for(
        state.theme_handle.workdir(),
        Some(Path::new(project)),
        BOARD_TIMEOUT,
    );
    let board = (payload.get("state").and_then(|v| v.as_str()) == Some("ok"))
        .then(|| payload.get("board").cloned())
        .flatten();
    match uninstall_project(Path::new(project), board.as_ref()) {
        Ok(()) => {
            write_response(state.hub, state.client, ok_response(id, serde_json::json!({ "ok": true })))
                .await?
        }
        Err(error) => {
            write_response(state.hub, state.client, err_response(id, crate::protocol::RpcError::internal(error)))
                .await?
        }
    }
}
```

- [ ] **Step 4: 跑测试**

Run: `cd yi-agent-rs && cargo test -p yi-agent-app-server --lib kanban && cargo clippy -p yi-agent-app-server --all-targets --all-features -- -D warnings`
Expected: 全绿。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs
git commit -m "feat(kanban): 新增 kanban/remove，有卡在跑时拒绝移除"
```

---

### Task 7: 启动时清理一次孤儿清单

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs`（`serve()` 早期，初始化 `WorkspaceIndex` 之后）
- Test: 已有 `sweep_orphan_manifests` 单测覆盖逻辑；此处只需确保调用存在且失败不致命。

**Interfaces:**
- Consumes: `crate::kanban_rpc::sweep_orphan_manifests(&[PathBuf]) -> Vec<String>`、`WorkspaceIndex::list()`。
- Produces: 启动时清一次残留，日志里列出被清项目。

- [ ] **Step 1: 定位插入点**

该文件里 `workspaces` 是 `serve()` 的形参（`workspaces: Arc<WorkspaceIndex>`，约 293 行）。
清理逻辑插在 `serve()` 开头、进入请求循环之前——那里 `workspaces` 已可用，且
一次启动只跑一次。

Run: `cd yi-agent-rs && sed -n 280,300p crates/yi-agent-app-server/src/server/transport/mod.rs`
确认形参名与作用域后再插入。

- [ ] **Step 2: 加调用**

```rust
// 一次性清理改造前的残留：那时候清单是「开关一开就批量部署」的派生物，
// 没有用户的显式添加记录。按新规则它们必须表现为「未添加」。
//
// 只删清单，数据一律不动（用户重新添加就全回来）。失败不致命：清理不成功
// 最多是某个项目多一个没人读的清单，界面判据仍是 `added.json`。
{
    let projects: Vec<std::path::PathBuf> = workspaces
        .list()
        .into_iter()
        .map(std::path::PathBuf::from)
        .collect();
    let swept = crate::kanban_rpc::sweep_orphan_manifests(&projects);
    if !swept.is_empty() {
        tracing::info!(count = swept.len(), projects = ?swept, "swept orphan kanban manifests");
    }
}
```

变量名按该文件实际的可访问名调整（可能是 `state.workspaces` 或局部 `workspaces`）。

- [ ] **Step 3: 构建确认**

Run: `cd yi-agent-rs && cargo build -p yi-agent-app-server`
Expected: 编译通过。

- [ ] **Step 4: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
cd .. && git add yi-agent-rs/crates/yi-agent-app-server/src/server/transport/mod.rs
git commit -m "feat(kanban): 启动时清理没有添加记录的残留清单"
```

---

### Task 8: `useKanbanBoard` 去掉折叠，改为常驻刷新

**Files:**
- Modify: `desktop/src/hooks/useKanbanBoard.ts`
- Modify: `desktop/src/components/ProjectKanban.tsx:41`
- Delete: `desktop/src/components/KanbanPanel.tsx`、`desktop/src/components/KanbanPanel.test.tsx`
- Modify: `desktop/src/App.tsx`（删除 `KanbanPanel` 的 import 与渲染块）
- Modify: `desktop/src/hooks/useKanbanBoard.test.tsx`

**Interfaces:**
- Consumes: 无。
- Produces: `useKanbanBoard({ enabled, call, project?, intervalMs? })` 返回 `{ payload }`——**不再有 `expanded` / `toggle`**。

- [ ] **Step 1: 改测试**

把 `desktop/src/hooks/useKanbanBoard.test.tsx` 里断言 `expanded` / `toggle` 的用例删掉，加：

```tsx
it("启用后无需任何展开动作就开始定时重读", async () => {
  vi.useFakeTimers();
  const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
  const { unmount } = renderHook(() =>
    useKanbanBoard({ enabled: true, call, intervalMs: 1000 }),
  );
  await vi.advanceTimersByTimeAsync(0);
  expect(call).toHaveBeenCalledTimes(1);

  await vi.advanceTimersByTimeAsync(1000);
  expect(call).toHaveBeenCalledTimes(2);

  unmount();
  await vi.advanceTimersByTimeAsync(5000);
  expect(call).toHaveBeenCalledTimes(2);
  vi.useRealTimers();
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useKanbanBoard.test.tsx`
Expected: FAIL——只有一次调用，没有定时器。

- [ ] **Step 3: 改实现**

把 `useKanbanBoard.ts` 的第一个 effect 改成「读一次 + 起定时器」，并删掉 `expanded` 相关的 state、`toggle`、第二个 effect：

```tsx
export function useKanbanBoard({
  enabled,
  call,
  intervalMs = DEFAULT_INTERVAL_MS,
  project,
}: {
  enabled: boolean;
  call: RpcCall;
  intervalMs?: number;
  project?: string | null;
}) {
  const [payload, setPayload] = useState<KanbanBoardPayload | null>(null);
  // `call` 的引用每次渲染都可能变；存进 ref，免得它成为 effect 依赖而反复重连。
  const callRef = useRef(call);
  callRef.current = call;

  useEffect(() => {
    if (!enabled) {
      // 关掉就清空：留着上一次的板会在下次打开时先闪一帧旧数据。
      setPayload(null);
      return;
    }
    let disposed = false;
    const read = async () => {
      try {
        const next = (await callRef.current(
          "kanban/board",
          project ? { project } : {},
        )) as KanbanBoardPayload;
        if (!disposed) setPayload(next);
      } catch {
        // 传输层错误也按「不可用」处理：对用户而言与看板没起来是一回事。
        if (!disposed) setPayload({ state: "unavailable", detail: "rpc failed" });
      }
    };
    void read();
    // 项目级看板是一块常驻视图：不刷新的话，"打开看板"和"看一张快照"没区别。
    const timer = setInterval(() => void read(), intervalMs);
    return () => {
      disposed = true;
      clearInterval(timer);
    };
  }, [enabled, project, intervalMs]);

  return { payload };
}
```

`ProjectKanban.tsx:41` 改为 `const { payload } = useKanbanBoard({ enabled, call, project });`（本来就只取 `payload`，确认无需改动）。

删文件：

```bash
cd desktop && git rm src/components/KanbanPanel.tsx src/components/KanbanPanel.test.tsx
```

删 `App.tsx` 里 `import { KanbanPanel }` 与 `{kanbanEnabled === true && (<KanbanPanel ... />)}` 整块。

- [ ] **Step 4: 跑测试**

Run: `cd desktop && npx vitest run src/hooks/useKanbanBoard.test.tsx src/components/ProjectKanban.test.tsx`
Expected: 全绿。

Run: `cd desktop && npx tsc --noEmit`
Expected: 无错误（确认 `KanbanPanel` 无残留引用）。

- [ ] **Step 5: 提交**

```bash
git add -A desktop/src
git commit -m "feat(desktop): 删除会话页折叠看板，改看板为常驻刷新"
```

---

### Task 9: 桌面接入「已添加」状态与三个动作

**Files:**
- Modify: `desktop/src/App.tsx`
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: RPC `kanban/installed`、`kanban/add`、`kanban/remove`。
- Produces: `kanbanAdded: string[]` 状态与 `addKanban(cwd)` / `removeKanban(cwd)` 两个动作，透传给 `ThreadSidebar`。

- [ ] **Step 1: 写失败测试**

在 `App.test.tsx` 的 `describe("App 项目看板入口")` 里替换既有三条用例为：

```tsx
it("未添加的项目右键只有「添加看板」，且没有常驻行", async () => {
  state.kanbanFlagEnabled = true;
  state.groupWorkspaces = ["/proj"];
  state.dataSources["kanban/installed"] = () => ({ installed: [] });
  render(<App />);
  await waitFor(() =>
    expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
  );

  openGroupMenu("/proj");
  expect(screen.getByText("添加看板")).toBeTruthy();
  expect(screen.queryByText("打开看板")).toBeNull();
  expect(document.querySelector('[data-kanban-row="/proj"]')).toBeNull();
});

it("已添加的项目右键有「打开看板」与「移除看板」，并出现常驻行", async () => {
  state.kanbanFlagEnabled = true;
  state.groupWorkspaces = ["/proj"];
  state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
  render(<App />);
  await waitFor(() =>
    expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
  );
  await waitFor(() =>
    expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
  );

  openGroupMenu("/proj");
  expect(screen.getByText("打开看板")).toBeTruthy();
  expect(screen.getByText("移除看板")).toBeTruthy();
});

it("点「添加看板」发 kanban/add 并点名项目", async () => {
  state.kanbanFlagEnabled = true;
  state.groupWorkspaces = ["/proj"];
  state.dataSources["kanban/installed"] = () => ({ installed: [] });
  render(<App />);
  await waitFor(() =>
    expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
  );

  openGroupMenu("/proj");
  fireEvent.click(screen.getByText("添加看板"));

  await waitFor(() =>
    expect(clients[0].requests).toContainEqual({
      method: "kanban/add",
      params: { project: "/proj" },
    }),
  );
});

it("移除被拒时把宿主的说明展示出来", async () => {
  state.kanbanFlagEnabled = true;
  state.groupWorkspaces = ["/proj"];
  state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
  state.rejectCode["kanban/remove"] = undefined;
  state.dataSources["kanban/remove"] = () => {
    throw { code: -1, message: "还有 1 张卡在运行：正在跑。请先让它们结束再移除看板。" };
  };
  render(<App />);
  await waitFor(() =>
    expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
  );

  openGroupMenu("/proj");
  fireEvent.click(screen.getByText("移除看板"));

  expect(await screen.findByText(/还有 1 张卡在运行/)).toBeTruthy();
});

it("全局开关关着时，未添加的项目右键没有看板项", async () => {
  state.kanbanFlagEnabled = false;
  state.groupWorkspaces = ["/proj"];
  state.dataSources["kanban/installed"] = () => ({ installed: [] });
  render(<App />);
  await waitFor(() =>
    expect(document.querySelector('[data-ws-header="/proj"]')).not.toBeNull(),
  );

  openGroupMenu("/proj");
  expect(screen.queryByText("添加看板")).toBeNull();
  expect(screen.queryByText("打开看板")).toBeNull();
});
```

同时删除 `describe("App 看板面板")` 整块（折叠栏已删）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "看板"`
Expected: FAIL——界面还没有「添加看板」。

- [ ] **Step 3: 改 App.tsx**

3a. 在 `kanbanProject` 附近加状态与读取：

```tsx
/**
 * 哪些项目装了看板（`<项目>/.yi-agent/superpowers-kanban/added.json` 存在）。
 *
 * 这是**唯一**的入口判据：未添加的项目不该有任何看板痕迹，也不该起进程。
 * 从宿主读，不在前端自己推断——推断会与磁盘真相分叉。
 */
const [kanbanAdded, setKanbanAdded] = useState<string[]>([]);

const refreshKanbanAdded = useCallback(async () => {
  const projects = sess.workspaces.map((workspace) => workspace.path);
  if (projects.length === 0) {
    setKanbanAdded([]);
    return;
  }
  try {
    const result = await rpc.request<{ installed: string[] }>("kanban/installed", {
      projects,
    });
    setKanbanAdded(result.installed ?? []);
  } catch {
    // 读不到就当没有：不显示未确认的入口，比显示一个点了会失败的入口好。
    setKanbanAdded([]);
  }
}, [rpc, sess.workspaces]);
```

3b. 在 `flags/list` 回灌那段之后（`setKanbanEnabled(kanbanOn)` 附近）触发一次：

```tsx
void refreshKanbanAdded();
```

并在 `sess.workspaces` 变化时重读：加一个 `useEffect(() => { void refreshKanbanAdded(); }, [refreshKanbanAdded]);`

3c. 加两个动作：

```tsx
const addKanban = async (cwd: string) => {
  try {
    await rpc.request("kanban/add", { project: cwd });
    await refreshKanbanAdded();
  } catch (e) {
    setCurrentError(`添加看板失败：${formatError(e)}`);
  }
};

const removeKanban = async (cwd: string) => {
  try {
    await rpc.request("kanban/remove", { project: cwd });
    // 移除的正是当前打开的那个项目时，把看板关掉，别留一块读不到数据的空板。
    if (kanbanProject === cwd) setKanbanProject(null);
    await refreshKanbanAdded();
  } catch (e) {
    // 宿主的拒绝理由（有卡在跑）要原样给用户看，不能吞掉。
    setCurrentError(`移除看板失败：${formatError(e)}`);
  }
};
```

3d. `ThreadSidebar` 的传参改为：

```tsx
onOpenKanban={
  kanbanEnabled === true
    ? (cwd: string) => setKanbanProject(cwd)
    : undefined
}
kanbanAdded={kanbanEnabled === true ? kanbanAdded : []}
onAddKanban={kanbanEnabled === true ? addKanban : undefined}
onRemoveKanban={kanbanEnabled === true ? removeKanban : undefined}
activeKanbanProject={kanbanEnabled === true ? kanbanProject : null}
```

- [ ] **Step 4: 提交**

```bash
git add -A desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): 看板入口按项目是否已添加区分"
```

---

### Task 10: 侧栏菜单与常驻行按「已添加」门控

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`

**Interfaces:**
- Consumes: `kanbanAdded: string[]`、`onAddKanban?`、`onRemoveKanban?`、`onOpenKanban?`。
- Produces: 右键菜单与常驻行按状态渲染。

- [ ] **Step 1: 加 props 与类型**

在 props 解构与类型里加：

```tsx
kanbanAdded = [],
onAddKanban,
onRemoveKanban,
```

```tsx
/** 哪些项目装了看板（`added.json` 存在）。为空即没有任何看板入口。 */
kanbanAdded?: string[];
/** 为某个项目装配看板。缺省即不渲染「添加看板」。 */
onAddKanban?: (cwd: string) => void;
/** 移除某个项目的看板。缺省即不渲染「移除看板」。 */
onRemoveKanban?: (cwd: string) => void;
```

- [ ] **Step 2: 跑既有测试确认仍然通过（基线）**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: PASS（新 props 有缺省值）。

- [ ] **Step 3: 改右键菜单**

把 `{!isChild && onOpenKanban && (<button …>打开看板</button>)}` 整块替换为：

```tsx
{!isChild && (() => {
  const added = kanbanAdded.includes(g.workspace);
  if (!added && !onAddKanban) return null;
  return (
    <>
      {added ? (
        onOpenKanban && (
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              closeMenus();
              onOpenKanban(g.workspace);
            }}
            className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
          >
            打开看板
          </button>
        )
      ) : (
        <button
          type="button"
          role="menuitem"
          onClick={() => {
            closeMenus();
            onAddKanban?.(g.workspace);
          }}
          className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg hover:bg-raised"
        >
          添加看板
        </button>
      )}
      {added && onRemoveKanban && (
        <button
          type="button"
          role="menuitem"
          onClick={() => {
            closeMenus();
            onRemoveKanban(g.workspace);
          }}
          className="block w-full px-3 py-1.5 text-left text-xs whitespace-nowrap text-fg-muted hover:bg-raised"
        >
          移除看板
        </button>
      )}
    </>
  );
})()}
```

- [ ] **Step 4: 改常驻行**

把 `{!isChild && onOpenKanban && !isCollapsed && (` 改为：

```tsx
{!isChild && onOpenKanban && kanbanAdded.includes(g.workspace) && !isCollapsed && (
```

- [ ] **Step 5: 跑测试**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/App.test.tsx -t "看板"`
Expected: 全绿。若 `ThreadSidebar.test.tsx` 里有断言「有 onOpenKanban 就有常驻行」的旧用例，把它改为传入 `kanbanAdded={["…"]}`。

- [ ] **Step 6: 提交**

```bash
git add -A desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): 侧栏看板入口按项目是否已添加渲染"
```

---

### Task 11: 切换会话即退出看板

**Files:**
- Modify: `desktop/src/App.tsx:1403`（`selectThread` 开头）
- Modify: `desktop/src/App.tsx:3826-3840` 区域里那条「随手切换会话时保持打开」的注释
- Test: `desktop/src/App.test.tsx`

**Interfaces:**
- Consumes: `setKanbanProject`。
- Produces: `selectThread` 一开始就关掉项目看板。

- [ ] **Step 1: 写失败测试**

```tsx
it("打开项目看板后点另一条会话，直接看到会话内容", async () => {
  state.kanbanFlagEnabled = true;
  state.groupWorkspaces = ["/proj"];
  state.dataSources["kanban/installed"] = () => ({ installed: ["/proj"] });
  state.dataSources["kanban/board"] = () => ({
    state: "ok",
    board: { cards: [{ id: "p1", title: "项目卡", state: "queued" }] },
  });
  render(<App />);
  await waitFor(() =>
    expect(document.querySelector('[data-kanban-row="/proj"]')).not.toBeNull(),
  );

  // 打开看板
  fireEvent.click(document.querySelector('[data-kanban-row="/proj"]')!);
  expect(await screen.findByText("项目卡")).toBeTruthy();

  // 点另一条会话（夹具里默认有 "one"）
  fireEvent.click(screen.getByText("one"));

  // 看板必须消失，会话内容可见。
  await waitFor(() => expect(screen.queryByText("项目卡")).toBeNull());
  expect(screen.queryByText("关闭看板")).toBeNull();
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "打开项目看板后点另一条会话"`
Expected: FAIL——看板仍占着主区域。

- [ ] **Step 3: 改 selectThread**

在 `selectThread` 函数体**最开头**（`const prevId = store.currentId;` 之前）插入：

```tsx
// 切会话 = 离开看板。看板是项目级视图、不持有任何会话状态，关掉它不丢数据；
// 而"点了会话却停在看板上"会让用户以为点击没生效。
// 放在这个唯一入口而不是侧栏每个点击处：旁支切换、搜索跳转、看板卡片跳转
// 都复用 `selectThread`，不会漏掉某条路径。
if (kanbanProject !== null) setKanbanProject(null);
```

若 `selectThread` 在 hook 之前定义导致闭包拿不到最新 `kanbanProject`，改用 ref：在 `kanbanProject` 声明旁加 `const kanbanProjectRef = useRef<string | null>(null); kanbanProjectRef.current = kanbanProject;`，此处读 ref。

- [ ] **Step 4: 改注释**

把 `App.tsx` 里那段「随手切换会话/旁支时保持打开——用户是来看板的，不是来切会话的。关掉走板头的关闭按钮（见下方 `onClose`）」改为：

```tsx
项目看板：用户从侧栏点名打开时占满主区域。

与会话页的折叠看板栏是同一份数据、两个入口（折叠栏已于 2026-11-26 删除）。
放在这里而不是塞进会话正文下方，是因为看板属于**项目**：一个项目的板不该
跟着某条会话的滚动位置走，也不该在没开会话时无处可看。

点击任意会话即离开看板（见 `selectThread` 开头）：用户点了会话就是想看会话。
板头的「关闭看板」按钮仍保留，用于"不切会话、只想退出看板"的情形。
```

- [ ] **Step 5: 跑测试**

Run: `cd desktop && npx vitest run src/App.test.tsx`
Expected: 全绿。

- [ ] **Step 6: 提交**

```bash
git add -A desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "fix(desktop): 点击会话即退出项目看板"
```

---

### Task 12: 全量验证与文档同步

**Files:**
- Modify: `docs/project-management/superpowers-kanban.md`
- Modify: `docs/project-management/desktop.md`（若其中记了看板入口）

**Interfaces:**
- Consumes: 全部前置任务。
- Produces: 通过的门禁与同步的文档。

- [ ] **Step 1: 跑 Rust 全量检查**

```bash
cd yi-agent-rs && cargo fmt --all && just ci
```

Expected: 全绿（含 `clippy --all-targets`、`test`、`bindings-check` 等 23 项）。

- [ ] **Step 2: 跑桌面检查**

```bash
cd desktop && npm run build && npx vitest run
```

Expected: 全绿。

- [ ] **Step 3: 更新模块文档**

在 `docs/project-management/superpowers-kanban.md` 的 Features 里新增并勾选（判据写成可执行命令/代码位置）：

```markdown
- [x] 看板为**项目级显式添加**：`<项目>/.yi-agent/superpowers-kanban/added.json`
      存在即视为该项目装了看板（`yi-agent-app-server/src/kanban_install.rs`）。
      验证：`cargo test -p yi-agent-app-server --lib kanban_install`
- [x] 添加只影响单个项目：`kanban/add` 只写该项目的监督清单与记录。
      验证：`cargo test -p yi-agent-app-server --lib kanban::tests::adding_a_project_touches_only_that_project`
- [x] 打开全局开关不再给任何项目部署清单。
      验证：`cargo test -p yi-agent-app-server --lib flags::tests::enabling_the_kanban_switch_deploys_no_manifest_anywhere`
- [x] 移除看板在有 `Running` 卡时被拒绝，且不删任何数据。
      验证：`cargo test -p yi-agent-app-server --lib kanban::tests::removing_with_a_running_card_is_refused_and_changes_nothing`
- [x] 改造前的残留清单在启动时被清理（只删清单，不动数据）。
      验证：`cargo test -p yi-agent-app-server --lib kanban_rpc::tests::sweeping_removes_manifests_without_an_added_record`
```

并在该文件顶部「开关」那段补一句：清单不再由开关批量部署，只看 `added.json`。

在 `docs/project-management/desktop.md` 里若有「看板入口」条目，补：

```markdown
- [x] 看板入口按项目是否已添加渲染（右键「添加看板」/「打开看板」+「移除看板」，
      常驻行仅已添加项目出现）；会话页折叠看板已删除（2026-11-26）。
      验证：`cd desktop && npx vitest run src/App.test.tsx -t 看板`
- [x] 点击任意会话即退出项目看板。
      验证：`cd desktop && npx vitest run src/App.test.tsx -t 打开项目看板后点另一条会话`
```

- [ ] **Step 4: 手工验收（§8.3 的七步）**

在一个**未添加**的项目上：

```bash
# 1. 确认没有痕迹
ls <项目>/.yi-agent/supervisors/ 2>/dev/null || echo "no supervisors dir"
ps ax -o command= | grep "superpowers-kanban run" | grep -v grep

# 2. 右键添加后（应用内操作）确认清单与进程出现
ls <项目>/.yi-agent/supervisors/
ps ax -o command= | grep "superpowers-kanban run" | grep -v grep

# 3. 另一个已登记项目仍然没有（逐个项目确认 —— 本需求的核心断言）
ls <其他项目>/.yi-agent/supervisors/ 2>/dev/null || echo "still absent"
```

4～7 在应用内操作，按 spec §8.3 的叙述逐条勾。

- [ ] **Step 5: 提交**

```bash
cd .. && git add -A docs/project-management
git commit -m "docs: 同步看板按项目显式添加的进度"
```

---

## Self-Review

**Spec coverage**

| Spec 章节 | 对应任务 |
|---|---|
| §4.1/4.2 `added.json` 位置与判据 | Task 1 |
| §4.3/4.4 为什么不复用清单/全局文件 | Task 1 的模块文档注释 |
| §5.1 添加只部署单项目 | Task 5 |
| §5.1 删除「遍历所有项目部署」 | Task 2 |
| §5.2 全局开关作为上级闸门（四态表） | Task 2 + Task 10 Step 3 |
| §5.3 移除：有 Running 卡拒绝 | Task 6 |
| §5.4 未添加项目的保护与一次性清理 | Task 3 + Task 7 |
| §6.1 `kanban/installed` | Task 4 |
| §6.2 `kanban/add` | Task 5 |
| §6.3 `kanban/remove` | Task 6 |
| §6 权限档与 dev-only | Task 4/5/6 的臂内门禁 |
| §7.1 右键菜单分项 | Task 10 |
| §7.2 常驻行门控 | Task 10 |
| §7.3 删除折叠栏 + 收掉折叠概念 | Task 8 |
| §7.4 切会话退出看板 | Task 11 |
| §8 测试 | 每个任务的 Step 1 |
| §8.3 手工验收 | Task 12 Step 4 |
| 文档同步 | Task 12 Step 3 |

**Placeholder scan**：已逐条检查，无 TBD/TODO；所有代码步骤都给了可粘贴的完整代码。

**Type consistency**

- `added_path` / `is_added` / `mark_added` / `unmark_added` / `installed_among`：Task 1 定义，Task 3/4/5/6 使用，签名一致。
- `remove_supervisor_manifest` / `sweep_orphan_manifests`：Task 3 定义，Task 6/7 使用。
- `install_project` / `uninstall_project` / `running_card_titles`：Task 5/6 定义并在自身测试中使用。
- `kanbanAdded` / `onAddKanban` / `onRemoveKanban`：Task 9 产出，Task 10 消费，命名一致。
- `useKanbanBoard` 返回 `{ payload }`：Task 8 定义，`ProjectKanban` 只取 `payload`，一致。
