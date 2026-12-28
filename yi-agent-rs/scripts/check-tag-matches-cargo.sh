#!/usr/bin/env bash
# 发布门禁：确认 Git tag 与 yi-agent-rs/Cargo.toml 的版本一致。
#
# 用法: check-tag-matches-cargo.sh <tag> [cargo-toml-path]
#
# 为什么需要它：GitHub release.yml（macOS / Windows 两个 job）与 GitLab 的
# desktop/scripts/release-dmg.sh 原先各自手写了一套「tag 格式 + Cargo.toml
# 版本比对」。三份实现只要有一份漂移，某条发布链路就会放过版本不一致的 tag。
# 这里收口成唯一真源：校验通过时在 stdout 输出纯版本号（如 0.1.27），
# 调用方直接 `VERSION="$(bash ...)"` 捕获即可。
set -euo pipefail

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  printf 'usage: %s <tag> [cargo-toml-path]\n' "$0" >&2
  exit 2
fi

TAG="$1"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CARGO_TOML="${2:-$SCRIPT_DIR/../Cargo.toml}"

fail() { printf 'release gate FAILED: %s\n' "$*" >&2; exit 1; }

[ -n "$TAG" ] || fail "empty tag name"

if ! [[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  fail "tag '$TAG' must look like v0.1.27 (got: $TAG)"
fi

[ -f "$CARGO_TOML" ] || fail "Cargo.toml not found: $CARGO_TOML"

# 取首个 `^version = "..."` 行。用单个 awk 完成，避免 grep|head 这类在
# `set -o pipefail` 下会因 SIGPIPE 早退的管道；顺便去掉 \r：Windows checkout
# （core.autocrlf=true）会把行尾变成 CRLF，不去掉版本号末尾带 \r 比对必挂。
# awk 无匹配时退出码仍是 0，所以空结果只能靠下面的 [ -n ] 判。
CARGO_VERSION="$(awk -F'"' '/^version[[:space:]]*=/ { gsub(/\r/, ""); print $2; exit }' "$CARGO_TOML")"
[ -n "$CARGO_VERSION" ] || fail "could not read a version line from $CARGO_TOML"

if [ "v$CARGO_VERSION" != "$TAG" ]; then
  fail "tag ($TAG) does not match $CARGO_TOML version (v$CARGO_VERSION); sync the version first, then tag"
fi

printf '%s\n' "$CARGO_VERSION"
