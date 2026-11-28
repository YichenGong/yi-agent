#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"
TAP_SCRIPT="$ROOT_DIR/.github/scripts/update-homebrew-tap.sh"

pass=0
fail=0

assert_contains() {
  local label="$1"
  local haystack="$2"
  local needle="$3"
  if printf '%s' "$haystack" | grep -Fq -- "$needle"; then
    pass=$((pass + 1))
  else
    echo "FAIL: $label (expected to contain: $needle)" >&2
    fail=$((fail + 1))
  fi
}

# Sourcing the script must not require TAP_REPO_TOKEN or run main.
# shellcheck source=/dev/null
source "$TAP_SCRIPT"

out="$(render_formula \
  "0.1.18" \
  "YichenGong/yi-agent" \
  "https://github.com/YichenGong/yi-agent/releases/download/v0.1.18" \
  "sha_intel_111" \
  "sha_arm_222" \
  "sha_linux_333")"

assert_contains "formula class header" "$out" 'class YiAgent < Formula'
assert_contains "formula version" "$out" 'version "0.1.18"'
assert_contains "intel sha256" "$out" 'sha256 "sha_intel_111"'
assert_contains "arm sha256" "$out" 'sha256 "sha_arm_222"'
assert_contains "linux sha256" "$out" 'sha256 "sha_linux_333"'
assert_contains "def caveats block" "$out" 'def caveats'
assert_contains "shellenv instruction preserved literally" "$out" 'eval "$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"'
assert_contains "brew link overwrite instruction" "$out" 'brew link --overwrite yi-agent'

if command -v ruby >/dev/null 2>&1; then
  tmp_rb="$(mktemp /tmp/yi-agent-formula-test.XXXXXX.rb)"
  trap 'rm -f "$tmp_rb"' EXIT
  printf '%s\n' "$out" > "$tmp_rb"
  if ruby -c "$tmp_rb" >/dev/null 2>&1; then
    pass=$((pass + 1))
  else
    echo "FAIL: ruby -c syntax check failed" >&2
    fail=$((fail + 1))
  fi
fi

# --- main() 退出契约回归测试 -------------------------------------------------
#
# 背景：曾经的实现在 main() 里把 formula_file 声明成 local，EXIT trap 却在
# main() 返回后才触发。那时 local 已销毁，`set -u` 下 trap 体读它会报
# "formula_file: unbound variable"，让一次**完全成功**的发布步骤以 1 退出，
# 并在成功路径上泄漏临时文件。下面的用例真跑 main() 的成功路径，锁定两点：
#   (1) 退出码必须是 0；
#   (2) 临时文件必须被清理（不得泄漏）。
#
# stub 的只有两样都落在被测契约之外的东西：需联网的 gh_curl，和只做 JSON 编解码
# 的 jq。jq 必须 stub —— 本门禁已进 `just ci`，而 GitLab 的 `ci-mr` 跑在
# `image: rust:latest`(buildpack-deps:bookworm) 上，该镜像只有
# ca-certificates/curl/gnupg/netbase/wget 与编译工具链，**没有 jq**；不 stub 就
# 会让每次 MR 都在这里 exit 127。base64/mktemp/tr 属 coreutils 基础包，各平台必
# 有，保留真实实现以维持与生产的同构。全程离线、确定性。
run_stubbed_main() {
  # $1 = 运行模式："success" 走成功路径；"error" 让 SHA 取空，main 在创建临时
  # 文件之前就以 exit 1 退出（验证既有的「取不到 SHA 必须失败」契约没被改动）。
  local mode="$1"
  bash -c '
    set -euo pipefail
    source "$1"
    TAP_REPO_TOKEN=stub
    # jq 只负责把内容包成 GitHub contents API 的 JSON：-n 造 payload、-e 断言
    # .content.url 存在、-r 取已有文件 sha。三种调用形态逐一对应 stubbed 语义，
    # 使本用例不再要求镜像预装 jq（原因见上方注释）。
    jq() {
      case " $* " in
        *" -e "*) return 0 ;;
        *" -n "*) printf "{}\n" ;;
        *) printf "" ;;
      esac
    }
    if [ "$2" = "success" ]; then
      gh_curl() {
        case "$*" in
          *".sha256")
            case "$*" in
              *x86_64-apple-darwin*) printf "intelsha\n" ;;
              *aarch64-apple-darwin*) printf "armsha\n" ;;
              *linux*) printf "linuxsha\n" ;;
            esac ;;
          *"-X PUT"*) printf "{\"content\":{\"url\":\"stub\"}}\n" ;;
          *) printf "" ;;
        esac
      }
      main v0.1.18 0.1.18
    else
      gh_curl() { printf ""; }
      main v0.1.18 0.1.18
    fi
  ' _ "$TAP_SCRIPT" "$mode"
}

# 用例 A：成功路径必须 exit 0，且不留临时文件。
#
# 用 find /tmp/（带尾斜杠）而不是 `find /tmp` 或 `ls glob` 计数：
#   - macOS 上 /tmp 是指向 private/tmp 的符号链接，`find /tmp` 默认不跟随起始符号链接
#     而恒返回 0，加尾斜杠才能在 macOS 和 Linux 两端都真正枚举目录内文件；
#   - 无匹配时 `ls` 返回非 0 会在 set -e + pipefail 下中断脚本，find 无匹配仍返回 0。
count_tmp_rb() {
  find /tmp/ -maxdepth 1 -name 'yi-agent.*.rb' 2>/dev/null | wc -l | tr -d ' '
}

tmp_before="$(count_tmp_rb)"
st=0
run_stubbed_main success >/dev/null 2>&1 || st=$?
if [ "$st" -eq 0 ]; then
  pass=$((pass + 1))
else
  echo "FAIL: successful main() run exited $st (expected 0; EXIT trap likely reads an out-of-scope local)" >&2
  fail=$((fail + 1))
fi
tmp_after="$(count_tmp_rb)"
if [ "$tmp_after" -le "$tmp_before" ]; then
  pass=$((pass + 1))
else
  echo "FAIL: successful main() run leaked a temp file (before=$tmp_before after=$tmp_after)" >&2
  fail=$((fail + 1))
fi

# 用例 B：错误路径必须 exit 非 0（仍是既有契约），且同样清理临时文件。
tmp_before="$(count_tmp_rb)"
st=0
run_stubbed_main error >/dev/null 2>&1 || st=$?
if [ "$st" -ne 0 ]; then
  pass=$((pass + 1))
else
  echo "FAIL: error-path main() run exited 0 (expected non-zero when SHA is missing)" >&2
  fail=$((fail + 1))
fi
tmp_after="$(count_tmp_rb)"
if [ "$tmp_after" -le "$tmp_before" ]; then
  pass=$((pass + 1))
else
  echo "FAIL: error-path main() run leaked a temp file (before=$tmp_before after=$tmp_after)" >&2
  fail=$((fail + 1))
fi

echo "homebrew-formula-check: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
