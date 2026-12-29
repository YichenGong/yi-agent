#!/usr/bin/env bash
# check-tag-matches-cargo.sh 的行为测试。
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCRIPT="$HERE/check-tag-matches-cargo.sh"

fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
pass() { printf 'ok: %s\n' "$*"; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

write_toml() { # write_toml <path> <version> [crlf]
  local path="$1" ver="$2" crlf="${3:-}"
  if [ -n "$crlf" ]; then
    printf '[workspace]\r\nmembers = ["a"]\r\n\r\n[package]\r\nversion = "%s"\r\n' "$ver" >"$path"
  else
    printf '[workspace]\nmembers = ["a"]\n\n[package]\nversion = "%s"\n' "$ver" >"$path"
  fi
}

# ---------- 1. 匹配 → 通过，并在 stdout 输出纯版本号 ----------
write_toml "$TMP/match.toml" 0.1.27
out="$("$SCRIPT" v0.1.27 "$TMP/match.toml")" || fail "a matching tag must pass"
[ "$out" = "0.1.27" ] || fail "matching tag must print the bare version, got '$out'"
pass "a matching tag passes and prints the bare version"

# ---------- 2. 版本不一致 → 拒绝 ----------
write_toml "$TMP/mismatch.toml" 0.1.27
if "$SCRIPT" v0.1.26 "$TMP/mismatch.toml" >/dev/null 2>&1; then
  fail "a version mismatch must be rejected"
fi
pass "a version mismatch is rejected"

# ---------- 3. 非法 tag 格式 → 拒绝 ----------
write_toml "$TMP/badtag.toml" 0.1.27
for bad in "0.1.27" "v0.1" "v0.1.27-rc1" "v0.1.27.4" "latest"; do
  if "$SCRIPT" "$bad" "$TMP/badtag.toml" >/dev/null 2>&1; then
    fail "an invalid tag format must be rejected: $bad"
  fi
done
pass "invalid tag formats are rejected"

# ---------- 4. 缺失 Cargo.toml → 拒绝 ----------
if "$SCRIPT" v0.1.27 "$TMP/does-not-exist.toml" >/dev/null 2>&1; then
  fail "a missing Cargo.toml must be rejected"
fi
pass "a missing Cargo.toml is rejected"

# ---------- 4b. 没有 version 行 → 拒绝且 stderr 有明确诊断 ----------
printf '[package]\nname = "x"\n' >"$TMP/noversion.toml"
if out="$("$SCRIPT" v0.1.27 "$TMP/noversion.toml" 2>&1 >/dev/null)"; then
  fail "a Cargo.toml without a version line must be rejected"
fi
printf '%s' "$out" | grep -q 'could not read a version line' || fail "missing version line must print a diagnostic, got: $out"
pass "a Cargo.toml without a version line is rejected with a diagnostic"

# ---------- 5. 首个 version 行不被 workspace 的其它字段干扰 ----------
printf '[workspace]\nresolver = "2"\nmembers = ["a"]\nversion = "0.9.9"\n\n[package]\nversion = "0.1.27"\n' >"$TMP/first.toml"
out="$("$SCRIPT" v0.9.9 "$TMP/first.toml")" || fail "must compare the FIRST version line"
[ "$out" = "0.9.9" ] || fail "expected 0.9.9, got '$out'"
pass "the first version line wins"

# ---------- 6. CRLF 的 Cargo.toml（Windows checkout）也能通过 ----------
write_toml "$TMP/crlf.toml" 0.1.27 crlf
out="$("$SCRIPT" v0.1.27 "$TMP/crlf.toml")" || fail "a CRLF Cargo.toml must pass"
[ "$out" = "0.1.27" ] || fail "CRLF: expected 0.1.27, got '$out'"
pass "a CRLF Cargo.toml is handled"

# ---------- 7. 允许 version = 两侧带空格 ----------
printf '[package]\nversion  =  "0.1.27"\n' >"$TMP/spaced.toml"
out="$("$SCRIPT" v0.1.27 "$TMP/spaced.toml")" || fail "spaced 'version =' must pass"
[ "$out" = "0.1.27" ] || fail "spaced: expected 0.1.27, got '$out'"
pass "spaces around '=' are handled"

# ---------- 8. 默认 Cargo.toml 路径 = 脚本旁的 ../Cargo.toml ----------
# 从任意 cwd 调用都能解析到仓库的 yi-agent-rs/Cargo.toml。
real_ver="$(grep -E '^version[[:space:]]*=' "$HERE/../Cargo.toml" | head -1 | tr -d '\r' | awk -F'"' '{print $2}')"
out="$(cd "$TMP" && "$SCRIPT" "v$real_ver")" || fail "default Cargo.toml path must resolve from any cwd"
[ "$out" = "$real_ver" ] || fail "default path: expected $real_ver, got '$out'"
pass "the default Cargo.toml path resolves from any cwd"

# ---------- 9. 参数个数不对 → 用法错误 ----------
if "$SCRIPT" >/dev/null 2>&1; then
  fail "wrong arity must fail"
fi
pass "wrong arity fails"

echo "all tag-matches-cargo checks passed"
