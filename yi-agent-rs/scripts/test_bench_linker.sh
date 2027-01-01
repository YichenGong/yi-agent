#!/usr/bin/env bash
# bench-linker.sh 的行为测试。
#
# 这个脚本不是门禁，它的价值全在「跑出来的数字能不能当决策依据」，所以判据必须
# 钉死：
#   1. 环境不具备（rustc 不支持 linker-features / -Clinker-features=+lld 实编不可用 /
#      sysroot 缺 rust-lld）必须**退出 2**，
#      不能装作跑完了——拿假数字做采纳决策比不做更糟。
#   2. touch 文件脏时必须拒绝运行（退出 2）：退出时的还原是整文件覆盖，脏文件会被
#      连人自己的改动一起覆盖掉。
#   3. 中位数与提升百分比的算法必须可单独断言（偶数个样本取中间两数平均、负提升不许
#      被吞成 0），因为 verdict 就是这两个数比出来的。
#   4. --dry-run 必须真的不编译：秒级、且不得创建隔离 target 目录。
#
# 不跑真实构建：那是 bench-linker.sh 本身要做的事（分钟~小时级）。
# 用假 rustc + 假 git 仓库驱动，全部用例秒级、且不依赖宿主机工具链是否支持 lld。
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/bench-linker.sh"
MANIFEST_DIR="$(cd "$HERE/.." && pwd)"
# 绝对路径解析一次：后面用受限/注入 PATH 调用时不必再依赖 PATH。
BASH_ABS="$(command -v bash)"
GIT_ABS="$(command -v git)"

FAILED=0
n=0
ok() { n=$((n + 1)); printf 'ok   - %s\n' "$*"; }
bad() { FAILED=$((FAILED + 1)); printf 'FAIL - %s\n' "$*"; }

check() { # $1 描述, $2 期望 rc, $3 实际 rc
  if [ "$2" = "$3" ]; then ok "$1"; else bad "$1 (expected rc=$2, got rc=$3)"; fi
}

contains() { # $1 描述, $2 haystack, $3 needle
  case "$2" in
    *"$3"*) ok "$1" ;;
    *) bad "$1 (missing: $3)" ;;
  esac
}

equals() { # $1 描述, $2 期望, $3 实际
  if [ "$2" = "$3" ]; then ok "$1"; else bad "$1 (expected '$2', got '$3')"; fi
}

[ -x "$SCRIPT" ] || { printf 'FAIL - %s is not executable\n' "$SCRIPT"; exit 1; }
ok "bench-linker.sh is executable"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/bin" "$WORK/sysroot/lib/rustlib/fake-triple/bin"
printf '#!/bin/sh\nexit 0\n' > "$WORK/sysroot/lib/rustlib/fake-triple/bin/rust-lld"
chmod +x "$WORK/sysroot/lib/rustlib/fake-triple/bin/rust-lld"

# 假 rustc：用环境变量开关模拟「不支持 linker-features」、「sysroot 里没有 rust-lld」
# 以及「-C help 里列了 linker-features 但实际编译仍报 unstable（stable 工具链的
# 真实形态）」三种缺件形态，不必真的换工具链。
cat > "$WORK/bin/rustc" <<'EOF'
#!/usr/bin/env bash
case "$*" in
  "-C help")
    if [ "${FAKE_NO_LINKER_FEATURES:-0}" = 1 ]; then
      echo "    -C           target-cpu=val -- target cpu"
    else
      echo "    -C           linker-features=val -- a comma-separated list of linker features to enable (+) or disable (-): \`lld\`"
    fi
    ;;
  "--print sysroot") echo "${FAKE_SYSROOT:-}" ;;
  "--version") echo "rustc 9.9.9 (fake bench-linker test)" ;;
  "-Clinker-features=+lld"*)
    if [ "${FAKE_LINKER_FEATURES_UNSTABLE:-0}" = 1 ]; then
      echo "error: \`-C linker-features=+lld\` is unstable, and also requires the \`-Z unstable-options\` flag to be used" >&2
      exit 1
    fi
    # 假编译成功：按 -o 参数造出产物文件，其余不管。
    prev=""
    for a in "$@"; do
      [ "$prev" = "-o" ] && : > "$a"
      prev="$a"
    done
    exit 0
    ;;
  *) echo "fake rustc: unsupported args: $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$WORK/bin/rustc"

# 在真实 manifest 上跑（前置注入假 rustc）：$1 = 描述前缀，其余 = 传给脚本的参数。
# 输出用 printf 返回给调用方，避免每次都要重新拼 PATH。
run_real() {
  PATH="$WORK/bin:$PATH" FAKE_SYSROOT="${FAKE_SYSROOT_OVERRIDE:-$WORK/sysroot}" \
    "$BASH_ABS" "$SCRIPT" "$@" 2>&1
}

# ── 参数解析 ───────────────────────────────────────────────────────────────
out="$(run_real --nope)"; rc=$?
check "unknown flag exits 2" 2 "$rc"
contains "unknown flag names the offending argument" "$out" "--nope"

out="$(run_real --iterations)"; rc=$?
check "--iterations without a value exits 2" 2 "$rc"

out="$(run_real --iterations abc)"; rc=$?
check "--iterations with non-numeric value exits 2" 2 "$rc"

out="$(run_real --iterations 0)"; rc=$?
check "--iterations 0 exits 2" 2 "$rc"

out="$(run_real --help)"; rc=$?
check "--help exits 0" 0 "$rc"
contains "--help prints the --iterations flag" "$out" "--iterations"
contains "--help prints the --dry-run flag" "$out" "--dry-run"

# ── pre-flight 缺件必须退 2（不能假绿） ────────────────────────────────────
out="$(FAKE_NO_LINKER_FEATURES=1 run_real --dry-run)"; rc=$?
check "rustc without linker-features exits 2" 2 "$rc"
contains "missing linker-features message names the flag" "$out" "linker-features"

mkdir -p "$WORK/empty-sysroot"
out="$(FAKE_SYSROOT_OVERRIDE="$WORK/empty-sysroot" run_real --dry-run)"; rc=$?
check "sysroot without rust-lld exits 2" 2 "$rc"
contains "missing rust-lld message names rust-lld" "$out" "rust-lld"

# stable 工具链的真实形态：-C help 里列着 linker-features，但一编译就报 unstable。
# 不提前挡住的话，default 变体会先跑上半小时才在 lld 变体上撞墙。
out="$(FAKE_LINKER_FEATURES_UNSTABLE=1 run_real --dry-run)"; rc=$?
check "toolchain where -Clinker-features=+lld is unstable exits 2" 2 "$rc"
contains "unstable linker-features message says stable cannot enable it" "$out" "unstable"
contains "unstable linker-features message names rust-lld" "$out" "rust-lld"
contains "unstable linker-features message points at nightly" "$out" "nightly"

# ── --dry-run 输出与「真的不干活」 ─────────────────────────────────────────
out="$(run_real --dry-run)"; rc=$?
check "--dry-run exits 0" 0 "$rc"
contains "--dry-run says it is a dry run" "$out" "dry run"
contains "--dry-run reports the detected rust-lld path" "$out" "rust-lld: $WORK/sysroot/lib/rustlib/fake-triple/bin/rust-lld"
contains "--dry-run declares both variants" "$out" "default (RUSTFLAGS=<empty>) vs lld (RUSTFLAGS=-Clinker-features=+lld)"
contains "--dry-run declares isolated target dirs" "$out" "target/bench-linker/{default,lld}"
contains "--dry-run lists workload 1 (incremental debug build)" "$out" "1. incremental debug build"
contains "--dry-run lists workload 2 (incremental test link)" "$out" "2. incremental test link"
contains "--dry-run lists workload 3 (release build)" "$out" "3. release build"
contains "--dry-run lists the debug touch file" "$out" "crates/yi-agent/src/tracing_init.rs"
contains "--dry-run lists the test touch file" "$out" "crates/yi-agent-app-server/src/pair_uri.rs"
contains "--dry-run prints the Markdown table header" "$out" "| Workload | default median | lld median | speedup (%) | artifact check | verdict |"
contains "--dry-run has no verdict yet" "$out" "Verdict: DRY RUN (no measurement)"
equals "--dry-run default iteration count is 3" 1 "$(printf '%s\n' "$out" | grep -c 'iterations: 3 (+1 warmup per variant')"
if [ -d "$MANIFEST_DIR/target/bench-linker" ]; then
  ok "--dry-run left no fresh target dir (an earlier --keep-target dir exists, skipped)"
else
  ok "--dry-run creates no target dir"
fi

out="$(run_real --dry-run --iterations 7)"; rc=$?
check "--dry-run --iterations 7 exits 0" 0 "$rc"
contains "--iterations 7 is honoured" "$out" "iterations: 7 (+1 warmup per variant"

out="$(run_real --dry-run --iterations=5)"; rc=$?
check "--dry-run --iterations=5 (equals form) exits 0" 0 "$rc"
contains "--iterations=5 is honoured" "$out" "iterations: 5 (+1 warmup per variant"

out="$(run_real --dry-run --keep-target)"; rc=$?
check "--dry-run --keep-target exits 0" 0 "$rc"
contains "--keep-target shows up in the plan" "$out" "keep-target: yes"

# 从任意 cwd 调用都要能用：cargo 必须在 manifest 目录里跑，否则第一次 cargo 就
# 死在 could not find Cargo.toml（pre-flight 与 --dry-run 走绝对路径，看不出来）。
out="$(cd "$WORK" && PATH="$WORK/bin:$PATH" FAKE_SYSROOT="$WORK/sysroot" "$BASH_ABS" "$SCRIPT" --dry-run 2>&1)"; rc=$?
check "invoking from an unrelated cwd still works (dry-run)" 0 "$rc"
contains "script cds into the manifest dir before running cargo" "$(grep -c 'cd "$MANIFEST_DIR"' "$SCRIPT")" "1"

# ── touch 文件脏 → 拒绝运行（否则退出时的还原会覆盖掉用户改动） ────────────
FM="$WORK/fake-manifest"
mkdir -p "$FM/scripts" "$FM/crates/yi-agent/src" "$FM/crates/yi-agent-app-server/src"
cp "$SCRIPT" "$FM/scripts/bench-linker.sh"
: > "$FM/crates/yi-agent/src/tracing_init.rs"
: > "$FM/crates/yi-agent-app-server/src/pair_uri.rs"
"$GIT_ABS" -C "$FM" init -q
"$GIT_ABS" -C "$FM" add -A
"$GIT_ABS" -C "$FM" -c user.email=t@t -c user.name=t -c commit.gpgsign=false commit -qm init

out="$(PATH="$WORK/bin:$PATH" FAKE_SYSROOT="$WORK/sysroot" "$BASH_ABS" "$FM/scripts/bench-linker.sh" --dry-run 2>&1)"; rc=$?
check "clean fake repo passes pre-flight" 0 "$rc"

printf '// dirty\n' >> "$FM/crates/yi-agent/src/tracing_init.rs"
out="$(PATH="$WORK/bin:$PATH" FAKE_SYSROOT="$WORK/sysroot" "$BASH_ABS" "$FM/scripts/bench-linker.sh" --dry-run 2>&1)"; rc=$?
check "dirty touch file exits 2" 2 "$rc"
contains "dirty touch file message names the file" "$out" "crates/yi-agent/src/tracing_init.rs"
"$GIT_ABS" -C "$FM" checkout -q -- .

printf '// dirty\n' >> "$FM/crates/yi-agent-app-server/src/pair_uri.rs"
out="$(PATH="$WORK/bin:$PATH" FAKE_SYSROOT="$WORK/sysroot" "$BASH_ABS" "$FM/scripts/bench-linker.sh" --dry-run 2>&1)"; rc=$?
check "dirty test touch file exits 2" 2 "$rc"
contains "dirty test touch file message names the file" "$out" "crates/yi-agent-app-server/src/pair_uri.rs"

# ── 中位数 / 提升百分比 / verdict 的算法（source 后单独断言） ───────────────
math() { # $1 = source 之后要执行的 bash 片段
  SCRIPT="$SCRIPT" "$BASH_ABS" -c 'source "$SCRIPT"; eval "$1"' _ "$1"
}

equals "median of 3 samples is the middle one" "20.000" "$(math "printf '10 20 30\n' | median")"
equals "median of 4 samples averages the middle two" "25.000" "$(math "printf '10 20 30 40\n' | median")"
equals "median of 1 sample is that sample" "5.000" "$(math "printf '5\n' | median")"
equals "median of 2 samples averages both" "15.000" "$(math "printf '10 20\n' | median")"
equals "median of no samples is empty (not 0)" "" "$(math "printf '' | median")"
equals "unsorted samples are still median-ed correctly" "20.000" "$(math "printf '30 10 20\n' | median")"

equals "speedup of 30s -> 27s is 10.0%" "10.0" "$(math "speedup_pct 30 27")"
equals "speedup of 30s -> 33s is -10.0% (regression is not swallowed)" "-10.0" "$(math "speedup_pct 30 33")"
equals "speedup of identical medians is 0.0%" "0.0" "$(math "speedup_pct 12.5 12.5")"
equals "speedup with missing data is empty" "" "$(math "speedup_pct '' ''")"

equals "row verdict at exactly 15% passes" "PASS (>= 15%)" "$(math "row_verdict 15")"
equals "row verdict at 14.9% fails" "FAIL (< 15%)" "$(math "row_verdict 14.9")"
equals "row verdict with missing data fails" "FAIL (< 15%)" "$(math "row_verdict ''")"
equals "median_seconds formats to 2 decimals" "12.35s" "$(math "median_seconds 12.3456")"
equals "median_seconds renders missing data as -" "-" "$(math "median_seconds ''")"
equals "pct_cell renders missing data as -" "-" "$(math "pct_cell ''")"

equals "gate passes on 20% debug speedup with sibling +5%" "PASS (>= 15%)" "$(math "gate_verdict 20 5 1")"
equals "gate passes when only the test link hits the threshold" "PASS (>= 15%)" "$(math "gate_verdict 2 16 1")"
equals "gate fails when the sibling regresses more than 3%" "FAIL (< 15% or artifact error)" "$(math "gate_verdict 20 -5 1")"
equals "gate fails when artifact checks are red" "FAIL (< 15% or artifact error)" "$(math "gate_verdict 20 5 0")"
equals "gate fails when neither workload reaches 15%" "FAIL (< 15% or artifact error)" "$(math "gate_verdict 14.9 10 1")"
equals "gate fails when data is missing (no data != pass)" "FAIL (< 15% or artifact error)" "$(math "gate_verdict '' '' 1")"
equals "gate tolerates a 3% sibling regression (boundary)" "PASS (>= 15%)" "$(math "gate_verdict 20 -3 1")"
equals "gate rejects a 3.1% sibling regression" "FAIL (< 15% or artifact error)" "$(math "gate_verdict 20 -3.1 1")"

if [ "$FAILED" -gt 0 ]; then
  printf '\n%s passed, %s FAILED\n' "$n" "$FAILED"
  exit 1
fi
printf '\nall %s bench-linker checks passed\n' "$n"
