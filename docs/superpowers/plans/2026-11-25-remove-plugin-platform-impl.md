# 移除插件平台实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 彻底删除自建插件平台（发布签名/信任根/安装激活/配额/受管进程/容器视图/契约门禁），保留 `superpowers-kanban` 为独立 workspace。

**Architecture:** 按「解耦 → 删后端 → 删桌面 → 删资产 → 收尾」五阶段推进。顺序不可调换：P0 先解除 `include_str!` 编译期耦合，否则后续任何一步编译都失败；crate 本体最后删，让依赖方先消失。每一步结束都必须能 `cargo build`。

**Tech Stack:** Rust workspace（`yi-agent-rs/`，含 12 个 crate）、Tauri 2 桌面端（`desktop/`）、React 19 + TypeScript 前端、独立 Rust workspace 看板（`plugins/superpowers-kanban/`）。

## Global Constraints

- **禁止在 `main` 分支改动**；所有工作在 worktree `.worktrees/remove-plugin-platform`（分支 `feat/remove-plugin-platform`）内进行。
- **提交前跑 `cargo fmt --all`**（在 `yi-agent-rs/` 下）。
- **Commit message 用 conventional commits**，首行 ≤72 字符，不写 `Co-Authored-By`。
- **不保留插件概念的兼容层、预留字段或 feature flag。**
- **`plugins/superpowers-kanban/` 目录位置本次不动**，其 workspace、CLI、UI、skills 全部保留。
- **`plugin_worktree::NAMESPACE` 的值 `"kanban"` 一字不改**（与现存的 worktree 目录名和分支名共享契约，改了会漏删真机数据）。
- **`ToolSource::Plugin` 与 `SkillSource::Managed` 是改名不是删除**（系统内建工具在用）。
- **`session_driver` 框架保留**，只摘掉「从插件清单读驱动源」这一层。
- **历史文档不改**：`docs/superpowers/plans/2026-11-02-*`、`docs/superpowers/reports/*` 是历史记录。
- **不删 `tauri-plugin-shell/opener/dialog`**：那是 Tauri 官方插件，与本平台无关。

---

## 文件结构总览

| 阶段 | 主要动作 | 目录/文件 |
|---|---|---|
| P0 | 迁移契约夹具、重命名、去插件语汇 | `yi-agent-rs/contracts/`（新建）、`plugin_worktree.rs`→`driver_worktree.rs`、`core/src/tool.rs`、`skills/src/model.rs` |
| P1 | 删后端执行层 | `crates/yi-agent-plugins/`、`app-server/src/plugin_manager/`、`app-server/src/rpc/plugin*.rs`、`app-server/src/plugin_gate.rs`、`cli/src/plugins_cmd.rs`、`store/src/ipc/` 插件通道、`supervisors` 安装激活层、`runtime/src/supervise.rs` |
| P2 | 删桌面端 | `desktop/src-tauri/src/plugin_host/`、前端 6 个组件/钩子目录、`App.tsx`/`SettingsDialog.tsx`/`routes.ts`/`index.css` 挂接点 |
| P3 | 删资产与门禁 | `plugins/{contracts,sdk,fixtures}/`、`scripts/plugins/`、justfile 9 个 recipe、`ci.yml` 的 `plugins` job、`rebuild.sh` 的 plugin 子命令 |
| P4 | 文档与收尾 | `docs/project-management/`、测试计数基线、`just ci` 全绿 |

依赖方向（决定删除顺序）：`desktop` → `app-server` → `store`/`supervisors`/`runtime` → `yi-agent-plugins`。

---

### Task 1: P0 — 迁移通用契约夹具

通用代码用 `include_str!` 在**编译期**引用 `plugins/contracts/fixtures/` 里的 4 份契约。不先迁走，后面任何改动都会编译失败。

**Files:**
- Create: `yi-agent-rs/contracts/fixtures/ipc-protocol.json`（复制自 `plugins/contracts/fixtures/ipc-protocol.json`）
- Create: `yi-agent-rs/contracts/fixtures/daemon-socket.json`（复制）
- Create: `yi-agent-rs/contracts/fixtures/driver-protocol.json`（复制）
- Create: `yi-agent-rs/contracts/fixtures/lifecycle-v1.schema.json`（复制）
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs:1143`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/tests/daemon_socket_contract.rs:11`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs:1112`
- Modify: `plugins/superpowers-kanban/crates/superpowers-kanban-ipc/src/wire.rs:144`
- Modify: `plugins/superpowers-kanban/crates/superpowers-kanban-ipc/tests/daemon_socket_contract.rs:13`
- Modify: `plugins/superpowers-kanban/crates/superpowers-kanban-runner/src/driver_observation.rs:267`
- Modify: `plugins/superpowers-kanban/crates/superpowers-kanban-runner/src/service.rs:5992`
- Modify: `plugins/superpowers-kanban/crates/superpowers-kanban-runner/src/drain.rs:305`

**Interfaces:**
- Consumes: 无（首个任务）
- Produces: 仓库内通用契约的**唯一位置** `yi-agent-rs/contracts/fixtures/`，后续任务删除 `plugins/contracts/` 时不再有编译期依赖。

- [ ] **Step 1: 建立新目录并复制 4 份通用契约**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
mkdir -p yi-agent-rs/contracts/fixtures
for f in ipc-protocol.json daemon-socket.json driver-protocol.json lifecycle-v1.schema.json; do
  cp "plugins/contracts/fixtures/$f" "yi-agent-rs/contracts/fixtures/$f"
done
ls -l yi-agent-rs/contracts/fixtures/
```

Expected: 列出 4 个文件。

- [ ] **Step 2: 改 Rust 侧 3 处 include_str! 路径**

只改下面三处。相对路径已按新位置算好：

```bash
cd yi-agent-rs
# store: 原 ../../../../../plugins/contracts/ → 新 ../../../../contracts/
python3 - <<'PY'
import pathlib
edits = [
 ("crates/yi-agent-store/src/ipc/protocol.rs",
  '"../../../../../plugins/contracts/fixtures/ipc-protocol.json"',
  '"../../../../contracts/fixtures/ipc-protocol.json"'),
 ("crates/yi-agent-lifecycle/tests/daemon_socket_contract.rs",
  '"../../../../plugins/contracts/fixtures/daemon-socket.json"',
  '"../../../contracts/fixtures/daemon-socket.json"'),
 ("crates/yi-agent-app-server/src/session_driver.rs",
  '"../../../../plugins/contracts/fixtures/driver-protocol.json"',
  '"../../../contracts/fixtures/driver-protocol.json"'),
]
for rel, old, new in edits:
    p = pathlib.Path(rel); s = p.read_text()
    assert old in s, f"missing {old} in {rel}"
    p.write_text(s.replace(old, new))
    print("patched", rel)
PY
```

Expected: 三行 `patched ...`。

- [ ] **Step 3: 改看板侧 4 处 include_str! 路径**

看板在 `plugins/superpowers-kanban/crates/...` 下，到仓库根是 6 级，再到 `yi-agent-rs/contracts/`：

```bash
cd ../plugins/superpowers-kanban
python3 - <<'PY'
import pathlib
NEW = '"../../../../../../yi-agent-rs/contracts/fixtures/'
edits = [
 ("crates/superpowers-kanban-ipc/src/wire.rs",
  '"../../../../contracts/fixtures/ipc-protocol.json"',
  NEW + 'ipc-protocol.json"'),
 ("crates/superpowers-kanban-ipc/tests/daemon_socket_contract.rs",
  '"../../../../contracts/fixtures/daemon-socket.json"',
  NEW + 'daemon-socket.json"'),
 ("crates/superpowers-kanban-runner/src/driver_observation.rs",
  '"../../../../contracts/fixtures/driver-protocol.json"',
  NEW + 'driver-protocol.json"'),
 ("crates/superpowers-kanban-runner/src/service.rs",
  '"../../../../contracts/fixtures/driver-protocol.json"',
  NEW + 'driver-protocol.json"'),
 ("crates/superpowers-kanban-runner/src/drain.rs",
  '"../../../../contracts/lifecycle-v1.schema.json"',
  NEW + 'lifecycle-v1.schema.json"'),
]
for rel, old, new in edits:
    p = pathlib.Path(rel); s = p.read_text()
    assert old in s, f"missing {old} in {rel}"
    p.write_text(s.replace(old, new))
    print("patched", rel)
PY
```

Expected: 五行 `patched ...`。

- [ ] **Step 4: 编译验证（两侧）**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo build --workspace 2>&1 | tail -5
cd ../plugins/superpowers-kanban
cargo test -p superpowers-kanban-ipc --no-run 2>&1 | tail -5
```

Expected: 两条命令都以 `Finished` 结尾，无 `error[E0583]`/`couldn't read`。

- [ ] **Step 5: 明确"通用契约已迁出"这一事实**

在新目录写一行说明，避免后人以为可以删：

```bash
cat > yi-agent-rs/contracts/README.md <<'EOF'
# 通用契约夹具

这些 JSON 是**通用设施**（store IPC、lifecycle socket、session driver 协议）与
看板共用的契约，被两侧用 `include_str!` 在编译期读取。

不属于插件平台，**不要**随 `plugins/contracts/` 一起删除。
EOF
```

- [ ] **Step 6: 提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git add yi-agent-rs/contracts yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs \
        yi-agent-rs/crates/yi-agent-lifecycle/tests/daemon_socket_contract.rs \
        yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs \
        plugins/superpowers-kanban/crates
git commit -m "refactor: 通用契约夹具迁出 plugins/contracts"
```

---

### Task 2: P0 — `plugin_worktree` 改名 `driver_worktree`

去掉插件语汇，但 `NAMESPACE` 的值不动——它是真机 worktree 目录名与分支名前缀的判据。

**Files:**
- Move: `yi-agent-rs/crates/yi-agent-app-server/src/plugin_worktree.rs` → `.../driver_worktree.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs:27`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:212`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:4571`（注释）

**Interfaces:**
- Consumes: Task 1 已完成（本任务与契约无关，但顺序依赖 P0 整体先做）
- Produces: `crate::driver_worktree::is_plugin_worktree` 改名后为 `crate::driver_worktree::is_driver_worktree`，`NAMESPACE` 保持 `&str = "kanban"`。

- [ ] **Step 1: 移动文件并改名函数**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git mv yi-agent-rs/crates/yi-agent-app-server/src/plugin_worktree.rs \
       yi-agent-rs/crates/yi-agent-app-server/src/driver_worktree.rs
```

- [ ] **Step 2: 改模块声明与函数名**

```bash
python3 - <<'PY'
import pathlib
base = pathlib.Path("yi-agent-rs/crates/yi-agent-app-server/src")
# lib.rs: mod 声明
p = base/"lib.rs"; s = p.read_text()
s = s.replace("pub(crate) mod plugin_worktree;", "pub(crate) mod driver_worktree;")
p.write_text(s)
# driver_worktree.rs: 函数名与文档语汇
p = base/"driver_worktree.rs"; s = p.read_text()
s = s.replace("pub fn is_plugin_worktree", "pub fn is_driver_worktree")
s = s.replace("插件 worktree", "驱动 worktree")
p.write_text(s)
# 调用点
p = base/"thread_store.rs"; s = p.read_text()
s = s.replace("crate::plugin_worktree::is_plugin_worktree",
              "crate::driver_worktree::is_driver_worktree")
s = s.replace("[`crate::plugin_worktree`]", "[`crate::driver_worktree`]")
p.write_text(s)
print("done")
PY
grep -rn "plugin_worktree\|is_plugin_worktree" yi-agent-rs/crates --include='*.rs' | grep -v '/target/'
```

Expected: 最后一条 grep 无输出（全部改净）。

- [ ] **Step 3: 编译验证**

```bash
cd yi-agent-rs && cargo build -p yi-agent-app-server 2>&1 | tail -5
```

Expected: `Finished`，无 error。

- [ ] **Step 4: 提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git add -A yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor: plugin_worktree 改名 driver_worktree，NAMESPACE 保持不变"
```

---

### Task 3: P0 — 去掉「插件」语汇的命名残留

`ToolSource::Plugin` 与 `SkillSource::Managed.plugin` 是**非内置来源**的标记，被组长/主题/技能等系统内建工具使用。只改名，不删。

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-core/src/tool.rs:85-88`、`:357-367`（测试）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/side_conversation/policy.rs:92`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/theme_tool.rs:125`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead_memory.rs:133`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lead.rs:357`
- Modify: `yi-agent-rs/crates/yi-agent-tools/src/skill_tool.rs:63`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/model.rs:37,49,59`
- Modify: `yi-agent-rs/crates/yi-agent-skills/src/service.rs:54-55`
- Modify: `yi-agent-rs/crates/yi-agent-skills/tests/managed_source.rs`（构造处）

**Interfaces:**
- Consumes: 无
- Produces: `ToolSource::Extension { name }`（原 `Plugin`）、`SkillSource::Managed { provider, version }`（原 `plugin`）、`ManagedRoot.provider`（原 `plugin`）。这些名字在后续任务里被引用。

- [ ] **Step 1: 改名 `ToolSource::Plugin` → `ToolSource::Extension`**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
grep -rln "ToolSource::Plugin" crates --include='*.rs' | grep -v '/target/' | while read f; do
  python3 - "$f" <<'PY'
import sys, pathlib
p = pathlib.Path(sys.argv[1]); s = p.read_text()
p.write_text(s.replace("ToolSource::Plugin", "ToolSource::Extension")
               .replace("tool_source_plugin_variant", "tool_source_extension_variant"))
PY
  echo "patched $f"
done
grep -rn "ToolSource::Plugin" crates --include='*.rs' | grep -v '/target/'
```

Expected: 每个文件一行 `patched`；最后 grep 无输出。

- [ ] **Step 2: 改名 `SkillSource::Managed.plugin` → `provider`**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
python3 - <<'PY'
import pathlib
edits = {
 "crates/yi-agent-skills/src/model.rs": [
   ("Managed { plugin: String, version: String }",
    "Managed { provider: String, version: String }"),
   ('SkillSource::Managed { plugin, version } => format!("{plugin}@{version}")',
    'SkillSource::Managed { provider, version } => format!("{provider}@{version}")'),
   ("    pub plugin: String,", "    pub provider: String,"),
 ],
 "crates/yi-agent-skills/src/service.rs": [
   ("                plugin: root.plugin,", "                provider: root.provider,"),
 ],
}
for rel, pairs in edits.items():
    p = pathlib.Path(rel); s = p.read_text()
    for old, new in pairs:
        assert old in s, f"missing {old!r} in {rel}"
        s = s.replace(old, new)
    p.write_text(s); print("patched", rel)
PY
```

Expected: 两行 `patched`。

- [ ] **Step 3: 修 `managed_source.rs` 测试里的字段名**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("crates/yi-agent-skills/tests/managed_source.rs")
s = p.read_text()
s = s.replace("plugin: ", "provider: ")
p.write_text(s); print("patched test")
PY
grep -n "plugin" crates/yi-agent-skills/tests/managed_source.rs | head
```

Expected: 若无 `plugin:` 构造残留即可（注释里出现允许）。

- [ ] **Step 4: 编译并跑受影响的测试**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo test -p yi-agent-core -p yi-agent-skills 2>&1 | tail -8
```

Expected: 全部 `test result: ok`。

- [ ] **Step 5: 提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git add -A yi-agent-rs/crates
git commit -m "refactor: ToolSource::Plugin 改名 Extension，SkillSource 字段 plugin 改 provider"
```

---

### Task 4: P1 — 删除 store 的插件 IPC 通道

`plugin_socket.rs` 与 `protocol/error/daemon/managed` 里的插件报文只有插件平台在用，整体删除。

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-store/src/ipc/plugin_socket.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/mod.rs:44,59,74`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/protocol.rs:395-417`、`:640-655`、`:1136-1150`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/error.rs:20-25`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/daemon.rs:376,1489,1825-1845`
- Modify: `yi-agent-rs/crates/yi-agent-store/src/ipc/managed.rs:27-40,240-340`（维护屏障）
- Delete: `yi-agent-rs/crates/yi-agent-store/tests/maintenance_ipc.rs`
- Modify: `yi-agent-rs/crates/yi-agent-store/Cargo.toml:17`（删 `yi-agent-plugins` 依赖）

**Interfaces:**
- Consumes: Task 1（契约夹具已迁走，`protocol.rs` 的 `include_str!` 指向新位置）
- Produces: `yi_agent_store::ipc` 不再导出 `register_plugin_sockets`/`plugin_socket_for`/`clear_plugin_sockets`/`MaintenanceBarrier`/`MaintenanceRequest`/`MaintenanceState`/`MaintenanceStatus`/`Compatibility`/`MAINTENANCE_PROTOCOL_VERSION`。后续 Task 6/7/8 依赖这些名字消失。

- [ ] **Step 1: 先删测试文件与依赖，让编译器指出所有断点**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git rm yi-agent-rs/crates/yi-agent-store/tests/maintenance_ipc.rs
git rm yi-agent-rs/crates/yi-agent-store/src/ipc/plugin_socket.rs
sed -i '' '/^yi-agent-plugins = /d' yi-agent-rs/crates/yi-agent-store/Cargo.toml
cd yi-agent-rs && cargo build -p yi-agent-store 2>&1 | grep -E "^error" | head -20
```

Expected: 一串 error，逐条对应下面要删的项。这是**预期**的，不是失败。

- [ ] **Step 2: 删协议与错误变体**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
python3 - <<'PY'
import pathlib, re

p = pathlib.Path("crates/yi-agent-store/src/ipc/error.rs"); s = p.read_text()
for block in [
'''    #[error("plugin {plugin} is not running or does not declare a query socket")]
    PluginUnavailable { plugin: String },
    #[error("plugin {plugin} did not answer within {seconds}s")]
    PluginTimeout { plugin: String, seconds: u64 },
    #[error("plugin {plugin} refused the query")]
    PluginRefused { plugin: String },
''',
]:
    assert block in s, "error block missing"
    s = s.replace(block, "")
p.write_text(s); print("error.rs ok")

p = pathlib.Path("crates/yi-agent-store/src/ipc/mod.rs"); s = p.read_text()
s = s.replace("mod plugin_socket;\n", "")
s = s.replace("pub(crate) use plugin_socket::*;\n", "")
s = s.replace("pub use plugin_socket::{clear_plugin_sockets, plugin_socket_for, register_plugin_sockets};\n", "")
s = s.replace("""pub use managed::{
    Compatibility, MAINTENANCE_PROTOCOL_VERSION, MaintenanceBarrier, MaintenanceRequest,
    MaintenanceState, MaintenanceStatus,
};
""", "")
p.write_text(s); print("mod.rs ok")
PY
```

Expected: 两行 ok。

- [ ] **Step 3: 删 `protocol.rs` 的请求/响应变体**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("crates/yi-agent-store/src/ipc/protocol.rs"); s = p.read_text()
# 请求侧：PluginQuery + PluginMaintenance（含前置文档注释）
s = s.replace('''    /// Ask a supervised plugin a question, verbatim.
    ///
    /// The daemon forwards `method`/`params` and returns whatever comes back; it
    /// attaches no meaning to either. Which methods exist is a contract between
    /// the caller and the plugin, not something the daemon knows.
    PluginQuery {
        plugin: String,
        method: String,
        #[serde(default)]
        params: serde_json::Value,
    },
''', "")
p.write_text(s); print("query variant removed")
PY
grep -n "PluginQuery\|PluginMaintenance\|PluginResult" crates/yi-agent-store/src/ipc/protocol.rs
```

Expected: 剩余 `PluginMaintenance` / `PluginMaintenanceStatus` / `PluginResult` 的行号，逐个按下方指引删除。

- [ ] **Step 4: 手工删除 `protocol.rs` 剩余插件变体**

打开 `crates/yi-agent-store/src/ipc/protocol.rs`，删除下列三段（每段含其上方文档注释）：

1. `PluginMaintenance { plugin, protocol }`（约 405-417 行）
2. `PluginResult { value }`（约 641-644 行）
3. `PluginMaintenanceStatus { state, ... }`（约 647-655 行）

删除后用 grep 确认：

```bash
grep -n "Plugin" crates/yi-agent-store/src/ipc/protocol.rs
```

Expected: 无输出。

- [ ] **Step 5: 删 `daemon.rs` 的分流与处理函数**

```bash
grep -n "PluginQuery\|PluginMaintenance\|forward_plugin_query\|plugin_maintenance\|clear_plugin_sockets" crates/yi-agent-store/src/ipc/daemon.rs
```

按 grep 结果删除：
- `IpcRequest::PluginQuery { .. } => forward_plugin_query(...)` 分支
- `IpcRequest::PluginMaintenance { .. } => plugin_maintenance(...)` 分支
- `fn forward_plugin_query` 函数体
- `fn plugin_maintenance` 函数体及其 `use crate::ipc::managed::{...}` 行
- `clear_plugin_sockets` 调用点

再确认：

```bash
grep -n "plugin" crates/yi-agent-store/src/ipc/daemon.rs
```

Expected: 无输出（注释里的历史说明可留，但代码标识符必须清除）。

- [ ] **Step 6: 删 `managed.rs` 的维护屏障**

`crates/yi-agent-store/src/ipc/managed.rs` 整个文件的职责就是插件维护屏障。确认没有其它用途后删除整个文件，并删 `mod.rs` 里的 `mod managed;`：

```bash
head -20 crates/yi-agent-store/src/ipc/managed.rs
```

若文件只含 `MaintenanceBarrier` 相关（预期如此），则：

```bash
git rm crates/yi-agent-store/src/ipc/managed.rs
sed -i '' '/^mod managed;$/d' crates/yi-agent-store/src/ipc/mod.rs
cargo build -p yi-agent-store 2>&1 | grep -E "^error" | head -20
```

Expected: 若仍有 error，说明 `managed.rs` 里有被别处引用的类型，按错误提示把那些类型移到 `mod.rs` 或新文件；不得保留 `Maintenance*` 名字。

- [ ] **Step 7: 测试与提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo test -p yi-agent-store 2>&1 | tail -8
cd .. && git add -A yi-agent-rs/crates/yi-agent-store
git commit -m "refactor: 删除 store 的插件 IPC 通道与维护屏障"
```

Expected: `test result: ok`；提交成功。

---

### Task 5: P1 — 删除 supervisors 的插件安装/激活执行层

`install`/`uninstall`/`adopt`/`pending` 是插件平台的执行层；`manifest`/`watch`/`daemon`/`supervisor` 是通用受管进程设施，保留。

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/src/{install,uninstall,adopt,pending}.rs`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lib.rs:6,8,12,16,20`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/managed.rs:35,63,627`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/supervisor.rs:232`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/Cargo.toml`（删 `yi-agent-plugins` 依赖）
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/{guardian_control,managed_launch,managed_process_groups,runtime_migration,runtime_restart_preview,client_reclamation,supervisor}.rs` 中依赖被删模块的部分

**Interfaces:**
- Consumes: Task 4（`MaintenanceBarrier` 已不可用，本任务不依赖它）
- Produces: `yi_agent_supervisors` 不再导出 `install`/`uninstall`/`adopt`/`pending` 模块。后续任务中 `yi_agent_supervisors::install::manifests_dir` 等调用点必须一并处理（见 Task 6 Step 5）。

- [ ] **Step 1: 先摸清哪些外部调用点依赖这四个模块**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
grep -rn "yi_agent_supervisors::\(install\|uninstall\|adopt\|pending\)" yi-agent-rs/crates --include='*.rs' | grep -v '/target/' | grep -v "yi-agent-supervisors/"
```

Expected: 列出调用点。预期全部在 `plugin_manager/`、`rpc/plugin.rs`、`server/watchman.rs`、`server/evict_idle_tests.rs` 里——前两者 Task 6 会整删，后两者需要就地改造。

- [ ] **Step 2: 删模块文件并更新 lib.rs**

```bash
cd yi-agent-rs
git rm crates/yi-agent-supervisors/src/install.rs \
       crates/yi-agent-supervisors/src/uninstall.rs \
       crates/yi-agent-supervisors/src/adopt.rs \
       crates/yi-agent-supervisors/src/pending.rs
python3 - <<'PY'
import pathlib
p = pathlib.Path("crates/yi-agent-supervisors/src/lib.rs"); s = p.read_text()
for line in ["pub mod adopt;\n", "pub mod install;\n", "pub mod pending;\n", "pub mod uninstall;\n"]:
    s = s.replace(line, "")
s = s.replace("pub use uninstall::{GcOutcome, KeptArtifact, RetainedData, UninstallOutcome};\n", "")
p.write_text(s); print("lib.rs ok")
PY
```

- [ ] **Step 3: 就地改造 `watchman.rs` 与 `evict_idle_tests.rs`**

`server/watchman.rs` 用 `install::manifests_dir` 判断「项目里有没有插件清单」，用途是**回收 daemon 前别打断插件**。插件平台删除后这条判据没有对象，改为恒 `false`：

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("crates/yi-agent-app-server/src/server/watchman.rs"); s = p.read_text()
old = '''pub(crate) fn project_has_plugin_manifest(project: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(yi_agent_supervisors::install::manifests_dir(project))
    else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "json")
    })
}'''
new = '''pub(crate) fn project_has_plugin_manifest(_project: &Path) -> bool {
    // 插件平台已移除：这个项目不再可能有插件清单。
    // 函数与调用点保留，是为了让 `should_evict` 的判据形状不变
    // （少一个 or 分支会让回收条件的可读性下降）。
    false
}'''
assert old in s, "watchman block missing"
p.write_text(s.replace(old, new)); print("watchman ok")
PY
```

`evict_idle_tests.rs:105` 用 `install::manifests_dir` 造夹具。改为在同路径手工 `create_dir_all` + 写一个 `.json`，保持测试语义（"有清单时不回收"）不变：

```bash
sed -n '95,125p' crates/yi-agent-app-server/src/server/evict_idle_tests.rs
```

按看到的实际代码，把 `yi_agent_supervisors::install::manifests_dir(plugin_project.path())` 替换为本地拼路径：

```rust
// 原：let manifests = yi_agent_supervisors::install::manifests_dir(plugin_project.path());
let manifests = plugin_project.path().join(".yi-agent").join("supervisors");
```

（`manifests_dir` 的实现就是这句拼法，见被删文件的历史版本；用 `git show HEAD:...install.rs` 可核对。）

- [ ] **Step 4: 摘除 `managed.rs` 里的插件类型**

```bash
grep -n "yi_agent_plugins" crates/yi-agent-supervisors/src/managed.rs
```

按结果删除 `ReleaseId` 字段、`OwnerGuard` 字段与 `use yi_agent_plugins::{...}` 行，并把 `ManagedInstall` 中只服务插件的字段一并摘掉。再跑：

```bash
cargo build -p yi-agent-supervisors 2>&1 | grep -E "^error" -A 4 | head -40
```

Expected: 逐步收敛到 `Finished`。

- [ ] **Step 5: 处理被删模块的测试**

```bash
cargo test -p yi-agent-supervisors --no-run 2>&1 | grep -E "^error" -A 3 | head -40
```

删除或改造引用了 `adopt`/`install`/`uninstall`/`pending` 的测试用例。**注意**：`guardian_control.rs` 里 `the_serving_guardian_honours_plugin_demand` 依赖 `AcquirePluginDemand`，属于 lifecycle 的 demand 机制（Task 8 处理），本任务先保留该测试，若编译失败则临时标注并在 Task 8 收尾。

- [ ] **Step 6: 测试与提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo test -p yi-agent-supervisors 2>&1 | tail -8
cd .. && git add -A yi-agent-rs/crates/yi-agent-supervisors yi-agent-rs/crates/yi-agent-app-server/src/server
git commit -m "refactor: 删除 supervisors 的插件安装与激活执行层"
```

---

### Task 6: P1 — 删除 app-server 的插件模块

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/plugin_manager/`（4 文件）
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/plugin_management.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/plugin.rs`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/plugin_gate.rs`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/lib.rs:25,26`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs:23,24`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs:510-520`（`driver_plugins`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs:1100-1115`（driver 契约测试）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs:119,188-200`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/server/turn/{start.rs:88-98,mod.rs:90-96}`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/thread_store.rs:153`（`plugin_bindings`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/session.rs:173`（`turn_permit`）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs:161-195`
- Modify: `yi-agent-rs/crates/yi-agent-app-server/Cargo.toml:43,79,80`
- Delete: `yi-agent-rs/crates/yi-agent-app-server/src/server/{session_driver_tests.rs 中插件夹具}`

**Interfaces:**
- Consumes: Task 4（store 插件 IPC 已删）、Task 5（supervisors 安装层已删）
- Produces: `session_driver::driver_plugins` 改为返回空表并保留日志；`DriverGate` trait 保留但无实现（`GrantGate` 已删），`tick.rs` 改为不设 gate。

- [ ] **Step 1: 删整文件与依赖声明**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git rm -r yi-agent-rs/crates/yi-agent-app-server/src/plugin_manager
git rm yi-agent-rs/crates/yi-agent-app-server/src/rpc/plugin_management.rs \
       yi-agent-rs/crates/yi-agent-app-server/src/rpc/plugin.rs \
       yi-agent-rs/crates/yi-agent-app-server/src/plugin_gate.rs
python3 - <<'PY'
import pathlib
for rel, lines in [
 ("yi-agent-rs/crates/yi-agent-app-server/src/lib.rs",
  ["pub mod plugin_gate;\n", "pub mod plugin_manager;\n"]),
 ("yi-agent-rs/crates/yi-agent-app-server/src/rpc/mod.rs",
  ["pub(crate) mod plugin;\n", "pub(crate) mod plugin_management;\n"]),
]:
    p = pathlib.Path(rel); s = p.read_text()
    for l in lines: s = s.replace(l, "")
    p.write_text(s); print("ok", rel)
PY
sed -i '' '/^yi-agent-plugins = /d' yi-agent-rs/crates/yi-agent-app-server/Cargo.toml
sed -i '' '/^superpowers-kanban-runner = /d;/^superpowers-kanban-core = /d' yi-agent-rs/crates/yi-agent-app-server/Cargo.toml
```

- [ ] **Step 2: `session_driver.rs` 摘掉插件驱动源**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs")
s = p.read_text()
old = '''pub(crate) fn driver_plugins(scope: &Path) -> Vec<String> {
    let dir = scope.join(".yi-agent").join("supervisors");
    let mut names: Vec<String> = yi_agent_supervisors::manifest::load_manifests(&dir)
        .into_iter()
        .filter(|manifest| manifest.session_driver)
        .map(|manifest| manifest.name)
        .collect();
    names.sort();
    names
}'''
new = '''pub(crate) fn driver_plugins(_scope: &Path) -> Vec<String> {
    // 插件平台已移除，当前没有任何驱动源。框架保留：看板内建后
    // 这里改为返回宿主内建的驱动声明（届时不再读清单目录）。
    Vec::new()
}'''
assert old in s, "driver_plugins body changed; re-read the file"
p.write_text(s.replace(old, new)); print("driver_plugins ok")
PY
```

同时删掉 `session_driver.rs:1100-1115` 那段 `DRIVER_CONTRACT` 测试（它读看板契约；Task 1 已迁文件，但该测试属于插件驱动语义）。删除后确认：

```bash
grep -n "DRIVER_CONTRACT\|driver_contract" yi-agent-rs/crates/yi-agent-app-server/src/session_driver.rs
```

Expected: 无输出。

- [ ] **Step 3: `tick.rs` 去掉 grant 与 admission**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs")
s = p.read_text()
s = s.replace('''    // 驱动闸门只装配一次，本拍所有 (项目, 插件) 共用。取不到实例根时
    // **不放行任何驱动动作**：一个猜不出的实例根意味着读不到真实授权表，
    // 而"读不到就放行"正是这套闸门要防的事。
    let gate = crate::plugin_manager::GrantGate::new(instance_home);
    // 插件准入：本拍起出的所有会话共用一份（同一个实例根就是同一个准入表）。
    // 它记录"哪些 turn 还没结束"，排空屏障靠它判断能不能关。
    let admission = yi_agent_plugins::Admission::new(instance_home);
''', "")
s = s.replace("                driver_gate: Some(&gate as &dyn crate::session_driver::DriverGate),",
              "                driver_gate: None,")
p.write_text(s); print("tick ok")
PY
grep -n "GrantGate\|yi_agent_plugins\|admission" yi-agent-rs/crates/yi-agent-app-server/src/server/driver/tick.rs
```

Expected: 无输出。

- [ ] **Step 4: 删会话与回合里的插件字段**

```bash
grep -rn "plugin_bindings\|turn_permit\|yi_agent_plugins" yi-agent-rs/crates/yi-agent-app-server/src --include='*.rs' | grep -v '/target/' | head -20
```

按结果：
- `thread_store.rs:153` 删 `pub plugin_bindings: Vec<yi_agent_plugins::Binding>`；所有构造点（约 10 处 `plugin_bindings: Vec::new()`）一并删。
- `session.rs:173` 删 `turn_permit` 字段。
- `turn/start.rs:88-98` 删 `plugin_bindings` 参数；`turn/mod.rs:90-96` 删 `admission` 参数。
- 删 `thread_store.rs:5042-5100` 里 `plugin_bindings` 的两个测试。

```bash
cargo build -p yi-agent-app-server 2>&1 | grep -E "^error" -A 4 | head -40
```

Expected: 逐步收敛。注意 `server/tests/thread_lifecycle.rs` 与 `session_driver_tests.rs` 里 `superpowers_kanban_*` 的引用——那些是 dev-dependency，已随 Step 1 删除，需要一并删掉对应测试函数。

- [ ] **Step 5: 删 `protocol.rs` 的插件错误码**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs")
s = p.read_text()
import re
# 删 fn plugin_query_error 整段（含其文档注释），保留其余
start = s.find("    pub fn plugin_query_error(")
if start != -1:
    # 向前吃掉文档注释
    doc_start = s.rfind("    ///", 0, start)
    # 向前找到该 fn 的结束大括号
    depth = 0; end = start
    for i in range(s.find("{", start), len(s)):
        if s[i] == "{": depth += 1
        elif s[i] == "}":
            depth -= 1
            if depth == 0: end = i + 1; break
    s = s[:doc_start] + s[end:]
p.write_text(s); print("protocol ok")
PY
grep -n "plugin_query_error\|plugin_unavailable\|plugin_not_installed\|plugin_rejected\|plugin_disabled" yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs
```

Expected: 只剩测试 `plugin_query_error_numbers_each_reason_without_renumbering`，一并删除该 `#[test]` 函数。

- [ ] **Step 6: 测试与提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo test -p yi-agent-app-server 2>&1 | tail -10
cd .. && git add -A yi-agent-rs/crates/yi-agent-app-server
git commit -m "refactor: 删除 app-server 插件模块，session_driver 摘除插件驱动源"
```

Expected: `test result: ok`。若 `session_driver_tests.rs` 有大量看板夹具测试需要删，允许分两次提交，但**不得**留下 `#[ignore]`。

---

### Task 7: P1 — 删除 CLI 的 plugins 子命令

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent/src/plugins_cmd.rs`
- Modify: `yi-agent-rs/crates/yi-agent/src/main.rs:12,206-212`
- Modify: `yi-agent-rs/crates/yi-agent/src/cli.rs`（`Command::Plugins` 定义，按 grep 定位）
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml:28`
- Delete: `yi-agent-rs/crates/yi-agent/tests/plugins_*.rs`

**Interfaces:**
- Consumes: Task 6（app-server 插件 RPC 已删，`plugins_cmd` 无法再编译）
- Produces: CLI 不再有 `plugins` 子命令。

- [ ] **Step 1: 定位 `Command::Plugins` 定义**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
grep -rn "Plugins" yi-agent-rs/crates/yi-agent/src --include='*.rs' | grep -v "plugins_cmd.rs" | head -10
```

Expected: 找到 `enum Command { ... Plugins { action: PluginsAction } ... }` 与 `PluginsAction` 枚举定义所在文件（预期在 `main.rs` 或 `cli.rs`）。

- [ ] **Step 2: 删除文件、枚举与分发**

```bash
git rm yi-agent-rs/crates/yi-agent/src/plugins_cmd.rs
ls yi-agent-rs/crates/yi-agent/tests/ | grep -i "plugin"
```

把 `plugins_*.rs` 测试文件逐个 `git rm`。然后按 Step 1 定位结果，删除：
- `mod plugins_cmd;`（main.rs:12）
- `Command::Plugins { .. } => { ... }` 整个分支（main.rs:206-212）
- `Plugins` 变体与 `PluginsAction` 枚举定义

```bash
sed -i '' '/^yi-agent-plugins = /d' yi-agent-rs/crates/yi-agent/Cargo.toml
cd yi-agent-rs && cargo build -p yi-agent 2>&1 | grep -E "^error" -A 4 | head -30
```

Expected: 收敛到 `Finished`。

- [ ] **Step 3: 处理 `session_store.rs` 的插件引用**

```bash
grep -n "plugin" yi-agent-rs/crates/yi-agent/src/session_store.rs | head
```

按结果删除插件相关字段与方法。

- [ ] **Step 4: 测试与提交**

```bash
cargo test -p yi-agent --lib 2>&1 | tail -6
cd .. && git add -A yi-agent-rs/crates/yi-agent
git commit -m "refactor: 删除 CLI plugins 子命令"
```

---

### Task 8: P1 — 删除 runtime 的插件监督胶水与 lifecycle demand

**Files:**
- Modify: `yi-agent-rs/crates/yi-agent-runtime/src/supervise.rs`（`WantedPlugins`、`register_plugin_sockets`）
- Modify: `yi-agent-rs/crates/yi-agent-runtime/Cargo.toml`（若声明了 `yi-agent-plugins`）
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/types.rs:399-415`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/client.rs:407-445`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/preview.rs:135,152,212`
- Modify: `yi-agent-rs/crates/yi-agent-lifecycle/src/authorization.rs:182-210`
- Modify: `yi-agent-rs/crates/yi-agent-supervisors/src/lifecycle/{demands,guardian}.rs`
- Delete: `yi-agent-rs/crates/yi-agent-supervisors/tests/guardian_control.rs` 中 `the_serving_guardian_honours_plugin_demand`

**Interfaces:**
- Consumes: Task 4/5/6（`register_plugin_sockets` 已不存在）
- Produces: lifecycle 不再有 `AcquirePluginDemand`/`ReleasePluginDemand` 控制请求；`preview.counts.plugins` 字段删除。

- [ ] **Step 1: 删 runtime 的监督胶水**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
grep -rn "register_plugin_sockets\|WantedPlugins\|plugin_socket" yi-agent-rs/crates/yi-agent-runtime/src yi-agent-rs/crates/yi-agent-subagent/src --include='*.rs' | grep -v '/target/' | head -15
```

按结果删除调用点与 `WantedPlugins` 结构体。`serve_managed*` 系列函数若只为 demand 存在则一并删；若被非插件路径使用（真机受管 runtime），保留但去掉 `wanted` 参数。

```bash
cd yi-agent-rs && cargo build -p yi-agent-runtime 2>&1 | grep -E "^error" -A 4 | head -30
```

- [ ] **Step 2: 删 lifecycle 的 demand 控制请求**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/crates/yi-agent-lifecycle/src/types.rs"); s = p.read_text()
s = s.replace('''    AcquirePluginDemand {''', '''    // removed: AcquirePluginDemand {''')
p.write_text(s); print("marker only - see next step")
PY
sed -n '390,425p' yi-agent-rs/crates/yi-agent-lifecycle/src/types.rs
```

读取实际内容后，删除 `AcquirePluginDemand` 与 `ReleasePluginDemand` 两个变体（含字段与文档注释），并同步删 `client.rs:407-445` 的 `acquire_plugin_demand`/`release_plugin_demand`/`plugin_demand` 三个方法。

- [ ] **Step 3: 删 preview 的 plugin 计数**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/crates/yi-agent-lifecycle/src/preview.rs"); s = p.read_text()
s = s.replace('pub const KIND_PLUGIN: &str = "plugin";\n', "")
s = s.replace("            KIND_PLUGIN => counts.plugins += 1,\n", "")
s = s.replace("            || counts.plugins > 0", "")
p.write_text(s); print("preview ok")
PY
grep -n "plugins" yi-agent-rs/crates/yi-agent-lifecycle/src/preview.rs | head
```

按结果删 `PluginCounts.plugins` 字段及其测试断言。**注意**：`|| counts.plugins > 0` 是「要不要二次确认」的判据之一，删除后确认前面那个条件的语法正确（可能留下 `|| ` 悬空）。

- [ ] **Step 4: 删 authorization 的 plugins 列表**

```bash
sed -n '180,215p' yi-agent-rs/crates/yi-agent-lifecycle/src/authorization.rs
```

删除 `plugins: Vec<String>` 字段及其文档注释，同步改构造点。

- [ ] **Step 5: 删 supervisors 的 demand 表与守护进程处理**

```bash
grep -rn "PluginDemandTable\|AcquirePluginDemand\|ReleasePluginDemand\|serve_plugin_demand" yi-agent-rs/crates/yi-agent-supervisors/src --include='*.rs' | head -15
```

删除 `lifecycle/demands.rs` 整文件（若只服务插件 demand）、`guardian.rs:3823,4184-4188` 的分支与 `serve_plugin_demand` 函数。

- [ ] **Step 6: 测试与提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo test -p yi-agent-lifecycle -p yi-agent-runtime 2>&1 | tail -8
cargo test -p yi-agent-supervisors 2>&1 | tail -6
cd .. && git add -A yi-agent-rs/crates
git commit -m "refactor: 删除 runtime 插件监督胶水与 lifecycle plugin demand"
```

---

### Task 9: P1 — 删除 `yi-agent-plugins` crate 本体

这是最后一块后端。前面所有依赖方都已消失，现在才能删它。

**Files:**
- Delete: `yi-agent-rs/crates/yi-agent-plugins/`（整个目录）
- Modify: `yi-agent-rs/Cargo.toml:20,48`
- Modify: `yi-agent-rs/.config/nextest.toml:75`
- Delete: `yi-agent-rs/crates/yi-agent/src/tests/plugins_maintenance_daemon.rs`（若存在）
- Modify: `yi-agent-rs/crates/yi-agent/Cargo.toml:28`（若尚未删）

**Interfaces:**
- Consumes: Task 4–8 必须全部完成（否则编译会失败）
- Produces: workspace 不再有 `yi-agent-plugins` 成员。

- [ ] **Step 1: 确认没有任何依赖方残留**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
grep -rn "yi-agent-plugins\|yi_agent_plugins" yi-agent-rs desktop/src-tauri --include='*.rs' --include='*.toml' | grep -v '/target/' | grep -v "crates/yi-agent-plugins/"
```

Expected: **无输出**。有输出则回到对应任务补齐，不要继续。

- [ ] **Step 2: 删除 crate 与 workspace 登记**

```bash
git rm -r yi-agent-rs/crates/yi-agent-plugins
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/Cargo.toml"); s = p.read_text()
s = s.replace('    "crates/yi-agent-plugins",\n', "")
s = s.replace('yi-agent-plugins = { path = "crates/yi-agent-plugins" }\n', "")
p.write_text(s); print("workspace ok")
PY
```

- [ ] **Step 3: 清 nextest 配置里的插件测试组**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("yi-agent-rs/.config/nextest.toml"); s = p.read_text()
s = s.replace(" + binary_id(yi-agent::plugins_maintenance_daemon)", "")
p.write_text(s); print("nextest ok")
PY
grep -n "plugin" yi-agent-rs/.config/nextest.toml
```

Expected: 无输出。

- [ ] **Step 4: 全 workspace 编译与测试**

```bash
cd yi-agent-rs
cargo build --workspace 2>&1 | tail -5
cargo test --workspace --no-run 2>&1 | grep -E "^error" | head -20
```

Expected: `Finished`；无 error。

- [ ] **Step 5: 提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git add -A yi-agent-rs
git commit -m "refactor: 删除 yi-agent-plugins crate"
```

---

### Task 10: P2 — 删除桌面端 `plugin_host`

**Files:**
- Delete: `desktop/src-tauri/src/plugin_host/`（10 文件，3539 行）
- Delete: `desktop/src-tauri/tests/plugin_host_runtime.rs`、`plugin_probe.rs`
- Modify: `desktop/src-tauri/src/lib.rs:8,16,50-56,76,87,112-113,122-126,153`
- Modify: `desktop/src-tauri/src/bridge.rs`（`plugin_host_identity`、`plugin_bind_host`）
- Modify: `desktop/src-tauri/Cargo.toml:20-22,65`
- Modify: `desktop/src-tauri/src/runtime_lifecycle.rs`（`runtime_plugin_demand_*`）

**Interfaces:**
- Consumes: Task 9（`yi-agent-plugins` crate 已不存在）
- Produces: Tauri 不再注册任何插件命令；`plugin-probe` feature 消失。

- [ ] **Step 1: 删模块与依赖**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git rm -r desktop/src-tauri/src/plugin_host
git rm desktop/src-tauri/tests/plugin_host_runtime.rs desktop/src-tauri/tests/plugin_probe.rs
sed -i '' '/^yi-agent-plugins = /d' desktop/src-tauri/Cargo.toml
```

- [ ] **Step 2: 删 lib.rs 的全部插件挂接**

```bash
python3 - <<'PY'
import pathlib, re
p = pathlib.Path("desktop/src-tauri/src/lib.rs"); s = p.read_text()
# 1) 模块声明与 feature 注释
s = s.replace("// 由 `plugin-probe` feature 单独门控（见 `plugin_host/mod.rs`）。\n", "")
s = s.replace("pub mod plugin_host;\n", "")
# 2) probe 分支（整块 if let）
s = re.sub(r"    #\[cfg\(all\(desktop, feature = \"plugin-probe\"\)\)\]\n"
           r"    if let Some\(parsed\) = plugin_host::run::ProbeOptions::from_args\(std::env::args\(\)\) \{.*?\n    \}\n",
           "", s, flags=re.S)
# 3) host state
s = s.replace("    let plugin_host_state = plugin_host::host_state();\n", "")
s = s.replace("        .manage(std::sync::Arc::clone(&plugin_host_state))\n", "")
# 4) 命令注册
for cmd in [
 "            runtime_lifecycle::runtime_plugin_demand_acquire,\n",
 "            runtime_lifecycle::runtime_plugin_demand_release,\n",
 "            plugin_host::host::open_plugin_view,\n",
 "            plugin_host::host::close_plugin_view,\n",
 "            plugin_host::host::plugin_committed_activation,\n",
 "            bridge::plugin_host_identity,\n",
 "            bridge::plugin_bind_host,\n",
]:
    s = s.replace(cmd, "")
# 5) protocol 注册
s = s.replace("    let builder = plugin_host::host::register_protocol(builder, plugin_host_state);\n", "")
p.write_text(s); print("lib.rs ok")
PY
grep -n "plugin" desktop/src-tauri/src/lib.rs
```

Expected: 无输出。

- [ ] **Step 3: 删 `bridge.rs` 与 `runtime_lifecycle.rs` 的插件命令**

```bash
grep -n "plugin" desktop/src-tauri/src/bridge.rs desktop/src-tauri/src/runtime_lifecycle.rs | head -20
```

按结果删除 `plugin_host_identity`、`plugin_bind_host`、`runtime_plugin_demand_acquire`、`runtime_plugin_demand_release` 四个 `#[tauri::command]` 函数及其辅助代码。

- [ ] **Step 4: 编译验证**

```bash
cd desktop/src-tauri && cargo build 2>&1 | grep -E "^error" -A 4 | head -30
```

Expected: 收敛到 `Finished`。

- [ ] **Step 5: 提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git add -A desktop/src-tauri
git commit -m "refactor: 删除桌面端 plugin_host 与插件 Tauri 命令"
```

---

### Task 11: P2 — 删除前端插件 UI 与挂接

**Files:**
- Delete: `desktop/src/components/{PluginView,PluginCatalog,SettingsPluginsTab}.tsx` 及 `.test.tsx`
- Delete: `desktop/src/hooks/{usePlugins.ts,usePlugins.test.ts,usePluginDemand.ts,usePluginDemand.test.tsx}`
- Delete: `desktop/src/lib/pluginHost/`（整个目录）
- Delete: `desktop/src/lib/{pluginDemand.ts,pluginDemand.test.ts,pluginDemandRegistry.ts,pluginDemandRegistry.test.ts,pluginSettings.ts,pluginSettings.test.ts}`
- Modify: `desktop/src/App.tsx:101,133,832,3796`
- Modify: `desktop/src/components/SettingsDialog.tsx:13,125,135,137,425`
- Modify: `desktop/src/lib/routes.ts:47-48`
- Modify: `desktop/src/index.css`
- Modify: `desktop/package.json:15`
- Modify: `desktop/src/lib/skills.ts`、`mcp.ts`、`models.ts`（只改注释里的引用）

**Interfaces:**
- Consumes: Task 10（Tauri 命令已删，前端调用会失败）
- Produces: 设置面板无「插件」tab；`App.tsx` 无插件视图分支。

- [ ] **Step 1: 删文件**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git rm desktop/src/components/PluginView.tsx desktop/src/components/PluginView.test.tsx \
       desktop/src/components/PluginCatalog.tsx desktop/src/components/PluginCatalog.test.tsx \
       desktop/src/components/SettingsPluginsTab.tsx desktop/src/components/SettingsPluginsTab.test.tsx \
       desktop/src/hooks/usePlugins.ts desktop/src/hooks/usePlugins.test.ts \
       desktop/src/hooks/usePluginDemand.ts desktop/src/hooks/usePluginDemand.test.tsx \
       desktop/src/lib/pluginDemand.ts desktop/src/lib/pluginDemand.test.ts \
       desktop/src/lib/pluginDemandRegistry.ts desktop/src/lib/pluginDemandRegistry.test.ts \
       desktop/src/lib/pluginSettings.ts desktop/src/lib/pluginSettings.test.ts
git rm -r desktop/src/lib/pluginHost
```

- [ ] **Step 2: 删 App.tsx 挂接**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("desktop/src/App.tsx"); s = p.read_text()
s = s.replace('import { pluginProjectPaths } from "./lib/pluginSettings";\n', "")
s = s.replace('import { usePluginDemand } from "./hooks/usePluginDemand";\n', "")
s = s.replace("  const pluginProjects = usePluginDemand();\n", "")
p.write_text(s); print("App.tsx ok")
PY
grep -n "plugin\|Plugin" desktop/src/App.tsx
```

Expected: 只剩注释（3796 行附近）与可能残留的视图渲染。逐个按实际代码删除：任何 `pluginProjects` 参数传递、`<PluginView` 渲染块、以及引用已删模块的 import。

- [ ] **Step 3: 删设置面板的插件 tab**

```bash
sed -n '25,60p' desktop/src/components/SettingsDialog.tsx
sed -n '120,145p' desktop/src/components/SettingsDialog.tsx
sed -n '415,435p' desktop/src/components/SettingsDialog.tsx
```

按实际结构删除：
- `import { SettingsPluginsTab }`（:13）
- tab 表里的「插件」项（:27 附近的表，找到 `id: "plugins"` 一项）
- `<SettingsPluginsTab ...>` 渲染块（:425 附近）
- props 定义里的 `pluginsRpc`/`pluginProjects`/`pluginProject`（:125,135,137）

- [ ] **Step 4: 删路由与样式**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("desktop/src/lib/routes.ts"); s = p.read_text()
s = s.replace('  pluginSettingsRead: "plugin/settings/read",\n', "")
s = s.replace('  pluginSettingsWrite: "plugin/settings/write",\n', "")
p.write_text(s); print("routes ok")
PY
grep -n "plugin" desktop/src/index.css | head
```

按 grep 结果删除插件视图样式块（预期为 `.plugin-view` / `.plugin-frame` 一类选择器，成段删除）。

- [ ] **Step 5: 修其余文件里的注释引用**

```bash
grep -rn "pluginSettings\|SettingsPluginsTab" desktop/src --include='*.ts' --include='*.tsx' | grep -v '\.test\.'
```

`skills.ts:6`、`mcp.ts:2`、`models.ts:4` 只在注释里拿 `pluginSettings.ts` 作类比，把该引用改成同目录仍存在的文件（如 `skills.ts`、`models.ts` 互相引用即可），不要让注释指向已删文件。

- [ ] **Step 6: 删 npm 脚本**

```bash
sed -i '' '/"probe:plugin":/d' desktop/package.json
grep -n "plugin" desktop/package.json
```

Expected: 只剩 `@tauri-apps/plugin-*` 与 `@vitejs/plugin-react`（Tauri 官方，保留）。

- [ ] **Step 7: 前端验证**

```bash
cd desktop && npx tsc --noEmit 2>&1 | head -20 && npx vitest run 2>&1 | tail -10 && npm run build 2>&1 | tail -5
```

Expected: tsc 无错误；vitest 全绿；build 完成。

- [ ] **Step 8: 提交**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git add -A desktop
git commit -m "refactor: 删除前端插件 UI 与设置 tab"
```

---

### Task 12: P3 — 删除资产、脚本与门禁

**Files:**
- Move: `plugins/sdk/` → `plugins/superpowers-kanban/sdk/`（看板 UI 的唯一构建依赖）
- Modify: `plugins/superpowers-kanban/ui/package.json:13`（`file:../../sdk` → `file:../sdk`）
- Delete: `plugins/contracts/`（迁移后剩余）、`plugins/fixtures/`
- Delete: `scripts/plugins/`（27 文件）
- Modify: `yi-agent-rs/justfile`（9 个 `plugin-*` recipe + `ci:` 依赖）
- Modify: `.github/workflows/ci.yml:62-153`
- Modify: `scripts/rebuild.sh`
- Modify: `desktop/src-tauri/tauri.conf.json`（若引用 plugins 资源）

**Interfaces:**
- Consumes: Task 1（通用契约已迁出）、Task 9/10/11（无代码引用 `plugins/{contracts,sdk,fixtures}`）
- Produces: `plugins/` 只剩 `superpowers-kanban/`；`just ci` 的 `plugins` job 消失。

- [ ] **Step 1: 确认无代码引用**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
grep -rn "plugins/contracts\|plugins/sdk\|plugins/fixtures" yi-agent-rs desktop --include='*.rs' --include='*.toml' --include='*.ts' --include='*.tsx' --include='*.json' | grep -v '/target/' | grep -v node_modules
```

Expected: 无输出。有输出则先补对应任务。

- [ ] **Step 2: 先把 SDK 迁进看板目录（顺序不能反，否则看板 UI 类型解析断裂）**

`plugins/sdk` 是看板 UI 唯一的构建依赖，必须在删它之前迁到看板自己的目录内：

```bash
git mv plugins/sdk plugins/superpowers-kanban/sdk
sed -i '' 's|"@yi-agent/plugin-sdk": "file:../../sdk"|"@yi-agent/plugin-sdk": "file:../sdk"|' \
    plugins/superpowers-kanban/ui/package.json
grep -n "plugin-sdk" plugins/superpowers-kanban/ui/package.json
```

Expected: `"@yi-agent/plugin-sdk": "file:../sdk"`。

- [ ] **Step 3: 验证 SDK 迁移后看板 UI 仍能类型检查**

SDK 的 `dist/` 被 gitignore，必须先构建：

```bash
cd plugins/superpowers-kanban/sdk && npm ci && npm run build && ls dist/
cd ../ui && npm ci && npx tsc --noEmit && echo "UI TYPES OK"
```

Expected: `dist/` 有 `index.js` 与 `index.d.ts`；`UI TYPES OK`。

若这里失败，**不要继续**——回填前面的迁移步骤。

- [ ] **Step 4: 删目录**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git rm -r plugins/contracts plugins/fixtures scripts/plugins
ls plugins/
```

Expected: 只剩 `superpowers-kanban`（含其新迁入的 `sdk/`）。

- [ ] **Step 5: 删 justfile 的插件 recipe，保留看板门禁并改名（含补 SDK 构建）**

```bash
cd yi-agent-rs
grep -n "plugin-" justfile | head -20
```

删除 `plugin-workspace-check`、`plugin-ui-check`、`plugin-daemon-socket-check`、`plugin-contracts-check`、`plugin-boundary-check`、`plugin-acceptance-check`、`plugin-fault-matrix`、`plugin-check`、`plugin-release-check` 九个 recipe。

把看板的两个门禁改名，并**补上 SDK 构建**（原 `plugin-ui-check` 缺这一步，只因本地 `dist/` 早已存在才没暴露）：

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("justfile"); s = p.read_text()
s = s.replace("# 插件工作区：", "# 看板工作区：")
s = s.replace("plugin-workspace-check:", "kanban-workspace-check:")
s = s.replace("plugin-ui-check:", "kanban-ui-check:")
# 在 kanban-ui-check 的 npm ci 前插入 SDK 构建
old = """kanban-ui-check:
    cd ../plugins/superpowers-kanban/ui && npm ci"""
new = """kanban-ui-check:
    cd ../plugins/superpowers-kanban/sdk && npm ci
    cd ../plugins/superpowers-kanban/sdk && npm run build
    cd ../plugins/superpowers-kanban/ui && npm ci"""
assert old in s, "kanban-ui-check shape changed"
s = s.replace(old, new)
p.write_text(s); print("renamed")
PY
grep -n "kanban-workspace-check\|kanban-ui-check\|superpowers-kanban/sdk" justfile
```

Expected: 两个 `kanban-*` recipe 存在，且 `kanban-ui-check` 含两行 `sdk` 构建。

- [ ] **Step 6: 从 `ci:` 依赖里去掉 `plugin-release-check`**

```bash
python3 - <<'PY'
import pathlib
p = pathlib.Path("justfile"); s = p.read_text()
old = "ci: fmt-check lint test-count-check test build bindings-check secret-check npm-version-check ios-version-check release-env-check tag-gate-check plugin-release-check build-env-check"
new = "ci: fmt-check lint test-count-check test build bindings-check secret-check npm-version-check ios-version-check release-env-check tag-gate-check build-env-check"
assert old in s, "ci line shape changed"
p.write_text(s.replace(old, new)); print("ci ok")
PY
git rm scripts/test_check_plugin_release.sh 2>/dev/null || true
```

- [ ] **Step 7: 删 CI workflow 的 plugins job**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
sed -n '55,160p' .github/workflows/ci.yml
```

把整个 `plugins:` job（约 :62-155）删除，同时删除对 `plugins/superpowers-kanban` 的 path filter。**保留**看板相关的 steps——若不删 job 而是改名，需保证它仍跑 `kanban-workspace-check`/`kanban-ui-check`。

- [ ] **Step 8: 改 `rebuild.sh`**

```bash
grep -n "plugin\|build_plugin\|PLUGIN_DIR" scripts/rebuild.sh | head -15
```

保留 `build_plugin`（它编的是看板二进制），把命名改中性：`PLUGIN_DIR` → `KANBAN_DIR`，`build_plugin` → `build_kanban`，子命令 `plugin` 保留但帮助文案改成「看板」。若用户已习惯 `./scripts/rebuild.sh plugin`，保留子命令名以免破坏肌肉记忆，只改内部变量名。

- [ ] **Step 9: 提交**

```bash
git add -A plugins scripts yi-agent-rs/justfile .github/workflows/ci.yml
git commit -m "chore: 删除插件平台资产与门禁，看板门禁改名保留"
```

---

### Task 13: P4 — 文档与收尾

**Files:**
- Delete: `docs/project-management/yi-agent-plugins.md`
- Modify: `docs/project-management/README.md:26`（模块索引行与计数）
- Modify: `docs/project-management/superpowers-kanban.md`（删插件形态描述）
- Modify: `docs/project-management/bug-list.md`（插件条目结案）
- Modify: `CLAUDE.md`（门禁数量描述）
- Modify: `yi-agent-rs/crates/yi-agent-app-server/.test-count-baseline`（删 118 条 plugin 条目）

**Interfaces:**
- Consumes: Task 1–12 全部完成
- Produces: `just ci` 全绿。

- [ ] **Step 1: 删模块文档并修索引**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
git rm docs/project-management/yi-agent-plugins.md
grep -n "yi-agent-plugins\|superpowers-kanban" docs/project-management/README.md
```

删除 `| yi-agent-plugins | 86 / 86 | ... |` 那一行，并在末尾「完成 / 总计」计数里同步减去。

- [ ] **Step 2: 改写看板模块文档**

`docs/project-management/superpowers-kanban.md` 第 59、76 行等提到「宿主通用插件核心」「插件发布 tag 门禁」的段落，改写为：看板是独立 workspace，不再以插件形式发布；插件平台已于 2026-11-25 移除。**保留**看板自身功能清单与验证命令。

- [ ] **Step 3: 清理测试计数基线**

```bash
cd yi-agent-rs
bash scripts/test-count-guard.sh 2>&1 | tail -20
```

按输出里 `MISSING` 的条目，从 `crates/yi-agent-app-server/.test-count-baseline` 删除对应行（预期 118 条含 `plugin` 的条目）。修完再跑：

```bash
bash scripts/test-count-guard.sh 2>&1 | tail -5
```

Expected: 退出码 0。

- [ ] **Step 4: 全量 CI**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform/yi-agent-rs
cargo fmt --all
just ci 2>&1 | tail -15
```

Expected: `CI passed`。

- [ ] **Step 5: 验收 grep**

```bash
cd /Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/yi-agent/.worktrees/remove-plugin-platform
echo "--- backend ---"
grep -rn "yi_agent_plugins\|yi-agent-plugins" yi-agent-rs --include='*.rs' --include='*.toml' | grep -v '/target/' || echo "clean"
echo "--- desktop ---"
grep -rn "plugin_host\|PluginView\|SettingsPluginsTab\|usePlugins\b" desktop/src desktop/src-tauri/src || echo "clean"
echo "--- remaining 'plugin' in crates (expect only tauri-plugin / ToolSource / Extension) ---"
grep -rni "plugin" yi-agent-rs/crates --include='*.rs' | grep -v '/target/' | grep -vi "tauri-plugin" | head -20
```

Expected: 前两组 `clean`；第三组最多剩注释里的历史说明，无代码标识符。

- [ ] **Step 6: 提交并合并**

```bash
git add -A docs CLAUDE.md yi-agent-rs/crates/yi-agent-app-server/.test-count-baseline
git commit -m "docs: 同步插件平台移除后的项目进度与基线"
git log --oneline main..HEAD
```

确认无遗漏后按 `finishing-a-development-branch` 流程合并回 `main`，在合并结果上再跑一次 `just ci`。

---

## 自检记录

**Spec 覆盖检查：**

| Spec 要求 | 对应任务 |
|---|---|
| 2.1 `ToolSource::Plugin` 改名不删 | Task 3 |
| 2.2 通用契约夹具迁移 | Task 1 |
| 2.3 `NAMESPACE` 保留、文件名去插件化 | Task 2 |
| 3.3 P1 后端删除 | Task 4–9 |
| 3.4 P2 桌面删除 | Task 10–11 |
| 3.5 P3 资产门禁 | Task 12 |
| 3.6 P4 文档收尾 | Task 13 |
| `session_driver` 保留、摘插件源 | Task 6 Step 2–3 |
| 看板门禁改名保留 | Task 12 Step 3 |

**实施中必须遵守的决定：**

1. **看板 UI 依赖的 SDK 迁到看板目录内，方案已定死。**

   `plugins/superpowers-kanban/ui/package.json` 里依赖 `@yi-agent/plugin-sdk: file:../../sdk`，
   并且 SDK 的 `dist/` 被 `.gitignore:81` 忽略——也就是说这个包**必须先构建**才有
   `dist/index.d.ts` 供 `tsc --noEmit` 解析。而 `plugin-ui-check` 只跑 `npm ci` +
   `tsc --noEmit` + `vitest run`，**不构建 SDK**；本地能过是因为 `plugins/sdk/dist`
   早已存在。这是既有隐患，迁移时必须一并修掉。

   Task 12 里执行（顺序不能反）：

   ```bash
   # 1) 迁目录
   git mv plugins/sdk plugins/superpowers-kanban/sdk
   # 2) 改 UI 的依赖路径
   sed -i '' 's|"@yi-agent/plugin-sdk": "file:../../sdk"|"@yi-agent/plugin-sdk": "file:../sdk"|' \
       plugins/superpowers-kanban/ui/package.json
   # 3) 在 UI 门禁里先构建 SDK，否则全新 checkout 上 tsc 找不到类型
   #    在 justfile 的 kanban-ui-check 里，npm ci 之前加一行：
   #    cd ../plugins/superpowers-kanban/sdk && npm ci && npm run build
   # 4) 重装 UI 依赖使软链指向新位置
   cd plugins/superpowers-kanban/ui && npm ci
   ```

   验证：`cd plugins/superpowers-kanban/sdk && rm -rf dist && npm run build` 后
   `cd ../ui && npx tsc --noEmit` 必须零错误。

   不允许保留 `plugins/sdk` 原地不同——那会在 `plugins/` 下留下一个名为
   `plugin-sdk` 的包，违反「不再有任何插件概念」。

2. **`SkillScope::Managed` 变体保留。** 它被 `skills/src/service.rs:189` 与 `runtime/src/live_settings/prompt.rs:308` 的排序逻辑使用。删变体要改排序，属于无关重构。改名 `plugin`→`provider` 已足够去插件语汇。

3. **看板 crate 的 `managed` 模式保留。** `superpowers-kanban-runner/src/managed.rs` 读 `YI_AGENT_PLUGIN_*` 环境变量，是看板自己的受管启动协议，不属于被删的平台。它读不到变量时走 standalone，功能不受影响。后续内建时再替换。

**类型一致性：** Task 3 产出的 `ToolSource::Extension` / `provider` 命名在 Task 4–13 中未被再次引用（那些任务只删不增），无跨任务签名冲突。
