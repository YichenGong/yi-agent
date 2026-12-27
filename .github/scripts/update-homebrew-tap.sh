#!/usr/bin/env bash
set -euo pipefail

# 用法: update-homebrew-tap.sh <tag> <version>
# 示例: update-homebrew-tap.sh v0.1.0 0.1.0
#
# 本脚本被 source 时必须只定义函数、不执行任何副作用（不读 $1/$2、不要求
# TAP_REPO_TOKEN、不发网络请求），以便 `yi-agent-rs/scripts/test_homebrew_formula.sh`
# 离线断言 Formula 渲染结果。顶部 `TAG="$1"` 之类在 `set -u` 下 sourced 时
# 会直接 `$1: unbound variable` 退出，故全部搬进 main()。

# 统一的 curl 包装：强制 HTTP/1.1 + 重试。
#
# 为什么必须显式 `--http1.1`：GitHub 侧偶发 `HTTP/2 framing layer error`
# （curl 退出码 16），不是 4xx/5xx，`--retry` 默认也不重试它。v0.1.17 的
# `Update Homebrew tap` 就是这样以 exit 16 失败：npm 与 Release 资产都已发好，
# 只差这一步，整条 Release 标红。HTTP/1.1 没有分帧层，从根上避开这类错误。
#
# `--retry-all-errors` 让重试覆盖「连接已建立但传输中断」的情形，否则
# `--retry` 只重试连接阶段的失败。
gh_curl() {
  curl --http1.1 \
       --retry 5 \
       --retry-delay 2 \
       --retry-all-errors \
       "$@"
}

# 渲染 Homebrew Formula 到 stdout。纯函数：只依赖参数，无 IO、无网络。
#
# render_formula <version> <repo> <base_url> <intel_sha> <arm_sha> <linux_sha>
#
# heredoc 故意不加引号（需要展开 $version/$repo/...），因此：
#   - `$(...)` 必须写成 `\$(...)`，否则 bash 会就地执行命令替换；
#   - 反引号必须写成 `\``，否则 `` `yi-agent` `` 会被当成命令执行；
#   - `#{HOMEBREW_PREFIX}` 不含 `$`，无需转义，原样进入 .rb 交给 Homebrew 展开。
render_formula() {
  local version="$1"
  local repo="$2"
  local base_url="$3"
  local intel_sha="$4"
  local arm_sha="$5"
  local linux_sha="$6"

  cat <<EOF
class YiAgent < Formula
  desc "A coding agent CLI"
  homepage "https://github.com/$repo"
  head "https://github.com/$repo.git", branch: "main"
  license :cannot_represent
  version "$version"

  on_macos do
    on_intel do
      url "$base_url/yi-agent-x86_64-apple-darwin.tar.gz"
      sha256 "$intel_sha"
    end
    on_arm do
      url "$base_url/yi-agent-aarch64-apple-darwin.tar.gz"
      sha256 "$arm_sha"
    end
  end

  on_linux do
    url "$base_url/yi-agent-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "$linux_sha"
  end

  def install
    bin.install "yi-agent"
  end

  def caveats
    <<~EOS
      If \`yi-agent\` is not found in your shell, ensure Homebrew is in your PATH:
        eval "\$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"

      If \`brew link\` skipped linking because another \`yi-agent\` (e.g. from npm or a local build) already exists at #{HOMEBREW_PREFIX}/bin/yi-agent, switch to the Homebrew-managed binary with:
        brew link --overwrite yi-agent
    EOS
  end

  test do
    assert_match "yi-agent", shell_output("#{bin}/yi-agent --version", 0)
  end
end
EOF
}

main() {
  local tag="${1:-}"
  local version="${2:-}"
  local tap_repo="YichenGong/homebrew-yi-agent"
  local repo="YichenGong/yi-agent"

  if [ "$#" -lt 2 ] || [ -z "$tag" ] || [ -z "$version" ]; then
    echo "ERROR: 用法: $(basename "$0") <tag> <version>" >&2
    exit 1
  fi

  : "${TAP_REPO_TOKEN:?需要设置 TAP_REPO_TOKEN 环境变量}"

  # 验证参数格式
  if ! [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "ERROR: TAG 必须匹配 v0.0.0 格式,实际: $tag" >&2
    exit 1
  fi
  if ! [[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "ERROR: VERSION 必须匹配 0.0.0 格式,实际: $version" >&2
    exit 1
  fi

  # 使用 mktemp 创建临时文件,带 trap 清理。
  #
  # formula_file 刻意**不做 local**：EXIT trap 在 main() 返回之后才触发，那时
  # main() 作用域里的 local 已经销毁，`set -u` 下读它会报 "unbound variable" 并
  # 让整个进程以 1 退出——一次完全成功的发布步骤因此被误判为失败，且临时文件在
  # 成功路径上泄漏。保持为全局变量，trap 才能读到；再用 `${formula_file:-}` 兜底，
  # 确保即使赋值前就退出也不会踩 set -u。
  formula_file=$(mktemp /tmp/yi-agent.XXXXXX.rb)
  trap 'rm -f "${formula_file:-}"' EXIT

  # 从刚上传的 GitHub Release 下载 SHA256 文件
  local base_url="https://github.com/$repo/releases/download/$tag"

  echo "Fetching SHA256 files from $base_url..."
  local intel_mac_sha arm_mac_sha linux_sha
  intel_mac_sha=$(gh_curl -sfL "$base_url/yi-agent-x86_64-apple-darwin.tar.gz.sha256")
  arm_mac_sha=$(gh_curl -sfL "$base_url/yi-agent-aarch64-apple-darwin.tar.gz.sha256")
  linux_sha=$(gh_curl -sfL "$base_url/yi-agent-x86_64-unknown-linux-gnu.tar.gz.sha256")

  if [ -z "$intel_mac_sha" ] || [ -z "$arm_mac_sha" ] || [ -z "$linux_sha" ]; then
    echo "ERROR: 无法获取 SHA256,可能 Release 资产未上传完成"
    exit 1
  fi

  echo "Intel Mac SHA256: $intel_mac_sha"
  echo "ARM Mac SHA256:   $arm_mac_sha"
  echo "Linux SHA256:     $linux_sha"

  # 生成新的公式文件
  render_formula "$version" "$repo" "$base_url" "$intel_mac_sha" "$arm_mac_sha" "$linux_sha" \
    > "$formula_file"

  # Base64 编码文件内容
  local content
  content=$(base64 < "$formula_file" | tr -d '\n')

  # 获取当前文件 SHA(支持首次创建场景)
  echo "Checking for existing formula in $tap_repo..."
  local file_sha=""
  local response
  response=$(gh_curl -sfL \
    -H "Authorization: token $TAP_REPO_TOKEN" \
    -H "Accept: application/vnd.github+json" \
    "https://api.github.com/repos/$tap_repo/contents/Formula/yi-agent.rb" 2>/dev/null) || true

  if [ -n "$response" ]; then
    file_sha=$(echo "$response" | jq -r '.sha // empty')
  fi

  local payload
  if [ -n "$file_sha" ]; then
    echo "Current file SHA: $file_sha (updating existing formula)"
    payload=$(jq -n \
      --arg message "Update yi-agent to $version" \
      --arg content "$content" \
      --arg sha "$file_sha" \
      '{message: $message, content: $content, sha: $sha}')
  else
    echo "No existing formula found (creating new file for first release)"
    payload=$(jq -n \
      --arg message "Add yi-agent $version" \
      --arg content "$content" \
      '{message: $message, content: $content}')
  fi

  echo "Updating Formula/yi-agent.rb to version $version..."

  response=$(gh_curl -sfL \
    -X PUT \
    -H "Authorization: token $TAP_REPO_TOKEN" \
    -H "Accept: application/vnd.github+json" \
    "https://api.github.com/repos/$tap_repo/contents/Formula/yi-agent.rb" \
    -d "$payload")

  echo "$response" | jq -e '.content.url' > /dev/null && \
    echo "Homebrew tap updated to $version successfully." || {
      echo "ERROR: 更新失败"
      echo "$response"
      exit 1
    }
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
