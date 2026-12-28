#!/usr/bin/env bash
# 自测 rebuild.sh 的安装段：dev/stable 两个 profile 分别把二进制装到哪、全局
# 软链指到哪、以及拒绝覆盖真实文件与缺失父目录时必须失败。
#
# 只 source 脚本、喂一个假二进制，不编译 Rust，也不碰真实的
# /opt/homebrew/bin（三个落点全由 REBUILD_* 环境变量指向 mktemp 目录）。
#
# 不用 `set -e`：下面多处要故意触发被测函数的非零退出。
#
#   bash scripts/test_rebuild_global_link.sh
#
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/rebuild.sh"
[ -f "$SCRIPT" ] || { echo "FAIL: $SCRIPT not found"; exit 1; }

pass=0
failn=0
ok()  { echo "ok   - $1"; pass=$((pass+1)); }
bad() { echo "FAIL - $1"; failn=$((failn+1)); }
check() { # check <name> <expected_exit> <actual_exit>
  if [ "$2" = "$3" ]; then ok "$1"; else bad "$1 (expected exit $2, got $3)"; fi
}

# --- 用例 0：rebuild.sh 必须能被 POSIX 模式的 sh 解析 -----------------------
# 用户习惯敲 `sh scripts/rebuild.sh`，而 macOS 的 /bin/sh 是 bash 3.2 的 POSIX
# 模式。进程替换 `done < <(...)`、`[[ ]]` 这类 bash 专属语法在该模式下是**语法
# 错误**，整份脚本连函数定义都加载不了（线上报过 `syntax error near unexpected
# token '<'`）。`local`、`<<<`、`set -o pipefail` 则能被 bash 3.2 容忍，不要顺手
# 一起改。这里只做纯语法门禁，不执行脚本。
if sh -n "$SCRIPT" 2>/dev/null; then
  ok "rebuild.sh parses under sh (POSIX mode)"
else
  bad "rebuild.sh has bash-only syntax; \`sh scripts/rebuild.sh\` fails with a syntax error"
fi

root="$(mktemp -d "${HERE}/.selftest.XXXXXX")" || { echo "FAIL: mktemp"; exit 1; }
trap 'rm -rf "$root"' EXIT

mkfake() { # mkfake <path> <marker>
  mkdir -p "$(dirname "$1")"
  printf '#!/bin/sh\necho %s\n' "$2" > "$1"
  chmod 0755 "$1"
}

# 切到一套独立的落点并立即重新加载常量。必须加载：LOCAL_BIN_DIR 等是从
# 环境变量算出来的脚本变量，只改 env 不重载会让后续用例继续用旧路径。
# 用法：use_case <case-dir> <profile>
use_case() {
  CASE="$1"
  # 生产里 /opt/homebrew/bin 一定存在；测试自建一个充当它。父目录缺失的
  # 分支由用例 5 单独验。
  mkdir -p "$CASE/global"
  export REBUILD_LOCAL_BIN_DIR="$CASE/local"
  export REBUILD_CARGO_BIN_DIR="$CASE/cargo"
  export REBUILD_GLOBAL_BIN="$CASE/global/yi-agent"
  load_script "$2"
}

# rebuild.sh 顶部有 `set -euo pipefail`，source 后会把 -e 带进本测试进程，
# 于是第一个「预期失败」的用例会导致测试静默退出。source 完立刻恢复。
load_script() { # load_script <profile>
  PROFILE="$1"
  # shellcheck source=/dev/null
  . "$SCRIPT"
  PROFILE="$1"
  set +e +u +o pipefail
}

link_target() { readlink "$GLOBAL_BIN" 2>/dev/null || true; }

# rebuild.sh 的 die 是 `exit 1`：在同一进程里直接调用会把本测试一起退掉。
# 每次都放进子 shell，退出码即被测函数的退出码，文件系统改动照样可见。
run_install() { ( install_cli_bin "$1" ) >/dev/null 2>&1; }

# --- 公共 setup + 校验 helper ----------------------------------------------
# 六个安装用例只差「profile / 预置状态 / 落点」三件事，重复的 setup 与检查
# 收口成下面一张表：每行跑完全部子断言只打印一条 `ok`，失败时 `FAIL` 列出
# 该行所有未通过的子断言。断言只看退出码与文件系统状态（软链目标、可执行
# 文件是否存在、跑起来的输出），不匹配任何提示文案。
install_case() { # install_case <case-dir> <profile> <marker>，设置 $src
  use_case "$1" "$2"
  src="$1/src-yi-agent"
  mkfake "$src" "$3"
}

expect_exit() { # expect_exit <label> <expected> <actual>
  check "$1" "$2" "$3"
}

assert_absent() { # assert_absent <label> <path>
  if [ ! -e "$2" ]; then ok "$1"; else bad "$1 ($2 exists)"; fi
}

assert_present() { # assert_present <label> <path>
  if [ -e "$2" ]; then ok "$1"; else bad "$1 ($2 missing)"; fi
}

# --- 安装用例表：6 个同构场景收口为一张表 ------------------------------------
# 列：case-dir|label|profile|marker|prestate|want_exit|want_target|extra
#   prestate:    none | real-global | existing-dev | switch | missing-parent | readonly-parent
#   want_target: local（$LOCAL_BIN_DIR/yi-agent-dev）| cargo（$CARGO_BIN_DIR/yi-agent）| none
#   extra:       逗号分隔的附加子断言；空表示没有
install_rows=(
  "dev|dev: install dev|dev|fake-dev-binary|none|0|local|local-dev-installed,cargo-bin-absent"
  "dev-real|dev: refuses to overwrite real file|dev|fake-dev-binary|real-global|1|none|real-file-kept,local-dev-installed"
  "stable|stable: install stable|stable|fake-stable-binary|existing-dev|0|cargo|dev-untouched"
  "switch|idempotent: dev twice then switch back|dev|fake-binary|switch|0|cargo|local-dev-installed"
  "absent|missing global dir: skip symlink|dev|fake-binary|missing-parent|0|none|parent-not-created,local-dev-installed"
  "ro|read-only global dir: fail|dev|fake-binary|readonly-parent|1|none|no-symlink"
)

row_fail() { errors="${errors:+$errors; }$1"; }

for row in "${install_rows[@]}"; do
  IFS='|' read -r case_name label profile marker prestate want_exit want_target extra <<<"$row"
  install_case "$root/$case_name" "$profile" "$marker"
  errors=""

  case "$prestate" in
    real-global)
      printf 'real-homebrew-binary\n' > "$GLOBAL_BIN" ;;
    existing-dev)
      mkfake "$LOCAL_BIN_DIR/yi-agent-dev" "pre-existing-dev" ;;
    missing-parent)
      GLOBAL_BIN="$root/$case_name/not-created/yi-agent" ;;
    readonly-parent)
      GLOBAL_BIN="$root/$case_name/locked/yi-agent"
      mkdir -p "$root/$case_name/locked"
      chmod 0555 "$root/$case_name/locked" ;;
  esac

  run_install "$src"
  rc=$?
  if [ "$prestate" = switch ]; then
    run_install "$src"
    rc=$?
  fi
  [ "$rc" = "$want_exit" ] || row_fail "exit expected $want_exit, got $rc"

  if [ "$prestate" = switch ]; then
    if [ -L "$GLOBAL_BIN" ] && [ "$(link_target)" = "$LOCAL_BIN_DIR/yi-agent-dev" ]; then :; else
      row_fail "idempotent symlink -> '$(link_target)', expected '$LOCAL_BIN_DIR/yi-agent-dev'"
    fi
    out="$("$GLOBAL_BIN" 2>&1)"
    [ "$out" = "$marker" ] || row_fail "idempotent run output '$out', expected '$marker'"
    load_script stable
    run_install "$src"
    rc_switch=$?
    [ "$rc_switch" = 0 ] || row_fail "switch back stable exit expected 0, got $rc_switch"
  fi

  case "$want_target" in
    local) expected_target="$LOCAL_BIN_DIR/yi-agent-dev" ;;
    cargo) expected_target="$CARGO_BIN_DIR/yi-agent" ;;
    *) expected_target="" ;;
  esac
  if [ "$want_target" != none ]; then
    if [ -L "$GLOBAL_BIN" ] && [ "$(link_target)" = "$expected_target" ]; then :; else
      row_fail "global symlink -> '$(link_target)', expected '$expected_target'"
    fi
    out="$("$GLOBAL_BIN" 2>&1)"
    [ "$out" = "$marker" ] || row_fail "global binary output '$out', expected '$marker'"
  fi

  old_ifs="$IFS"; IFS=','
  for extra_check in $extra; do
    case "$extra_check" in
      local-dev-installed)
        [ -x "$LOCAL_BIN_DIR/yi-agent-dev" ] || row_fail "local dev binary missing or not executable" ;;
      cargo-bin-absent)
        [ ! -e "$CARGO_BIN_DIR/yi-agent" ] || row_fail "cargo bin should be absent" ;;
      real-file-kept)
        if [ -L "$GLOBAL_BIN" ] || [ "$(cat "$GLOBAL_BIN" 2>/dev/null)" != "real-homebrew-binary" ]; then
          row_fail "real global file was altered or replaced"
        fi ;;
      dev-untouched)
        out="$("$LOCAL_BIN_DIR/yi-agent-dev" 2>&1)"
        [ "$out" = "pre-existing-dev" ] || row_fail "existing dev binary changed (ran '$out')" ;;
      parent-not-created)
        [ ! -e "$root/$case_name/not-created" ] || row_fail "missing parent dir was created" ;;
      no-symlink)
        if [ -e "$GLOBAL_BIN" ] || [ -L "$GLOBAL_BIN" ]; then row_fail "global symlink created where it must not be"; fi ;;
    esac
  done
  IFS="$old_ifs"

  if [ "$prestate" = readonly-parent ]; then
    chmod 0755 "$root/$case_name/locked"
  fi

  if [ -z "$errors" ]; then
    ok "$label"
  else
    bad "$label: $errors"
  fi
done

# --- 用例 7：--help 不吞代码（usage 截注释靠「遇非注释即停」） ----------
if bash "$SCRIPT" --help 2>/dev/null | grep -q '^set -euo pipefail'; then
  bad "--help leaks script body"
else ok "--help stops at the first non-comment line"; fi

# --- 用例 8：僵尸进程必须算作「已退出」 ---------------------------
#
# 回归缺陷（2026-11-09 实测）：guardian 被杀后停在 `<defunct>`（父进程
# app-server 活着却不 wait），`kill -0` 对僵尸仍返回成功，于是 `wait_gone`
# 永不到期、`stop_dependents` 报「仍有进程停不下来」并 die——而进程其实早就
# 死了。`is_alive` 必须按 `ps -o stat=Z` 判否。
sh_pid=""
# 后台起一个长命进程，取它真实的 pid（不走管道：管道会让 `head` 退出后
# `sleep` 收到 SIGPIPE 立刻死掉，pid 立刻变僵尸，用例就失去了意义）。
sleep 30 &
sh_pid=$!
if [ -n "$sh_pid" ]; then
  # 先确认它此刻是活进程（非 Z），否则本用例没有意义。
  if is_alive "$sh_pid"; then ok "is_alive: a running process counts as alive"
  else bad "is_alive: a running process was reported dead (pid $sh_pid, stat=$(ps -o stat= -p "$sh_pid" 2>/dev/null | xargs))"; fi
  kill -KILL "$sh_pid" 2>/dev/null || true
  wait "$sh_pid" 2>/dev/null || true
else
  bad "zombie fixture: could not spawn a probe process"
fi

# 造一个真僵尸：子进程 kill 掉但不 wait，父进程继续活着。
zombie_parent="$(sh -c '
  sh -c "sleep 30" &
  child=$!
  kill -KILL "$child" 2>/dev/null
  # 不 wait：子进程停在 Z，父进程挂着保持它不被回收。
  sleep 5
' >/dev/null 2>&1 &
echo $!)"
# 等僵尸出现：固定 sleep 在高负载下会抓不到（原版 0.5s 偶发失败），改成有界
# 轮询。只改变「何时读 ps」，断言语义不变。
zombie_pid=""
for _ in $(seq 1 30); do
  # 从父进程的僵尸子进程里挑一个。
  zombie_pid="$(ps -axo pid=,ppid=,stat= 2>/dev/null | awk -v p="$zombie_parent" '$2==p && $3 ~ /^Z/ {print $1}' | head -1)"
  [ -n "$zombie_pid" ] && break
  sleep 0.1
done
if [ -n "$zombie_pid" ]; then
  if is_alive "$zombie_pid"; then
    bad "is_alive: a zombie (Z) was reported alive (pid $zombie_pid)"
  else
    ok "is_alive: a zombie (Z) counts as gone"
  fi
  # kill -0 对僵尸成功，这条断言把「为什么不能用 kill -0」钉住。
  if kill -0 "$zombie_pid" 2>/dev/null; then
    ok "zombie fixture: kill -0 still succeeds (the reason is_alive exists)"
  else
    ok "zombie fixture: kill -0 already fails on this platform"
  fi
  if wait_gone 1 "$zombie_pid"; then
    ok "wait_gone: returns 0 for an already-dead zombie"
  else
    bad "wait_gone: timed out on a zombie (pid $zombie_pid)"
  fi
  kill -KILL "$zombie_parent" 2>/dev/null || true
else
  bad "zombie fixture: could not produce a zombie child"
  kill -KILL "$zombie_parent" 2>/dev/null || true
fi

# --- 用例 9（已放弃，2026-11-29 remove-managed-runtime Phase 3/4）---
#
# 原先这里验证 rebuild.sh 在停 daemon 之前先停掉记录里的 `internal-runtime
# guardian`：覆盖 `guardian_pid_records` 的解析、只认 internal-runtime 身份，
# 以及 zh_CN.UTF-8 下 `$pid` 紧邻全角括号不会让 `set -u` 中止。
# `internal-runtime`、guardian 与这两个 helper 已随托管运行时整体删除
# （`rebuild.sh` 里也不再定义 `guardian_pid_records` / `stop_recorded_guardians`），
# 故整段用例删除。下面的 `is_alive` 用例不依赖受管代码，保留在用例 8 里。

# --- cleanup_legacy_kanban: the one destructive function ------------------
#
# 它 `rm -f` 两个固定路径（/opt/homebrew/bin 与 $HOME 下）。这里把它重指到
# fixture 目录，验四件事：清单还指向旧二进制时必须保留、清单改写后才删、
# 以及旧 skill 总会被删（内置版由系统层提供）。
#
# 只断言退出码与文件系统状态：告警文案属于用户可见措辞，改文案不该让测试红。
#
# `HOME` 必须一起换：LEGACY_KANBAN_SKILL 是从 $HOME 算出来的，source 时已经定值。
saved_home="$HOME"
LEGACY_KANBAN_BIN="$root/legacy/bin/superpowers-kanban"
LEGACY_KANBAN_SKILL="$root/legacy/home/skills/superpowers-kanban/SKILL.md"
export HOME="$root/legacy/home"
mkdir -p "$(dirname "$LEGACY_KANBAN_BIN")" "$(dirname "$LEGACY_KANBAN_SKILL")" \
         "$root/legacy/proj/.yi-agent/supervisors" "$HOME/.yi-agent"
legacy_setup() {
  # 每个用例都重建目录：上一个用例的 cleanup 会 rmdir 掉空的 skill 目录。
  mkdir -p "$(dirname "$LEGACY_KANBAN_BIN")" "$(dirname "$LEGACY_KANBAN_SKILL")" \
           "$root/legacy/proj/.yi-agent/supervisors" "$HOME/.yi-agent"
  printf '#!/bin/sh\necho legacy\n' > "$LEGACY_KANBAN_BIN"; chmod 0755 "$LEGACY_KANBAN_BIN"
  printf 'old skill\n' > "$LEGACY_KANBAN_SKILL"
  printf '{"dirs":["%s/legacy/proj"]}\n' "$root" > "$HOME/.yi-agent/workspaces.json"
}

# A) 清单仍指向旧二进制 -> 绝不删。
legacy_setup
printf '{"command":"%s","args":["run"]}\n' "$LEGACY_KANBAN_BIN" \
  > "$root/legacy/proj/.yi-agent/supervisors/superpowers-kanban.json"
( cleanup_legacy_kanban ) >/dev/null 2>&1
expect_exit "cleanup: a live manifest naming the legacy binary still exits 0" 0 $?
assert_present "cleanup: legacy binary is kept while a manifest still names it" "$LEGACY_KANBAN_BIN"
assert_absent "cleanup: legacy user-layer skill is removed" "$LEGACY_KANBAN_SKILL"

# B) 清单已改写 -> 旧二进制可以删；且空的用户层 skill 目录会被 rmdir 清掉。
legacy_setup
printf '{"command":"yi-agent","args":["kanban","run"]}\n' \
  > "$root/legacy/proj/.yi-agent/supervisors/superpowers-kanban.json"
( cleanup_legacy_kanban ) >/dev/null 2>&1
assert_absent "cleanup: legacy binary is removed once no manifest names it" "$LEGACY_KANBAN_BIN"
assert_absent "cleanup: empty legacy skill directory is removed" "$(dirname "$LEGACY_KANBAN_SKILL")"

# B2) skill 目录内有用户备份文件时只删 SKILL.md，不删目录也不碰备份。
legacy_setup
printf '{"command":"yi-agent","args":["kanban","run"]}\n' \
  > "$root/legacy/proj/.yi-agent/supervisors/superpowers-kanban.json"
printf 'backup\n' > "$(dirname "$LEGACY_KANBAN_SKILL")/SKILL.md.bak"
( cleanup_legacy_kanban ) >/dev/null 2>&1
if [ ! -e "$LEGACY_KANBAN_SKILL" ] && [ -f "$(dirname "$LEGACY_KANBAN_SKILL")/SKILL.md.bak" ]; then
  ok "cleanup: non-empty legacy skill directory keeps user backups"
else
  bad "cleanup: damaged user backup inside legacy skill directory"
fi
rm -f "$(dirname "$LEGACY_KANBAN_SKILL")/SKILL.md.bak"

# B3) 多个 stale manifest 时：任一清单仍指向旧二进制就不能删，且清理本身
#     退出 0（不打断 set -e 下的构建）。不再核对输出的缩进空格（措辞/格式易碎）。
legacy_setup
mkdir -p "$root/legacy/proj2/.yi-agent/supervisors"
printf '{"dirs":["%s/legacy/proj","%s/legacy/proj2"]}\n' "$root" "$root" \
  > "$HOME/.yi-agent/workspaces.json"
printf '{"command":"%s","args":["run"]}\n' "$LEGACY_KANBAN_BIN" \
  > "$root/legacy/proj/.yi-agent/supervisors/superpowers-kanban.json"
printf '{"command":"%s","args":["run"]}\n' "$LEGACY_KANBAN_BIN" \
  > "$root/legacy/proj2/.yi-agent/supervisors/superpowers-kanban.json"
( cleanup_legacy_kanban ) >/dev/null 2>&1
expect_exit "cleanup: multiple stale manifests exit 0" 0 $?
assert_present "cleanup: legacy binary kept while any of several manifests names it" "$LEGACY_KANBAN_BIN"

# C) 没有 workspaces.json（新机器）-> 视作无清单，照删，不报错。
legacy_setup
rm -f "$HOME/.yi-agent/workspaces.json"
if ( cleanup_legacy_kanban ) >/dev/null 2>&1 && [ ! -e "$LEGACY_KANBAN_BIN" ]; then
  ok "cleanup: a missing workspaces.json does not block the cleanup"
else bad "cleanup: a missing workspaces.json broke the cleanup"; fi

# D) 坏 JSON 不能让脚本失败（监督清单扫描必须只读、可失败即跳过）。
legacy_setup
printf 'not json\n' > "$HOME/.yi-agent/workspaces.json"
if ( cleanup_legacy_kanban ) >/dev/null 2>&1; then ok "cleanup: a malformed workspaces.json does not fail the build"
else bad "cleanup: a malformed workspaces.json made the cleanup exit nonzero"; fi
export HOME="$saved_home"

# --- 用例 10：桌面壳 build_kind 映射（PROFILE -> YI_AGENT_BUILD_KIND） -----
# `tauri build` 走 Cargo release profile，如果不显式传 YI_AGENT_BUILD_KIND，
# 桌面壳会默认编成 release，与 dev sidecar 分裂（实验功能开关能开、但壳把
# dev-only 入口全隐藏）。
(
  unset YI_AGENT_BUILD_KIND
  PROFILE=dev
  got="$(desktop_build_kind)"
  [ "$got" = "dev" ]
)
check "desktop_build_kind: dev profile maps to dev" 0 $?

(
  unset YI_AGENT_BUILD_KIND
  PROFILE=stable
  got="$(desktop_build_kind)"
  [ "$got" = "release" ]
)
check "desktop_build_kind: stable profile maps to release" 0 $?

(
  export YI_AGENT_BUILD_KIND=release
  PROFILE=dev
  got="$(desktop_build_kind)"
  [ "$got" = "release" ]
)
check "desktop_build_kind: explicit env override wins over PROFILE" 0 $?

echo
if [ "$failn" -ne 0 ]; then echo "$failn failed, $pass passed"; exit 1; fi
echo "$pass passed"
