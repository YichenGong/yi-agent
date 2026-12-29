# yi-agent-paths

## 模块说明

实例状态根（instance home）解析的唯一实现。把 `YI_AGENT_HOME` / `YI_AGENT_INSTANCE_HOME` /
`$HOME` 到具体目录的规则收敛到一处，供宿主、`yi-agent-store`、`yi-agent-flags`、看板三 crate、
`yi-agent-tools`、`yi-agent-app-server` 与桌面壳共同转发，消除此前"1 个规范实现 + 7 个独立副本
+ 1 个退化实现"的漂移面。设计见
[2026-12-13-yi-agent-paths-design.md](../superpowers/specs/2026-12-13-yi-agent-paths-design.md)，
实现计划见 [2026-12-13-yi-agent-paths.md](../superpowers/plans/2026-12-13-yi-agent-paths.md)。

## 范围边界

**做什么：**

- `lib.rs`：`os_home` / `instance_home` / `instance_home_from_env` / `instance_home_from_values` /
  `instance_home_for_sockets` / `home_join` 与三个常量（`INSTANCE_DIR_NAME`、`ENV_INSTANCE_HOME`、
  `ENV_HOME_OVERRIDE`）
- 空白与 `.yi-agent` 后缀归一化：纯空白覆盖视为未设置；覆盖值末级不是 `.yi-agent` 时补一层

**不做什么：**

- 不解析项目级 runtime 目录（仍在 `yi-agent-store` 的 `runtime_directory`）
- 不引入 `dirs`：桌面壳的 passwd 回退留在 `desktop/src-tauri/src/bridge.rs` 的 `home_dir()`
- 不定义任何错误类型：解析不到返回 `Option::None`，调用方自行决定回退

## 功能

本 crate 由 Task 1 建立（`68492539`），Task 2–4 把消费者逐个迁到它上面。判据统一用
`cargo test -p yi-agent-paths`（8 passed）与 `grep -rn 'fn instance_home'` 两类可执行检查。

- [x] crate 零第三方依赖 — `Cargo.toml` 的 `[dependencies]` 为空段；`ci` 的 `audit-deps-check` 也盯它。判据：`cd desktop/src-tauri && cargo tree -p yi-agent-paths --prefix none` 仅输出 `yi-agent-paths v0.1.21 (…/crates/yi-agent-paths)` 一行
- [x] 二源解析 `instance_home_from_env` — `src/lib.rs:33`；覆盖值非纯空白时赢，末级为 `.yi-agent` 原样返回，否则 `join(".yi-agent")`；否则 `home.join(".yi-agent")`。判据：`cargo test -p yi-agent-paths --lib instance_home_source_precedence_is_table_driven`（9 行表，含 home-only / override 补后缀 / override 已有后缀 / 空与空白覆盖）
- [x] 空白覆盖统一语义 — `src/lib.rs:10` 的 `non_blank_os`：UTF-8 值按 `trim()` 判空，非 UTF-8 值只判 `is_empty()`，因此合法非 UTF-8 Unix 路径不被丢弃。判据：`cargo test -p yi-agent-paths --lib instance_home_source_precedence_is_table_driven` 的 `empty override falls back to home` 与 `whitespace override falls back to home` 两行
- [x] 三源解析 `instance_home_from_values` — `src/lib.rs:47`；`YI_AGENT_INSTANCE_HOME` 原样（不补后缀）> `YI_AGENT_HOME` > `HOME`。判据：`cargo test -p yi-agent-paths --lib instance_home_source_precedence_is_table_driven` 的 `instance home wins verbatim without suffix`、`whitespace instance home falls back to override`、`whitespace everywhere falls back to home` 三行
- [x] 进程环境入口 — `src/lib.rs:86` 的 `instance_home()` 与 `:92` 的 `instance_home_for_sockets()`；`os_home()`（`:48`，见下条 Windows 回退）读 `HOME → USERPROFILE → HOMEDRIVE+HOMEPATH` 且过滤纯空白，`home_join()`（`:99`）在实例根下拼相对路径。判据：`cargo test -p yi-agent-paths`（10 passed）；`instance_home_source_precedence_is_table_driven` 的 `nothing set` 行钉住"两者都缺 → None"
- [x] `yi-agent-store` 转发（Task 2）— `src/paths.rs:21` 的 `instance_home`、`:12` 的 `os_home`、`:47` 的 `home_join` 均只转调 `yi_agent_paths`；`scope.rs:225` 的 `instance_home_for_sockets`、`:242` 的 `instance_home_from_env` 同样只做转发（公开签名不变）。判据：`cargo test -p yi-agent-store`
- [x] `yi-agent-flags` 转发（Task 2）— `src/store.rs:50` 的私有 `instance_home` 只剩一行 `yi_agent_paths::instance_home()`，`flags_path`（`:40`）据此拼 `flags.json`。判据：`cargo test -p yi-agent-flags --lib instance_home_matches_the_store_crate`（`store.rs:205`，跨 crate 逐字对照）
- [x] 看板三 crate 转发（Task 3）— `yi-agent-kanban-core/src/layout.rs:44`、`yi-agent-kanban-ipc/src/daemon_socket.rs:76`（只保留 `Option -> Result` 映射）、`yi-agent-kanban-runner/src/service.rs:484` 均转调本 crate。判据：`cargo test -p yi-agent-kanban-core -p yi-agent-kanban-ipc -p yi-agent-kanban-runner`。（2026-12-28 batch2 去重：`yi-agent-kanban-ipc/src/daemon_socket.rs` 已删除，daemon socket 解析收口到 `yi-agent-store::ipc::{socket_path_for, socket_path_with_home}`。）
- [x] 修复 `resident::default_dir` 忽略 `YI_AGENT_HOME` 的缺陷（Task 3）— `yi-agent-kanban-runner/src/resident.rs:40` 的 `default_dir_from` 转调 `instance_home_from_env`，与宿主 `yi-agent-store::resident::default_dir` 落到同一目录。判据：`cargo test -p yi-agent-kanban-runner --lib default_dir_respects_yi_agent_home_override`（`resident.rs:225`）。（2026-12-28 batch2 去重：`yi-agent-kanban-runner/src/resident.rs` 已删除，runner 改用 `yi_agent_store::resident`。）
- [x] `yi-agent-tools` 转发（Task 4）— 私有 `instance_home()` 已删除，`src/web/config.rs:173` 的 `websearch_path()` 直接调 `yi_agent_paths::instance_home()`（`:174`），不可解析时仍回退 `.yi-agent/websearch.json`。判据：`cargo test -p yi-agent-tools --lib web::config`（10 passed）
- [x] `yi-agent-app-server` 转发（Task 4）— `src/server/watchman.rs:42` 的 `skills_home_from` 保留 `Option<&OsStr> -> PathBuf` 签名，函数体为 `yi_agent_paths::instance_home_from_env(override_home, home.map(Path::new)).unwrap_or_default()`（`:46`）。判据：`cargo test -p yi-agent-app-server --all-features --lib path_semantics`（3 passed）
- [x] 桌面壳转发（Task 4）— `desktop/src-tauri/src/bridge.rs:757` 的 `instance_home_from` 委托本 crate，`instance_home()`（`:765`）刻意继续传 `dirs::home_dir()` 以保留 passwd 回退；`sidecar_cwd_from` 与 `remote/argv.rs` 未动。判据：`cd yi-agent-rs && just desktop-rust-check -- --skip the_main_window_has_a_policy_at_all --skip the_main_window_embeds_nothing`（214 个 lib 测试含 4 个 `instance_home_*` 全过）
- [x] 桌面壳依赖树不新增第三方 crate — `desktop/src-tauri/Cargo.lock` 仅新增 `yi-agent-paths` 这个本地包，以及 `desktop`、`yi-agent-flags` 对它的依赖行。判据：`cd desktop/src-tauri && cargo tree --prefix none | sed 's/ v.*//' | sort -u | wc -l` 与迁移前同为 289；`grep -ci rusqlite Cargo.lock` 为 0
- [x] 全仓只剩单一解析实现 — 本 crate 之外的 `fn instance_home*` 都已退化为一行转发或环境读取壳（`bridge.rs:765` 只读 `YI_AGENT_HOME` 再交给 `instance_home_from`，不含后缀/空白规则）。判据：`grep -rn 'fn instance_home' yi-agent-rs/crates/*/src desktop/src-tauri/src` 的输出中，`yi-agent-paths/src/lib.rs` 是唯一带判定逻辑的位置

## Windows home 回退（spec 2026-12-19-windows-support-design Task 1）

Windows 没有 `HOME`（只有 `USERPROFILE` 或 `HOMEDRIVE`+`HOMEPATH`），`os_home()` 原先只读 `HOME`，导致整条实例根解析链在 Windows 上落到 `None`。

- [x] `os_home()` 三源回退 — `src/lib.rs:28` 的 `os_home_from(home, userprofile, homedrive, homepath)` 按 `HOME` → `USERPROFILE` → `HOMEDRIVE + HOMEPATH` 取值，每源都过 `non_blank_os`（`src/lib.rs:10`，纯空白视为未设置）；`os_home()`（`:48`）从进程环境取这四个变量交给它。判据：`cargo test -p yi-agent-paths`（10 passed，含 `os_home_platform_precedence_is_table_driven`（8 行，含 HOME → USERPROFILE → HOMEDRIVE+HOMEPATH 回退））；`cargo test -p yi-agent-paths --lib os_home_platform_precedence_is_table_driven`
- [x] 全仓不再直接读 `HOME` — Task 1 把 `yi-agent-store` / `yi-agent-kanban-*` / `yi-agent-supervisors` 等生产路径里的 `var_os("HOME")` 改为经本 crate 解析；`grep -rn 'var_os("HOME")' yi-agent-rs/crates --include=*.rs` 的命中只剩 `yi-agent-paths/src/lib.rs:49`（解析本身）与测试代码。判据：`grep -rn 'var_os("HOME")' yi-agent-rs/crates --include=*.rs | grep -v '/tests/\|tests.rs\|_tests.rs'` 只余 `yi-agent-paths/src/lib.rs` 与各 `#[cfg(test)]` 块
- [x] 清理死依赖 `reedline` — `yi-agent-rs/Cargo.toml` 删除从未使用的 `reedline` 行（TUI 的输入编辑器是自实现，见 `yi-agent-tui.md`）。判据：`grep -n reedline yi-agent-rs/Cargo.toml yi-agent-rs/Cargo.lock` 无输出

## Windows 平台优化：共享原语（spec 2026-12-27-windows-optimization-design Task 1）

设计见 [Windows 平台全面优化设计](../superpowers/specs/2026-12-27-windows-optimization-design.md) 模块 A，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-optimization.md)。本 crate 作为 Windows 底层原语单一真源（DRY），被 store / tools / runtime / app-server / kanban-* / mcp / flags / supervisors / yi-agent 共用；Windows 专属分支在本机只验证编译与平台参数化单测。

- [x] **Git Bash / MSYS2 下的 `os_home()` 修正** — `src/lib.rs:39` 的 `os_home_from_for_platform(is_windows, home, userprofile, homedrive, homepath)`：Windows 下 `HOME` 仅在是盘符根（`X:\` / `X:/`）或 UNC（`\\server\share`）绝对路径时采用，否则跳过 POSIX 形态的 `HOME`（如 `/c/Users/alice`）回退 `USERPROFILE` → `HOMEDRIVE + HOMEPATH`；`os_home()` 传 `cfg!(windows)`。判据：`cargo test -p yi-agent-paths --lib os_home_platform_precedence_is_table_driven`（含 `windows ignores git-bash posix HOME`、`windows keeps an absolute drive-letter HOME`、`windows keeps a UNC HOME` 行）
- [x] **共享原子替换与无黑窗原语** — `src/fs_atomic.rs:20` 的 `replace_file_atomic(tmp, dst)`：非 Windows 直接 rename，Windows 对 `PermissionDenied`/`AlreadyExists`/raw OS error 5/32 按 `[10,20,30,50,80,120,200,300]` ms 退避重试至多 8 次，失败清理 `tmp`；`src/process_util.rs:6` 的 `CREATE_NO_WINDOW` 与 `:11`/`:16` 的 `configure_no_window(_with_flags)`，另导出 `configure_git_command`（`:35`）与 `spawn_new_process_group_no_window`（`:52`）。判据：`cargo test -p yi-agent-paths`（18 passed）

## Windows 全仓审计缺陷修复：共享原语（spec 2026-12-27-windows-audit-bugfixes-design M1）

设计见 [Windows 全仓审计缺陷修复设计](../superpowers/specs/2026-12-27-windows-audit-bugfixes-design.md) M1，计划见[同名 plan](../superpowers/plans/2026-12-27-windows-audit-bugfixes.md) Task 1。

- [x] **verbatim 前缀剥离与 `canonicalize_clean` 单一真源** — `src/lib.rs:135` 的 `strip_verbatim_prefix_str(&str) -> String`（`\\?\UNC\srv\sh\…` → `\\srv\sh\…`、`\\?\X:\…` → `X:\…`，设备路径 `\\?\Volume{…}` 原样保留）、`:151` 的 `strip_verbatim_prefix(&Path) -> PathBuf`、`:161` 的 `canonicalize_clean(&Path) -> io::Result<PathBuf>`（`fs::canonicalize` 后去 `\\?\`），供 tools/store/yi-agent 复用。判据：`cargo test -p yi-agent-paths`（含 `strip_verbatim_prefix_handles_drive_unc_and_device_paths` `src/lib.rs:327`、`canonicalize_clean_yields_absolute_clean_path` `src/lib.rs:354`）
- [x] **`is_retryable_rename_error` 纳入 `ERROR_LOCK_VIOLATION (33)`** — `src/fs_atomic.rs:11` 改为 `matches!(err.raw_os_error(), Some(5 | 32 | 33))`（`ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION` / `ERROR_LOCK_VIOLATION` 重试）；desktop 壳侧的同名实现已删除，`desktop/src-tauri/src/fs_atomic.rs` 的 `write_file_atomic` 直接调用 `yi_agent_paths::fs_atomic::replace_file_atomic`。判据：`cargo test -p yi-agent-paths fs_atomic`（`is_retryable_rename_error_matches_kinds_and_win32_codes` `src/fs_atomic.rs:113`、`lock_violation_33_is_retryable` `src/fs_atomic.rs:131`）与 `cd desktop/src-tauri && cargo test --lib fs_atomic`（2 passed：`write_file_atomic_writes_and_leaves_no_temp_file`、`acquire_exclusive_lock_creates_the_lock_file_and_releases_on_drop`）

## 冗余测试精简（spec 2026-12-28-prune-redundant-tests-kanban-misc-design）

- [x] **来源优先级与 `os_home_*` 平台分支表驱动化** — `instance_home_source_precedence_is_table_driven`（9 行）与 `os_home_platform_precedence_is_table_driven`（8 行），删除 `process_util.rs` 的 Win32 常量自证与两条无断言冒烟（保留 `spawn_new_process_group_no_window_spawns_on_all_platforms`）；多字节/UNC/canonicalize 边界测试保留。判据：`cargo nextest run --all-features -p yi-agent-paths`（10 passed）

## 看板与插件去重：共享文件锁（spec 2026-12-28-batch2-kanban-plugin-dedup-design）

设计见 [看板与插件去重设计](../superpowers/specs/2026-12-28-batch2-kanban-plugin-dedup-design.md)，计划见[同名 plan](../superpowers/plans/2026-12-28-batch2-kanban-plugin-dedup.md)。跨进程文件锁原语从 `yi-agent-store` / `yi-agent-kanban-runner` 两处副本收口到本 crate，`Cargo.toml` 的 `[dependencies]` 仍为空段（纯 std `File::lock` / `try_lock` / `lock_shared`，零第三方依赖）。

- [x] **共享文件锁模块 `src/flock.rs`（batch2 Task 1）** — `src/lib.rs:166` 的 `pub mod flock` 提供 `lock_blocking`（`src/flock.rs:41`）、`try_lock`（`:54`）、`try_lock_within`（`:69`）、`acquire_shared`（`:95`，走 `File::lock_shared`）、`is_exclusive_held`（`:116`）、`probe_contended`（`:136`）与 `FileLock` / `TryLockOutcome`（`:21` / `:35`）；全部基于 std `File::lock` / `try_lock` / `lock_shared`（Unix 走 `flock`，Windows 走 `LockFileEx`），锁文件永不 unlink、Drop 关 fd 释放。`yi-agent-store/src/flock.rs:10` 改为 `pub use yi_agent_paths::flock::FileLock` 并把 `try_acquire_exclusive` / `acquire_shared` / `is_exclusive_held` 委托给本模块；`yi-agent-kanban-runner/src/file_lock.rs` 已删除，persist / operations / single_instance / lease / merge_lock / quota 直接调 `yi_agent_paths::flock`。判据：`grep -n "pub mod flock" yi-agent-rs/crates/yi-agent-paths/src/lib.rs`；`test ! -e yi-agent-rs/crates/yi-agent-kanban-runner/src/file_lock.rs`；`cd yi-agent-rs && cargo nextest run --all-features -p yi-agent-paths`（17 passed）
