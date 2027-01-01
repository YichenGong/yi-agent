#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
RS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

usage() {
    echo "Usage: ci-merge.sh <pre-merge-rev> [--dry-run]" >&2
}

if [ "$#" -lt 1 ] || [ -z "$1" ] || [[ "$1" == -* ]]; then
    usage
    exit 2
fi

PRE_MERGE_REV="$1"
shift

DRY_RUN=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run) DRY_RUN=1 ;;
        *)
            echo "ci-merge: unknown argument: $1" >&2
            usage
            exit 2
            ;;
    esac
    shift
done

TOPLEVEL="$(git -C "$RS_DIR" rev-parse --show-toplevel 2>/dev/null || true)"
if [ -z "${FAKE_DIFF+x}" ] || [ "${CI_MERGE_VALIDATE_REV:-0}" = "1" ]; then
    if [ -z "$TOPLEVEL" ]; then
        echo "ci-merge: not inside a git worktree" >&2
        exit 2
    fi
    if ! git -C "$TOPLEVEL" rev-parse --verify --quiet "${PRE_MERGE_REV}^{commit}" >/dev/null; then
        echo "ci-merge: invalid pre-merge commit rev: $PRE_MERGE_REV" >&2
        exit 2
    fi
fi

DIFF_FILES=""
if [ -n "${FAKE_DIFF+x}" ]; then
    DIFF_FILES="$(printf '%s\n' "$FAKE_DIFF" | sed '/^$/d' | sort -u)"
else
    DIFF_FILES="$(git -C "$TOPLEVEL" diff --name-only "${PRE_MERGE_REV}..HEAD" | sed '/^$/d' | sort -u)"
fi

need_full_ci=0
has_docs=0
has_desktop_web=0
has_desktop_tauri=0
has_protocol_or_bindings=0
has_kanban_ui=0

if [ -z "$DIFF_FILES" ]; then
    echo "ci-merge: empty diff for ${PRE_MERGE_REV}..HEAD; falling back to full just ci" >&2
    need_full_ci=1
else
    while IFS= read -r p; do
        [ -z "$p" ] && continue

        # Cross-boundary protocol / generated bindings detection
        case "$p" in
            yi-agent-rs/crates/yi-agent-app-server/src/protocol.rs|\
            yi-agent-rs/crates/yi-agent-app-server/src/protocol/*|\
            desktop/src/lib/generated/*)
                has_protocol_or_bindings=1
                ;;
        esac

        # Strict lightweight allowlists; everything else conservatively falls back to full ci
        case "$p" in
            docs/*|CLAUDE.md|AGENTS.md|README.md|README.en.md|LICENSE|\
            .yi-agent/*.md|.yi-agent/skills/*.md|.yi-agent/skills/*/*.md|.yi-agent/skills/*/*/*.md)
                has_docs=1
                ;;
            desktop/src-tauri/*)
                has_desktop_tauri=1
                ;;
            desktop/scripts/*)
                need_full_ci=1
                has_desktop_web=1
                ;;
            desktop/*)
                has_desktop_web=1
                ;;
            yi-agent-rs/kanban/*|plugins/superpowers-kanban/*)
                has_kanban_ui=1
                case "$p" in
                    *.rs|*/Cargo.toml|*/Cargo.lock)
                        need_full_ci=1
                        ;;
                esac
                ;;
            *)
                need_full_ci=1
                ;;
        esac
    done <<< "$DIFF_FILES"
fi

PLAN=()
add_step() {
    local step="$1"
    local existing
    for existing in "${PLAN[@]+"${PLAN[@]}"}"; do
        if [ "$existing" = "$step" ]; then
            return
        fi
    done
    PLAN+=("$step")
}

if [ "$need_full_ci" -eq 1 ]; then
    add_step "ci"
elif [ "$has_docs" -eq 1 ] && [ "$has_desktop_web" -eq 0 ] && [ "$has_desktop_tauri" -eq 0 ] && [ "$has_kanban_ui" -eq 0 ]; then
    add_step "model-setup-docs-check"
    add_step "secret-check"
else
    if [ "$has_docs" -eq 1 ]; then
        add_step "model-setup-docs-check"
    fi
    add_step "secret-check"
fi

if [ "$has_desktop_web" -eq 1 ] || [ "$has_protocol_or_bindings" -eq 1 ]; then
    add_step "desktop-check"
fi
if [ "$has_desktop_tauri" -eq 1 ]; then
    add_step "desktop-rust-check"
fi
if [ "$has_kanban_ui" -eq 1 ]; then
    add_step "kanban-ui-check"
fi

echo "PLAN: ${PLAN[*]}"
if [ "$DRY_RUN" -eq 1 ]; then
    exit 0
fi

# 合并门禁本身就是「持锁的那份」，所以默认按合并角色发配额（大口径）。
# 已有值时不覆盖：外层显式指定优先。
export YI_TEST_ROLE="${YI_TEST_ROLE:-merge}"

ran_ci=0
for step in "${PLAN[@]}"; do
    echo "=== ci-merge: running 'just $step' ==="
    (cd "$RS_DIR" && just "$step")
    if [ "$step" = "ci" ]; then
        ran_ci=1
    fi
done

if [ "$ran_ci" -eq 0 ]; then
    echo "CI merge passed"
    if [ "${YI_SKIP_AUTO_RECLAIM:-0}" != "1" ]; then
        bash "$SCRIPT_DIR/auto-reclaim-main.sh"
    fi
fi
