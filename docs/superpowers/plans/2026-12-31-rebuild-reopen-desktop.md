# `rebuild.sh` 杀掉 Desktop App 后编完自动后台重新打开 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 当 `scripts/rebuild.sh` 在 `stop_dependents` 阶段实际停掉了 YiAgent Desktop App（`${APP_DEST}/Contents/MacOS/desktop`）时，在 `all` / `cli` / `desktop` 构建成功后自动以 `open -g "$APP_DEST"` 在后台重新打开它；`stop` 子命令与构建失败时不打开。

**Architecture:** 在 `scripts/rebuild.sh` 中新增 `is_desktop_app_command` 与 `reopen_desktop_app_if_killed` 两个职责单一的 shell 函数，并用状态变量 `KILLED_DESKTOP_APP` 连接 `stop_dependents` 与 `main` 的构建收尾阶段。通过 `REBUILD_APP_DEST` 与 `REBUILD_OPEN_CMD` 两个环境变量注入点，在 `scripts/test_rebuild_global_link.sh` 中完成全路径隔离单测（不触碰真实 `/Applications/yi-agent.app`）。

**Tech Stack:** Bash / POSIX `sh`（macOS `/bin/sh` = bash 3.2 POSIX mode）、macOS `open -g`、`scripts/test_rebuild_global_link.sh`。

## Global Constraints

- `scripts/rebuild.sh` 必须通过 `sh -n scripts/rebuild.sh`（POSIX 模式语法检查），严禁使用 `[[ ]]` 或进程替换 `< <(...)`。
- 脚本启用 `set -euo pipefail`：`reopen_desktop_app_if_killed` 在无需打开、bundle 缺失或 `open` 失败时均须返回 `0`，不得因 `test && cmd` 为假触发 `set -e` 退出。
- `is_desktop_app_command` 仅精确匹配 `argv[0] == "${APP_DEST}/Contents/MacOS/desktop"`，不得匹配 bundle 内 sidecar（`.../Contents/MacOS/yi-agent`）或命令行参数中包含该路径的无关进程。
- 所有自动化测试不得杀掉或打开真实的 `/Applications/yi-agent.app`，必须通过临时目录与 `REBUILD_APP_DEST` / `REBUILD_OPEN_CMD` 隔离执行。
- 本次改动仅涉及 `scripts/` 与 `docs/`，不修改 Rust 或前端代码；验证命令为 `bash scripts/test_rebuild_global_link.sh` 与 `sh -n scripts/rebuild.sh`。

---

### Task 1: 实现 Desktop App 停止检测、后台自动重开与单元测试

**Files:**
- Modify: `scripts/rebuild.sh:55-80`, `scripts/rebuild.sh:143-160`, `scripts/rebuild.sh:355-451`, `scripts/rebuild.sh:771-777`
- Test: `scripts/test_rebuild_global_link.sh:358-388`

**Interfaces:**
- Produces (in `scripts/rebuild.sh`):
  - Variables: `APP_DEST="${REBUILD_APP_DEST:-/Applications/yi-agent.app}"`, `OPEN_CMD="${REBUILD_OPEN_CMD:-open}"`, `KILLED_DESKTOP_APP=0`
  - `is_desktop_app_command "$command"` -> exit `0` iff `${command%% *}` equals `"${APP_DEST}/Contents/MacOS/desktop"`
  - `stop_dependents <cmd>` -> resets `KILLED_DESKTOP_APP=0`, sets `KILLED_DESKTOP_APP=1` after `wait_gone` succeeds iff at least one stopped entry in `entries` matched `is_desktop_app_command`
  - `reopen_desktop_app_if_killed` -> no-op exit `0` when `KILLED_DESKTOP_APP != 1`; warns and exits `0` when `[ ! -d "$APP_DEST" ]`; runs `"$OPEN_CMD" -g "$APP_DEST"`, logs on success or warns on failure, always exits `0`
  - `main` `case "$CMD"`: calls `reopen_desktop_app_if_killed` before `summary` for `cli`, `desktop`, `all`; does NOT call it for `stop`

- [ ] **Step 1: 在 `scripts/test_rebuild_global_link.sh` 末尾（`echo` 汇总前）新增失败测试**

在 `scripts/test_rebuild_global_link.sh` 第 385 行之后、`echo`（第 386 行）之前插入以下测试用例：

```bash
# --- 用例 11：Desktop App 停止判定与编完自动后台重开 ------------------------
reopen_dir="$root/reopen"
fake_app="$reopen_dir/yi-agent.app"
fake_open="$reopen_dir/fake-open.sh"
open_log="$reopen_dir/open.log"
mkdir -p "$fake_app/Contents/MacOS"
cat > "$fake_open" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >> "$open_log"
EOF
chmod 0755 "$fake_open"

export REBUILD_APP_DEST="$fake_app"
export REBUILD_OPEN_CMD="$fake_open"
load_script dev

# 11a) is_desktop_app_command：只认桌面壳主进程，不认 sidecar / CLI / 误匹配参数
if is_desktop_app_command "$fake_app/Contents/MacOS/desktop"; then
  ok "is_desktop_app_command: matches bare desktop executable"
else
  bad "is_desktop_app_command: failed to match bare desktop executable"
fi

if is_desktop_app_command "$fake_app/Contents/MacOS/desktop --arg 1"; then
  ok "is_desktop_app_command: matches desktop executable with args"
else
  bad "is_desktop_app_command: failed to match desktop executable with args"
fi

if is_desktop_app_command "$fake_app/Contents/MacOS/yi-agent daemon serve"; then
  bad "is_desktop_app_command: must not match bundle sidecar"
else
  ok "is_desktop_app_command: ignores bundle sidecar"
fi

if is_desktop_app_command "/opt/homebrew/bin/yi-agent"; then
  bad "is_desktop_app_command: must not match CLI binary"
else
  ok "is_desktop_app_command: ignores CLI binary"
fi

if is_desktop_app_command "vi $fake_app/Contents/MacOS/desktop"; then
  bad "is_desktop_app_command: must not match unrelated command referencing path"
else
  ok "is_desktop_app_command: ignores path in argv[1+]"
fi

# 11b) reopen_desktop_app_if_killed：KILLED_DESKTOP_APP=1 时后台拉起（open -g）
rm -f "$open_log"
KILLED_DESKTOP_APP=1
( reopen_desktop_app_if_killed ) >/dev/null 2>&1
expect_exit "reopen: exits 0 when KILLED_DESKTOP_APP=1" 0 $?
if [ -f "$open_log" ] && [ "$(cat "$open_log")" = "-g $fake_app" ]; then
  ok "reopen: invokes open -g <APP_DEST>"
else
  bad "reopen: expected '-g $fake_app' in log, got '$(cat "$open_log" 2>/dev/null)'"
fi

# 11c) KILLED_DESKTOP_APP=0 时不调用 open
rm -f "$open_log"
KILLED_DESKTOP_APP=0
( reopen_desktop_app_if_killed ) >/dev/null 2>&1
expect_exit "reopen: exits 0 when KILLED_DESKTOP_APP=0" 0 $?
assert_absent "reopen: does not invoke open when KILLED_DESKTOP_APP=0" "$open_log"

# 11d) bundle 缺失时降级为 warn 且返回 0（不打断成功构建）
rm -f "$open_log"
(
  APP_DEST="$reopen_dir/nonexistent.app"
  KILLED_DESKTOP_APP=1
  reopen_desktop_app_if_killed
) >/dev/null 2>&1
expect_exit "reopen: missing app bundle still exits 0" 0 $?
assert_absent "reopen: does not invoke open when app bundle is missing" "$open_log"

# 11e) open 返回非零时仍返回 0（不把已成功的构建报成失败）
failing_open="$reopen_dir/failing-open.sh"
printf '#!/bin/sh\nexit 1\n' > "$failing_open"
chmod 0755 "$failing_open"
(
  OPEN_CMD="$failing_open"
  KILLED_DESKTOP_APP=1
  reopen_desktop_app_if_killed
) >/dev/null 2>&1
expect_exit "reopen: failing open command still exits 0" 0 $?

# 11f) stop_dependents 状态流转：仅当实际停掉桌面壳时置 KILLED_DESKTOP_APP=1
(
  stop_test_helpers() { :; }
  stop_orphaned_test_binaries() { :; }
  ancestor_pids() { printf ''; }
  launchctl() { return 1; }
  sleep 30 &
  victim=$!
  target_pids() { printf '%s %s/Contents/MacOS/desktop\n' "$victim" "$APP_DEST"; }
  stop_dependents all >/dev/null 2>&1
  [ "$KILLED_DESKTOP_APP" = 1 ]
)
check "stop_dependents: sets KILLED_DESKTOP_APP=1 after stopping desktop app" 0 $?

(
  stop_test_helpers() { :; }
  stop_orphaned_test_binaries() { :; }
  ancestor_pids() { printf ''; }
  launchctl() { return 1; }
  sleep 30 &
  victim=$!
  target_pids() { printf '%s %s/Contents/MacOS/yi-agent daemon serve\n' "$victim" "$APP_DEST"; }
  stop_dependents all >/dev/null 2>&1
  [ "$KILLED_DESKTOP_APP" = 0 ]
)
check "stop_dependents: keeps KILLED_DESKTOP_APP=0 when only sidecar stopped" 0 $?

(
  stop_test_helpers() { :; }
  stop_orphaned_test_binaries() { :; }
  ancestor_pids() { printf ''; }
  launchctl() { return 1; }
  target_pids() { :; }
  KILLED_DESKTOP_APP=1
  stop_dependents all >/dev/null 2>&1
  [ "$KILLED_DESKTOP_APP" = 0 ]
)
check "stop_dependents: resets KILLED_DESKTOP_APP=0 when nothing stopped" 0 $?

# 11g) main 编排：stop 不拉起；cli / desktop / all 均在编完后拉起
for subcmd in stop cli desktop all; do
  rm -f "$open_log"
  (
    preflight() { :; }
    stop_dependents() { KILLED_DESKTOP_APP=1; }
    build_cli() { :; }
    build_desktop() { :; }
    cleanup_legacy_kanban() { :; }
    summary() { :; }
    main "$subcmd" >/dev/null 2>&1
  )
  rc=$?
  if [ "$subcmd" = "stop" ]; then
    if [ "$rc" = 0 ] && [ ! -e "$open_log" ]; then
      ok "main stop: does not reopen desktop app"
    else
      bad "main stop: expected rc=0 and no open call (rc=$rc)"
    fi
  else
    if [ "$rc" = 0 ] && [ -f "$open_log" ] && [ "$(cat "$open_log")" = "-g $fake_app" ]; then
      ok "main $subcmd: reopens desktop app in background after build"
    else
      bad "main $subcmd: expected rc=0 and '-g $fake_app' (rc=$rc, log='$(cat "$open_log" 2>/dev/null)')"
    fi
  fi
done

unset REBUILD_APP_DEST REBUILD_OPEN_CMD
```

- [ ] **Step 2: 运行测试确认新增用例失败（RED）**

Run: `bash scripts/test_rebuild_global_link.sh`
Expected: FAIL（`is_desktop_app_command` 与 `reopen_desktop_app_if_killed` 未定义，用例 11 失败）。

- [ ] **Step 3: 在 `scripts/rebuild.sh` 中实现检测、状态传递与后台自动重开**

按以下四处修改 `scripts/rebuild.sh`：

1. 常量段（第 58 行与第 73-79 行）：
```bash
APP_DEST="${REBUILD_APP_DEST:-/Applications/yi-agent.app}"
OPEN_CMD="${REBUILD_OPEN_CMD:-open}"
```
在 `CMD="all"` 后增加：
```bash
KILLED_DESKTOP_APP=0
```

2. `is_target_command`（第 143-159 行）之后新增 `is_desktop_app_command`，并将 `is_target_command` 中的 bundle 路径对齐为 `${APP_DEST}/Contents/`：
```bash
is_target_command() {
  local command="$1" exe base
  case "$command" in
    *"${APP_DEST}/Contents/"*) return 0 ;;
  esac
  exe="${command%% *}"
  base="${exe##*/}"
  case "$base" in
    # `superpowers-kanban` 是改造前的独立看板二进制（现为 `yi-agent kanban`）。
    # 升级机器上可能仍在跑：旧 daemon 还托管着它，或它作为子进程还在记账。重建
    # 必须能停掉它，否则「换了二进制但旧进程还在服务」看起来就像重建没生效
    # （实测本机就有 /opt/homebrew/bin/superpowers-kanban run 常驻）。看板并入主
    # 二进制是 Task 5 的收口，这条匹配刻意保留，而不是随构建单元一起删。
    yi-agent|yi-agent-dev|superpowers-kanban) return 0 ;;
  esac
  return 1
}

# 判定一行进程 command 是否为桌面壳 GUI 主进程（不含 bundle 内的 sidecar/helper）。
#
# 只认 argv[0] 精确等于 "${APP_DEST}/Contents/MacOS/desktop"：若用户已关闭桌面窗口、
# 后台只留 setsid 脱离的 sidecar（.../Contents/MacOS/yi-agent），不应视为「杀掉了
# Desktop App」，避免编完后凭空弹出 GUI 窗口。
is_desktop_app_command() {
  local command="$1" exe
  exe="${command%% *}"
  [ "$exe" = "${APP_DEST}/Contents/MacOS/desktop" ]
}
```

3. `stop_dependents`（第 355-445 行）：
- 函数开头 `local cmd="${1:-all}"` 之后重置 `KILLED_DESKTOP_APP=0`。
- `if [ -z "$entries" ]; then ... else` 分支中：
```bash
    local pids="" killed_desktop=0
    while IFS= read -r line; do
      [ -n "$line" ] || continue
      pids="$pids ${line%% *}"
      if is_desktop_app_command "${line#* }"; then
        killed_desktop=1
      fi
      echo "  停止 -> $(printf '%s' "$line" | cut -c1-140)"
    done <<< "$entries"
```
- 在 `wait_gone` 块结束之后、`fi` 之前写：
```bash
    KILLED_DESKTOP_APP="$killed_desktop"
```

4. 在 `app_is_running()`（第 450 行）之后新增 `reopen_desktop_app_if_killed()`：
```bash
# 若本次 stop_dependents 实际停掉了桌面 App，则在编完后后台重新拉起（不抢焦点）。
#
# 失败降级为 warn 而非 die：构建与安装已经成功落地，拉起失败不应把整次构建
# 判成失败；用户按提示手动打开即可。
reopen_desktop_app_if_killed() {
  [ "${KILLED_DESKTOP_APP:-0}" = 1 ] || return 0
  if [ ! -d "$APP_DEST" ]; then
    warn "未能自动重新打开桌面 App：${APP_DEST} 不存在"
    return 0
  fi
  if "$OPEN_CMD" -g "$APP_DEST"; then
    echo "已重新打开 -> $APP_DEST（后台启动）"
  else
    warn "自动重新打开桌面 App 失败，请手动执行：open -g \"$APP_DEST\""
  fi
  return 0
}
```

5. `main()` 的 `case "$CMD"`（第 771-776 行）：
```bash
  case "$CMD" in
    stop)      preflight; stop_dependents stop; summary ;;
    cli)       preflight; stop_dependents cli; build_cli; cleanup_legacy_kanban; reopen_desktop_app_if_killed; summary ;;
    desktop)   preflight; stop_dependents desktop; build_desktop; reopen_desktop_app_if_killed; summary ;;
    all)       preflight; stop_dependents all; build_cli; build_desktop; cleanup_legacy_kanban; reopen_desktop_app_if_killed; summary ;;
  esac
```

- [ ] **Step 4: 运行测试与 POSIX 语法检查确认全部通过（GREEN）**

Run: `sh -n scripts/rebuild.sh && bash scripts/test_rebuild_global_link.sh`
Expected: `sh -n` exit 0；`test_rebuild_global_link.sh` 全部用例 passed，0 failed。

- [ ] **Step 5: 提交 Task 1**

```bash
git add scripts/rebuild.sh scripts/test_rebuild_global_link.sh
git commit -m "feat(scripts): reopen desktop app in background after rebuild kills it"
```

---

### Task 2: 同步脚本注释、汇总文案与项目进度文档

**Files:**
- Modify: `scripts/rebuild.sh:34-39`, `scripts/rebuild.sh:709-714`
- Modify: `docs/project-management/tooling.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: Task 1's `reopen_desktop_app_if_killed` and `scripts/test_rebuild_global_link.sh` verification results.
- Produces: Accurate header help text, accurate `summary()` output, and up-to-date `tooling` progress entry + README count.

- [ ] **Step 1: 更新 `scripts/rebuild.sh` 头部注释与 `summary()` 文案**

1. 在 `scripts/rebuild.sh` 头部注释（第 34-39 行）`stop_dependents` 说明后补充一句：
```bash
# 若本次 stop_dependents 实际停掉了桌面 App（/Applications/yi-agent.app/Contents/MacOS/desktop），
# `all` / `cli` / `desktop` 在构建成功后会自动通过 `open -g` 后台重新打开它；`stop` 只停不重开。
```

2. 在 `summary()`（第 709-714 行）将桌面 App 提示改为：
```bash
注意：已运行的进程不会自动换用新二进制，需重启才生效：
  - 桌面 App（若本次重建停掉了桌面 App，编完已自动后台重新打开；否则需手动启动）
  - 终端里的 yi-agent / TUI
  - 看板（daemon 按 supervisor 清单重新拉起 `yi-agent kanban run`；
    清单 command 仍指向旧独立二进制的项目，需重装/升级 App 让清单自动改写）
```

- [ ] **Step 2: 更新 `docs/project-management/tooling.md` 与 `docs/project-management/README.md`**

1. 在 `docs/project-management/tooling.md` 的 `## Features` 列表末尾新增一条 `[x]` 记录（附实测通过数与 spec/plan 相对链接）：
```markdown
- [x] `rebuild.sh` 停掉 Desktop App 后编完自动后台重开 — `stop_dependents` 在实际停掉桌面壳主进程（`${APP_DEST}/Contents/MacOS/desktop`，不含孤立 sidecar 与被跳过的祖先进程）并经 `wait_gone` 确认退出后置 `KILLED_DESKTOP_APP=1`；`all` / `cli` / `desktop` 构建成功后调用 `reopen_desktop_app_if_killed` 执行 `open -g "$APP_DEST"` 后台拉起不抢焦点（bundle 缺失或 `open` 失败降级为 warn 且返回 0，不把成功构建判成失败）；`stop` 子命令与构建失败均不拉起。支持 `REBUILD_APP_DEST` / `REBUILD_OPEN_CMD` 注入以便隔离测试，保持 POSIX `sh -n` 兼容。判据：`sh -n scripts/rebuild.sh` + `bash scripts/test_rebuild_global_link.sh`（全绿，含 `is_desktop_app_command`、`reopen_desktop_app_if_killed`、`stop_dependents` 状态流转与 `main` 子命令编排用例） — [设计](../superpowers/specs/2026-12-31-rebuild-reopen-desktop-design.md) · [计划](../superpowers/plans/2026-12-31-rebuild-reopen-desktop.md)
```
2. 按 `docs/project-management/README.md` 统计口径重算 `tooling` 行的 `完成 / 总计`（`grep -cE "^- \[x\]" docs/project-management/tooling.md` 与 `grep -cE "^- \[( |x|-)\]" docs/project-management/tooling.md`），并在 `tooling` 行详情列追加本需求的 spec/plan 链接。

- [ ] **Step 3: 最终验证**

Run:
```bash
sh -n scripts/rebuild.sh && bash scripts/test_rebuild_global_link.sh && bash scripts/rebuild.sh --help | grep -q 'open -g'
```
Expected: 全部 exit 0，`--help` 输出包含 `open -g` 说明且不泄漏脚本正文。

- [ ] **Step 4: 提交 Task 2**

```bash
git add scripts/rebuild.sh docs/project-management/tooling.md docs/project-management/README.md
git commit -m "docs(scripts): document rebuild.sh desktop app auto-reopen and update progress"
```
