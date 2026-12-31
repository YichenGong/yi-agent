# `rebuild.sh` 杀掉 Desktop App 后编完自动后台重新打开 — 设计规格

- **日期**：2026-12-31
- **模块**：`tooling`（`scripts/rebuild.sh`）
- **关联设计**：[2026-11-01-rebuild-stop-dependents-design.md](./2026-11-01-rebuild-stop-dependents-design.md)

## 1. 背景与目标

`scripts/rebuild.sh` 的所有构建子命令（`all`、`cli`、`desktop`）以及 `stop` 都会先调用 `stop_dependents`，停掉包括 `/Applications/yi-agent.app` 在内的所有依附进程，以确保旧二进制被彻底替换。

当前 `rebuild.sh` 编完后只打印提示让用户手动重启桌面 App。日常开发时，用户往往开着 Desktop App，跑完 `./scripts/rebuild.sh`（或 `cli` / `desktop`）后需要再手动重新打开一次。

**目标**：当 `rebuild.sh` 在 `stop_dependents` 阶段实际停掉了 YiAgent 的 Desktop App 时，在构建成功完成后自动将其在后台重新打开（不抢占当前窗口焦点）。

## 2. 需求与行为规范

### 2.1 触发范围（按子命令）

| 子命令 | 构建成功且本次停掉了 Desktop App | 本次未停掉 Desktop App | 中途构建/安装失败（`set -e` / `die`） |
|---|---|---|---|
| `all` | 后台重新打开（`open -g`） | 不打开 | 不打开 |
| `desktop` | 后台重新打开（`open -g`） | 不打开 | 不打开 |
| `cli` | 后台重新打开（`open -g`） | 不打开 | 不打开 |
| `stop` | **不打开**（只停不编） | 不打开 | 不打开 |

### 2.2 判定口径：什么算「停掉了 Desktop App」

采用**精确匹配桌面壳主进程**的策略，避免误弹 GUI 窗口：

1. 新增判定函数 `is_desktop_app_command "$command"`：
   - 提取 `argv[0]`（`exe="${command%% *}"`）。
   - 当且仅当 `exe` 精确等于 `"${APP_DEST}/Contents/MacOS/desktop"`（默认 `/Applications/yi-agent.app/Contents/MacOS/desktop`）时返回 `0`，其余返回 `1`。
   - **刻意不命中**：
     - bundle 内的 sidecar 进程（`${APP_DEST}/Contents/MacOS/yi-agent ...`）：用户可能早已关闭桌面窗口，后台只残留 `setsid` 脱离的 daemon；杀掉孤立 sidecar 不应凭空弹出 GUI 窗口。
     - 普通 CLI / 看板进程（`yi-agent`、`yi-agent-dev`、`superpowers-kanban`）。
     - 命令行参数里恰好包含该路径的其他程序（如 `vi /Applications/yi-agent.app/Contents/MacOS/desktop`）。
2. 状态变量 `KILLED_DESKTOP_APP`：
   - 常量段初始化为 `KILLED_DESKTOP_APP=0`（支持被测试 `source`）。
   - `stop_dependents` 入口处重置为 `KILLED_DESKTOP_APP=0`。
   - 遍历本次非祖先目标列表 `entries`（由 `target_pids "$protected"` 产出，已排除 `ancestor_pids`）时，若任一条目的 command 部分（`${line#* }`）命中 `is_desktop_app_command`，记录 `killed_desktop=1`。
   - 只有在 `SIGTERM` / `SIGKILL` 与 `wait_gone` 成功确认进程已退出之后，才写入 `KILLED_DESKTOP_APP="$killed_desktop"`。
   - 被 `ancestor_pids` 跳过的桌面 App 不在 `entries` 内，不会置位（不会重复拉起第二个实例）。
3. `is_target_command` 同步使用 `"${APP_DEST}/Contents/"`（替代硬编码的 `/Applications/yi-agent.app/Contents/`），保证默认生产路径完全一致，同时允许测试通过 `REBUILD_APP_DEST` 注入临时路径。

### 2.3 自动后台重新打开（`reopen_desktop_app_if_killed`）

1. 可测试性注入（默认值保持生产行为不变）：
   - `APP_DEST="${REBUILD_APP_DEST:-/Applications/yi-agent.app}"`
   - `OPEN_CMD="${REBUILD_OPEN_CMD:-open}"`
2. 执行逻辑：
   - 若 `[ "${KILLED_DESKTOP_APP:-0}" = 1 ]` 不成立，直接静默返回 `0`。
   - 若 `[ ! -d "$APP_DEST" ]`，调用 `warn "未能自动重新打开桌面 App：${APP_DEST} 不存在"` 并返回 `0`（构建与安装已成功，不能因拉起失败而把构建判成非零退出）。
   - 执行 `"$OPEN_CMD" -g "$APP_DEST"`（`-g` 为 macOS `open` 的后台打开标志，不抢占当前前台窗口焦点）：
     - 返回 `0`：打印 `已重新打开 -> $APP_DEST（后台启动）`。
     - 返回非 `0`：调用 `warn "自动重新打开桌面 App 失败，请手动执行：open -g \"$APP_DEST\""` 并返回 `0`。
3. 调用位置（`main` 的 `case "$CMD"`）：
   - `cli`：`preflight; stop_dependents cli; build_cli; cleanup_legacy_kanban; reopen_desktop_app_if_killed; summary`
   - `desktop`：`preflight; stop_dependents desktop; build_desktop; reopen_desktop_app_if_killed; summary`
   - `all`：`preflight; stop_dependents all; build_cli; build_desktop; cleanup_legacy_kanban; reopen_desktop_app_if_killed; summary`
   - `stop`：`preflight; stop_dependents stop; summary`（不调用）

### 2.4 文档与提示同步

- `scripts/rebuild.sh` 头部注释补充说明：若 `stop_dependents` 停掉了桌面 App，`all`/`cli`/`desktop` 编完成功后会自动后台重新打开（`open -g`）；`stop` 只停不重开。
- `summary()` 中桌面 App 一行同步说明自动重开行为，避免在刚自动拉起后仍误导用户手动重启。
- 更新 `docs/project-management/tooling.md` 与 `docs/project-management/README.md` 进度条目及计数。

## 3. 全局约束

- **POSIX `sh -n` 兼容性**：`scripts/rebuild.sh` 必须通过 `sh -n scripts/rebuild.sh`（macOS `/bin/sh` 为 bash 3.2 POSIX 模式），严禁引入 `[[ ]]` 或进程替换 `< <(...)`。
- **`set -euo pipefail` 安全**：脚本顶部启用 `set -euo pipefail`，`reopen_desktop_app_if_killed` 在无需打开、bundle 缺失或 `open` 失败分支都必须返回 `0`，不得因 `test && cmd` 为假触发 `set -e` 误退。
- **不触碰真实本机 App**：所有自动化测试必须通过 `REBUILD_APP_DEST` / `REBUILD_OPEN_CMD` / 临时 fixture 完成，不得真实杀掉或拉起 `/Applications/yi-agent.app`。

## 4. 验证与测试方案

在 `scripts/test_rebuild_global_link.sh` 中新增测试段，覆盖：

1. **POSIX 语法门禁**：既有 `sh -n scripts/rebuild.sh` 持续通过。
2. **`is_desktop_app_command` 判定**：
   - 命中 `${APP_DEST}/Contents/MacOS/desktop`（带参数与不带参数均命中）。
   - 不命中 `${APP_DEST}/Contents/MacOS/yi-agent daemon serve`（sidecar）。
   - 不命中 `/opt/homebrew/bin/yi-agent`、`vi ${APP_DEST}/Contents/MacOS/desktop`。
3. **`reopen_desktop_app_if_killed` 行为**：
   - `KILLED_DESKTOP_APP=1` 且 bundle 目录存在 → 调用 `"$OPEN_CMD" -g "$APP_DEST"`（断言参数为 `-g` 与 `$APP_DEST`），返回 `0`。
   - `KILLED_DESKTOP_APP=0` → 不调用 `$OPEN_CMD`，返回 `0`。
   - `KILLED_DESKTOP_APP=1` 但 bundle 目录不存在 → 不调用 `$OPEN_CMD`，返回 `0`（不打断构建）。
   - `KILLED_DESKTOP_APP=1` 且 `$OPEN_CMD` 返回非零 → 仍返回 `0`（降级为 warn）。
4. **`stop_dependents` 状态流转（隔离 fixture）**：
   - 覆盖 `target_pids` / `stop_test_helpers` / `stop_orphaned_test_binaries` / `ancestor_pids` 为局部 mock：
     - 目标列表含 `${APP_DEST}/Contents/MacOS/desktop` 的可停止子进程（如 `sleep 30`）→ 停止完成后 `KILLED_DESKTOP_APP` 为 `1`。
     - 目标列表仅含 `${APP_DEST}/Contents/MacOS/yi-agent daemon serve` → 停止完成后 `KILLED_DESKTOP_APP` 为 `0`。
     - 目标列表为空 → `KILLED_DESKTOP_APP` 为 `0`。
5. **`main` 编排验证（隔离 mock）**：
   - `stop` 子命令即使 `KILLED_DESKTOP_APP=1` 也不调用 `reopen_desktop_app_if_killed`。
   - `cli`、`desktop`、`all` 在构建成功后调用 `reopen_desktop_app_if_killed`。
