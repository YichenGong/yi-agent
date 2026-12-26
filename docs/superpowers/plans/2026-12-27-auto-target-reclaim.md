# `main` 分支 `target/` 自动回收与 7 天过期清理 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为 `reclaim-target.sh` 增加 7 天过期清理（D5 过期增量单元目录、D6 旧世代 `.rlib`/`.rmeta`/`build/`）、快速自动模式 `--auto`，并通过守卫脚本 `auto-reclaim-main.sh` 集成到 `just ci` 尾部，在本地 `main` 分支 CI 通过后自动回收 `target/`。

**Architecture:** 复用现有 `yi-agent-rs/scripts/reclaim-target.sh` 的 bash + 内嵌 python3 扫描/清理架构，在保留 D1–D4 向后兼容的前提下新增 `--skip-rcgu-o`、`--max-age-days <N>`、`--auto` 及 D5/D6 判据；新增薄包装脚本 `yi-agent-rs/scripts/auto-reclaim-main.sh` 负责 `main` 分支守卫、CI 环境检测与永不阻断 `just ci` 的容错边界；所有逻辑由 `yi-agent-rs/scripts/test_reclaim_target.sh` 用假文件与可控 `mtime` 驱动测试（挂在 `just reclaim-check` 中）。

**Tech Stack:** Bash、Python 3（标准库 `os`/`shutil`/`sys`/`time`）、Justfile

## Global Constraints

- 严禁对 `deps/` 执行无条件的 `mtime > 7d` 删除；D6 必须按 crate 分组且无条件保留最新 2 个 hash（`KEEP_HASHES = 2`），仅删除排名第 3 及之后且 `mtime >= max_age_days * 86400` 的旧世代。
- `auto-reclaim-main.sh` 在任何条件下（包括持锁、非 `main` 分支、远端 CI 环境、内部错误）都必须返回退出码 `0`，绝不让已跑绿的 `just ci` 变红。
- 自动模式 `--auto` 等价于 `--apply --skip-rcgu-o --max-age-days 7`（显式传入 `--max-age-days M` 时覆盖默认值 7），必须跳过依赖 `nm -pa` 的 D2 扫描。
- 现有 `just reclaim` 无参预演与 `--apply` 行为保持 100% 向后兼容（`max_age_days` 默认为 `0`）。
- 不引入任何新的外部工具或 crate 依赖，仅使用 `bash` 与系统 `python3`。
- 代码提交前必须在 `yi-agent-rs/` 下执行 `cargo fmt --all` 与 `just ci` 全绿（本任务无 Rust 改动，但按仓库规范仍须运行 `just ci` 验证）。

---

### Task 1: 为 `reclaim-target.sh` 增加 `--skip-rcgu-o`、`--max-age-days`、`--auto` 与 D5 判据

**Files:**
- Modify: `yi-agent-rs/scripts/reclaim-target.sh`
- Test: `yi-agent-rs/scripts/test_reclaim_target.sh`

**Interfaces:**
- Consumes: 现有 `reclaim-target.sh` 的 `MIN_AGE`、`MODE`、`SKIP_DEPS`、`SKIP_INCREMENTAL`、`scan_incremental`、`apply_incremental`、`scan_stale_bins`、`apply_stale_bins`、`scan_deps`、`apply_clean`。
- Produces:
  - CLI 参数：`--skip-rcgu-o`、`--max-age-days <non-negative int>`、`--auto`
  - 内部函数：`scan_expired_units "$target" "$max_age_days" "$min_age"` → stdout `"dirs\tfiles\tbytes"`
  - 内部函数：`apply_expired_units "$target" "$max_age_days" "$min_age"` → stdout `"removed_dirs\tfreed_bytes"`
  - 报告输出行：`   过期增量单元    : <dirs> 个目录 / <files> 个文件，<human_bytes>`（仅在 `MAX_AGE_DAYS > 0` 且未 `--skip-incremental` 时输出）

- [ ] **Step 1: 在 `yi-agent-rs/scripts/test_reclaim_target.sh` 末尾（`printf '\n%d passed\n' "$n"` 之前）追加 D5 与新选项的失败测试**

在 `yi-agent-rs/scripts/test_reclaim_target.sh` 的 `--help` 断言块中补充 `--skip-rcgu-o --max-age-days --auto`，并在末尾追加以下测试：

```bash
# ---- D5: --max-age-days 清理过期 incremental 单元目录 ----
t11="$tmp/t11"; inc11="$t11/debug/incremental"
mkdir -p "$inc11/old_crate-1111/s-1" "$inc11/active_inner-2222/s-1" "$inc11/fresh_crate-3333/s-1"
printf 'x%.0s' {1..4000} >"$inc11/old_crate-1111/s-1/work.bin"
printf 'y%.0s' {1..2000} >"$inc11/active_inner-2222/s-1/work.bin"
printf 'z%.0s' {1..1000} >"$inc11/fresh_crate-3333/s-1/work.bin"
# old_crate 整体置为 2025-01-01（远超 7 天）
touch -t 202501010000 "$inc11/old_crate-1111/s-1/work.bin" "$inc11/old_crate-1111/s-1" "$inc11/old_crate-1111"
# active_inner 目录 mtime 很旧，但内部文件是刚刚写的，必须判定为活跃
touch -t 202501010000 "$inc11/active_inner-2222" "$inc11/active_inner-2222/s-1"

# 不传 --max-age-days 时不得删除过期单元
bash "$SCRIPT" --apply --target "$t11" --min-age 0 >/dev/null 2>&1 || fail "D5 default apply failed"
[ -d "$inc11/old_crate-1111" ] || fail "D5 deleted expired unit without --max-age-days"
n=$((n + 1)); pass "D5 is off by default when --max-age-days is omitted"

# 预演报告过期单元但不删
out="$(bash "$SCRIPT" --target "$t11" --max-age-days 7 --min-age 0 2>/dev/null)" || fail "D5 dry-run failed"
grep -q "过期增量单元    : 1 个目录" <<<"$out" \
  || { printf '%s\n' "$out" >&2; fail "D5 dry-run did not report 1 expired unit"; }
[ -d "$inc11/old_crate-1111" ] || fail "D5 dry-run deleted expired unit"
n=$((n + 1)); pass "D5 dry-run reports expired unit without deleting"

# --apply 删除过期单元，保留活跃单元（含目录旧但内部文件新）
bash "$SCRIPT" --apply --target "$t11" --max-age-days 7 --min-age 0 >/dev/null 2>&1 || fail "D5 apply failed"
[ -d "$inc11/old_crate-1111" ] && fail "D5 kept expired incremental unit"
[ -d "$inc11/active_inner-2222" ] || fail "D5 deleted unit whose inner file is fresh"
[ -d "$inc11/fresh_crate-3333" ] || fail "D5 deleted fresh incremental unit"
n=$((n + 1)); pass "D5 removes expired units and preserves units with fresh inner files"

# --skip-rcgu-o 跳过 D2 但仍执行 D4
t12="$tmp/t12"; d12="$t12/debug/deps"; f12="$t12/debug/.fingerprint"
mkdir -p "$d12" "$f12/app-1111111111111111" "$f12/app-2222222222222222"
printf 'o%.0s' {1..500} >"$d12/orphan-aaaaaaaaaaaaaaaa.0.rcgu.o"
: >"$f12/app-1111111111111111/bin-app.json"
: >"$f12/app-2222222222222222/bin-app.json"
printf 'old' >"$d12/app-1111111111111111"; chmod +x "$d12/app-1111111111111111"
printf 'new' >"$d12/app-2222222222222222"; chmod +x "$d12/app-2222222222222222"
touch -t 202501010000 "$d12/app-1111111111111111"
touch -t 202601020000 "$d12/app-2222222222222222"
bash "$SCRIPT" --apply --skip-rcgu-o --target "$t12" --min-age 0 >/dev/null 2>&1 || fail "--skip-rcgu-o failed"
[ -f "$d12/orphan-aaaaaaaaaaaaaaaa.0.rcgu.o" ] || fail "--skip-rcgu-o still deleted .rcgu.o"
[ -e "$d12/app-1111111111111111" ] && fail "--skip-rcgu-o skipped D4 stale binary"
[ -x "$d12/app-2222222222222222" ] || fail "--skip-rcgu-o deleted newest binary"
n=$((n + 1)); pass "--skip-rcgu-o skips D2 while keeping D4 active"

# --max-age-days 参数校验
bash "$SCRIPT" --max-age-days abc >/dev/null 2>&1 && fail "accepted non-integer --max-age-days"
n=$((n + 1)); pass "--max-age-days rejects non-integer values"
```

- [ ] **Step 2: 运行自测验证新增用例失败**

Run: `cd yi-agent-rs && bash scripts/test_reclaim_target.sh`
Expected: FAIL（`unknown option '--max-age-days'` 或 `--help omits --skip-rcgu-o`）

- [ ] **Step 3: 在 `yi-agent-rs/scripts/reclaim-target.sh` 中实现新选项与 D5**

1. 在文件头注释块（`set -uo pipefail` 之前）的判据说明与用法块补充：
   - 判据 `D5`（`--max-age-days N` 过期增量单元目录）和 `D6`（`--max-age-days N` 旧世代 `.rlib`/`.rmeta`/`build/`）
   - 用法行：
     ```bash
     #   --skip-rcgu-o           仅跳过 D2（.rcgu.o 扫描），保留 D4 与 D6
     #   --max-age-days N        启用 D5/D6，清理超过 N 天的过期单元与旧世代库产物（默认 0 关闭）
     #   --auto                  自动回收预设：等价于 --apply --skip-rcgu-o --max-age-days 7
     ```
2. 在参数解析处新增变量与分支：
   ```bash
   SKIP_RCGU_O=0
   MAX_AGE_DAYS=0
   EXPLICIT_MAX_AGE_DAYS=0
   AUTO_MODE=0
   ```
   在 `while [ $# -gt 0 ]` 中添加：
   ```bash
       --skip-rcgu-o) SKIP_RCGU_O=1 ;;
       --max-age-days)
         shift
         MAX_AGE_DAYS="${1:-}"
         EXPLICIT_MAX_AGE_DAYS=1
         case "$MAX_AGE_DAYS" in
           ''|*[!0-9]*) echo "reclaim-target: --max-age-days 需要一个非负整数（得到 '${MAX_AGE_DAYS:-}'）" >&2; exit 1 ;;
         esac
         ;;
       --auto) AUTO_MODE=1 ;;
   ```
   在参数循环结束后展开 `--auto`：
   ```bash
   if [ "$AUTO_MODE" = "1" ]; then
     MODE="apply"
     SKIP_RCGU_O=1
     if [ "$EXPLICIT_MAX_AGE_DAYS" = "0" ]; then
       MAX_AGE_DAYS=7
     fi
   fi
   ```
3. 新增 `_run_expired_units`、`scan_expired_units`、`apply_expired_units` 函数：
   ```bash
   # D5：--max-age-days N —— 清理超过 N 天未更新的 incremental/<unit>/ 整个单元目录。
   # 活跃时间取目录本身及其全部子文件的最大 mtime，避免误删仍在写入的单元。
   _run_expired_units() { python3 - "$1" "$2" "$3" "$4" <<'PY'
   import os, shutil, sys, time
   root, max_days, min_age, mode = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
   now = time.time()
   cutoff = now - max_days * 86400
   dirs = files = size = 0
   if max_days > 0:
       for prof in sorted(os.listdir(root)):
           inc = os.path.join(root, prof, "incremental")
           if not os.path.isdir(inc):
               continue
           for unit in os.scandir(inc):
               if not unit.is_dir(follow_symlinks=False):
                   continue
               try:
                   latest = unit.stat(follow_symlinks=False).st_mtime
               except OSError:
                   continue
               u_files = 0
               u_bytes = 0
               for r, _ds, fs in os.walk(unit.path):
                   try:
                       rmt = os.lstat(r).st_mtime
                       if rmt > latest:
                           latest = rmt
                   except OSError:
                       pass
                   for f in fs:
                       p = os.path.join(r, f)
                       try:
                           st = os.lstat(p)
                           u_files += 1
                           u_bytes += st.st_size
                           if st.st_mtime > latest:
                               latest = st.st_mtime
                       except OSError:
                           pass
               if latest > cutoff:
                   continue
               if min_age > 0 and now - latest < min_age:
                   continue
               if mode == "apply":
                   try:
                       shutil.rmtree(unit.path)
                       dirs += 1
                       files += u_files
                       size += u_bytes
                   except OSError:
                       pass
               else:
                   dirs += 1
                   files += u_files
                   size += u_bytes
   if mode == "apply":
       print(f"{dirs}\t{size}")
   else:
       print(f"{dirs}\t{files}\t{size}")
   PY
   }

   scan_expired_units() { _run_expired_units "$1" "${2:-0}" "${3:-0}" dry; }
   apply_expired_units() { _run_expired_units "$1" "${2:-0}" "${3:-0}" apply; }
   ```
4. 在主循环中：
   - 将 D2 条件由 `[ "$SKIP_DEPS" = "0" ]` 改为 `[ "$SKIP_DEPS" = "0" ] && [ "$SKIP_RCGU_O" = "0" ]`（跳过时打印 `   .rcgu.o         : 已跳过（--skip-rcgu-o）`），而 D4 保持 `[ "$SKIP_DEPS" = "0" ]`。
   - 在 D1 之后增加 D5 扫描（当 `[ "$SKIP_INCREMENTAL" = "0" ] && [ "$MAX_AGE_DAYS" -gt 0 ]` 时调用 `scan_expired_units "$t" "$MAX_AGE_DAYS" "$MIN_AGE"` 并打印 `   过期增量单元    : $d5_dirs 个目录 / $d5_files 个文件，$(human "$d5_bytes")`）。
   - 在 `MODE == "apply"` 中，于 D1 apply 之后执行 `apply_expired_units`（当 `$d5_dirs -gt 0` 时），累加 `grand_freed`，并更新「无需清理」条件使其包含 `$d5_dirs -eq 0`。

- [ ] **Step 4: 运行自测确认全部通过**

Run: `cd yi-agent-rs && bash scripts/test_reclaim_target.sh`
Expected: PASS（0 失败）

- [ ] **Step 5: 提交 Task 1**

```bash
git add yi-agent-rs/scripts/reclaim-target.sh yi-agent-rs/scripts/test_reclaim_target.sh
git commit -m "feat(reclaim): add --skip-rcgu-o, --max-age-days, --auto and D5 expired unit cleanup"
```

---

### Task 2: 实现 D6 判据（旧世代 `.rlib`/`.rmeta`/`.d`、对应 `.fingerprint` 与 `build/` 清理）

**Files:**
- Modify: `yi-agent-rs/scripts/reclaim-target.sh`
- Test: `yi-agent-rs/scripts/test_reclaim_target.sh`

**Interfaces:**
- Consumes: Task 1 引入的 `MAX_AGE_DAYS`、`MIN_AGE`、`SKIP_DEPS`、`AUTO_MODE`。
- Produces:
  - 内部函数：`scan_expired_libs "$target" "$max_age_days" "$min_age"` → stdout `"hashes\tfiles\tbytes\tbuild_dirs\tbuild_bytes"`
  - 内部函数：`apply_expired_libs "$target" "$max_age_days" "$min_age"` → stdout `"removed_hashes\tremoved_files\tfreed_bytes\tremoved_build_dirs\tfreed_build_bytes"`
  - 报告输出行：`   过期旧世代库    : <hashes> 个 hash（<files> 个文件）+ <build_dirs> 个 build 目录，<human_bytes>`（仅在 `MAX_AGE_DAYS > 0` 且未 `--skip-deps` 时输出）

- [ ] **Step 1: 在 `yi-agent-rs/scripts/test_reclaim_target.sh` 追加 D6 与 `--auto` 端到端失败测试**

在 `printf '\n%d passed\n' "$n"` 之前追加：

```bash
# ---- D6: --max-age-days 清理旧世代 rlib/rmeta/d + fingerprint + build/ ----
t13="$tmp/t13"
d13="$t13/debug/deps"
f13="$t13/debug/.fingerprint"
b13="$t13/debug/build"
mkdir -p "$d13" "$f13" "$b13"

# 1) 稳定第三方依赖 stable_dep：只有 1 个 hash 且远超 7 天 -> 必须保留
h_st="aaaaaaaaaaaaaaaa"
printf 's%.0s' {1..1000} >"$d13/libstable_dep-$h_st.rlib"
printf 'm%.0s' {1..500}  >"$d13/libstable_dep-$h_st.rmeta"
mkdir -p "$f13/stable-dep-$h_st"
: >"$f13/stable-dep-$h_st/lib-stable_dep.json"
touch -t 202501010000 "$d13/libstable_dep-$h_st.rlib" "$d13/libstable_dep-$h_st.rmeta" "$f13/stable-dep-$h_st"

# 2) 双活跃组合 dual_dep：2 个 hash 且都超 7 天 -> 必须全部保留（KEEP_HASHES=2）
for h in 1111111111111111 2222222222222222; do
  printf 'd%.0s' {1..1000} >"$d13/libdual_dep-$h.rlib"
  touch -t 202501010000 "$d13/libdual_dep-$h.rlib"
done

# 3) 多世代 crate churn_dep：4 个 hash
#    - h4（最新）与 h3（次新）：保留
#    - h2（第 3，但 mtime 为今天，未满 7 天）：保留
#    - h1（第 4，mtime 2025-01-01，超 7 天）：删除 rlib/rmeta/d + fingerprint
h1="0000000000000001"; h2="0000000000000002"; h3="0000000000000003"; h4="0000000000000004"
for h in "$h1" "$h2" "$h3" "$h4"; do
  printf 'r%.0s' {1..1000} >"$d13/libchurn_dep-$h.rlib"
  printf 'm%.0s' {1..500}  >"$d13/libchurn_dep-$h.rmeta"
  printf 'd'               >"$d13/libchurn_dep-$h.d"
  mkdir -p "$f13/churn-dep-$h"
  : >"$f13/churn-dep-$h/lib-churn_dep.json"
done
touch -t 202501010000 "$d13/libchurn_dep-$h1.rlib" "$d13/libchurn_dep-$h1.rmeta" "$d13/libchurn_dep-$h1.d" "$f13/churn-dep-$h1"
# h2 保持当前时间（未满 7 天）；h3、h4 设为比 h2 更晚的未来/当前顺序，这里用显式 mtime 确保 h4 > h3 > h2 > h1
python3 - "$d13" "$h2" "$h3" "$h4" <<'PY'
import os, sys, time
d, h2, h3, h4 = sys.argv[1:]
now = time.time()
for h, delta in [(h2, -3600), (h3, -1800), (h4, -600)]:
    t = now + delta
    for ext in (".rlib", ".rmeta", ".d"):
        os.utime(os.path.join(d, f"libchurn_dep-{h}{ext}"), (t, t))
PY

# 4) build/ 目录：同 crate 3 个 hash，最旧的超 7 天 -> 删最旧，留最新 2 个
bh1="aaaa000000000001"; bh2="aaaa000000000002"; bh3="aaaa000000000003"
for bh in "$bh1" "$bh2" "$bh3"; do
  mkdir -p "$b13/ring-$bh/out"
  printf 'b%.0s' {1..1000} >"$b13/ring-$bh/out/lib.a"
done
touch -t 202501010000 "$b13/ring-$bh1/out/lib.a" "$b13/ring-$bh1/out" "$b13/ring-$bh1"
touch -t 202601020000 "$b13/ring-$bh2/out/lib.a" "$b13/ring-$bh2/out" "$b13/ring-$bh2"
touch -t 202601030000 "$b13/ring-$bh3/out/lib.a" "$b13/ring-$bh3/out" "$b13/ring-$bh3"

# 预演只报告不删
out="$(bash "$SCRIPT" --target "$t13" --max-age-days 7 --min-age 0 2>/dev/null)" || fail "D6 dry-run failed"
grep -q "过期旧世代库    : 1 个 hash.*1 个 build 目录" <<<"$out" \
  || { printf '%s\n' "$out" >&2; fail "D6 dry-run did not report 1 stale hash + 1 build dir"; }
[ -f "$d13/libchurn_dep-$h1.rlib" ] || fail "D6 dry-run deleted rlib"
n=$((n + 1)); pass "D6 dry-run reports stale lib hashes and build dirs without deleting"

# 使用 --auto 执行（同时验证 --auto 启用 apply + skip-rcgu-o + max-age-days 7）
printf 'o' >"$d13/orphan-bbbbbbbbbbbbbbbb.0.rcgu.o"
touch -t 202501010000 "$d13/orphan-bbbbbbbbbbbbbbbb.0.rcgu.o"
bash "$SCRIPT" --auto --target "$t13" --min-age 0 >/dev/null 2>&1 || fail "--auto failed"

[ -f "$d13/libstable_dep-$h_st.rlib" ] || fail "D6 deleted single-hash stable dependency"
[ -f "$d13/libdual_dep-1111111111111111.rlib" ] && [ -f "$d13/libdual_dep-2222222222222222.rlib" ] \
  || fail "D6 deleted one of the top-2 hashes"
[ -f "$d13/libchurn_dep-$h4.rlib" ] && [ -f "$d13/libchurn_dep-$h3.rlib" ] && [ -f "$d13/libchurn_dep-$h2.rlib" ] \
  || fail "D6 deleted recent or top-2 churn_dep hash"
[ -e "$d13/libchurn_dep-$h1.rlib" ] && fail "D6 kept expired 4th hash rlib"
[ -e "$d13/libchurn_dep-$h1.rmeta" ] && fail "D6 kept expired 4th hash rmeta"
[ -e "$d13/libchurn_dep-$h1.d" ] && fail "D6 kept expired 4th hash .d"
[ -d "$f13/churn-dep-$h1" ] && fail "D6 kept expired 4th hash fingerprint dir"
[ -d "$b13/ring-$bh1" ] && fail "D6 kept expired 3rd build dir"
[ -d "$b13/ring-$bh2" ] && [ -d "$b13/ring-$bh3" ] || fail "D6 deleted top-2 build dirs"
[ -f "$d13/orphan-bbbbbbbbbbbbbbbb.0.rcgu.o" ] || fail "--auto did not skip .rcgu.o"
n=$((n + 1)); pass "D6 and --auto preserve stable/top-2/fresh libs and clean expired old generations"
```

- [ ] **Step 2: 运行自测验证新增用例失败**

Run: `cd yi-agent-rs && bash scripts/test_reclaim_target.sh`
Expected: FAIL（`D6 dry-run did not report 1 stale hash + 1 build dir`）

- [ ] **Step 3: 在 `yi-agent-rs/scripts/reclaim-target.sh` 实现 D6**

在 `apply_expired_units` 之后新增 `_run_expired_libs`、`scan_expired_libs`、`apply_expired_libs`：

```bash
# D6：--max-age-days N —— 清理旧世代库产物（deps/*.rlib|*.rmeta|*.d 及对应 .fingerprint）
# 与 build/<pkg>-<hash>/。
#
# 安全规则：同一 crate 前缀下按最大 mtime 降序，无条件保留最新 2 个 hash（覆盖
# `cargo build` 与 `cargo test --all-features` 双组合，并 100% 保护稳定第三方依赖），
# 仅删除排名第 3 及之后且超过 N 天的旧世代。
_run_expired_libs() { python3 - "$1" "$2" "$3" "$4" <<'PY'
import os, shutil, sys, time
root, max_days, min_age, mode = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), sys.argv[4]
now = time.time()
cutoff = now - max_days * 86400
KEEP_HASHES = 2
HEX = set("0123456789abcdef")

def is_hash16(s):
    return len(s) == 16 and all(c in HEX for c in s)

def dir_stats(d):
    latest = 0.0
    tot = 0
    try:
        latest = os.lstat(d).st_mtime
    except OSError:
        pass
    for r, _ds, fs in os.walk(d):
        try:
            rmt = os.lstat(r).st_mtime
            if rmt > latest:
                latest = rmt
        except OSError:
            pass
        for f in fs:
            p = os.path.join(r, f)
            try:
                st = os.lstat(p)
                tot += st.st_size
                if st.st_mtime > latest:
                    latest = st.st_mtime
            except OSError:
                pass
    return latest, tot

hashes_cnt = files_cnt = files_bytes = bdirs_cnt = bdirs_bytes = 0
if max_days > 0:
    for prof in sorted(os.listdir(root)):
        pdir = os.path.join(root, prof)
        if not os.path.isdir(pdir):
            continue

        # D6a: deps/ 下的 .rlib / .rmeta（连带同前缀 .d 及 .fingerprint/<pkg>-<hash>）
        deps = os.path.join(pdir, "deps")
        froot = os.path.join(pdir, ".fingerprint")
        if os.path.isdir(deps):
            # 索引 fingerprint 目录：hash -> [dir_path, ...]
            fp_by_hash = {}
            if os.path.isdir(froot):
                for ent in os.scandir(froot):
                    if not ent.is_dir(follow_symlinks=False) or "-" not in ent.name:
                        continue
                    _, _, h = ent.name.rpartition("-")
                    if is_hash16(h):
                        fp_by_hash.setdefault(h, []).append(ent.path)

            # 收集库产物分组：stem -> hash -> {"latest": float, "files": [(path, size)]}
            groups = {}
            d_files = {}
            for e in os.scandir(deps):
                if not e.is_file(follow_symlinks=False):
                    continue
                name = e.name
                if name.endswith(".rlib"):
                    base = name[:-5]
                    kind = "lib"
                elif name.endswith(".rmeta"):
                    base = name[:-6]
                    kind = "lib"
                elif name.endswith(".d"):
                    base = name[:-2]
                    kind = "d"
                else:
                    continue
                if "-" not in base:
                    continue
                stem, _, h = base.rpartition("-")
                if not stem or not is_hash16(h):
                    continue
                try:
                    st = e.stat(follow_symlinks=False)
                except OSError:
                    continue
                if kind == "d":
                    d_files.setdefault((stem, h), []).append((e.path, st.st_size, st.st_mtime))
                else:
                    rec = groups.setdefault(stem, {}).setdefault(h, {"latest": 0.0, "files": []})
                    rec["files"].append((e.path, st.st_size))
                    if st.st_mtime > rec["latest"]:
                        rec["latest"] = st.st_mtime

            for stem, by_hash in groups.items():
                ranked = sorted(by_hash.items(), key=lambda kv: -kv[1]["latest"])
                for h, rec in ranked[KEEP_HASHES:]:
                    latest = rec["latest"]
                    if latest > cutoff:
                        continue
                    if min_age > 0 and now - latest < min_age:
                        continue
                    victims = list(rec["files"])
                    for dp, dsz, _dmt in d_files.get((stem, h), []):
                        victims.append((dp, dsz))
                    fp_dirs = fp_by_hash.get(h, [])
                    if mode == "apply":
                        rm_any = False
                        for vp, vsz in victims:
                            try:
                                os.unlink(vp)
                                files_cnt += 1
                                files_bytes += vsz
                                rm_any = True
                            except OSError:
                                pass
                        for fpd in fp_dirs:
                            if os.path.isdir(fpd):
                                _l, fsz = dir_stats(fpd)
                                try:
                                    shutil.rmtree(fpd)
                                    files_bytes += fsz
                                except OSError:
                                    pass
                        if rm_any:
                            hashes_cnt += 1
                    else:
                        hashes_cnt += 1
                        files_cnt += len(victims)
                        files_bytes += sum(vsz for _vp, vsz in victims)
                        for fpd in fp_dirs:
                            if os.path.isdir(fpd):
                                _l, fsz = dir_stats(fpd)
                                files_bytes += fsz

        # D6b: build/<pkg>-<hash>/
        broot = os.path.join(pdir, "build")
        if os.path.isdir(broot):
            bgroups = {}
            for e in os.scandir(broot):
                if not e.is_dir(follow_symlinks=False) or "-" not in e.name:
                    continue
                pkg, _, h = e.name.rpartition("-")
                if not pkg or not is_hash16(h):
                    continue
                latest, sz = dir_stats(e.path)
                bgroups.setdefault(pkg, []).append((latest, sz, e.path))
            for pkg, items in bgroups.items():
                items.sort(key=lambda x: -x[0])
                for latest, sz, path in items[KEEP_HASHES:]:
                    if latest > cutoff:
                        continue
                    if min_age > 0 and now - latest < min_age:
                        continue
                    if mode == "apply":
                        try:
                            shutil.rmtree(path)
                            bdirs_cnt += 1
                            bdirs_bytes += sz
                        except OSError:
                            pass
                    else:
                        bdirs_cnt += 1
                        bdirs_bytes += sz

print(f"{hashes_cnt}\t{files_cnt}\t{files_bytes}\t{bdirs_cnt}\t{bdirs_bytes}")
PY
}

scan_expired_libs() { _run_expired_libs "$1" "${2:-0}" "${3:-0}" dry; }
apply_expired_libs() { _run_expired_libs "$1" "${2:-0}" "${3:-0}" apply; }
```

在主循环的 D4 之后加入 D6 扫描与执行：
- 扫描条件：`[ "$SKIP_DEPS" = "0" ] && [ "$MAX_AGE_DAYS" -gt 0 ]`
- 打印：`say "   过期旧世代库    : $d6_hashes 个 hash（$d6_files 个文件）+ $d6_bdirs 个 build 目录，$(human $((d6_fbytes + d6_bbytes)))"`
- 在 `MODE == "apply"` 且 `[ "$d6_hashes" -gt 0 ] || [ "$d6_bdirs" -gt 0 ]` 时执行 `apply_expired_libs`，累加 `grand_freed`，并更新「无需清理」条件使其包含 `[ "$d6_hashes" -eq 0 ] && [ "$d6_bdirs" -eq 0 ]`。

- [ ] **Step 4: 运行自测验证全部通过**

Run: `cd yi-agent-rs && bash scripts/test_reclaim_target.sh`
Expected: PASS（0 失败）

- [ ] **Step 5: 提交 Task 2**

```bash
git add yi-agent-rs/scripts/reclaim-target.sh yi-agent-rs/scripts/test_reclaim_target.sh
git commit -m "feat(reclaim): add D6 expired stale rlib/rmeta/build cleanup preserving top-2 hashes"
```

---

### Task 3: 新增 `auto-reclaim-main.sh` 守卫脚本并接入 `just ci`

**Files:**
- Create: `yi-agent-rs/scripts/auto-reclaim-main.sh`
- Modify: `yi-agent-rs/justfile`（`ci:` recipe）
- Test: `yi-agent-rs/scripts/test_reclaim_target.sh`

**Interfaces:**
- Consumes: `yi-agent-rs/scripts/reclaim-target.sh --auto`
- Produces:
  - 可执行脚本 `yi-agent-rs/scripts/auto-reclaim-main.sh`（退出码恒为 `0`）
  - 环境变量接口：
    - `YI_SKIP_AUTO_RECLAIM=1`：显式跳过
    - `CI` / `GITHUB_ACTIONS` / `GITLAB_CI`：任一非空则跳过
    - `YI_AUTO_RECLAIM_BRANCH_OVERRIDE`：测试注入分支名（为空时读取 `git symbolic-ref --short HEAD`）
    - `YI_AUTO_RECLAIM_TARGET_OVERRIDE`：测试注入 target 目录（为空时使用 `$RS_DIR/target`）
    - `YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE`：测试注入 `--min-age`（为空时使用 `reclaim-target.sh` 默认值 600）
    - `YI_AUTO_RECLAIM_SCRIPT_OVERRIDE`：测试注入替代脚本路径（用于验证异常时仍退出 `0`）

- [ ] **Step 1: 在 `yi-agent-rs/scripts/test_reclaim_target.sh` 追加 `auto-reclaim-main.sh` 的失败测试**

在 `printf '\n%d passed\n' "$n"` 之前追加：

```bash
# ---- auto-reclaim-main.sh 守卫与容错测试 ----
AUTO_SCRIPT="$HERE/auto-reclaim-main.sh"
[ -x "$AUTO_SCRIPT" ] || fail "$AUTO_SCRIPT not executable"

make_auto_fixture() {
  local dir="$1"
  mkdir -p "$dir/debug/incremental/stale_unit-1111/s-1"
  printf 'x%.0s' {1..1000} >"$dir/debug/incremental/stale_unit-1111/s-1/work.bin"
  touch -t 202501010000 "$dir/debug/incremental/stale_unit-1111/s-1/work.bin" \
    "$dir/debug/incremental/stale_unit-1111/s-1" "$dir/debug/incremental/stale_unit-1111"
}

# 1) 非 main 分支跳过
a1="$tmp/a1"; make_auto_fixture "$a1"
env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_SKIP_AUTO_RECLAIM \
  YI_AUTO_RECLAIM_BRANCH_OVERRIDE="feat/demo" \
  YI_AUTO_RECLAIM_TARGET_OVERRIDE="$a1" \
  YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE="0" \
  bash "$AUTO_SCRIPT" >/dev/null || fail "auto-reclaim non-main exited nonzero"
[ -d "$a1/debug/incremental/stale_unit-1111" ] || fail "auto-reclaim ran on non-main branch"
n=$((n + 1)); pass "auto-reclaim-main skips non-main branches"

# 2) CI=true 跳过
a2="$tmp/a2"; make_auto_fixture "$a2"
env -u GITHUB_ACTIONS -u GITLAB_CI -u YI_SKIP_AUTO_RECLAIM CI=true \
  YI_AUTO_RECLAIM_BRANCH_OVERRIDE="main" \
  YI_AUTO_RECLAIM_TARGET_OVERRIDE="$a2" \
  YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE="0" \
  bash "$AUTO_SCRIPT" >/dev/null || fail "auto-reclaim under CI exited nonzero"
[ -d "$a2/debug/incremental/stale_unit-1111" ] || fail "auto-reclaim ran under CI=true"
n=$((n + 1)); pass "auto-reclaim-main skips when CI env is set"

# 3) YI_SKIP_AUTO_RECLAIM=1 跳过
a3="$tmp/a3"; make_auto_fixture "$a3"
env -u CI -u GITHUB_ACTIONS -u GITLAB_CI YI_SKIP_AUTO_RECLAIM=1 \
  YI_AUTO_RECLAIM_BRANCH_OVERRIDE="main" \
  YI_AUTO_RECLAIM_TARGET_OVERRIDE="$a3" \
  YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE="0" \
  bash "$AUTO_SCRIPT" >/dev/null || fail "auto-reclaim opt-out exited nonzero"
[ -d "$a3/debug/incremental/stale_unit-1111" ] || fail "auto-reclaim ran despite YI_SKIP_AUTO_RECLAIM=1"
n=$((n + 1)); pass "auto-reclaim-main honours YI_SKIP_AUTO_RECLAIM=1"

# 4) 本地 main 分支真实清理
a4="$tmp/a4"; make_auto_fixture "$a4"
env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_SKIP_AUTO_RECLAIM \
  YI_AUTO_RECLAIM_BRANCH_OVERRIDE="main" \
  YI_AUTO_RECLAIM_TARGET_OVERRIDE="$a4" \
  YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE="0" \
  bash "$AUTO_SCRIPT" >/dev/null || fail "auto-reclaim on local main exited nonzero"
[ -d "$a4/debug/incremental/stale_unit-1111" ] && fail "auto-reclaim did not clean stale unit on local main"
n=$((n + 1)); pass "auto-reclaim-main runs cleanup on local main"

# 5) 底层清理返回非零（如持锁）时，auto-reclaim-main 仍必须返回 0
fake_fail="$tmp/fake_fail.sh"
printf '#!/usr/bin/env bash\nexit 1\n' >"$fake_fail"
chmod +x "$fake_fail"
a5="$tmp/a5"; make_auto_fixture "$a5"
out="$(env -u CI -u GITHUB_ACTIONS -u GITLAB_CI -u YI_SKIP_AUTO_RECLAIM \
  YI_AUTO_RECLAIM_BRANCH_OVERRIDE="main" \
  YI_AUTO_RECLAIM_TARGET_OVERRIDE="$a5" \
  YI_AUTO_RECLAIM_SCRIPT_OVERRIDE="$fake_fail" \
  bash "$AUTO_SCRIPT" 2>&1)" || fail "auto-reclaim propagated non-zero exit code"
grep -q "skipped" <<<"$out" || fail "auto-reclaim did not report skip on underlying failure"
n=$((n + 1)); pass "auto-reclaim-main never fails CI when reclaim exits non-zero"
```

- [ ] **Step 2: 运行自测验证失败**

Run: `cd yi-agent-rs && bash scripts/test_reclaim_target.sh`
Expected: FAIL（`auto-reclaim-main.sh not executable`）

- [ ] **Step 3: 创建 `yi-agent-rs/scripts/auto-reclaim-main.sh` 并接入 `yi-agent-rs/justfile`**

创建 `yi-agent-rs/scripts/auto-reclaim-main.sh`（记得 `chmod +x`）：

```bash
#!/usr/bin/env bash
#
# 本地 main 分支 `just ci` 跑绿后的自动 target/ 回收包装脚本。
# 任何跳过条件、并发持锁或清理异常均以 exit 0 结束，绝不阻断 `just ci`。
set -uo pipefail

if [ "${YI_SKIP_AUTO_RECLAIM:-0}" = "1" ]; then
  exit 0
fi

if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ] || [ -n "${GITLAB_CI:-}" ]; then
  exit 0
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

branch="${YI_AUTO_RECLAIM_BRANCH_OVERRIDE:-}"
if [ -z "$branch" ]; then
  branch="$(git -C "$RS_DIR" symbolic-ref --short HEAD 2>/dev/null || true)"
fi

if [ "$branch" != "main" ]; then
  exit 0
fi

target_dir="${YI_AUTO_RECLAIM_TARGET_OVERRIDE:-$RS_DIR/target}"
if [ ! -d "$target_dir" ]; then
  exit 0
fi

reclaim_script="${YI_AUTO_RECLAIM_SCRIPT_OVERRIDE:-$SCRIPT_DIR/reclaim-target.sh}"
args=(--auto --target "$target_dir")
if [ -n "${YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE:-}" ]; then
  args+=(--min-age "$YI_AUTO_RECLAIM_MIN_AGE_OVERRIDE")
fi

echo "==> auto-reclaim-main: 清理 main 分支过期编译缓存（>7d）与陈旧产物..."
if ! bash "$reclaim_script" "${args[@]}"; then
  rc=$?
  echo "auto-reclaim-main: skipped (exit $rc)" >&2
fi
exit 0
```

在 `yi-agent-rs/justfile` 的 `ci:` recipe（约第 256–257 行）追加调用：

```just
ci: fmt-check lint test build bindings-check secret-check npm-version-check homebrew-formula-check ios-version-check release-env-check tag-gate-check build-env-check release-targets-check-test model-setup-docs-check desktop-target-dir-check tauri-sidecar-dest-check rebuild-install-check msrv-check eval-baseline-check nightly-workflow-check audit-deps-check reclaim-check affected-check audit
    @echo "CI passed"
    bash scripts/auto-reclaim-main.sh
```

- [ ] **Step 4: 运行自测验证通过**

Run: `chmod +x yi-agent-rs/scripts/auto-reclaim-main.sh && cd yi-agent-rs && just reclaim-check`
Expected: PASS（全部断言通过）

- [ ] **Step 5: 提交 Task 3**

```bash
git add yi-agent-rs/scripts/auto-reclaim-main.sh yi-agent-rs/scripts/test_reclaim_target.sh yi-agent-rs/justfile
git commit -m "feat(ci): auto-reclaim stale target caches on local main after just ci"
```

---

### Task 4: 更新 `docs/dev-ops.md` 文档并执行完整验证

**Files:**
- Modify: `docs/dev-ops.md:68-88`

**Interfaces:**
- Consumes: Task 1–3 完成的 `reclaim-target.sh` 新参数与 `auto-reclaim-main.sh` 行为。
- Produces: 更新后的运维文档说明。

- [ ] **Step 1: 更新 `docs/dev-ops.md` 中「磁盘占用：`target/` 回收」章节**

在 `docs/dev-ops.md` 第 68–88 行补充自动回收说明及新参数用法：

```markdown
## 磁盘占用:`target/` 回收

本地 `main` 分支跑完 `just ci` 后会自动触发 `scripts/auto-reclaim-main.sh`（等价于 `just reclaim --auto`）：清理旧增量会话（D1）、陈旧二进制与 dSYM（D4）、超过 7 天的增量单元目录（D5）以及同 crate 保留最新 2 个 hash 之外且超过 7 天的旧世代 `.rlib`/`.rmeta`/`build/`（D6）。远端 CI 与非 `main` 分支自动跳过，遇编译锁仅提示跳过且不阻断 `just ci`；临时关闭可加 `YI_SKIP_AUTO_RECLAIM=1`。

- **先看再删**:
  ```bash
  cargo clean --dry-run
  du -sh target .worktrees/*/yi-agent-rs/target
  df -h .
  ```
- **手动触发 `just reclaim`,不要整体 `cargo clean`**（六个判据：D1 旧增量会话、D2 孤儿与未引用 `.o`、D3 `--prune-units=N` 多余单元目录、D4 陈旧二进制与 dSYM、D5 `--max-age-days N` 过期增量单元目录、D6 `--max-age-days N` 旧世代库与 build 目录；自带 `--min-age 600` 和 `.cargo-build-lock` 并发护栏）:
  ```bash
  cd yi-agent-rs
  just reclaim                              # 预演（D1/D2/D4）
  just reclaim --max-age-days 7             # 预演（含 D5/D6 七天过期）
  just reclaim --auto                       # 立即执行自动档回收（跳过 nm 扫描）
  just reclaim --apply                      # 全量语义清理（含 D2 .rcgu.o）
  just reclaim --apply --include-worktrees  # 连 .worktrees/* 的 target 一起
  just reclaim --apply --prune-units 1      # 额外裁掉多余单元目录
  ```
- **按粒度清理**:`cargo clean --profile dev` / `cargo clean -p <crate>` / `cargo clean`。已合并的 worktree 直接 `git worktree remove <path>` 最省空间。
- **删之前确认无编译进程**:`ps aux | grep -v grep | grep -E "cargo|rustc|yi_agent"`。
```

- [ ] **Step 2: 运行完整验证（含 `cargo fmt --all` 与 `just ci`）**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: `CI passed`，在 worktree 开发分支上 `auto-reclaim-main.sh` 静默跳过且退出 `0`。

- [ ] **Step 3: 提交 Task 4**

```bash
git add docs/dev-ops.md
git commit -m "docs(dev-ops): document automatic main target reclaim and 7-day expiry"
```
