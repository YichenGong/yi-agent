#!/usr/bin/env bash
# bench-linker.sh — `rust-lld` 链接器 A/B 基准（default vs `-Clinker-features=+lld`）
#
# 目的：给「要不要在本平台默认启用 rust-lld」这个决策提供可复现的实测数字，
# 而不是靠感觉。判据与门槛见
# docs/superpowers/specs/2027-01-01-slow-test-speedup-and-linker-ab-design.md §3.4：
#   >= 15% 中位数提升（增量 debug 构建 **或** 测试二进制链接任一命中，且另一个
#   退化 <= 3%），**并且** 产物完整性检查全绿，才允许启用。
#
# 用法：
#   bash scripts/bench-linker.sh [--iterations N] [--keep-target] [--dry-run]
#
#   --iterations N  每个 workload 每个 variant 的计时次数（默认 3；另有 1 次预热）
#   --keep-target   保留隔离的 target 目录供事后检查（默认退出时清理）
#   --dry-run       只做 pre-flight 并打印计划与表头，不编译、不测量（秒级）
#
# 三个 workload（每个 variant 各 1 次预热 + N 次计时，取中位数）：
#   1. 增量 debug 构建   : cargo build -p yi-agent
#   2. 增量测试二进制链接 : cargo test --no-run --lib -p yi-agent-app-server
#   3. release 构建       : cargo build --release -p yi-agent + 平台产物完整性检查
#
# 为什么每次计时前要「改一行注释」：增量构建只有真的重新链接才有可比性，否则
# cargo 什么都不做、两个 variant 都是 0.05 秒。每次计时前在一个**小叶子模块**
# 里追加（或删除）一行标记注释，强制所属 crate 重编并重新链接。
# 为什么用叶子模块而不是 crate root：改 crate root 会让整个 crate 重编，编译
# 时间把链接时间淹没，链接器差异就测不出来了。
# 改动的安全性：启动时先核对这几个文件在 git 里是干净的（脏文件一律拒绝运行，
# 因为退出时的还原会连你的改动一起覆盖掉），并用备份副本在 `trap EXIT` 里原样
# 还原内容，因此不会留下任何改动。
#
# 退出码：0 = 测量完成（无论 verdict 是 PASS 还是 FAIL）；1 = 构建/检查本身失败；
#         2 = 用法错误或环境不具备（缺 linker-features 支持 / `-Clinker-features=+lld`
#             在本工具链上不可用，如 stable 上仍是 unstable / 缺 rust-lld / 工作树脏）。

set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MANIFEST_DIR="$(cd "$HERE/.." && pwd)"

BENCH_TARGET_ROOT="$MANIFEST_DIR/target/bench-linker"

# 采纳门槛：spec §3.4 的硬数字，改成别的值等于偷偷放宽门禁。
THRESHOLD_PCT=15
REGRESSION_PCT=3

ITERATIONS=3
KEEP_TARGET=0
DRY_RUN=0

# 被「改一行注释」的叶子模块。工作负载 1/3 共用 yi-agent 的一个小叶子模块
# （116 行），工作负载 2 用 app-server 的一个小叶子模块（4 KB）。
DEBUG_TOUCH_FILE="$MANIFEST_DIR/crates/yi-agent/src/tracing_init.rs"
TEST_TOUCH_FILE="$MANIFEST_DIR/crates/yi-agent-app-server/src/pair_uri.rs"
RELEASE_TOUCH_FILE="$DEBUG_TOUCH_FILE"
TOGGLE_MARKER="// bench-linker-a-b-toggle (auto-restored on exit)"

RUSTC_VERSION=""
RUST_LLD=""
BENCH_TMP=""
RESTORE_DIR=""
TIMED_ELAPSED=""

# 每个 (variant, workload) 的计时样本（秒）。
declare -a TIMES_DEBUG_DEFAULT=() TIMES_DEBUG_LLD=()
declare -a TIMES_TEST_DEFAULT=() TIMES_TEST_LLD=()
declare -a TIMES_RELEASE_DEFAULT=() TIMES_RELEASE_LLD=()
ARTIFACT_DEFAULT=""
ARTIFACT_LLD=""

usage() {
  cat <<'EOF'
用法: bash scripts/bench-linker.sh [--iterations N] [--keep-target] [--dry-run]

  --iterations N   每个 workload 每个 variant 的计时次数（默认 3，另有 1 次预热）
  --keep-target    保留隔离的 target 目录（默认退出时清理）
  --dry-run        只做 pre-flight 并打印计划与表头，不编译、不测量
  -h, --help       打印本帮助

退出码: 0 测量完成（verdict 可能是 PASS 或 FAIL）/ 1 构建或检查失败 / 2 用法或环境错误
EOF
}

die_usage() {
  printf 'bench-linker: %s\n' "$*" >&2
  usage >&2
  exit 2
}

die_preflight() {
  printf 'bench-linker: %s\n' "$*" >&2
  exit 2
}

die_bench() {
  printf 'bench-linker: %s\n' "$*" >&2
  exit 1
}

note() {
  printf '[bench-linker] %s\n' "$*"
}

# ── 纯函数（可被 test_bench_linker.sh source 后单独断言）────────────────────

median() {
  # stdin: 若干秒数（空白分隔）→ stdout: 中位数（偶数个取中间两数平均）
  python3 -c '
import statistics, sys
xs = [float(x) for x in sys.stdin.read().split()]
print(f"{statistics.median(xs):.3f}" if xs else "")
'
}

speedup_pct() {
  # $1 = default 中位数(秒)  $2 = lld 中位数(秒) → 提升百分比，一位小数；负值代表更慢
  python3 -c '
import sys
try:
    d, l = float(sys.argv[1]), float(sys.argv[2])
except ValueError:
    print("")
    raise SystemExit(0)
print(f"{(d - l) / d * 100:.1f}" if d > 0 else "")
' "$1" "$2"
}

median_seconds() {
  # $1 = 中位数(秒) → 表格里显示的 "12.34s"；空值显示 "-"
  python3 -c '
import sys
try:
    print(f"{float(sys.argv[1]):.2f}s")
except ValueError:
    print("-")
' "${1:-}"
}

pct_cell() {
  # $1 = 提升百分比 → 表格里显示的 "12.3"；空值显示 "-"
  python3 -c '
import sys
try:
    print(f"{float(sys.argv[1]):.1f}")
except ValueError:
    print("-")
' "${1:-}"
}

row_verdict() {
  # $1 = 提升百分比  $2 = 门槛百分比 → "PASS (>= N%)" / "FAIL (< N%)"
  python3 -c '
import sys
s, thr = sys.argv[1], sys.argv[2]
try:
    ok = float(s) >= float(thr)
except ValueError:
    ok = False
print(f"PASS (>= {thr}%)" if ok else f"FAIL (< {thr}%)")
' "${1:-}" "${2:-$THRESHOLD_PCT}"
}

gate_verdict() {
  # $1 = debug 提升%  $2 = test 提升%  $3 = artifact 全绿(1/0)
  # $4 = 门槛%  $5 = 兄弟退化容忍%
  # 采纳条件（spec §3.4）：debug 或 test 任一 >= 门槛，另一个退化不超过容忍度，
  # 且产物检查全绿。任何一项数据缺失都判 FAIL（缺数据不能当通过）。
  python3 -c '
import sys
d_s, t_s, art, thr, reg = sys.argv[1:6]
try:
    d, t = float(d_s), float(t_s)
    ok = (art == "1" and max(d, t) >= float(thr) and min(d, t) >= -float(reg))
except ValueError:
    ok = False
print(f"PASS (>= {thr}%)" if ok else f"FAIL (< {thr}% or artifact error)")
' "${1:-}" "${2:-}" "${3:-0}" "${4:-$THRESHOLD_PCT}" "${5:-$REGRESSION_PCT}"
}

# ── 参数解析与 pre-flight ──────────────────────────────────────────────────

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --iterations)
        [ $# -ge 2 ] || die_usage "--iterations 需要一个正整数参数"
        ITERATIONS="$2"
        shift 2
        ;;
      --iterations=*)
        ITERATIONS="${1#--iterations=}"
        shift
        ;;
      --keep-target)
        KEEP_TARGET=1
        shift
        ;;
      --dry-run)
        DRY_RUN=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        die_usage "未知参数: $1"
        ;;
    esac
  done

  case "$ITERATIONS" in
    ''|*[!0-9]*) die_usage "--iterations 必须是正整数，得到: '$ITERATIONS'" ;;
  esac
  [ "$ITERATIONS" -ge 1 ] || die_usage "--iterations 必须 >= 1，得到: $ITERATIONS"
}

preflight() {
  command -v cargo >/dev/null 2>&1 || die_preflight "找不到 cargo，无法测量"
  command -v python3 >/dev/null 2>&1 || die_preflight "找不到 python3（计时与中位数计算依赖它）"
  command -v rustc >/dev/null 2>&1 || die_preflight "找不到 rustc，无法确认 linker-features 支持"

  # 1) rustc 是否支持 -Clinker-features（rust-lld 通过它启用）
  local help_out
  help_out="$(rustc -C help 2>&1)" || die_preflight "rustc -C help 执行失败"
  case "$help_out" in
    *linker-features*) ;;
    *) die_preflight "当前 rustc 不支持 -Clinker-features=+lld，无法评估 rust-lld。请升级工具链（rust-toolchain.toml 声明的版本应已支持）。" ;;
  esac

  # 2) sysroot 里是否真的带着 rust-lld
  local sysroot
  sysroot="$(rustc --print sysroot 2>/dev/null)" || die_preflight "rustc --print sysroot 执行失败"
  local cand
  for cand in "$sysroot"/lib/rustlib/*/bin/rust-lld "$sysroot"/lib/rustlib/*/bin/gcc-ld/ld.lld; do
    if [ -x "$cand" ]; then
      RUST_LLD="$cand"
      break
    fi
  done
  [ -n "$RUST_LLD" ] || die_preflight "sysroot ($sysroot) 内找不到 rust-lld，无法评估 rust-lld。请确认工具链完整（rustup component 未缺件）。"

  RUSTC_VERSION="$(rustc --version 2>/dev/null)"

  # 2b) `-C help` 里列出来 ≠ 真的能用：stable 工具链上
  #     `-Clinker-features=+lld` 会报 "is unstable, and also requires the
  #     `-Z unstable-options` flag"（而 `-Z` 只在 nightly 可用）。真编一个最小程序
  #     确认这个 flag 在本工具链上能用，否则提前退 2 —— 不能等 default 变体跑完
  #     半小时才在 lld 变体的第一次构建上撞墙。
  local probe_dir probe_log
  probe_dir="$(mktemp -d "${TMPDIR:-/tmp}/bench-linker-preflight.XXXXXX")" \
    || die_preflight "mktemp 失败，无法探测 -Clinker-features=+lld 是否可用"
  printf 'fn main() {}\n' > "$probe_dir/probe.rs"
  if ! probe_log="$(rustc -Clinker-features=+lld --edition 2021 \
      -o "$probe_dir/probe" "$probe_dir/probe.rs" 2>&1)"; then
    rm -rf "$probe_dir"
    case "$probe_log" in
      *unstable*)
        die_preflight "当前工具链（${RUSTC_VERSION}）上 -Clinker-features=+lld 仍是 unstable（需要 nightly 的 -Z unstable-options），stable 无法启用 rust-lld，无法评估。等该 flag 稳定后重跑本基准。" ;;
      *)
        die_preflight "rustc -Clinker-features=+lld 实测编译失败，无法评估 rust-lld：$(printf '%s\n' "$probe_log" | head -n 1)" ;;
    esac
  fi
  rm -rf "$probe_dir"

  # 3) 被「改一行注释」的文件必须在 git 里干净：退出时的还原是整文件覆盖，
  #    脏文件会被一起覆盖掉 = 丢工作。
  local f dirty
  for f in "$DEBUG_TOUCH_FILE" "$TEST_TOUCH_FILE"; do
    [ -f "$f" ] || die_preflight "touch 文件不存在: $f"
    dirty="$(git -C "$MANIFEST_DIR" status --porcelain -- "$f" 2>/dev/null)" \
      || die_preflight "$MANIFEST_DIR 不在 git 仓库内，无法确认 touch 文件干净（拒绝运行）"
    [ -n "$dirty" ] && die_preflight "touch 文件有未提交改动: ${f}（先 commit 或 stash——脚本退出时会覆盖它）"
  done
}

# ── 注释行切换与计时 ───────────────────────────────────────────────────────

toggle_comment() {
  # $1 = 文件路径：有标记行就删掉，没有就追加一行。逐字节可逆（内容层面）。
  python3 - "$1" "$TOGGLE_MARKER" <<'PY'
import sys

path, marker = sys.argv[1], sys.argv[2]
with open(path, "r", encoding="utf-8") as f:
    text = f.read()
lines = text.splitlines()
if marker in lines:
    new = "\n".join(l for l in lines if l != marker)
    if text.endswith("\n"):
        new += "\n"
else:
    new = text
    if new and not new.endswith("\n"):
        new += "\n"
    new += marker + "\n"
with open(path, "w", encoding="utf-8") as f:
    f.write(new)
PY
}

timed_run() {
  # 用 python 的 monotonic 计时包住整条命令（macOS 的 date 不支持 %N），
  # 被测命令的输出照常透传（便于在 CI 日志里看进度），耗时写入 TIMED_ELAPSED。
  local tf="$BENCH_TMP/elapsed"
  : > "$tf"
  python3 - "$tf" "$@" <<'PY'
import subprocess, sys, time

tf, cmd = sys.argv[1], sys.argv[2:]
t0 = time.monotonic()
rc = subprocess.call(cmd)
with open(tf, "w") as f:
    f.write(f"{time.monotonic() - t0:.3f}\n")
sys.exit(rc)
PY
  local rc=$?
  TIMED_ELAPSED="$(tr -d '[:space:]' < "$tf" 2>/dev/null)"
  return $rc
}

# ── 运行期资源：备份/还原、target 目录清理 ─────────────────────────────────

prepare_runtime() {
  BENCH_TMP="$(mktemp -d "${TMPDIR:-/tmp}/bench-linker.XXXXXX")" || die_bench "mktemp 失败"
  RESTORE_DIR="$BENCH_TMP/orig"
  mkdir -p "$RESTORE_DIR"
  cp "$DEBUG_TOUCH_FILE" "$RESTORE_DIR/debug.rs" || die_bench "备份 $DEBUG_TOUCH_FILE 失败"
  cp "$TEST_TOUCH_FILE" "$RESTORE_DIR/test.rs" || die_bench "备份 $TEST_TOUCH_FILE 失败"
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
}

cleanup() {
  local rc=$?
  # 还原被切换过注释的文件（整文件覆盖，pre-flight 已确认它们原本是干净的）
  if [ -n "$RESTORE_DIR" ] && [ -f "$RESTORE_DIR/debug.rs" ]; then
    cp "$RESTORE_DIR/debug.rs" "$DEBUG_TOUCH_FILE" 2>/dev/null
    cp "$RESTORE_DIR/test.rs" "$TEST_TOUCH_FILE" 2>/dev/null
  fi
  if [ "$KEEP_TARGET" = 1 ]; then
    [ -n "$BENCH_TARGET_ROOT" ] && printf '[bench-linker] --keep-target：保留 %s\n' "$BENCH_TARGET_ROOT"
  else
    rm -rf "$BENCH_TARGET_ROOT" 2>/dev/null
  fi
  [ -n "$BENCH_TMP" ] && rm -rf "$BENCH_TMP" 2>/dev/null
  exit "$rc"
}

# ── workload 测量 ─────────────────────────────────────────────────────────

touch_file_for() {
  case "$1" in
    debug) printf '%s' "$DEBUG_TOUCH_FILE" ;;
    test) printf '%s' "$TEST_TOUCH_FILE" ;;
    release) printf '%s' "$RELEASE_TOUCH_FILE" ;;
    *) die_bench "未知 workload: $1" ;;
  esac
}

samples_var_for() {
  # $1 = workload  $2 = variant → 打印样本数组名（供调用方 eval 取用）
  local suffix
  case "$2" in
    default) suffix="DEFAULT" ;;
    lld) suffix="LLD" ;;
    *) die_bench "未知 variant: $2" ;;
  esac
  case "$1" in
    debug) printf 'TIMES_DEBUG_%s' "$suffix" ;;
    test) printf 'TIMES_TEST_%s' "$suffix" ;;
    release) printf 'TIMES_RELEASE_%s' "$suffix" ;;
    *) die_bench "未知 workload: $1" ;;
  esac
}

run_workload() {
  # $1 = workload 键（debug/test/release）  $2 = variant  $3.. = 被测命令
  local key="$1" variant="$2"
  shift 2
  local touch_file samples_var
  touch_file="$(touch_file_for "$key")"
  samples_var="$(samples_var_for "$key" "$variant")"

  note "variant=$variant workload=$key 预热（冷构建）…"
  if ! timed_run "$@"; then
    die_bench "variant=$variant workload=$key 预热构建失败"
  fi
  note "variant=$variant workload=$key 预热完成 ${TIMED_ELAPSED}s"

  local i=0
  while [ "$i" -lt "$ITERATIONS" ]; do
    i=$((i + 1))
    toggle_comment "$touch_file" || die_bench "切换 $touch_file 的注释行失败"
    note "variant=$variant workload=$key 第 $i/$ITERATIONS 次计时…"
    if ! timed_run "$@"; then
      die_bench "variant=$variant workload=$key 第 $i 次计时构建失败"
    fi
    note "variant=$variant workload=$key 第 $i 次 ${TIMED_ELAPSED}s"
    eval "$samples_var+=(\"\$TIMED_ELAPSED\")"
  done
}

# ── 平台产物完整性检查 ─────────────────────────────────────────────────────

run_artifact_checks() {
  # $1 = variant  $2 = release 二进制路径 → 通过时打印 "ok"，否则 "FAIL: <步骤>"
  local variant="$1" bin="$2"
  local work="$BENCH_TMP/artifacts-$variant"
  rm -rf "$work"; mkdir -p "$work"

  [ -f "$bin" ] || { printf 'FAIL: binary missing'; return 0; }

  local step
  case "$(uname -s)" in
    Darwin)
      # 顺序：file → 签名（ad-hoc + 严格校验）→ strip（在副本上做，别毁掉原件的签名）
      # → dsymutil（+ DWARF 校验）→ 运行 --version。原件保持可执行，副本用于破坏
      # 性步骤，这样每一步的失败都能定位到具体工具。
      step="file"
      if ! file "$bin" > "$work/file.log" 2>&1 || ! grep -q "Mach-O" "$work/file.log"; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="codesign sign"
      if ! codesign --force --sign - "$bin" > "$work/codesign-sign.log" 2>&1; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="codesign --verify --strict"
      if ! codesign --verify --strict --verbose=2 "$bin" > "$work/codesign-verify.log" 2>&1; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="strip -x"
      cp "$bin" "$work/stripped"
      if ! strip -x "$work/stripped" > "$work/strip.log" 2>&1; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="dsymutil"
      if ! dsymutil "$bin" -o "$work/artifact.dSYM" > "$work/dsymutil.log" 2>&1; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="dsymutil --verify"
      if ! dsymutil --verify "$bin" -o "$work/verified.dSYM" > "$work/dsymutil-verify.log" 2>&1; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="--version"
      if ! "$bin" --version > "$work/version.log" 2>&1 || [ ! -s "$work/version.log" ]; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      ;;
    Linux)
      step="file"
      if ! file "$bin" > "$work/file.log" 2>&1 || ! grep -q "ELF" "$work/file.log"; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="ldd"
      if ! ldd "$bin" > "$work/ldd.log" 2>&1 || grep -q "not found" "$work/ldd.log"; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      step="--version"
      if ! "$bin" --version > "$work/version.log" 2>&1 || [ ! -s "$work/version.log" ]; then
        printf 'FAIL: %s' "$step"; return 0
      fi
      ;;
    *)
      printf 'FAIL: unsupported platform %s' "$(uname -s)"
      return 0
      ;;
  esac
  printf 'ok'
}

run_variant() {
  # $1 = default | lld
  local variant="$1"
  export CARGO_TARGET_DIR="$BENCH_TARGET_ROOT/$variant"
  # 编译缓存包装器会跳过 rustc（含链接）从而抹掉要测的东西；两个 variant 都摘掉，
  # 保证每次都是真实的重新链接。
  unset RUSTC_WRAPPER CARGO_BUILD_RUSTC_WRAPPER
  if [ "$variant" = lld ]; then
    export RUSTFLAGS="-Clinker-features=+lld"
  else
    unset RUSTFLAGS
  fi

  rm -rf "$CARGO_TARGET_DIR"
  note "=========== variant=$variant RUSTFLAGS=${RUSTFLAGS:-<empty>} CARGO_TARGET_DIR=$CARGO_TARGET_DIR"

  run_workload debug "$variant" cargo build -p yi-agent
  run_workload test "$variant" cargo test --no-run --lib -p yi-agent-app-server
  run_workload release "$variant" cargo build --release -p yi-agent

  local checks
  checks="$(run_artifact_checks "$variant" "$CARGO_TARGET_DIR/release/yi-agent")"
  note "variant=$variant artifact checks: $checks"
  if [ "$variant" = lld ]; then ARTIFACT_LLD="$checks"; else ARTIFACT_DEFAULT="$checks"; fi

  # 两个 variant 依次跑，跑完就删：隔离目录很大（dev target 单个可达十余 GB），
  # 没必要同时留两份。--keep-target 时全部保留。
  if [ "$KEEP_TARGET" != 1 ]; then rm -rf "$CARGO_TARGET_DIR"; fi
}

# ── 汇总输出 ───────────────────────────────────────────────────────────────

median_of() {
  # $@ = 样本（秒）→ 中位数
  printf '%s\n' "$@" | median
}

print_plan() {
  printf 'bench-linker: dry run（不编译、不测量）\n\n'
  printf 'pre-flight:\n'
  printf '  rustc: %s\n' "$RUSTC_VERSION"
  printf '  rust-lld: %s\n' "$RUST_LLD"
  printf '  touch files clean (git status): yes\n'
  printf 'plan:\n'
  printf '  iterations: %s (+1 warmup per variant, median via python3)\n' "$ITERATIONS"
  printf '  variants: default (RUSTFLAGS=<empty>) vs lld (RUSTFLAGS=-Clinker-features=+lld)\n'
  printf '  target dirs: %s/{default,lld} (keep-target: %s)\n' "$BENCH_TARGET_ROOT" \
    "$([ "$KEEP_TARGET" = 1 ] && echo yes || echo no)"
  printf 'workloads:\n'
  printf '  1. incremental debug build: cargo build -p yi-agent (toggles %s)\n' "$DEBUG_TOUCH_FILE"
  printf '  2. incremental test link: cargo test --no-run --lib -p yi-agent-app-server (toggles %s)\n' "$TEST_TOUCH_FILE"
  printf '  3. release build: cargo build --release -p yi-agent (toggles %s) + platform artifact checks\n' "$RELEASE_TOUCH_FILE"
  printf '\n'
}

print_table() {
  local d_debug d_test d_release l_debug l_test l_release
  d_debug="$(median_of ${TIMES_DEBUG_DEFAULT[@]+"${TIMES_DEBUG_DEFAULT[@]}"})"
  d_test="$(median_of ${TIMES_TEST_DEFAULT[@]+"${TIMES_TEST_DEFAULT[@]}"})"
  d_release="$(median_of ${TIMES_RELEASE_DEFAULT[@]+"${TIMES_RELEASE_DEFAULT[@]}"})"
  l_debug="$(median_of ${TIMES_DEBUG_LLD[@]+"${TIMES_DEBUG_LLD[@]}"})"
  l_test="$(median_of ${TIMES_TEST_LLD[@]+"${TIMES_TEST_LLD[@]}"})"
  l_release="$(median_of ${TIMES_RELEASE_LLD[@]+"${TIMES_RELEASE_LLD[@]}"})"

  local sp_debug sp_test sp_release
  sp_debug="$(speedup_pct "$d_debug" "$l_debug")"
  sp_test="$(speedup_pct "$d_test" "$l_test")"
  sp_release="$(speedup_pct "$d_release" "$l_release")"

  local artifact_ok=1
  [ "$ARTIFACT_DEFAULT" = "ok" ] && [ "$ARTIFACT_LLD" = "ok" ] || artifact_ok=0

  local artifact_cell
  artifact_cell="default=$ARTIFACT_DEFAULT, lld=$ARTIFACT_LLD"

  local release_verdict
  if [ "$artifact_ok" = 1 ]; then
    release_verdict="$(row_verdict "$sp_release")"
  else
    release_verdict="FAIL (< ${THRESHOLD_PCT}% or artifact error)"
  fi

  local gate
  gate="$(gate_verdict "$sp_debug" "$sp_test" "$artifact_ok")"

  printf '## rust-lld A/B benchmark\n\n'
  printf -- '- host: %s\n' "$(uname -sm)"
  printf -- '- rustc: %s\n' "$RUSTC_VERSION"
  printf -- '- rust-lld: %s\n' "$RUST_LLD"
  printf -- '- iterations: %s per workload per variant (+1 warmup), median via python3\n' "$ITERATIONS"
  printf -- '- gate: >= %s%% median speedup on incremental debug build OR test link, sibling regression <= %s%%, artifact checks green\n' "$THRESHOLD_PCT" "$REGRESSION_PCT"
  printf -- '- default variant: RUSTFLAGS=<empty>\n'
  printf -- '- lld variant: RUSTFLAGS=-Clinker-features=+lld\n'
  printf -- '- isolated target dirs: %s/{default,lld} (%s)\n' "$BENCH_TARGET_ROOT" \
    "$([ "$KEEP_TARGET" = 1 ] && echo kept || echo cleaned)"
  printf '\n'
  printf '| Workload | default median | lld median | speedup (%%) | artifact check | verdict |\n'
  printf '|---|---:|---:|---:|---|---|\n'
  printf '| incremental debug build (`cargo build -p yi-agent`) | %s | %s | %s | n/a | %s |\n' \
    "$(median_seconds "$d_debug")" "$(median_seconds "$l_debug")" "$(pct_cell "$sp_debug")" "$(row_verdict "$sp_debug")"
  printf '| incremental test link (`cargo test --no-run --lib -p yi-agent-app-server`) | %s | %s | %s | n/a | %s |\n' \
    "$(median_seconds "$d_test")" "$(median_seconds "$l_test")" "$(pct_cell "$sp_test")" "$(row_verdict "$sp_test")"
  printf '| release build (`cargo build --release -p yi-agent`) | %s | %s | %s | %s | %s |\n' \
    "$(median_seconds "$d_release")" "$(median_seconds "$l_release")" "$(pct_cell "$sp_release")" "$artifact_cell" "$release_verdict"
  printf '\n**Verdict: %s**\n' "$gate"
  printf '\n原始样本（秒，按迭代顺序）：\n'
  printf -- '- debug default: %s\n' "${TIMES_DEBUG_DEFAULT[*]:-}"
  printf -- '- debug lld: %s\n' "${TIMES_DEBUG_LLD[*]:-}"
  printf -- '- test default: %s\n' "${TIMES_TEST_DEFAULT[*]:-}"
  printf -- '- test lld: %s\n' "${TIMES_TEST_LLD[*]:-}"
  printf -- '- release default: %s\n' "${TIMES_RELEASE_DEFAULT[*]:-}"
  printf -- '- release lld: %s\n' "${TIMES_RELEASE_LLD[*]:-}"
}

print_dry_table() {
  printf '| Workload | default median | lld median | speedup (%%) | artifact check | verdict |\n'
  printf '|---|---:|---:|---:|---|---|\n'
  printf '| incremental debug build (`cargo build -p yi-agent`) | - | - | - | n/a | - |\n'
  printf '| incremental test link (`cargo test --no-run --lib -p yi-agent-app-server`) | - | - | - | n/a | - |\n'
  printf '| release build (`cargo build --release -p yi-agent`) | - | - | - | - | - |\n'
  printf '\n**Verdict: DRY RUN (no measurement)**\n'
}

main() {
  parse_args "$@"
  # cargo 必须在 manifest 目录里跑（脚本允许从任意 cwd 调用，dry-run 与 pre-flight 走绝对路径）。
  cd "$MANIFEST_DIR" || die_usage "无法进入 manifest 目录: $MANIFEST_DIR"
  preflight

  if [ "$DRY_RUN" = 1 ]; then
    print_plan
    print_dry_table
    exit 0
  fi

  prepare_runtime
  run_variant default
  run_variant lld
  print_table
}

# 被 source（test_bench_linker.sh 断言纯函数）时不执行主流程。
if [ "${BASH_SOURCE[0]:-}" = "$0" ]; then
  main "$@"
fi
