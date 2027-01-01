#!/usr/bin/env bash
# 分级测试入口的实现。七个子命令：
#   map          路径列表(stdin) → MAPPED/UNMAPPED/DOCS 三行
#   crate <名>   校验 crate 名并输出 nextest 参数
#   affected [ref]  git diff → crate 名 → rdeps 表达式
#   concurrency  检测本机其它 cargo 进程（只警告，不阻断）+ 打印当前角色/配额
#   role         当前并发角色（ci / merge / dev-idle / dev-yield）
#   nextest-threads  本角色下的 nextest 线程数（CI 下为空 = 不干预）
#   vitest-workers   本角色下的 vitest worker 数（CI 下为空 = 不干预）
#
# 为什么这些逻辑不写在 justfile 里：justfile 里的多行 bash 无法单测，
# 而「路径 → crate」这一步判据写宽/写窄都不报错，只能靠自测钉住。
set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib-git-diff.sh
source "$SCRIPT_DIR/lib-git-diff.sh"

# 读 workspace 成员：优先用环境变量（自测注入），否则问 cargo。
# 必须处理 cwd：从仓库根调用时要指到 yi-agent-rs/Cargo.toml，否则 cargo
# 找不到 manifest，输出为空 → 所有 crate 都被判成 unmapped（静默全错）。
#
# 失败必须显式非零：读不到成员列表时，任何路径都不可能匹配成 crate，
# 于是全部落进 UNMAPPED 而退出码仍是 0。这是本设计要消除的「静默少测」，
# 所以这里宁可报错停下，也不能返回空列表。
workspace_crates() {
    if [ -n "${WORKSPACE_CRATES:-}" ]; then
        printf '%s\n' $WORKSPACE_CRATES
        return 0
    fi
    local manifest="Cargo.toml"
    if [ ! -f "$manifest" ] && [ -f "yi-agent-rs/Cargo.toml" ]; then
        manifest="yi-agent-rs/Cargo.toml"
    fi
    if ! command -v cargo >/dev/null 2>&1; then
        printf 'error: cargo not found in PATH; cannot read workspace members\n' >&2
        printf '       (set WORKSPACE_CRATES="a b c" to override)\n' >&2
        return 1
    fi
    if ! command -v python3 >/dev/null 2>&1; then
        printf 'error: python3 not found in PATH; cannot parse cargo metadata\n' >&2
        return 1
    fi
    local meta
    if ! meta="$(cargo metadata --no-deps --format-version 1 --manifest-path "$manifest" 2>/dev/null)"; then
        printf 'error: cargo metadata failed for %s; cannot read workspace members\n' "$manifest" >&2
        return 1
    fi
    local names
    if ! names="$(printf '%s' "$meta" | python3 -c '
import json, sys
try:
    doc = json.load(sys.stdin)
except Exception:
    sys.exit(3)
for pkg in doc["packages"]:
    print(pkg["name"])
' 2>/dev/null)"; then
        printf 'error: could not parse cargo metadata output\n' >&2
        return 1
    fi
    # 解析成功但一个成员都没有：同样是「空成员列表 → 全部判 unmapped」。
    # 正常 workspace 不会这样，但把这条路堵死才谈得上「读不到就报错」。
    if [ -z "$names" ]; then
        printf 'error: cargo metadata reported no packages for %s\n' "$manifest" >&2
        return 1
    fi
    printf '%s\n' "$names"
}

# 判定一条路径属于哪一类。
#   crates/<name>/... 且 <name> 是成员  → crate
#   *.md / docs/ / AGENTS.md / CLAUDE.md → docs
#   其余                                 → unmapped
# 注意：crates/<name>/ 但 <name> 不是成员（crate 被删/改名）要落到 unmapped，
# 不能因为路径长得像 crate 就当成 crate——那是静默少测的来源。
cmd_map() {
    local -a members=() mapped=() unmapped=() docs=()
    local m p rest name is_member
    # 先收集成员列表并判成败，再消费 stdin。否则读失败会变成「空成员列表」，
    # 所有路径静默落进 UNMAPPED——看起来成功，实际什么都没测。
    local member_list
    if ! member_list="$(workspace_crates)"; then
        printf 'error: cannot determine workspace members; refusing to classify paths\n' >&2
        exit 1
    fi
    while IFS= read -r m; do
        [ -n "$m" ] && members+=("$m")
    done <<<"$member_list"

    while IFS= read -r p; do
        [ -z "$p" ] && continue
        case "$p" in
            yi-agent-rs/crates/*)
                rest="${p#yi-agent-rs/crates/}"
                name="${rest%%/*}"
                is_member=0
                for m in ${members[@]+"${members[@]}"}; do
                    [ "$m" = "$name" ] && { is_member=1; break; }
                done
                if [ "$is_member" = "1" ]; then
                    # 去重，保持首次出现顺序
                    local seen=0 e
                    for e in ${mapped[@]+"${mapped[@]}"}; do
                        [ "$e" = "$name" ] && { seen=1; break; }
                    done
                    [ "$seen" = "0" ] && mapped+=("$name")
                else
                    unmapped+=("$p")
                fi
                ;;
            *.md | AGENTS.md | CLAUDE.md | docs/*)
                docs+=("$p")
                ;;
            *)
                unmapped+=("$p")
                ;;
        esac
    done

    printf 'MAPPED: %s\n' "${mapped[*]:-}"
    printf 'UNMAPPED: %s\n' "${unmapped[*]:-}"
    printf 'DOCS: %s\n' "${docs[*]:-}"
}

# 校验 crate 名。nextest -p 对拼错的名字不会报错，而是零匹配 → rc=4，
# 看起来像崩溃。先对齐 workspace 成员，把「名字写错」变成一条明确的错误。
# 成员列表读失败时直接返回 2（区别于「名字不存在」的 1），避免把环境问题
# 误报成「这个 crate 不存在」。
cmd_crate() {
    [ $# -ge 1 ] || usage
    local want="$1" m found=0
    local -a members=() avail=()
    local member_list
    if ! member_list="$(workspace_crates)"; then
        return 2
    fi
    while IFS= read -r m; do
        [ -n "$m" ] && members+=("$m")
    done <<<"$member_list"

    for m in ${members[@]+"${members[@]}"}; do
        [ "$m" = "$want" ] && { found=1; break; }
    done

    if [ "$found" = "1" ]; then
        printf 'OK %s\n' "$want"
        return 0
    fi

    printf 'error: %s is not a workspace crate\n' "$want" >&2
    printf 'available crates:\n' >&2
    for m in ${members[@]+"${members[@]}"}; do
        printf '  %s\n' "$m" >&2
    done
    return 1
}

# 取改动文件列表（含未追踪文件）。委托共享库 lib-git-diff.sh：它从仓库
# toplevel 跑 git（子目录 cwd 不丢仓库根下的改动），并统一了 FAKE_DIFF 注入方式。
# 默认基准是 merge-base 的两点 diff：三点 diff（main...HEAD）会漏掉未提交改动，
# 而「刚改了点东西想跑相关测试」正是 L2 最常见的用法。
# 显式传 ref 时不做 merge-base：调用方要的就是「相对这个 ref 的改动」。
diff_paths() {
    yi_collect_changed_paths --ref "${1:-}" --include-untracked
}

cmd_affected() {
    local ref="${1:-}" paths p
    if ! paths="$(diff_paths "$ref")"; then
        printf 'error: could not read the changed-file list from git\n' >&2
        return 1
    fi
    # 去掉空行，只用于判空
    local nonempty
    nonempty="$(printf '%s\n' "$paths" | sed '/^$/d')"
    if [ -z "$nonempty" ]; then
        printf 'error: no changes to infer from (empty diff)\n' >&2
        printf 'hint: pass a base ref, e.g. `just test-affected origin/main`\n' >&2
        return 1
    fi

    # cmd_map 读不到成员列表时会 exit 1（它是整个脚本的终端命令），这里必须在
    # 子 shell 里调用并把失败原样转成「映射不可用」，不能当成「没有改动」。
    local out
    if ! out="$(printf '%s\n' "$paths" | cmd_map)"; then
        printf 'error: cannot map changed paths to crates\n' >&2
        return 1
    fi
    local mapped unmapped docs
    mapped="$(printf '%s\n' "$out" | sed -n 's/^MAPPED: //p')"
    unmapped="$(printf '%s\n' "$out" | sed -n 's/^UNMAPPED: //p')"
    docs="$(printf '%s\n' "$out" | sed -n 's/^DOCS: //p')"

    if [ -n "$unmapped" ]; then
        printf 'warning: these paths are not covered by test-affected:\n' >&2
        # cmd_map 的 UNMAPPED 是空格拼接的单行（spec 定义的三行格式），所以这里
        # 整行输出。含空格的路径在这里无法与分隔符区分，但它只用于提示，不参与
        # 判定，不影响实际跑哪些 crate。
        printf '  %s\n' "$unmapped" >&2
        printf 'note: run `just test` if your change is not reachable from a crate.\n' >&2
    fi

    if [ -z "$mapped" ]; then
        if [ -n "$docs" ] && [ -z "$unmapped" ]; then
            printf 'ok: no tests needed (docs-only change)\n' >&2
            return 0
        fi
        printf 'error: no changed path maps to a workspace crate\n' >&2
        return 1
    fi

    local expr="" c
    for c in $mapped; do
        [ -n "$expr" ] && expr="$expr | "
        expr="${expr}rdeps($c)"
    done
    printf '%s\n' "$expr"
    return 0
}

# === 并发协调（Phase 2：本地测试并发 / 合并让路） ===
#
# 背景：合并锁（`.yi-agent/superpowers-kanban/merge.lock.holder`）被某个会话持有时，
# 它会把整个 workspace 跑一遍（几分钟、吃满所有核）；同时其它卡片的开发会话也在跑
# `just test-crate` / `just affected-check`，两拨一起把 CPU 打满，于是 nextest 超时
# 变成假红。配置层解决不了「谁该多拿核」，只能在这里按角色发配额：
#   merge      持有合并锁的那份（在主仓库跑）→ 大口径
#   dev-yield  锁被占时的普通开发会话（worktree）→ 压到最低，让路
#   dev-idle   没人合并的普通开发会话 → 中等
#   ci         远端 CI → 完全不干预（返回空串，配方不设该变量）
#
# 远端 CI 必须永远不被限流：GitLab/GitHub runner 核数是买的，压到 3 线程等于把
# 门禁拖成几倍时长，且没有任何 CPU 争抢要避让。
#
# 判据只认两个来源：环境变量 CI 与 merge.lock.holder 里的 pid 是否活着。
# 残留 holder（pid 已死）绝不能限流——否则一次崩溃会让本机此后所有开发都跑在最慢档。

# 主仓库根（worktree 里也能拿到）。`--git-common-dir` 在 worktree 下指向主仓库
# 的 .git，所以 dirname 就是主仓库根；拿不到（不在 git 里）时返回 1 交给调用方降级。
resolve_main_repo_root() {
    if [ -n "${YI_TEST_MAIN_ROOT:-}" ]; then
        printf '%s\n' "$YI_TEST_MAIN_ROOT"
        return 0
    fi
    local common_dir common_abs
    common_dir="$(git rev-parse --git-common-dir 2>/dev/null || true)"
    if [ -z "$common_dir" ]; then
        return 1
    fi
    common_abs="$(cd "$common_dir" && pwd -P)"
    dirname "$common_abs"
}

# 当前 cwd 是不是主仓库本身（而不是 worktree）。合并只能发生在主仓库，
# 所以「锁被占 + 人在主仓库」= 本人正在合并；其余情况都是要给合并让路的开发会话。
is_in_main_repo() {
    local main_root="$1"
    if [ "${YI_TEST_IS_WORKTREE:-}" = "1" ]; then
        return 1
    elif [ "${YI_TEST_IS_WORKTREE:-}" = "0" ]; then
        return 0
    fi
    local top top_abs
    top="$(git rev-parse --show-toplevel 2>/dev/null || true)"
    [ -n "$top" ] || return 1
    top_abs="$(cd "$top" && pwd -P)"
    [ "$top_abs" = "$main_root" ]
}

# 合并锁是否真的被一个活着的进程持有。holder 的 pid 已死（会话崩了）就不算占用：
# 残留文件会把本机永久钉在 dev-yield 上，比不限流更糟。
is_merge_lock_active() {
    local main_root="$1"
    local holder="$main_root/.yi-agent/superpowers-kanban/merge.lock.holder"
    [ -s "$holder" ] || return 1
    local pid
    pid="$(sed -n 's/.*"pid"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$holder" | head -n 1)"
    [ -n "$pid" ] && [ "$pid" -gt 0 ] 2>/dev/null || return 1
    # 钩子与 is_in_main_repo 的 YI_TEST_IS_WORKTREE 对称：1/0 两个值都要认。
    # 只认 "1" 而让 "0" 落到 kill -0 上时，注入「pid 已死」会被真实进程表推翻，
    # 钩子就变成了只能加限流、不能减限流的单向开关。
    if [ "${YI_TEST_PID_ALIVE:-}" = "1" ]; then
        return 0
    elif [ "${YI_TEST_PID_ALIVE:-}" = "0" ]; then
        return 1
    fi
    kill -0 "$pid" 2>/dev/null
}

# 核数。Linux 没有 sysctl，macOS 没有 nproc，两边的失败都要落到 4 而不是空串
# （空串会让后面的算术全部出错 → 配额变成错误值）。
detect_nproc() {
    if [ -n "${YI_TEST_NPROC:-}" ] && [ "$YI_TEST_NPROC" -gt 0 ] 2>/dev/null; then
        printf '%s\n' "$YI_TEST_NPROC"
        return 0
    fi
    local n
    n="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"
    if [ "$n" -gt 0 ] 2>/dev/null; then
        printf '%s\n' "$n"
    else
        echo 4
    fi
}

# 夹到 [lo, hi]。绝不返回 <= 0：nextest 的线程数为 0 会直接报错，
# 小核机器上 `nproc - 4` 就是负数。
clamp_int() {
    local val="$1" lo="$2" hi="$3"
    if [ "$val" -lt "$lo" ]; then
        echo "$lo"
    elif [ "$val" -gt "$hi" ]; then
        echo "$hi"
    else
        echo "$val"
    fi
}

cmd_role() {
    # 远端 CI 第一优先：不管 holder 写着什么，都不参与本地让路。
    case "${CI:-}" in
        ""|0|false|FALSE) ;;
        *) echo "ci"; return 0 ;;
    esac

    local main_root=""
    main_root="$(resolve_main_repo_root 2>/dev/null || true)"
    local lock_active=0
    if [ -n "$main_root" ] && is_merge_lock_active "$main_root"; then
        lock_active=1
    fi

    case "${YI_TEST_ROLE:-auto}" in
        merge) echo "merge" ;;
        dev)
            if [ "$lock_active" -eq 1 ]; then echo "dev-yield"; else echo "dev-idle"; fi
            ;;
        *)
            if [ "$lock_active" -eq 1 ]; then
                if [ -n "$main_root" ] && is_in_main_repo "$main_root"; then
                    echo "merge"
                else
                    echo "dev-yield"
                fi
            else
                echo "dev-idle"
            fi
            ;;
    esac
}

cmd_nextest_threads() {
    # 显式设了就用它：调用方（人 / 脚本 / 下一层配方）要的就是覆盖。
    if [ -n "${NEXTEST_TEST_THREADS:-}" ]; then
        printf '%s\n' "$NEXTEST_TEST_THREADS"
        return 0
    fi
    local role nproc_val
    role="$(cmd_role)"
    nproc_val="$(detect_nproc)"
    case "$role" in
        # 空串 = 不设该变量，nextest 用自己按核数的默认值。
        ci) printf '' ;;
        # 合并留 4 个核给别的进程（编辑器 / 上一个会话的残留编译）。
        merge) clamp_int $((nproc_val - 4)) 2 14 ;;
        dev-idle)
            local hi=$((nproc_val - 2))
            [ "$hi" -lt 2 ] && hi=2
            clamp_int 6 2 "$hi"
            ;;
        dev-yield)
            local q=$((nproc_val / 4))
            [ "$q" -lt 1 ] && q=1
            clamp_int "$q" 1 3
            ;;
    esac
}

cmd_vitest_workers() {
    if [ -n "${YI_VITEST_MAX_WORKERS:-}" ]; then
        printf '%s\n' "$YI_VITEST_MAX_WORKERS"
        return 0
    fi
    local role nproc_val
    role="$(cmd_role)"
    nproc_val="$(detect_nproc)"
    case "$role" in
        ci) printf '' ;;
        merge) clamp_int $((nproc_val / 3)) 2 6 ;;
        dev-idle)
            local q=$((nproc_val / 4))
            [ "$q" -lt 1 ] && q=1
            clamp_int "$q" 1 3
            ;;
        dev-yield)
            if [ "$nproc_val" -le 2 ]; then echo 1; else echo 2; fi
            ;;
    esac
}

# 只警告，不阻断。跨会话并发是假红的根因（spec D3），但在配置层修不掉，
# 所以让它在发生时可见。阻断会让 CI 失效、并让人养成绕过习惯。
# 注意 pgrep -x 匹配整机进程，无法判断对方是否用同一个 CARGO_TARGET_DIR，
# 所以文案说的是「本机上」，不是「同一个 target」。
cmd_concurrency() {
    # 先把角色与配额打出来：配额是「静默生效」的，不打出来就没法解释
    # 「为什么这次 nextest 只有 3 个线程」。
    local role nt vw
    role="$(cmd_role)"
    nt="$(cmd_nextest_threads)"
    vw="$(cmd_vitest_workers)"
    printf '并发角色 %s：nextest 线程 %s / vitest worker %s\n' \
        "$role" "${nt:-默认}" "${vw:-默认}"

    local name pid list
    local -a pids=()
    for name in cargo cargo-nextest rustc; do
        list="$(pgrep -x "$name" 2>/dev/null)" || continue
        for pid in $list; do
            pids+=("$pid")
        done
    done
    if [ "${#pids[@]}" -gt 0 ]; then
        printf 'WARN: 本机上另有 %d 个 cargo/rustc 进程（PID: %s）\n' \
            "${#pids[@]}" "${pids[*]}" >&2
        printf '      若本次出现超时类失败，先用独占运行复跑对应 crate 再判断\n' >&2
    fi
    return 0
}

cmd_check() {
    cargo check --all-targets --all-features
}

# 跑 nextest 并解释退出码。
# nextest 在「0 个用例匹配」时返回 4（实测），不是 0。原样透传会让人以为是
# 崩溃；改写成 0 又会让「其实一个测试都没跑」变成绿灯。所以透传 4，
# 但补一句说明，把注意力引向映射而不是被测代码。
#
# 线程数按角色发：CI 下 cmd_nextest_threads 返回空串 → 不设变量，让 nextest
# 用默认值（远端 CI 绝不被限流）；本地则按 merge / dev-idle / dev-yield 分档。
cmd_run() {
    local expr="$1"
    local threads
    threads="$(cmd_nextest_threads)"
    if [ -n "$threads" ]; then
        NEXTEST_TEST_THREADS="$threads" \
            cargo nextest run --all-features --profile ci -E "$expr"
    else
        cargo nextest run --all-features --profile ci -E "$expr"
    fi
    local rc=$?
    if [ "$rc" -eq 4 ]; then
        printf '\nnote: nextest exited 4 = no tests matched the filter.\n' >&2
        printf '      the path-to-crate mapping may be off, or these crates have no tests.\n' >&2
    fi
    return "$rc"
}

usage() {
    cat >&2 <<'EOF'
usage: test-tiers.sh <command> [args]
  map                  路径列表从 stdin 读入，输出 MAPPED/UNMAPPED/DOCS
  crate <name>         校验 crate 名
  affected [ref]       推断受影响的 crate
  concurrency          检测本机其它 cargo 进程，并打印当前并发角色/配额
  role                 当前并发角色（ci / merge / dev-idle / dev-yield）
  nextest-threads      本角色下的 nextest 线程数（CI 下为空）
  vitest-workers       本角色下的 vitest worker 数（CI 下为空）
EOF
    exit 2
}

main() {
    [ $# -ge 1 ] || usage
    case "$1" in
        map) cmd_map ;;
        crate) shift; cmd_crate "$@" ;;
        affected) shift; cmd_affected "$@" ;;
        concurrency) cmd_concurrency ;;
        role) cmd_role ;;
        nextest-threads) cmd_nextest_threads ;;
        vitest-workers) cmd_vitest_workers ;;
        check) cmd_check ;;
        run) shift; cmd_run "$@" ;;
        *) usage ;;
    esac
}

main "$@"
