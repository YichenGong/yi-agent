# Remote SSH 远端版本管理加固 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在保持 `DEFAULT_BINARY_VERSION` 与桌面 App 版本强绑定的前提下，完成 Remote SSH 远端版本管理的 6 项加固：精确版本探测、`remote_arch` 自动纠正、`force_reinstall` 强制重装、运行版本透出与切换引导、握手期版本偏斜检测、以及监督循环二进制缺失自愈。

**Architecture:** 后端逻辑集中在 `desktop/src-tauri/src/remote/probe.rs` 与 `desktop/src-tauri/src/bridge.rs`，通过单行 SSH 探测返回原始版本串、将 `remote_arch` 降级为乐观并行缓存、在 `Sidecar` 内维护槽位级 `running_versions` 并在监督循环识别退出码 127 做单次自愈；前端在 `desktop/src/lib/remoteVersionSkew.ts` 实现纯函数版本比较，并在 `RemoteSettings.tsx`、`useRemoteEnvironments.ts`、`handshakeRecovery.ts` 与 `App.tsx` 完成状态展示、一键切换与升级引导。

**Tech Stack:** Rust (Tauri v2 `desktop/src-tauri`), TypeScript / React / Vitest (`desktop/`).

## Global Constraints

- 保持 `DEFAULT_BINARY_VERSION`（`desktop/src-tauri/src/remote/profile.rs`）与 `desktop/src-tauri/tauri.conf.json` 强绑定，不解耦。
- `remote.json` 保持 `CONFIG_VERSION = 2`，不做破坏性 schema 变更。
- 所有新增 IPC 字段（`force_reinstall`、`defaultBinaryVersion`、`runningVersion`、`errorCode = "remote_binary_missing"`）必须向后兼容旧调用方。
- `probe_command` 必须保持单行且不嵌套 `ssh`。
- 所有前端用户可见文案必须同时补齐 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `desktop/src/lib/i18n/messages/en/settings.ts`（及必要时的公共消息文件）。
- 遵循仓库分支与 CI 规范：在 `yi-agent-rs/` 外（本计划主要改动 `desktop/`），Rust 侧用 `cd desktop/src-tauri && cargo test --lib` 与 `cargo clippy --all-targets`，前端用 `cd desktop && npx vitest run` 与 `npm run typecheck` 验证；合并前后按 `CLAUDE.md` 执行 `just ci`。
- 完成最后一步时同步更新 `docs/project-management/remote-ssh.md`。

---

### Task 1: 探测阶段精确版本匹配（`probe.rs`）

**Files:**
- Modify: `desktop/src-tauri/src/remote/probe.rs:28-201`
- Modify: `desktop/src-tauri/src/bridge.rs:1802`（同步更新 `parse_probe(&output, version)` 调用）

**Interfaces:**
- Consumes: `crate::remote::argv::remote_binary_expr`, `crate::remote::profile::version_is_safe`
- Produces:
  - `pub struct RemoteProbe { pub target: &'static str, pub version_installed: bool, pub reported_version: Option<String>, pub tools: RemoteTools, pub prev_version: Option<String> }`
  - `pub fn extract_reported_version(line: &str) -> Option<&str>`
  - `pub fn version_matches(reported_line: &str, expected: &str) -> bool`
  - `pub fn parse_probe(output: &str, expected_version: &str) -> Result<RemoteProbe, String>`

- [ ] **Step 1: Write failing unit tests in `desktop/src-tauri/src/remote/probe.rs`**

在 `desktop/src-tauri/src/remote/probe.rs` 的 `mod tests` 中添加精确版本匹配与 `parse_probe` 测试：

```rust
    #[test]
    fn extract_reported_version_handles_clap_and_bare_formats() {
        assert_eq!(extract_reported_version("yi-agent 0.1.31"), Some("0.1.31"));
        assert_eq!(
            extract_reported_version("yi-agent 0.1.31-dev"),
            Some("0.1.31-dev")
        );
        assert_eq!(extract_reported_version("v0.1.31"), Some("0.1.31"));
        assert_eq!(extract_reported_version("0.1.31"), Some("0.1.31"));
        assert_eq!(extract_reported_version("   "), None);
    }

    #[test]
    fn version_matches_rejects_prefix_and_prerelease_skew() {
        assert!(version_matches("yi-agent 0.1.31", "0.1.31"));
        assert!(!version_matches("yi-agent 0.1.31", "0.1.3"));
        assert!(!version_matches("yi-agent 0.1.31-dev", "0.1.31"));
        assert!(!version_matches("", "0.1.31"));
    }

    #[test]
    fn parse_probe_checks_exact_reported_version() {
        let exact = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let probed = parse_probe(exact, "0.1.31").unwrap();
        assert!(probed.version_installed);
        assert_eq!(probed.reported_version.as_deref(), Some("0.1.31"));

        let dev = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31-dev\nYI_TOOLS=zstd\nYI_PREV_VER=\n";
        let probed_dev = parse_probe(dev, "0.1.31").unwrap();
        assert!(!probed_dev.version_installed);
        assert_eq!(probed_dev.reported_version.as_deref(), Some("0.1.31-dev"));

        let prefix = "YI_UNAME=Linux x86_64\nYI_BIN_VERSION=yi-agent 0.1.31\nYI_TOOLS=\nYI_PREV_VER=\n";
        let probed_prefix = parse_probe(prefix, "0.1.3").unwrap();
        assert!(!probed_prefix.version_installed);
    }
```

同时更新 `probe.rs` 内已有单测中对 `parse_probe(out)` 的调用为 `parse_probe(out, "0.1.30")`，以及 `probe_command_is_single_line_and_checks_version_tools_and_prev` 改为断言包含 `YI_BIN_VERSION=`。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop/src-tauri && cargo test --lib remote::probe::tests`
Expected: FAIL（`extract_reported_version` / `version_matches` 未定义，`parse_probe` 参数数量不匹配）。

- [ ] **Step 3: Implement exact version probe and parser**

在 `desktop/src-tauri/src/remote/probe.rs` 中：
1. `RemoteProbe` 新增 `pub reported_version: Option<String>`。
2. 更新 `probe_command(version: &str) -> String`，把 `YI_VERSION_OK` 替换为：
   ```rust
   "echo YI_UNAME=$(uname -sm); \
    if [ -x \"{bin}\" ]; then \
      V=$(\"{bin}\" --version 2>/dev/null | head -n 1); \
    else \
      V=''; \
    fi; \
    echo \"YI_BIN_VERSION=$V\"; \
    ..."
   ```
3. 实现 `extract_reported_version` 与 `version_matches`：
   ```rust
   pub fn extract_reported_version(line: &str) -> Option<&str> {
       let mut parts = line.split_whitespace();
       let first = parts.next()?;
       let raw = if first == "yi-agent" {
           parts.next()?
       } else {
           first
       };
       let trimmed = raw
           .strip_prefix('v')
           .filter(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
           .unwrap_or(raw);
       (!trimmed.is_empty()).then_some(trimmed)
   }

   pub fn version_matches(reported_line: &str, expected: &str) -> bool {
       extract_reported_version(reported_line) == Some(expected)
   }
   ```
4. 更新 `parse_probe(output: &str, expected_version: &str) -> Result<RemoteProbe, String>`：
   - 若 `tagged(output, "YI_BIN_VERSION=")` 为 `Some(raw)`，则 `reported_version = extract_reported_version(raw).map(str::to_string)`，`version_installed = version_matches(raw, expected_version)`；
   - 否则兼容旧标记：`reported_version = None`，`version_installed = tagged(output, "YI_VERSION_OK=") == Some("1")`。
5. 同步更新 `desktop/src-tauri/src/bridge.rs:1802` 为 `parse_probe(&output, version)?`（以及 `bridge.rs` 中所有调用 `parse_probe` 的单测）。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop/src-tauri && cargo test --lib remote::probe::tests`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/remote/probe.rs desktop/src-tauri/src/bridge.rs
git commit -m "fix(remote): match exact reported binary version in remote probe"
```

---

### Task 2: `remote_arch` 自动纠正与 `force_reinstall` 强制重装（`bridge.rs`）

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs:1482-1842`（`remote_connect`, `connect_remote`, `resolve_install_source`, `ensure_installed`）
- Test: `desktop/src-tauri/src/bridge.rs`（`mod tests` 中 `resolve_install_source` 与新增 `reconcile_prep_for_target` 单测）

**Interfaces:**
- Consumes: `crate::remote::probe::parse_probe`（Task 1）
- Produces:
  - `#[tauri::command] pub async fn remote_connect(app: AppHandle, server_id: String, from_path: Option<String>, force_reinstall: Option<bool>) -> Result<(), String>`
  - `fn resolve_install_source(from: Option<&Path>, force_reinstall: bool, version_installed: bool, prep: Result<Option<PathBuf>, String>) -> Result<Option<Option<PathBuf>>, String>`
  - `fn reconcile_prep_for_target(configured_arch: Option<&str>, probed_target: &str, prep: Result<Option<PathBuf>, String>) -> Result<Option<PathBuf>, String>`

- [ ] **Step 1: Write failing unit tests in `desktop/src-tauri/src/bridge.rs`**

在 `desktop/src-tauri/src/bridge.rs` 测试模块中更新现有 `resolve_install_source` 单测，并新增 `force_reinstall` 与 `reconcile_prep_for_target` 单测：

```rust
    #[test]
    fn force_reinstall_bypasses_version_installed_short_circuit() {
        let sidecar = PathBuf::from("/tmp/yi-agent");
        let res = resolve_install_source(None, true, true, Ok(Some(sidecar.clone()))).unwrap();
        assert_eq!(res, Some(Some(sidecar)));

        let err = resolve_install_source(None, true, true, Err("download failed".into()));
        assert!(err.is_err());
    }

    #[test]
    fn reconcile_prep_discards_result_when_probed_arch_differs_from_cached() {
        let wrong_sidecar = PathBuf::from("/tmp/wrong-arch-sidecar");
        let kept = reconcile_prep_for_target(
            Some("x86_64-unknown-linux-gnu"),
            "x86_64-unknown-linux-gnu",
            Ok(Some(wrong_sidecar.clone())),
        )
        .unwrap();
        assert_eq!(kept, Some(wrong_sidecar.clone()));

        let discarded = reconcile_prep_for_target(
            Some("x86_64-unknown-linux-gnu"),
            "aarch64-apple-darwin",
            Ok(Some(wrong_sidecar)),
        )
        .unwrap();
        assert_eq!(discarded, None);

        let discarded_err = reconcile_prep_for_target(
            Some("x86_64-unknown-linux-gnu"),
            "aarch64-apple-darwin",
            Err("stale arch download failed".into()),
        )
        .unwrap();
        assert_eq!(discarded_err, None);
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop/src-tauri && cargo test --lib bridge::tests::force_reinstall_bypasses`
Expected: FAIL（签名不匹配、`reconcile_prep_for_target` 未定义）。

- [ ] **Step 3: Implement `force_reinstall` and `remote_arch` auto-correction**

在 `desktop/src-tauri/src/bridge.rs` 中：
1. `remote_connect` 与 `connect_remote` 新增 `force_reinstall: Option<bool>` 参数，`let force = force_reinstall.unwrap_or(false);` 并传给 `ensure_installed`。
2. `resolve_install_source` 新增 `force_reinstall: bool`：
   ```rust
   fn resolve_install_source(
       from: Option<&Path>,
       force_reinstall: bool,
       version_installed: bool,
       prep: Result<Option<PathBuf>, String>,
   ) -> Result<Option<Option<PathBuf>>, String> {
       if from.is_none() && !force_reinstall && version_installed {
           return Ok(None);
       }
       prep.map(Some)
   }
   ```
3. 新增纯函数 `reconcile_prep_for_target`：
   ```rust
   fn reconcile_prep_for_target(
       configured_arch: Option<&str>,
       probed_target: &str,
       prep: Result<Option<PathBuf>, String>,
   ) -> Result<Option<PathBuf>, String> {
       if configured_arch == Some(probed_target) {
           prep
       } else {
           Ok(None)
       }
   }
   ```
4. 在 `ensure_installed` 中：
   - 移除 `bridge.rs:1805-1813` 的架构不符硬拒代码；
   - 改为 `let prep_result = reconcile_prep_for_target(server.remote_arch.as_deref(), target, prep_result);`；
   - 调用 `resolve_install_source(from, force_reinstall, probe.version_installed, prep_result)?`。
5. 在 `connect_remote`（`bridge.rs:1600-1605`）中，将回写条件从 `if task_server.remote_arch.is_none()` 改为：
   ```rust
   if task_server.remote_arch.as_deref() != Some(target.as_str()) {
       persist_remote_arch(&task_config, &task_server.id, target);
   }
   ```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop/src-tauri && cargo test --lib bridge::tests`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "feat(remote): support force_reinstall and auto-correct stale remote_arch"
```

---

### Task 3: 透出 `runningVersion`、`defaultBinaryVersion` 与监督循环二进制缺失自愈（`bridge.rs`）

**Files:**
- Modify: `desktop/src-tauri/src/bridge.rs:212-300`（`StatusPayload`, `Sidecar` 新增 `running_versions`）
- Modify: `desktop/src-tauri/src/bridge.rs:670-895`（`ExitVerdict`, `classify_exit_with_code`, `spawn` 监督循环自愈）
- Modify: `desktop/src-tauri/src/bridge.rs:1868-1940`（`remote_status_impl`, `remote_list`）
- Modify: `desktop/src-tauri/src/bridge.rs:2628-2655`（`spawn_remote_once` 记录 `running_version`）

**Interfaces:**
- Consumes: `ensure_installed`（Task 2）, `DEFAULT_BINARY_VERSION`（`crate::remote::profile`）
- Produces:
  - `StatusPayload` 新增 `runningVersion?: string`（camelCase，缺失时不序列化）
  - `remote_status` 每个槽位条目新增 `runningVersion?: string`
  - `remote_list` 返回体新增 `defaultBinaryVersion: string`
  - `errorCode = "remote_binary_missing"`（自愈失败或二次缺失时发射）
  - `fn classify_exit_with_code(exit_code: Option<i32>, stderr_tail: &str) -> ExitVerdict`

- [ ] **Step 1: Write failing unit tests in `desktop/src-tauri/src/bridge.rs`**

在 `desktop/src-tauri/src/bridge.rs` 的 `mod tests` 中添加测试：

```rust
    #[test]
    fn classify_exit_with_code_prioritizes_host_key_then_binary_missing() {
        assert_eq!(
            classify_exit_with_code(
                Some(127),
                "Host key verification failed.\n/home/u/.yi-agent/bin/0.1.31/yi-agent: not found"
            ),
            ExitVerdict::HostKeyUntrusted
        );
        assert_eq!(
            classify_exit_with_code(Some(127), ""),
            ExitVerdict::BinaryMissing
        );
        assert_eq!(
            classify_exit_with_code(
                Some(1),
                "bash: /home/u/.yi-agent/bin/0.1.31/yi-agent: No such file or directory"
            ),
            ExitVerdict::BinaryMissing
        );
        assert_eq!(
            classify_exit_with_code(Some(255), "ssh: connect to host example port 22: Connection refused"),
            ExitVerdict::Retry
        );
    }

    #[test]
    fn status_payload_includes_running_version_only_when_present() {
        let with_ver = status_payload(
            &SlotState::Connected,
            None,
            None,
            Some("0.1.31".to_string()),
        );
        let json = serde_json::to_value(&with_ver).unwrap();
        assert_eq!(json["runningVersion"], "0.1.31");

        let without_ver = status_payload(&SlotState::Disconnected, None, None, None);
        let json = serde_json::to_value(&without_ver).unwrap();
        assert!(json.get("runningVersion").is_none());
    }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop/src-tauri && cargo test --lib bridge::tests::classify_exit_with_code`
Expected: FAIL（`classify_exit_with_code` / `ExitVerdict::BinaryMissing` 未定义，`status_payload` 参数不匹配）。

- [ ] **Step 3: Implement `running_versions`, `defaultBinaryVersion`, and binary-missing self-heal**

在 `desktop/src-tauri/src/bridge.rs` 中：
1. `StatusPayload` 增加 `#[serde(skip_serializing_if = "Option::is_none")] running_version: Option<String>`，`status_payload` 增加 `running_version: Option<String>` 参数。
2. `Sidecar` 新增 `running_versions: Mutex<HashMap<ProfileKey, String>>` 及 `set_running_version` / `clear_running_version` / `running_version` 方法；在 `Sidecar::set_state` 中，当状态为 `SlotState::Disconnected | SlotState::Installing { .. }` 时自动 `clear_running_version(key)` 并传 `None`，否则读取当前 `running_version(key)` 附入 `StatusPayload`。
3. `spawn_remote_once` 在 `set_state(..., SlotState::Connecting, ...)` 之前调用 `app.state::<Sidecar>().set_running_version(key, version.clone())`。
4. `remote_status_impl` 在存在 `state.running_version(&key)` 时写入 `entry["runningVersion"] = Value::String(ver)`。
5. `remote_list` 在返回 JSON 中新增 `"defaultBinaryVersion": crate::remote::profile::DEFAULT_BINARY_VERSION`（闸门关闭时也可一并或仅开启时返回，统一两者都带 `"defaultBinaryVersion": crate::remote::profile::DEFAULT_BINARY_VERSION` 更稳妥）。
6. 扩展 `ExitVerdict` 增加 `BinaryMissing`，实现：
   ```rust
   fn is_binary_missing_error(stderr_tail: &str) -> bool {
       let lower = stderr_tail.to_ascii_lowercase();
       let mentions_bin = lower.contains("yi-agent") || lower.contains(".yi-agent/bin");
       let mentions_missing =
           lower.contains("no such file or directory") || lower.contains("not found");
       mentions_bin && mentions_missing
   }

   fn classify_exit_with_code(exit_code: Option<i32>, stderr_tail: &str) -> ExitVerdict {
       if is_host_key_error(stderr_tail) {
           ExitVerdict::HostKeyUntrusted
       } else if exit_code == Some(127) || is_binary_missing_error(stderr_tail) {
           ExitVerdict::BinaryMissing
       } else {
           ExitVerdict::Retry
       }
   }
   ```
7. 在 `spawn` 监督循环中：
   - 维护 `let mut self_healed_binary = false;`（`if reached_connected { consecutive_restarts = 0; self_healed_binary = false; }`）；
   - 在内层事件循环维护 `let mut last_exit_code: Option<i32> = None;`，在 `CommandEvent::Terminated(payload)` 时记录 `last_exit_code = payload.code;`；
   - 在 `matches!(key, ProfileKey::Remote(ref server_id)) && !reached_connected` 分支中，对 `classify_exit_with_code(last_exit_code, &tail)` 做 `match`：
     - `ExitVerdict::HostKeyUntrusted`：保持原有逻辑。
     - `ExitVerdict::BinaryMissing`：
       - 若 `!self_healed_binary`：置 `self_healed_binary = true`，发 `SlotState::Installing { stage: "probing", progress: None }`，在 `spawn_blocking` 中读取 `remote.json` 找到对应 `server`、`home`、`version` 并调用 `ensure_installed(&server, &home, &version, None, false, &progress)`（成功后若 `remote_arch` 变化同样调用 `persist_remote_arch`）。回到 async 后先检查 `is_current_generation` 与 `should_respawn`：若安装成功直接 `continue;`；若安装失败，则发 `Disconnected` + `errorCode = Some("remote_binary_missing".to_string())` + `unmark_desired` 并 `return`。
       - 若 `self_healed_binary` 已为 `true`：直接发 `Disconnected` + `Some(tail)`（空时兜底 `"remote yi-agent binary is missing"`）+ `Some("remote_binary_missing".to_string())` + `unmark_desired` 并 `return`。
     - `ExitVerdict::Retry`：照常进入退避重试。

- [ ] **Step 4: Run Rust tests and clippy**

Run: `cd desktop/src-tauri && cargo test --lib bridge::tests && cargo clippy --lib -- -D warnings`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src-tauri/src/bridge.rs
git commit -m "feat(remote): expose runningVersion and self-heal missing remote binary"
```

---

### Task 4: 前端版本偏斜纯函数模块与 `useRemoteEnvironments` 透传

**Files:**
- Create: `desktop/src/lib/remoteVersionSkew.ts`
- Create: `desktop/src/lib/remoteVersionSkew.test.ts`
- Modify: `desktop/src/hooks/useRemoteEnvironments.ts:33-160, 260-345`
- Modify: `desktop/src/hooks/useRemoteEnvironments.test.tsx`

**Interfaces:**
- Consumes: 后端 `StatusPayload.runningVersion` 与 `remote_status` 的 `runningVersion`（Task 3）
- Produces:
  - `export function parseServerVersion(initialized: Record<string, unknown>): string | null`
  - `export function parseSemverTriplet(version: string): [number, number, number] | null`
  - `export function isRemoteVersionOutdated(remoteVersion: string | null | undefined, localVersion: string | null | undefined): boolean`
  - `StatusEventPayload.runningVersion?: string | null`、`StatusRow.runningVersion?: string | null`

- [ ] **Step 1: Write failing tests in `desktop/src/lib/remoteVersionSkew.test.ts` and `useRemoteEnvironments.test.tsx`**

创建 `desktop/src/lib/remoteVersionSkew.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import {
  isRemoteVersionOutdated,
  parseSemverTriplet,
  parseServerVersion,
} from "./remoteVersionSkew";

describe("remoteVersionSkew", () => {
  it("extracts serverInfo.version from initialize response", () => {
    expect(parseServerVersion({ serverInfo: { version: "0.1.30" } })).toBe("0.1.30");
    expect(parseServerVersion({ serverInfo: { version: " 0.1.31-dev " } })).toBe("0.1.31-dev");
    expect(parseServerVersion({ serverInfo: {} })).toBeNull();
    expect(parseServerVersion({})).toBeNull();
  });

  it("parses semver triplets with optional leading v or prerelease suffix", () => {
    expect(parseSemverTriplet("0.1.31")).toEqual([0, 1, 31]);
    expect(parseSemverTriplet("v1.2.3-rc.1")).toEqual([1, 2, 3]);
    expect(parseSemverTriplet("invalid")).toBeNull();
  });

  it("detects outdated remote version without false positives", () => {
    expect(isRemoteVersionOutdated("0.1.30", "0.1.31")).toBe(true);
    expect(isRemoteVersionOutdated("0.1.31", "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated("0.2.0", "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated("0.1.31-dev", "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated(null, "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated("unknown", "0.1.31")).toBe(false);
  });
});
```

在 `desktop/src/hooks/useRemoteEnvironments.test.tsx` 中追加一条测试：验证 `remote_status` 快照与 `app-server://status/<id>` 事件中的 `runningVersion` 均正确写入 `statuses[id].runningVersion`，断开后清空为 `null`。

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/remoteVersionSkew.test.ts src/hooks/useRemoteEnvironments.test.tsx`
Expected: FAIL

- [ ] **Step 3: Implement `remoteVersionSkew.ts` and update `useRemoteEnvironments.ts`**

1. 创建 `desktop/src/lib/remoteVersionSkew.ts` 实现上述 3 个纯函数。
2. 更新 `desktop/src/hooks/useRemoteEnvironments.ts`：
   - `StatusEventPayload` 与 `StatusRow` 增加 `runningVersion?: string | null`；
   - `sameStatusRow` 比较 `a.runningVersion === b.runningVersion`；
   - 在 `remote_status` 快照映射与 `app-server://status/<id>` 事件回调中透传 `typeof raw === "string" && raw.trim() ? raw.trim() : null`。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/remoteVersionSkew.test.ts src/hooks/useRemoteEnvironments.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/remoteVersionSkew.ts desktop/src/lib/remoteVersionSkew.test.ts desktop/src/hooks/useRemoteEnvironments.ts desktop/src/hooks/useRemoteEnvironments.test.tsx
git commit -m "feat(desktop): add remote version skew helpers and pass runningVersion through status"
```

---

### Task 5: 设置页 UI：重新安装按钮、版本待切换横幅与 `remote_binary_missing` 补救入口

**Files:**
- Modify: `desktop/src/RemoteSettings.tsx:57-125, 250-715`
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts:200-235`
- Modify: `desktop/src/lib/i18n/messages/en/settings.ts:200-235`
- Modify: `desktop/src/RemoteSettings.test.tsx`

**Interfaces:**
- Consumes:
  - `remote_list` 的 `defaultBinaryVersion`（Task 3）
  - `remote_status` 与 `app-server://status/<id>` 的 `runningVersion`、`errorCode = "remote_binary_missing"`（Task 3）
  - `remote_connect(serverId, fromPath, forceReinstall)`（Task 2）
- Produces:
  - `RemoteSettings` 设置页完整的“重新安装”、“重连并切换版本”、“重新安装并连接”交互与中英双语文案

- [ ] **Step 1: Write failing tests in `desktop/src/RemoteSettings.test.tsx`**

在 `desktop/src/RemoteSettings.test.tsx` 中新增 3 条测试：
1. 点击“重新安装”按钮调用 `invoke("remote_connect", { serverId: "build-box", fromPath: null, forceReinstall: true })`。
2. 当 `remote_list` 返回 `defaultBinaryVersion: "0.1.31"`、服务器 `binary_version: null`（或 `"0.1.31"`）、且 `remote_status` 返回 `status: "connected", runningVersion: "0.1.30"` 时，展示版本待切换提示横幅，点击“重连并切换”触发 `invoke("remote_connect", { serverId: "build-box", fromPath: null })`。
3. 当 `remote_status` 返回 `status: "disconnected", errorCode: "remote_binary_missing", lastError: "..."` 时，渲染“重新安装并连接”按钮，点击触发 `invoke("remote_connect", { serverId: "build-box", fromPath: null, forceReinstall: true })`。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/RemoteSettings.test.tsx`
Expected: FAIL

- [ ] **Step 3: Implement i18n keys and `RemoteSettings.tsx` UI**

1. 在 `desktop/src/lib/i18n/messages/zh/settings.ts` 与 `en/settings.ts` 中新增 key：
   - `settings.remoteServer.reinstall`: `"重新安装"` / `"Reinstall"`
   - `settings.remoteServer.action.reinstall`: `"重新安装"` / `"Reinstall"`
   - `settings.remoteServer.runningVersion`: `" · 运行中 {version}"` / `" · running {version}"`
   - `settings.remoteServer.versionPendingHint`: `"当前运行 {running}，重连后将切换到目标版本 {target}。"` / `"Currently running {running}; reconnect to switch to target version {target}."`
   - `settings.remoteServer.reconnectToSwitch`: `"重连并切换"` / `"Reconnect & switch"`
   - `settings.remoteServer.binaryMissingHint`: `"远端 yi-agent 组件缺失，自动重装未能恢复。你可以手动重新安装并连接。"` / `"The remote yi-agent binary is missing and automatic recovery failed. Reinstall to reconnect."`
   - `settings.remoteServer.reinstallAndConnect`: `"重新安装并连接"` / `"Reinstall & connect"`
2. 在 `desktop/src/RemoteSettings.tsx` 中：
   - `RemoteSlotState` 与 `RemoteStatusListener` 载荷增加 `runningVersion?: string | null`；
   - `refresh` 保存 `defaultBinaryVersion`（取自 `listed.defaultBinaryVersion ?? null`），并在 `remote_status` 快照和事件订阅里同步 `runningVersion`；
   - `ServerRow` 计算 `targetVersion = server.binary_version?.trim() || defaultBinaryVersion` 与 `versionSwitchPending = status === "connected" && Boolean(slot?.runningVersion && targetVersion && slot.runningVersion !== targetVersion)`；
   - 副标题行：已连接且有 `runningVersion` 时显示 `settings.remoteServer.runningVersion`，否则沿用 `settings.remoteServer.version`；
   - 当 `versionSwitchPending` 为真时，渲染 `SettingsBanner tone="warning"` + “重连并切换”按钮；
   - 当 `slot?.errorCode === "remote_binary_missing"` 时，渲染 `SettingsBanner tone="warning"` + “重新安装并连接”按钮（调用 `onReinstall`）；
   - 操作栏右侧增加“重新安装”按钮（`status === "installing"` 或 `busy` 时禁用），调用 `onReinstall`（`invoke("remote_connect", { serverId: server.id, fromPath: null, forceReinstall: true })`）。

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/RemoteSettings.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/RemoteSettings.tsx desktop/src/RemoteSettings.test.tsx desktop/src/lib/i18n/messages/zh/settings.ts desktop/src/lib/i18n/messages/en/settings.ts
git commit -m "feat(desktop): add reinstall action, pending version switch banner, and missing-binary recovery UI"
```

---

### Task 6: 握手期主动感知版本偏斜横幅 + 更新项目进度台账

**Files:**
- Modify: `desktop/src/hooks/handshakeRecovery.ts:410-445`（解析 `serverInfo.version` 并回调 `onSlotServerVersion`）
- Modify: `desktop/src/App.tsx`（记录 `remoteServerVersions`、计算当前活跃远端槽位是否偏旧、处理一键“升级到本机版本”与“稍后”忽略）
- Modify: `desktop/src/components/MainLayout.tsx`（在主内容区顶部渲染非阻塞版本偏斜横幅，或通过已有顶部横幅槽渲染）
- Modify: `desktop/src/lib/i18n/messages/zh/settings.ts` & `en/settings.ts`（或 `zh/common.ts` & `en/common.ts`）
- Modify: `desktop/src/App.test.tsx`
- Modify: `docs/project-management/remote-ssh.md`

**Interfaces:**
- Consumes: `parseServerVersion`, `isRemoteVersionOutdated`（Task 4）
- Produces:
  - `handshakeRecovery` 可选参数 `onSlotServerVersion?: (slot: string, version: string | null) => void`
  - 主界面非阻塞远端版本过旧横幅（“升级到本机版本”：调用 `remote_upsert` 清空 `binary_version` 为 `null` 并保留 `id`/`label`/`host`/`port` 后调用 `remote_connect`）

- [ ] **Step 1: Write failing test in `desktop/src/App.test.tsx`**

在 `desktop/src/App.test.tsx` 中新增集成测试：
- 本地槽位 `build/info` 返回 `version: "0.1.31"`；
- 切换到远端槽位 `gpu-1` 后，`initialize` 返回 `serverInfo: { version: "0.1.29" }`；
- 断言主界面渲染远端版本过旧告警横幅（包含 `0.1.29` 与 `0.1.31`）；
- 点击“升级到本机版本”按钮后，断言先以 `binaryVersion: null`（或对应 `remote_upsert` payload）清除了手动锁定的版本，再触发 `remote_connect({ serverId: "gpu-1", ... })`。

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "remote version skew"`
Expected: FAIL

- [ ] **Step 3: Wire `onSlotServerVersion` in `handshakeRecovery.ts`, `App.tsx`, and `MainLayout.tsx`**

1. 在 `desktop/src/hooks/handshakeRecovery.ts` 中：
   - 引入 `parseServerVersion`；
   - 在参数选项中新增 `onSlotServerVersion?: (slot: string, version: string | null) => void`；
   - 在 `initialize` 成功后（`if (isStale()) return;` 之后）调用 `onSlotServerVersion?.(slotOfClient(client), parseServerVersion(initialized))`。
2. 在 `desktop/src/App.tsx` 中：
   - 维护 `remoteServerVersions: Record<string, string | null>` 与 `dismissedSkewKey: string | null`；
   - 将 `onSlotServerVersion` 传入 `handshakeRecovery`；
   - 当 `activeSlot !== LOCAL_SLOT` 且 `isRemoteVersionOutdated(remoteVer, serverVersion)` 且未被同 `(activeSlot, remoteVer)` 忽略时，向 `MainLayout` 传递 `remoteVersionSkewBanner`（包含 `remoteVersion`, `localVersion`, `onUpgrade`, `onDismiss`）；
   - `onUpgrade`：通过 `remote_list` 或已有 `servers` 读取该服务器当前 `id`/`label`/`host`/`port`，调用 `remote_upsert` 将 `binary_version` 置为 `null`（对齐本机版本），再调用 `remote_connect({ serverId: activeSlot })`。
3. 在 `desktop/src/components/MainLayout.tsx` 渲染该非阻塞横幅（使用语义 token，中英双语文案）。
4. 更新 `docs/project-management/remote-ssh.md`，登记这 6 项加固及对应代码与测试验证判据。

- [ ] **Step 4: Run frontend tests, typecheck, and Rust tests**

Run:
```bash
cd desktop && npx vitest run src/lib/remoteVersionSkew.test.ts src/hooks/useRemoteEnvironments.test.tsx src/RemoteSettings.test.tsx src/App.test.tsx -t "remote" && npm run typecheck
cd desktop/src-tauri && cargo test --lib && cargo clippy --lib -- -D warnings
```
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/handshakeRecovery.ts desktop/src/App.tsx desktop/src/components/MainLayout.tsx desktop/src/App.test.tsx desktop/src/lib/i18n/messages/ docs/project-management/remote-ssh.md
git commit -m "feat(desktop): warn on remote version skew during handshake and update remote-ssh tracker"
```
