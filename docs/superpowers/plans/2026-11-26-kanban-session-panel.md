# 看板会话页面板实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让打开 `superpowers_kanban` 开关的用户在会话页看到一块可折叠的四列看板面板，开关关闭或看板不可用时面板完全不占位置。

**Architecture:** 三个环节。(1) 开关打开时把看板自述的监督清单写入 `<workdir>/.yi-agent/supervisors/`，让既有的 `yi-agent-supervisors` 管起进程；(2) 新增只读 RPC `kanban/board`，经 `query_client::query` 向看板 socket 发 `plugin.query`，原样转交应答；(3) 桌面新增 `KanbanPanel` 组件，按开关决定是否发请求，四列渲染，折叠即停轮询。

**Tech Stack:** Rust（`yi-agent-app-server`、`yi-agent-supervisors`、`yi-agent-kanban-*`）、TypeScript + React（`desktop/src`）、nextest、vitest。

## Global Constraints

- 开关名固定为 `superpowers_kanban`；只在 `build_kind == "dev"` 时可能为真，闸门在 `yi-agent-flags::store`，不得绕开。
- 不恢复插件平台：不得引入插件目录、安装/激活/回滚、配额域、受管视图容器、`plugin-asset://` 协议、`plugin-host://presentation` 桥。（依据 `docs/superpowers/specs/2026-11-25-remove-plugin-platform-design.md`）
- 看板二进制名固定 `superpowers-kanban`；状态目录名、socket 文件名（`superpowers-kanban.sock`）、worktree 命名空间（`kanban`）、`SUPERPOWERS_KANBAN_REQUESTER` 均不得改名。
- 不得使用 `~/.yi-agent/plugins/installed/superpowers-kanban/0.3.0` 下那份旧安装的二进制；命令必须指向当前构建产物。
- 开关关闭时，桌面侧**不得发出任何 `kanban/board` 请求**，面板渲染 `null`。
- 看板读取失败不是会话错误：不显示错误条、不写 `lastError`。
- 提交前 `cargo fmt --all`；合并前 `just ci` 全绿。
- 用户可见文案用中文；代码注释用中文或英文均可，与所在文件既有风格一致。

---

### Task 1: 部署监督清单

**Files:**
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs`（新增 `mod kanban_rpc;`）

**Interfaces:**
- Produces:
  - `pub(crate) fn ensure_supervisor_manifest(workdir: &Path, kanban_bin: &Path) -> Result<ManifestOutcome, String>`
  - `pub(crate) enum ManifestOutcome { Deployed { path: PathBuf }, AlreadyCurrent { path: PathBuf } }`
- Consumes: `yi_agent_supervisors::supervisor::Layout::for_workdir`、`Layout::manifests_dir()`、`yi_agent_supervisors::manifest::load_manifests`

- [ ] **Step 1: 写失败的测试**

在 `kanban_rpc.rs` 底部加：

```rust
#[cfg(test)]
mod tests {
    use super::*;

    /// 清单缺席时必须写出来，且能被既有加载器读回。
    #[test]
    fn a_missing_manifest_is_deployed_and_loadable() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");

        let outcome = ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let ManifestOutcome::Deployed { path } = outcome else {
            panic!("a missing manifest must be deployed, got {outcome:?}");
        };

        let loaded = yi_agent_supervisors::manifest::load_manifests(
            &path.parent().unwrap(),
        );
        let manifest = loaded
            .iter()
            .find(|m| m.name == "superpowers-kanban")
            .expect("the deployed manifest must be loadable by name");
        assert_eq!(manifest.switch_key, "superpowers_kanban");
        assert!(manifest.stop_when_disabled);
        assert!(manifest.session_driver);
        assert_eq!(
            manifest.command,
            "/opt/kanban/superpowers-kanban",
            "the command must be the absolute path it was given, never a bare name"
        );
    }

    /// 内容已一致时不再重写，避免每次开开关都动文件。
    #[test]
    fn a_current_manifest_is_left_alone() {
        let workdir = tempfile::tempdir().unwrap();
        let bin = Path::new("/opt/kanban/superpowers-kanban");
        let first = ensure_supervisor_manifest(workdir.path(), bin).unwrap();
        let ManifestOutcome::Deployed { path } = first else {
            panic!("first call must deploy");
        };
        let before = std::fs::read_to_string(&path).unwrap();

        let second = ensure_supervisor_manifest(workdir.path(), bin).unwrap();

        assert!(
            matches!(second, ManifestOutcome::AlreadyCurrent { .. }),
            "an unchanged manifest must not be rewritten, got {second:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    /// 二进制换路径（重建后 target 变了）必须重写清单，否则会一直跑旧产物。
    #[test]
    fn a_changed_binary_path_rewrites_the_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        ensure_supervisor_manifest(workdir.path(), Path::new("/old/bin")).unwrap();

        let outcome =
            ensure_supervisor_manifest(workdir.path(), Path::new("/new/bin")).unwrap();

        let ManifestOutcome::Deployed { path } = outcome else {
            panic!("a different command must redeploy, got {outcome:?}");
        };
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("/new/bin"), "manifest still points at the old binary: {text}");
    }
}
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(manifest)'`
Expected: 编译失败，`ensure_supervisor_manifest` / `ManifestOutcome` 未定义。

- [ ] **Step 3: 实现**

`kanban_rpc.rs` 顶部（测试模块之前）：

```rust
//! 看板面板的宿主侧支撑。
//!
//! 两件事：把看板自述的监督清单部署到项目里（让既有 supervisor 管起进程），
//! 以及经通用的 `plugin.query` 通道读一次看板数据。
//!
//! 这里**不认识**看板的数据形状：`board/list` 的应答原样转交给桌面。宿主一旦
//! 解析卡片字段，就等于把看板业务复制一份进宿主，下次看板改字段宿主得跟着改。

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// 清单名。与看板二进制的 `MANIFEST_NAME`、`switch_key` 是同一套约定。
const MANIFEST_NAME: &str = "superpowers-kanban";
/// 开关名。只在开发版可能为真，闸门在 `yi-agent-flags::store`。
const SWITCH_KEY: &str = "superpowers_kanban";

/// 部署结果。`AlreadyCurrent` 让调用方不必关心「写没写」，只需知道可用了。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ManifestOutcome {
    Deployed { path: PathBuf },
    AlreadyCurrent { path: PathBuf },
}

/// 构造清单。抽成纯函数，测试能直接比对字段而不写盘。
fn manifest_json(kanban_bin: &Path) -> Value {
    json!({
        "name": MANIFEST_NAME,
        "command": kanban_bin.to_string_lossy(),
        "args": [
            "run",
            "--runtime-dir", "{runtime_dir}",
            "--state-dir", "{state_dir}",
            "--project-root", "{workdir}"
        ],
        "switch_key": SWITCH_KEY,
        "stop_when_disabled": true,
        "session_driver": true,
        "restart_backoff_ms": 1000,
        "restart_backoff_max_ms": 30000,
        "query_socket": "{state_dir}/superpowers-kanban.sock"
    })
}

/// 确保 `<workdir>/.yi-agent/supervisors/superpowers-kanban.json` 存在且指向
/// `kanban_bin`。已一致则不动文件。
///
/// `command` 必须是绝对路径：supervisor 用 daemon 的 `PATH` 拉子进程，
/// 而构建产物在哪个 `target/` 下与那个 `PATH` 不保证一致。
pub(crate) fn ensure_supervisor_manifest(
    workdir: &Path,
    kanban_bin: &Path,
) -> Result<ManifestOutcome, String> {
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir);
    let dir = layout.manifests_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let path = dir.join(format!("{MANIFEST_NAME}.json"));

    let wanted = serde_json::to_string_pretty(&manifest_json(kanban_bin))
        .map_err(|error| format!("cannot encode the manifest: {error}"))?;

    if let Ok(existing) = std::fs::read_to_string(&path) {
        if existing.trim() == wanted.trim() {
            return Ok(ManifestOutcome::AlreadyCurrent { path });
        }
    }

    std::fs::write(&path, format!("{wanted}\n"))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(ManifestOutcome::Deployed { path })
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(manifest)'`
Expected: 3 passed。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-app-server/src/kanban_rpc.rs crates/yi-agent-app-server/src/lib.rs
git commit -m "feat(kanban): 部署看板监督清单，让既有 supervisor 管起进程"
```

---

### Task 2: 找到看板二进制并部署

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`

**Interfaces:**
- Produces:
  - `pub(crate) fn resolve_kanban_binary() -> Option<PathBuf>`
- Consumes: Task 1 的 `ensure_supervisor_manifest`

- [ ] **Step 1: 写失败的测试**

```rust
    /// 二进制找不到时必须返回 None，而不是编一个路径让 supervisor 反复重启失败。
    #[test]
    fn a_missing_binary_resolves_to_none() {
        // 用一个必然不存在的名字查：PATH 上不会有它。
        assert!(
            resolve_named_binary("yi-agent-kanban-must-not-exist-9f3a").is_none(),
            "an absent binary must resolve to None"
        );
    }

    /// 找得到就返回绝对路径。
    #[test]
    fn an_existing_binary_resolves_to_an_absolute_path() {
        let found = resolve_named_binary("sh").expect("`sh` is on PATH in any test env");
        assert!(found.is_absolute(), "got a relative path: {}", found.display());
    }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(binary)'`
Expected: 编译失败，`resolve_named_binary` 未定义。

- [ ] **Step 3: 实现**

```rust
/// 在 `PATH` 上找一个可执行文件，返回绝对路径。
///
/// 抽出来是为了测试能用一个必然不存在的名字验证「找不到就是找不到」，
/// 而不必去伪造整个 `PATH`。
fn resolve_named_binary(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// 解析当前构建的看板二进制。
///
/// 优先用与本进程**同目录**的那份：`cargo build` 把 workspace 所有 bin 放在
/// 同一个 `target/<profile>/` 里，所以 app-server 旁边就是 `superpowers-kanban`。
/// 这条优先于 `PATH`，因为用户机器上的 `PATH` 可能指向一个旧版本（插件平台
/// 时代装到 `~/.cargo/bin` 的那种），那会让「改了代码却没生效」变成常态。
pub(crate) fn resolve_kanban_binary() -> Option<PathBuf> {
    const NAME: &str = "superpowers-kanban";

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(NAME);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    resolve_named_binary(NAME)
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(binary)'`
Expected: 2 passed。

- [ ] **Step 5: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-app-server/src/kanban_rpc.rs
git commit -m "feat(kanban): 优先用同目录构建产物解析看板二进制"
```

---

### Task 3: `kanban/board` 只读 RPC

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/kanban_rpc.rs`
- Create: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/kanban.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs`（`mod kanban;` + 域分发）

**Interfaces:**
- Produces:
  - `pub(crate) fn board_payload(workdir: &Path, timeout: Duration) -> Value`（形状 `{"state":"unavailable"|"ok","board":Value|_, "detail":String|_} `）
  - `rpc::kanban::handle(state, req, id) -> anyhow::Result<Flow>`
- Consumes: Task 1/2、`yi_agent_supervisors::{manifest, query_client, supervisor::Layout}`

- [ ] **Step 1: 写失败的测试**

在 `kanban_rpc.rs` 的 tests 里加：

```rust
    /// 清单缺失 → unavailable，且不是错误。桌面据此隐藏面板。
    #[test]
    fn a_missing_manifest_reports_unavailable() {
        let workdir = tempfile::tempdir().unwrap();
        let payload = board_payload(workdir.path(), Duration::from_millis(200));
        assert_eq!(payload["state"], "unavailable");
        assert!(
            payload["detail"].as_str().unwrap().contains("manifest"),
            "the detail must name the missing manifest: {payload}"
        );
    }

    /// 清单在但 socket 不在（进程没跑）→ unavailable，detail 指出 socket。
    #[test]
    fn an_absent_socket_reports_unavailable_with_the_path() {
        let workdir = tempfile::tempdir().unwrap();
        ensure_supervisor_manifest(workdir.path(), Path::new("/bin/true")).unwrap();

        let payload = board_payload(workdir.path(), Duration::from_millis(200));

        assert_eq!(payload["state"], "unavailable");
        let detail = payload["detail"].as_str().unwrap();
        assert!(detail.contains("superpowers-kanban.sock"), "detail: {detail}");
    }
```

再加一个用假 socket 证明透传的测试（需要 `std::os::unix::net::UnixListener`）：

```rust
    /// 看板应答什么，宿主就转交什么——不解释、不改写。
    #[test]
    fn the_board_answer_is_relayed_verbatim() {
        let workdir = tempfile::tempdir().unwrap();
        let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path());
        ensure_supervisor_manifest(workdir.path(), Path::new("/bin/true")).unwrap();
        let state_dir = layout.state_dir(MANIFEST_NAME);
        std::fs::create_dir_all(&state_dir).unwrap();
        let sock = state_dir.join("superpowers-kanban.sock");

        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(stream.try_clone().unwrap()).read_line(&mut line).unwrap();
            assert!(line.contains("\"plugin.query\""), "unexpected request: {line}");
            stream
                .write_all(
                    br#"{"type":"plugin.result","value":{"cards":[{"id":"c1"}]}}"#.as_ref(),
                )
                .unwrap();
            stream.write_all(b"\n").unwrap();
        });

        let payload = board_payload(workdir.path(), Duration::from_secs(2));
        server.join().unwrap();

        assert_eq!(payload["state"], "ok", "payload: {payload}");
        assert_eq!(payload["board"]["cards"][0]["id"], "c1");
    }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(board)'`
Expected: 编译失败，`board_payload` 未定义。

- [ ] **Step 3: 实现 `board_payload`**

在 `kanban_rpc.rs`（测试模块之前）加：

```rust
/// 读一次看板，把结果包成线格式。
///
/// 三态只有两种：`ok` 与 `unavailable`。后者**不是错误**——看板没注册、进程
/// 没起来、socket 连不上，都是「现在没有板可看」，桌面隐藏面板即可。把它当错
/// 误会让会话页在正常的启停过程中闪红。
pub(crate) fn board_payload(workdir: &Path, timeout: std::time::Duration) -> Value {
    let layout = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir);
    let manifests = yi_agent_supervisors::manifest::load_manifests(&layout.manifests_dir());
    let Some(manifest) = manifests.into_iter().find(|m| m.name == MANIFEST_NAME) else {
        return json!({
            "state": "unavailable",
            "detail": format!(
                "no `{MANIFEST_NAME}` manifest under {}",
                layout.manifests_dir().display()
            ),
        });
    };

    let state_dir = layout.state_dir(&manifest.name);
    let socket = match manifest.query_socket_path(&layout.workdir, &state_dir, &layout.runtime_dir) {
        Some(Ok(path)) => path,
        Some(Err(error)) => {
            return json!({ "state": "unavailable", "detail": format!("unusable socket path: {error}") });
        }
        None => {
            return json!({ "state": "unavailable", "detail": "the manifest declares no query_socket" });
        }
    };

    match yi_agent_supervisors::query_client::query(&socket, "list", &json!({}), timeout) {
        Ok(board) => json!({ "state": "ok", "board": board }),
        Err(error) => json!({
            "state": "unavailable",
            "detail": format!("{}: {error}", socket.display()),
        }),
    }
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(board)'`
Expected: 3 passed。

- [ ] **Step 5: 写 RPC 处理器（含其测试）**

`src/rpc/kanban.rs`：

```rust
//! `kanban/*` 域的 RPC 处理函数。
//!
//! 只读域，权限档 `Observe`：看板是本地文件推导出来的事实，不含凭据。
//! 省掉「哪些项目有权看看板」这个问题——与 `mcp/list`、`skill/list` 同档。

use crate::protocol::{RequestEnvelope, RequestId};
use crate::rpc::{AppState, Flow};
use crate::server::{ok_response, write_response};

/// 读看板的超时。短是刻意的：调用方是桌面面板的一次刷新，等太久不如先显示
/// 「不可用」——那是一个正常状态，不是失败。
const BOARD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

pub(crate) async fn handle(
    state: &mut AppState<'_>,
    req: &RequestEnvelope,
    id: RequestId,
) -> anyhow::Result<Flow> {
    match req.method.as_str() {
        "kanban/board" => {
            let workdir = state.theme_handle.workdir();
            let payload = crate::kanban_rpc::board_payload(workdir, BOARD_TIMEOUT);
            write_response(state.hub, state.client, ok_response(id, payload)).await?;
        }
        _ => return Ok(Flow::Unknown),
    }
    Ok(Flow::Continue)
}

#[cfg(test)]
mod tests {
    /// 没有清单时回答 unavailable，且确实是 `ok` 信封——不是错误帧。
    #[test]
    fn an_unregistered_board_answers_unavailable_not_an_error() {
        let workdir = tempfile::tempdir().unwrap();
        let payload = crate::kanban_rpc::board_payload(
            workdir.path(),
            std::time::Duration::from_millis(100),
        );
        assert_eq!(payload["state"], "unavailable");
    }
}
```

- [ ] **Step 6: 在 `rpc/mod.rs` 与传输层接线（三处，都要改）**

**(a) 注册模块。** 在 `src/rpc/mod.rs` 的 `pub(crate) mod flags;` 那一行附近加：

```rust
pub(crate) mod kanban;
```

并在 `src/lib.rs` 加 `mod kanban_rpc;`（若已有 `mod` 块，按字母序插入）。

**(b) 登记域。** `src/rpc/mod.rs:193` 的 `enum Domain` 里，在 `Mcp` 旁边加：

```rust
    /// `kanban/*`（会话页看板面板：只读取数）。
    Kanban,
```

再在 `src/rpc/mod.rs:241` 的 `domain_for` 里加一条：

```rust
        Some("kanban") => Domain::Kanban,
```

**(c) 分发。** `src/server/transport/mod.rs:943` 那一串 `dispatch_domain!` 里，在
`Domain::Mcp` 那行旁边加：

```rust
                    crate::rpc::Domain::Kanban => dispatch_domain!(crate::rpc::kanban::handle),
```

注意：该 match 是穷尽匹配，注释里明确要求不要用 `_` 兜底——加域就必须加臂，
否则编译失败（这正是我们要的）。

**(d) 补路由回归表。** `src/server/tests/thread_index.rs:341` 起有一张手维护的
`(method, Domain)` 表（注释说明它是 `domain_for` 的回归网：漏一个前缀不会编译
报错，只会把本来能工作的 RPC 静默降级成 `method_not_found`）。在 `---- Mcp ----`
那一段后面加：

```rust
        // ---- Kanban ----
        ("kanban/board", Domain::Kanban),
```

不补这一条，测试不会红——所以它必须靠人加上，这也是它存在的理由（把「新域忘
登记」变成一次可见的改动）。

- [ ] **Step 7: 端到端跑一次**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib`
Expected: 全绿（lib 基线计数 +1，见 Step 8）。

- [ ] **Step 8: 确认无需更新测试基线**

`crates/yi-agent-app-server/.test-count-baseline` 是**测试名清单**（一行一个
`module::tests::name`），不是计数；`just test-count-check` 只在基线里的某个测试
**消失**时失败，**新增测试不需要登记**（`justfile:50` 明说「新增测试不算失败，
避免门禁被 --no-verify 绕过」）。所以本任务只要确认
`bash scripts/test-count-guard.sh` 不报 MISSING 即可，不要改基线文件。

Run: `cd yi-agent-rs && bash scripts/test-count-guard.sh`
Expected: 通过，无 MISSING。

- [ ] **Step 9: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-app-server/src/kanban_rpc.rs crates/yi-agent-app-server/src/rpc/kanban.rs crates/yi-agent-app-server/src/rpc/mod.rs
git commit -m "feat(kanban): 新增 kanban/board 只读 RPC，经通用 query 通道读看板"
```

---

### Task 4: 开关打开时确保清单已部署

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/flags.rs`

**Interfaces:**
- Consumes: Task 1/2 的 `ensure_supervisor_manifest`、`resolve_kanban_binary`
- Produces: `flags/set` 在打开 `superpowers_kanban` 时的副作用

- [ ] **Step 1: 写失败的测试**

在 `src/rpc/flags.rs` 的 tests 里加：

```rust
    /// 打开看板开关必须让清单落到项目里。清单是 supervisor 拉起进程的唯一依据，
    /// 少了它开关就只是个布尔值。
    #[test]
    fn enabling_the_kanban_switch_deploys_its_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(
            workdir.path(),
            "superpowers_kanban",
            true,
            Some(Path::new("/opt/kanban/superpowers-kanban")),
        );
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(path.is_file(), "the manifest must exist after enabling: {}", path.display());
    }

    /// 关掉开关不动清单：文件留着，进程由 `stop_when_disabled` 停掉。
    /// 删文件会让下一次打开多一条「为什么没起来」的排查路径。
    #[test]
    fn disabling_the_kanban_switch_leaves_the_manifest_alone() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(workdir.path(), "superpowers_kanban", true, Some(Path::new("/opt/k")));
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");

        deploy_for_switch(workdir.path(), "superpowers_kanban", false, Some(Path::new("/opt/k")));

        assert!(path.is_file(), "disabling must not delete the manifest");
    }

    /// 别的开关不触发部署。
    #[test]
    fn another_switch_does_not_touch_the_kanban_manifest() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(workdir.path(), "lead_agent", true, Some(Path::new("/opt/k")));
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(!path.exists(), "an unrelated switch must not deploy the board");
    }

    /// 找不到二进制时静默跳过：开关仍然打开，只是进程起不来。
    /// 这里不能报错——用户打开一个开关不该收到「你的构建缺个文件」。
    #[test]
    fn a_missing_binary_does_not_fail_the_switch() {
        let workdir = tempfile::tempdir().unwrap();
        deploy_for_switch(workdir.path(), "superpowers_kanban", true, None);
        let path = yi_agent_supervisors::supervisor::Layout::for_workdir(workdir.path())
            .manifests_dir()
            .join("superpowers-kanban.json");
        assert!(!path.exists(), "with no binary there is nothing to point a manifest at");
    }
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(deploy)'`
Expected: 编译失败，`deploy_for_switch` 未定义。

- [ ] **Step 3: 实现**

在 `src/rpc/flags.rs`（测试模块之前）加：

```rust
/// 打开看板开关时把监督清单部署到项目里。
///
/// 只处理「打开」这一个方向：关掉时清单留着，由 `stop_when_disabled` 让
/// supervisor 停进程。删文件会让下次打开多一条排查路径，而它什么也没换来。
///
/// 找不到二进制时**静默跳过**，不把失败回给 `flags/set`：用户点一个开关不该
/// 收到「你的构建缺个文件」。清单缺席会在 `kanban/board` 里如实报 unavailable。
pub(crate) fn deploy_for_switch(
    workdir: &Path,
    name: &str,
    enabled: bool,
    kanban_bin: Option<&Path>,
) {
    if !enabled || name != "superpowers_kanban" {
        return;
    }
    let Some(bin) = kanban_bin else {
        return;
    };
    if let Err(error) = crate::kanban_rpc::ensure_supervisor_manifest(workdir, bin) {
        tracing::warn!(%error, "cannot deploy the kanban supervisor manifest");
    }
}
```

- [ ] **Step 4: 在 `flags/set` 分支里调用**

在 `src/rpc/flags.rs` 的 `"flags/set"` 臂内、写入成功之后（`handle_flags_request` 返回 `Ok` 的那一支），加：

```rust
            // 开关打开 = 允许看板干活。进程由 supervisor 按清单拉起，所以先把
            // 清单放到它读的位置。这里拿不到二进制也不报错（见 deploy_for_switch）。
            if let Ok(params) = serde_json::from_value::<serde_json::Value>(req.params.clone()) {
                let name = params["name"].as_str().unwrap_or_default();
                let enabled = params["enabled"].as_bool().unwrap_or(false);
                let workdir = state.theme_handle.workdir().to_path_buf();
                let bin = crate::kanban_rpc::resolve_kanban_binary();
                deploy_for_switch(&workdir, name, enabled, bin.as_deref());
            }
```

注意：`state.theme_handle` 是借用，先 `to_path_buf()` 收成 owned 再调用，避免与 `write_response` 的借用冲突。

- [ ] **Step 5: 跑测试确认通过**

Run: `cd yi-agent-rs && cargo nextest run -p yi-agent-app-server --lib -E 'test(deploy)'`
Expected: 4 passed。

- [ ] **Step 6: 提交**

```bash
cd yi-agent-rs && cargo fmt --all
git add crates/yi-agent-app-server/src/rpc/flags.rs
git commit -m "feat(kanban): 打开看板开关时部署监督清单"
```

---

### Task 5: 桌面取数钩子

**Files:**
- Create: `desktop/src/hooks/useKanbanBoard.ts`
- Create: `desktop/src/hooks/useKanbanBoard.test.tsx`

**Interfaces:**
- Consumes: `RpcCall`（`desktop/src/lib/rpcCall.ts`）、`kanban/board` 应答形状
- Produces:
  - `export type KanbanBoardPayload = { state: "unavailable"; detail: string } | { state: "ok"; board: unknown }`
  - `export function useKanbanBoard(opts: { enabled: boolean; call: RpcCall; intervalMs?: number }): { payload: KanbanBoardPayload | null; expanded: boolean; toggle(): void }`

- [ ] **Step 1: 写失败的测试**

`useKanbanBoard.test.tsx`：

```tsx
import { renderHook, act, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { useKanbanBoard } from "./useKanbanBoard";

describe("useKanbanBoard", () => {
  it("开关关闭时不发任何请求", () => {
    const call = vi.fn().mockResolvedValue({ state: "unavailable", detail: "x" });
    renderHook(() => useKanbanBoard({ enabled: false, call }));
    expect(call).not.toHaveBeenCalled();
  });

  it("开关打开时读一次看板", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: { cards: [] } });
    const { result } = renderHook(() => useKanbanBoard({ enabled: true, call }));
    await waitFor(() => expect(result.current.payload).not.toBeNull());
    expect(call).toHaveBeenCalledWith("kanban/board", {});
  });

  it("不可用时照样记录，由组件决定隐藏", async () => {
    const call = vi
      .fn()
      .mockResolvedValue({ state: "unavailable", detail: "no manifest" });
    const { result } = renderHook(() => useKanbanBoard({ enabled: true, call }));
    await waitFor(() =>
      expect(result.current.payload?.state).toBe("unavailable"),
    );
  });

  it("默认折叠；toggle 能展开", () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: {} });
    const { result } = renderHook(() => useKanbanBoard({ enabled: true, call }));
    expect(result.current.expanded).toBe(false);
    act(() => result.current.toggle());
    expect(result.current.expanded).toBe(true);
  });

  it("开关关掉后停止请求", async () => {
    const call = vi.fn().mockResolvedValue({ state: "ok", board: {} });
    const { result, rerender } = renderHook(
      ({ enabled }) => useKanbanBoard({ enabled, call, intervalMs: 10 }),
      { initialProps: { enabled: true } },
    );
    await waitFor(() => expect(call).toHaveBeenCalled());
    rerender({ enabled: false });
    const count = call.mock.calls.length;
    await new Promise((r) => setTimeout(r, 60));
    expect(call.mock.calls.length).toBe(count);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useKanbanBoard.test.tsx`
Expected: 失败，模块不存在。

- [ ] **Step 3: 实现**

`useKanbanBoard.ts`：

```ts
/**
 * 读看板的一次刷新。
 *
 * 三条约束，都是为了让「开关关着」时会话页完全不受影响：
 *
 * 1. `enabled === false` 时**一格请求都不发**，也不建定时器。
 * 2. 折叠时停止轮询：面板收起来还在定时读盘是纯浪费。
 * 3. 读失败不改成一个错误态——`unavailable` 本来就是正常状态（进程没起来、
 *    清单还没部署），交给组件决定「不显示」。
 */

import { useCallback, useEffect, useRef, useState } from "react";

import type { RpcCall } from "../lib/rpcCall";

export type KanbanBoardPayload =
  | { state: "unavailable"; detail: string }
  | { state: "ok"; board: unknown };

const DEFAULT_INTERVAL_MS = 5000;

export function useKanbanBoard({
  enabled,
  call,
  intervalMs = DEFAULT_INTERVAL_MS,
}: {
  enabled: boolean;
  call: RpcCall;
  intervalMs?: number;
}) {
  const [payload, setPayload] = useState<KanbanBoardPayload | null>(null);
  const [expanded, setExpanded] = useState(false);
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
        const next = (await callRef.current("kanban/board", {})) as KanbanBoardPayload;
        if (!disposed) setPayload(next);
      } catch {
        // 传输层错误也按「不可用」处理：对用户而言与看板没起来是一回事。
        if (!disposed) setPayload({ state: "unavailable", detail: "rpc failed" });
      }
    };
    void read();
    return () => {
      disposed = true;
    };
  }, [enabled]);

  useEffect(() => {
    if (!enabled || !expanded) return;
    const timer = setInterval(() => {
      void callRef.current("kanban/board", {}).then(
        (next) => setPayload(next as KanbanBoardPayload),
        () => setPayload({ state: "unavailable", detail: "rpc failed" }),
      );
    }, intervalMs);
    return () => clearInterval(timer);
  }, [enabled, expanded, intervalMs]);

  const toggle = useCallback(() => setExpanded((value) => !value), []);

  return { payload, expanded, toggle };
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/hooks/useKanbanBoard.test.tsx`
Expected: 5 passed。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useKanbanBoard.ts desktop/src/hooks/useKanbanBoard.test.tsx
git commit -m "feat(desktop): 看板取数钩子，关着不发请求、折叠停轮询"
```

---

### Task 6: 四列映射

**Files:**
- Create: `desktop/src/lib/kanbanColumns.ts`
- Create: `desktop/src/lib/kanbanColumns.test.ts`

**Interfaces:**
- Produces:
  - `export type KanbanColumn = "queued" | "doing" | "needDecision" | "done"`
  - `export interface KanbanCard { id: string; title: string; column: KanbanColumn; threadId?: string; stale: boolean }`
  - `export function toCards(board: unknown): KanbanCard[]`
  - `export function boardColumns(cards: KanbanCard[]): Record<KanbanColumn, KanbanCard[]>`
  - `export const COLUMN_ORDER: KanbanColumn[]`, `export const COLUMN_TITLES: Record<KanbanColumn, string>`

**背景（实测，别凭想象）**

`board/list` 的应答（`service.rs::list`）里，每张卡是这些键：
`id`、`state`、`spec_path`、`plan_path`、`workdir`、`thread_id`、
`origin_thread_id`、`kind`、`source`、`base`、`origin_card`、`detail`、
`title`、`merge_queued_at`、`merging`、`stale`、`session_observation`、
`observed_at`、`last_alive_at`。

两点关键：

1. **`title` 是可空的**（`card.rs:126` 的 `Option<String>`）。实现卡多半没有，
   预排队卡才有。回落顺序：`title` → `spec_path` 的文件名 → `id`。
2. **没有 `enqueued_at` / `order` / `terminal_at`**，所以列内**不做时间或序号
   排序**。图省事去排序就得改看板的输出契约（那是另一件事）。首版按看板给的顺序
   原样排。
3. `state` 有 9 个值，映射到 4 列。未知状态进 `doing`（绝不进 `done`，否则
   会让人以为完成了而漏掉）。这是旧版 `84dbd39f` 定下的规矩。

- [ ] **Step 1: 写失败的测试**

```ts
import { describe, expect, it } from "vitest";

import { COLUMN_ORDER, COLUMN_TITLES, boardColumns, toCards } from "./kanbanColumns";

describe("toCards", () => {
  it("把九种状态映射到四列", () => {
    const cards = toCards({
      cards: [
        { id: "a", state: "pre_queued" },
        { id: "b", state: "queued" },
        { id: "c", state: "running" },
        { id: "d", state: "needs_you" },
        { id: "e", state: "awaiting_merge" },
        { id: "f", state: "merge_queued" },
        { id: "g", state: "done" },
        { id: "h", state: "failed" },
        { id: "i", state: "cancelled" },
      ],
    });
    expect(cards.map((c) => [c.id, c.column])).toEqual([
      ["a", "queued"],
      ["b", "queued"],
      ["c", "doing"],
      ["d", "needDecision"],
      ["e", "needDecision"],
      ["f", "doing"],
      ["g", "done"],
      ["h", "done"],
      ["i", "done"],
    ]);
  });

  it("不认识的状态进 doing，绝不进 done", () => {
    const cards = toCards({ cards: [{ id: "x", state: "brand_new_state" }] });
    expect(cards[0].column).toBe("doing");
  });

  it("标题回落：title → spec 文件名 → id", () => {
    const cards = toCards({
      cards: [
        { id: "a", title: "有标题", state: "queued" },
        { id: "b", spec_path: "/w/specs/login.spec.md", state: "queued" },
        { id: "c", state: "queued" },
      ],
    });
    expect(cards.map((c) => c.title)).toEqual(["有标题", "login.spec.md", "c"]);
  });

  it("thread_id 映到 threadId，stale 透传", () => {
    const cards = toCards({
      cards: [{ id: "a", state: "running", thread_id: "t-1", stale: true }],
    });
    expect(cards[0].threadId).toBe("t-1");
    expect(cards[0].stale).toBe(true);
  });

  it("不认识的形状返回空数组，而不是抛错", () => {
    expect(toCards(null)).toEqual([]);
    expect(toCards({})).toEqual([]);
    expect(toCards({ cards: "nope" })).toEqual([]);
    expect(toCards({ cards: [{ id: 1, state: "queued" }] })).toEqual([]);
  });
});

describe("boardColumns", () => {
  it("四列顺序与标题固定", () => {
    expect(COLUMN_ORDER).toEqual(["queued", "doing", "needDecision", "done"]);
    expect(COLUMN_TITLES.doing).toBe("进行中");
    expect(COLUMN_TITLES.needDecision).toBe("待处理");
  });

  it("同一列内保持看板给的顺序（不重排）", () => {
    const cards = toCards({
      cards: [
        { id: "z", state: "queued" },
        { id: "a", state: "queued" },
      ],
    });
    expect(boardColumns(cards).queued.map((c) => c.id)).toEqual(["z", "a"]);
  });

  it("空输入给出四个空列", () => {
    const columns = boardColumns([]);
    expect(Object.keys(columns).sort()).toEqual(
      ["doing", "done", "needDecision", "queued"].sort(),
    );
    expect(columns.queued).toEqual([]);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: 失败，模块不存在。

- [ ] **Step 3: 实现**

```ts
/**
 * 看板应答 → 四列卡片。
 *
 * 只做**形状收敛**与状态归类，不做业务判断：谁是「待处理」由看板的 `state`
 * 说。认不出的形状返回空数组——面板显示「暂无任务」比让会话页崩掉好。
 *
 * 状态映射沿用旧桌面端（`84dbd39f`）的规矩：未知状态进 `doing` 而不是
 * `done`。放进 `done` 会让人误以为完成了而漏掉，放进 `doing` 最坏只是「看着
 * 还在跑」。
 */

export type KanbanColumn = "queued" | "doing" | "needDecision" | "done";

export const COLUMN_ORDER: KanbanColumn[] = [
  "queued",
  "doing",
  "needDecision",
  "done",
];

export const COLUMN_TITLES: Record<KanbanColumn, string> = {
  queued: "排队中",
  doing: "进行中",
  needDecision: "待处理",
  done: "已完成",
};

export interface KanbanCard {
  id: string;
  title: string;
  column: KanbanColumn;
  threadId?: string;
  /** 看板派生的展示角标：卡说 running 但会话没了。 */
  stale: boolean;
}

/** 看板的 9 个状态 → 4 列。`pre_queued` 与 `queued` 同列：都还没进会话。 */
export function columnForState(state: string): KanbanColumn {
  switch (state) {
    case "pre_queued":
    case "queued":
      return "queued";
    case "needs_you":
    case "awaiting_merge":
      return "needDecision";
    case "done":
    case "failed":
    case "cancelled":
      return "done";
    case "running":
    case "merge_queued":
      return "doing";
    default:
      return "doing";
  }
}

/** 标题回落：看板给的 `title` → `spec_path` 的文件名 → 卡片 id。 */
function titleOf(entry: Record<string, unknown>, id: string): string {
  if (typeof entry.title === "string" && entry.title.trim() !== "") return entry.title;
  if (typeof entry.spec_path === "string") {
    const name = entry.spec_path.split("/").pop();
    if (name) return name;
  }
  return id;
}

export function toCards(board: unknown): KanbanCard[] {
  if (typeof board !== "object" || board === null) return [];
  const raw = (board as { cards?: unknown }).cards;
  if (!Array.isArray(raw)) return [];

  const cards: KanbanCard[] = [];
  for (const entry of raw) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    const id = record.id;
    if (typeof id !== "string") continue;
    cards.push({
      id,
      title: titleOf(record, id),
      column: columnForState(typeof record.state === "string" ? record.state : ""),
      threadId: typeof record.thread_id === "string" ? record.thread_id : undefined,
      stale: record.stale === true,
    });
  }
  return cards;
}

/** 按列分组，列内保持传入顺序（看板给的顺序就是 FIFO 顺序）。 */
export function boardColumns(
  cards: KanbanCard[],
): Record<KanbanColumn, KanbanCard[]> {
  const columns: Record<KanbanColumn, KanbanCard[]> = {
    queued: [],
    doing: [],
    needDecision: [],
    done: [],
  };
  for (const card of cards) columns[card.column].push(card);
  return columns;
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/lib/kanbanColumns.test.ts`
Expected: 8 passed。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/kanbanColumns.ts desktop/src/lib/kanbanColumns.test.ts
git commit -m "feat(desktop): 看板应答到四列的映射，含标题回落与未知状态兜底"
```

---

### Task 7: `KanbanPanel` 组件

**Files:**
- Create: `desktop/src/components/KanbanPanel.tsx`
- Create: `desktop/src/components/KanbanPanel.test.tsx`

**Interfaces:**
- Consumes: Task 5 的 `useKanbanBoard`、Task 6 的 `toCards` / `boardColumns` / `COLUMN_ORDER` / `COLUMN_TITLES`
- Produces: `export function KanbanPanel(props: { enabled: boolean; call: RpcCall; onOpenThread?: (threadId: string) => void })`

- [ ] **Step 1: 写失败的测试**

```tsx
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { KanbanPanel } from "./KanbanPanel";

const callWith = (payload: unknown) => vi.fn().mockResolvedValue(payload);

describe("KanbanPanel", () => {
  it("开关关闭时不渲染任何东西，也不发请求", () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    const { container } = render(<KanbanPanel enabled={false} call={call} />);
    expect(container).toBeEmptyDOMElement();
    expect(call).not.toHaveBeenCalled();
  });

  it("不可用时不渲染任何东西", async () => {
    const call = callWith({ state: "unavailable", detail: "no manifest" });
    const { container } = render(<KanbanPanel enabled call={call} />);
    await waitFor(() => expect(call).toHaveBeenCalled());
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(container).toBeEmptyDOMElement();
  });

  it("有卡片时出现折叠条，展开后四列各就位", async () => {
    const call = callWith({
      state: "ok",
      board: {
        cards: [
          { id: "a", title: "排队卡", state: "queued" },
          { id: "b", title: "在跑卡", state: "running" },
        ],
      },
    });
    render(<KanbanPanel enabled call={call} />);
    fireEvent.click(await screen.findByRole("button", { name: /看板/ }));

    expect(screen.getByText("排队卡")).toBeInTheDocument();
    expect(screen.getByText("在跑卡")).toBeInTheDocument();
    expect(screen.getByText("待处理")).toBeInTheDocument();
    expect(screen.getByText("已完成")).toBeInTheDocument();
  });

  it("空队列时折叠条仍可见", async () => {
    const call = callWith({ state: "ok", board: { cards: [] } });
    render(<KanbanPanel enabled call={call} />);
    expect(await screen.findByRole("button", { name: /看板/ })).toBeInTheDocument();
  });

  it("卡片有会话时可点开", async () => {
    const onOpenThread = vi.fn();
    const call = callWith({
      state: "ok",
      board: {
        cards: [{ id: "a", title: "可点", state: "running", thread_id: "t-9" }],
      },
    });
    render(<KanbanPanel enabled call={call} onOpenThread={onOpenThread} />);
    fireEvent.click(await screen.findByRole("button", { name: /看板/ }));
    fireEvent.click(screen.getByText("可点"));
    expect(onOpenThread).toHaveBeenCalledWith("t-9");
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/components/KanbanPanel.test.tsx`
Expected: 失败，模块不存在。

- [ ] **Step 3: 实现**

```tsx
/**
 * 会话页里的看板面板。
 *
 * 默认折叠：会话页的主体是对话，一块面板不该抢位置。折叠条上是计数，展开后
 * 是四列。
 *
 * 三种「没东西可看」都渲染 `null`：开关关着、看板不可用、还没读到第一份
 * 应答。会话页不该因为看板而变样——这是旧版 `SessionPluginView` 定下的规矩，
 * 也让「关掉开关」在视觉上完全等价于「没装过这个功能」。
 */

import { useMemo } from "react";

import type { RpcCall } from "../lib/rpcCall";
import { useKanbanBoard } from "../hooks/useKanbanBoard";
import { COLUMN_ORDER, COLUMN_TITLES, boardColumns, toCards } from "../lib/kanbanColumns";

export function KanbanPanel({
  enabled,
  call,
  onOpenThread,
}: {
  enabled: boolean;
  call: RpcCall;
  onOpenThread?: (threadId: string) => void;
}) {
  const { payload, expanded, toggle } = useKanbanBoard({ enabled, call });

  const cards = useMemo(
    () => (payload?.state === "ok" ? toCards(payload.board) : []),
    [payload],
  );
  const columns = useMemo(() => boardColumns(cards), [cards]);

  if (!enabled) return null;
  if (payload === null) return null;
  if (payload.state === "unavailable") return null;

  return (
    <div className="shrink-0 border-t border-line bg-surface">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={expanded}
        className="flex w-full items-center justify-between px-4 py-1.5 text-xs text-fg-muted hover:bg-surface-raised"
      >
        <span>看板{cards.length > 0 ? ` · ${cards.length} 张卡` : ""}</span>
        <span>{expanded ? "收起" : "展开"}</span>
      </button>
      {expanded && (
        <div className="grid max-h-64 grid-cols-4 gap-2 overflow-y-auto border-t border-line px-4 py-2">
          {COLUMN_ORDER.map((column) => (
            <div key={column} className="min-w-0">
              <div className="mb-1 text-xs font-medium text-fg-muted">
                {COLUMN_TITLES[column]}
                {columns[column].length > 0 ? ` (${columns[column].length})` : ""}
              </div>
              <ul className="space-y-1">
                {columns[column].map((card) => (
                  <li key={card.id}>
                    <button
                      type="button"
                      disabled={!card.threadId || !onOpenThread}
                      onClick={() => card.threadId && onOpenThread?.(card.threadId)}
                      className="w-full truncate rounded border border-line px-2 py-1 text-left text-xs hover:bg-surface-raised disabled:cursor-default disabled:opacity-70"
                      title={card.title}
                    >
                      {card.title}
                      {card.stale ? " · 已失联" : ""}
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/components/KanbanPanel.test.tsx`
Expected: 5 passed。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/KanbanPanel.tsx desktop/src/components/KanbanPanel.test.tsx
git commit -m "feat(desktop): 会话页看板折叠面板"
```

---

### Task 8: 挂到会话页

**Files:**
- Modify: `desktop/src/App.tsx`（在 `ChatView` 与 `SearchBar` 之间的转录列内挂载；读开关）

**Interfaces:**
- Consumes: Task 7 `KanbanPanel`、既有 `flags/list` 读取模式（`App.tsx:1024` 附近）

- [ ] **Step 1: 加开关状态与读取**

照 `lead_agent` / `dynamic_island` 的既有写法（`App.tsx:446-460` 附近）：

```tsx
  /**
   * 看板开关（`flags/list` 里的 `superpowers_kanban`）。`null` = 还不知道。
   * 与既有开关同源：只在开发版可能为真，闸门在 `yi-agent-flags`。
   */
  const [kanbanEnabled, setKanbanEnabled] = useState<boolean | null>(null);
```

在既有的 `flags/list` 回灌处（`App.tsx:1024` 那个 `call("flags/list", {})` 的结果处理里）加一行：

```tsx
        setKanbanEnabled(read("superpowers_kanban") === true);
```

- [ ] **Step 2: 挂载组件**

在 `App.tsx` 的 `</ErrorBoundary>` 之后、`{searchOpen && ...}` 之前插入：

```tsx
                  {/*
                   看板面板：开关关着、看板不可用、或还没读到应答时都渲染 null，
                   会话页与没有这个功能时完全一致。放在转录列内是为了让它随消息
                   列表一起滚，而不是压在输入区上。
                  */}
                  <KanbanPanel
                    enabled={kanbanEnabled === true}
                    call={call}
                    onOpenThread={(threadId) => void openThread(threadId)}
                  />
```

`call` 与 `openThread` 用该作用域里现成的句柄；若 `openThread` 名字不同，按实际的 `thread/resume` 入口（`grep -n "thread/resume" desktop/src/App.tsx`）接线。

- [ ] **Step 3: 加一条 App 级测试**

在 `desktop/src/App.test.tsx` 里加：

```tsx
  it("看板开关关闭时会话页没有看板面板", async () => {
    // 复用既有渲染夹具；确保 flags/list 返回 superpowers_kanban: false
    // （默认就是 false，故只要断言面板不存在即可）。
    const { container } = render(<App />);
    await waitFor(() => expect(container.querySelector(".app-shell")).not.toBeNull());
    expect(screen.queryByRole("button", { name: /看板/ })).toBeNull();
  });
```

- [ ] **Step 4: 跑桌面测试**

Run: `cd desktop && npx vitest run src/App.test.tsx`
Expected: 全绿。

- [ ] **Step 5: 类型检查与构建**

Run: `cd desktop && npx tsc --noEmit && npm run build`
Expected: 无错误。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): 会话页挂上折叠看板面板"
```

---

### Task 9: 全量门禁与文档

**Files:**
- Modify: `docs/project-management/superpowers-kanban.md`

- [ ] **Step 1: 跑全量 CI**

Run: `cd yi-agent-rs && just ci`
Expected: `CI passed`（exit 0）。若出现 `managed_production_integration quitting_one_frontend_leaves_the_others_work_running` 失败，先重跑确认——那是 `docs/bug-list.md` 里已记录的并发偶发，与本改动无关。

- [ ] **Step 2: 跑看板 UI 门禁证明没被破坏**

Run: `cd yi-agent-rs && just kanban-ui-check`
Expected: 全绿。本次不改 `kanban/ui/`，但桌面新增文件不能影响它。

- [ ] **Step 3: 更新模块文档**

在 `docs/project-management/superpowers-kanban.md` 里补一节「桌面呈现」，写明：

- 面板位置（会话页转录列内，默认折叠）
- 三态：开关关/不可用 → 不渲染；有卡 → 折叠条 + 四列
- 进程由 `superpowers-kanban.json` 清单托管，开关打开时由 `flags/set` 部署
- 首版只读，不含投递/提升（留待后续）
- 完成判据：`desktop/src/components/KanbanPanel.tsx`、`crates/yi-agent-app-server/src/kanban_rpc.rs`

- [ ] **Step 4: 提交**

```bash
git add docs/project-management/superpowers-kanban.md
git commit -m "docs(kanban): 记录桌面呈现与进程托管"
```

---

## 自检

**规格覆盖**

| 规格要求 | 落在哪 |
|---|---|
| 开关打开拉起进程 | Task 1+2+4 |
| 关闭停止进程 | 清单 `stop_when_disabled: true`（Task 1），无需新代码 |
| 桌面取数 | Task 3（RPC）+ Task 5（钩子） |
| 四列呈现 | Task 6+7 |
| 开关关闭不占位置 | Task 7 Step 3 的 `if (!enabled) return null`；Task 5 的 `!enabled` 不请求 |
| 不可用静默隐藏 | Task 7 的 `state === "unavailable" → null` |
| 折叠停轮询 | Task 5 第二个 effect 依赖 `expanded` |
| 失败不改会话页 | Task 3 的 `unavailable` 是 `ok` 信封；Task 5 的 catch 转 `unavailable` |
| 不用旧安装二进制 | Task 2 的 `resolve_kanban_binary` 优先同目录 |
| 只在开发版 | 既有 `build_kind` 闸门，Task 8 只读它的结果 |

**类型一致性**

- `ManifestOutcome`（Task 1）与 Task 4 的调用一致（只判 `Err` / `Ok(_)`）。
- `board_payload`（Task 3）返回的 `{"state","board","detail"}` 与 Task 5 的 `KanbanBoardPayload` 逐字段对应。
- `toCards`（Task 6）产出的 `KanbanCard.column` 是 `KanbanColumn`；`boardColumns` 返回
  `Record<KanbanColumn, KanbanCard[]>`，Task 7 用 `columns[column]` 按 `COLUMN_ORDER` 消费。
- `useKanbanBoard`（Task 5）返回 `{payload, expanded, toggle}`，Task 7 解构同名。
- Task 6 的 `threadId` 与 Task 7 的 `onOpenThread(threadId)` 同型（`string`）。

**实测核对过的事实（不是猜的）**

| 事实 | 依据 |
|---|---|
| 卡片 JSON 键集合 | `kanban-runner/src/service.rs::list` 的 `json!` 块 |
| `title` 可空 | `kanban-core/src/card.rs:126` 的 `Option<String>` |
| 状态有 9 个值、序列化为 snake_case | `kanban-core/src/card.rs` 的 `CardState` + `#[serde(rename_all = "snake_case")]` |
| `list` 应答**不含** `enqueued_at`/`order`/`terminal_at` | 同上 `json!` 块逐个核对 |
| 旧版四列映射与「未知进 doing」 | `84dbd39f:desktop/src/lib/superpowersKanbanBoard.ts` |
| 清单目录是 `<workdir>/.yi-agent/supervisors` | `supervisors/src/refresh.rs:401`、`supervisor.rs:44` |
| 清单字段名（`query_socket`/`session_driver`/`stop_when_disabled`） | `supervisors/src/manifest.rs:31-90` |
| `manifest` 子命令输出绝对路径的完整清单 | 实跑 `superpowers-kanban manifest` |
| `QueryError` 实现 `Display` | `supervisors/src/query_client.rs:58` |
| 域分发是穷尽 match + 手维护回归表 | `server/transport/mod.rs:927-948`、`server/tests/thread_index.rs:341` |

**已知缺口（刻意不做）**

- 写操作（投递、提升预排队卡）。需要先决定「谁有权改队列」，属独立决策。
- 侧栏入口与独立主区域页面（用户明确只要折叠面板）。
- 看板自带 UI 的嵌入（会需要恢复已删除的插件桥）。
