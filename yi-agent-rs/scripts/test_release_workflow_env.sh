#!/usr/bin/env bash
# 自测 .github/workflows/release.yml 的环境不变量。
#
# 背景：v0.1.4 起每次 tag 触发的 GitHub Release 都在
# `Build & package all platforms` 这一步 **1~3 秒** 内失败（云端可查到的
# run 39238815577 / 38434825794 / 38430215902 / 38424746408 / 38064651580
# 全部是同一个 step 失败，且后续 Upload/npm/Homebrew 全部 skipped）。
# v0.1.3 用同样的 justfile 是成功的，差别在 runner 侧的环境：
#
#   1. workflow 把 PATH 与 CARGO_TARGET_DIR 硬编码成
#      `/Users/agenticlabs/...`。cargo 在创建 target 目录失败时会在
#      **0.2 秒**内直接退出（实测：`error: failed to create directory
#      /Users/agenticlabs/cargo-target: Permission denied`），与 CI 观测到的
#      1~3 秒耗时就完全吻合。只要 runner 的登录用户不是 agenticlabs，
#      整条 release 就必然在第一步构建时秒挂。仓库历史里 GitLab 侧的
#      提交直接写过「runner 用户可能是 agenticlabs 或 gongyichen」，
#      所以这个假设有实际依据，不是猜测。
#   2. workflow 只 `rustup default stable`，从不 `rustup update stable`。
#      `default` 只切换别名，不会升级已安装的工具链；而 GitLab 的 ci-push
#      是带 `rustup update stable` 的。0.1.4 引入的依赖把构建图的最高 MSRV
#      抬到了 1.88（time/zip/rmcp/lopdf），0.1.7 又抬到 1.89（aes 0.9.3）。
#
#   3. （真机复现后补充）PATH 顺序让 Homebrew 的 rust 抢占了 rustup 的 rust。
#      runner 上 /opt/homebrew/bin/cargo 指向 Cellar/rust/1.98.1，而
#      GITHUB_PATH 是「后写的在前」：workflow 先写 $HOME/.cargo/bin、
#      再写 /opt/homebrew/bin，结果 brew 排在前面。brew 的 cargo 看不见
#      rustup 装在 ~/.rustup/toolchains 下的跨平台 std，交叉编译立刻报
#      `error[E0463]: can't find crate for 'core'`——实测 0.5~3 秒失败，
#      与 CI 观测耗时完全吻合。同一台机器把 $HOME/.cargo/bin 提到最前，
#      同一 target 1m05s 构建成功。
#   4. （真机复现后补充）launchd 的 maxfiles 是 256。14 核并行链接
#      x86_64-unknown-linux-gnu 时撞上
#      `ProcessFdQuotaExceeded`。抬到 65536 后 1m06s 成功。
#
# 这个脚本是静态门禁：把这几条不变量钉死，避免再次「本地能编、CI 秒挂」。
set -uo pipefail

WORKFLOW="$(cd "$(dirname "$0")/../.." && pwd)/.github/workflows/release.yml"

pass=0
failn=0
ok() { echo "ok   - $1"; pass=$((pass + 1)); }
bad() { echo "FAIL - $1"; failn=$((failn + 1)); }

if [ ! -f "$WORKFLOW" ]; then
  echo "FAIL - workflow not found: $WORKFLOW"
  exit 1
fi

# 只保留非注释行。注释里解释历史写法时会出现 /Users/... 之类的字样，
# 那不是配置，不该判红。
config="$(grep -vE '^[[:space:]]*#' "$WORKFLOW")"

# 1) 配置里不得出现写死的家目录（/Users/<someone> 或 /home/<someone>）。
#    这类路径只在作者本机成立，runner 换用户就直接不可写。
if printf '%s\n' "$config" | grep -qE '/Users/[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+'; then
  bad "workflow must not hardcode a user home directory"
  printf '%s\n' "$config" | grep -nE '/Users/[A-Za-z0-9._-]+|/home/[A-Za-z0-9._-]+' | sed 's/^/       /'
else
  ok "workflow has no hardcoded user home directory"
fi

# 2) CARGO_TARGET_DIR 必须由 $HOME 推导。写死绝对路径会让 runner 换用户后
#    无法创建 target 目录，cargo 会立刻失败。
if printf '%s\n' "$config" | grep -qE 'CARGO_TARGET_DIR[=:][[:space:]]*"?\$?\{?HOME\}?/'; then
  ok "CARGO_TARGET_DIR is derived from \$HOME"
else
  bad "CARGO_TARGET_DIR must be derived from \$HOME (e.g. \$HOME/cargo-target/github)"
  printf '%s\n' "$config" | grep -n 'CARGO_TARGET_DIR' | sed 's/^/       /'
fi

# 3) PATH 必须包含 $HOME 下的工具目录（写进 GITHUB_PATH 也算），
#    否则自安装的 cargo / just 找不到。
if printf '%s\n' "$config" | grep -qE '\$HOME/\.cargo/bin|\$\{HOME\}/\.cargo/bin' &&
   printf '%s\n' "$config" | grep -qE '\$HOME/\.local/bin|\$\{HOME\}/\.local/bin'; then
  ok "PATH includes \$HOME/.cargo/bin and \$HOME/.local/bin"
else
  bad "PATH must include \$HOME/.cargo/bin and \$HOME/.local/bin"
fi

# 4) 工具链必须升级而不仅是切换别名。`rustup default stable` 不会拉新版本，
#    依赖 MSRV 一旦超过 runner 上已装的 stable，构造期的解析就会失败。
if printf '%s\n' "$config" | grep -qE '^[[:space:]]*rustup update stable'; then
  ok "workflow runs 'rustup update stable'"
else
  bad "workflow must run 'rustup update stable' (default alone never upgrades)"
fi

# 5) GITHUB_PATH 的写入顺序：/opt/homebrew/bin 必须先于 $HOME/.cargo/bin。
#    GITHUB_PATH 是后写优先，所以「先 brew 后 cargo」最终让 rustup 胜出。
#    顺序反了会让 Homebrew 的 rust 抢到 cargo，交叉编译以 E0463 秒挂。
brew_line="$(printf '%s\n' "$config" | grep -n 'GITHUB_PATH' | grep -F '/opt/homebrew/bin' | head -1 | cut -d: -f1)"
cargo_line="$(printf '%s\n' "$config" | grep -n 'GITHUB_PATH' | grep -F 'HOME/.cargo/bin' | head -1 | cut -d: -f1)"
if [ -n "$brew_line" ] && [ -n "$cargo_line" ] && [ "$brew_line" -lt "$cargo_line" ]; then
  ok "GITHUB_PATH adds /opt/homebrew/bin before \$HOME/.cargo/bin (rustup wins)"
else
  bad "GITHUB_PATH must add /opt/homebrew/bin BEFORE \$HOME/.cargo/bin (lines: brew=${brew_line:-none} cargo=${cargo_line:-none})"
fi

# 6) 构建步骤必须显式装好构建环境（重排 PATH、抬高 fd 上限）。
if printf '%s\n' "$config" | grep -qF 'source scripts/setup-build-env.sh'; then
  ok "build step sources scripts/setup-build-env.sh"
else
  bad "build step must source scripts/setup-build-env.sh before building"
fi

# 7) 环境脚本本身必须存在，并且真的处理了 fd 上限。
ENV_SCRIPT="$(cd "$(dirname "$0")" && pwd)/setup-build-env.sh"
if [ -f "$ENV_SCRIPT" ]; then
  ok "scripts/setup-build-env.sh exists"
  if grep -q 'ulimit -n 65536' "$ENV_SCRIPT"; then
    ok "setup-build-env.sh raises the file descriptor limit"
  else
    bad "setup-build-env.sh must raise the fd limit (launchd defaults to 256)"
  fi
  if grep -q 'shadowing rustup' "$ENV_SCRIPT"; then
    ok "setup-build-env.sh rejects Homebrew's Rust shadowing rustup"
  else
    bad "setup-build-env.sh must reject Homebrew's cargo shadowing rustup"
  fi
else
  bad "scripts/setup-build-env.sh is missing"
fi

# 8) 目标平台必须装齐三平台，否则 package-all 里会缺产物。
for target in x86_64-apple-darwin aarch64-apple-darwin x86_64-unknown-linux-gnu; do
  if printf '%s\n' "$config" | grep -qF "$target"; then
    ok "workflow covers target $target"
  else
    bad "workflow is missing target $target"
  fi
done

# 9) 调用 `just` 的 step 必须有 working-directory 指向 yi-agent-rs。
#    justfile 在 yi-agent-rs/ 下，仓库根没有。漏掉 working-directory 时
#    just 会在 **0.03 秒**内以「no justfile found」退 1（v0.1.9 实测），
#    看起来像环境问题，实际只是少了一行。这里逐个 step 检查。
missing_wd=""
cur_step=""
while IFS= read -r line; do
  case "$line" in
    *"- name:"*)
      cur_step="${line#*- name: }"
      ;;
    *"working-directory: yi-agent-rs"*)
      cur_step=""
      ;;
    *"just "*)
      # 只认「just <recipe>」形式的调用；`just --version` / `command -v just`
      # 不读 justfile，不该要求 working-directory。
      if printf '%s\n' "$line" | grep -qE '^[[:space:]]*just [a-zA-Z]'; then
        if [ -n "$cur_step" ]; then
          missing_wd="$missing_wd
       step '$cur_step' calls just without working-directory: yi-agent-rs"
        fi
      fi
      ;;
  esac
done <<EOF
$(printf '%s\n' "$config")
EOF
if [ -z "$missing_wd" ]; then
  ok "every step invoking 'just' sets working-directory: yi-agent-rs"
else
  bad "steps invoking 'just' must set working-directory: yi-agent-rs"
  printf '%s\n' "$missing_wd"
fi

# 10) npm 子包产物校验必须能真的读到 workspace 的 Cargo.toml。
#     从 yi-agent-rs/yi-agent-cli/platforms/darwin-arm64 出发，
#     ../../ 只到 yi-agent-cli/（那里没有 Cargo.toml），必须用 ../../../
#     ——否则版本不一致时门禁静默失效。
VERIFY_DEPTH="$(printf '%s\n' "$config" | grep -c '\.\./\.\./\.\./Cargo\.toml')"
if [ "$VERIFY_DEPTH" -ge 1 ]; then
  ok "desktop verification reads Cargo.toml at the correct depth (../../../)"
else
  bad "desktop verification must use ../../../Cargo.toml (../../ lands in yi-agent-cli/)"
fi

# 11) job 级 env 必须把代理置空。mini 的 runner 守护进程带着公司代理
#     http://10.9.0.31:8838，它对所有请求返回 403（实测：经它访问
#     uploads.github.com 得 000，直连得 302）。v0.1.19 因此在上传 Release
#     资产那一步失败，报 "The proxy tunnel request to proxy
#     'http://10.9.0.31:8838/' failed with status code '403'"，npm 与
#     Homebrew 随之 skipped。守护进程的 plist 在 /Library/LaunchDaemons 下、
#     改它要 root，仓库只能在自己的 workflow 里覆盖，所以这条不变量必须钉死。
#
#     只允许小写两把，且**禁止**再出现大写 HTTP_PROXY/HTTPS_PROXY：
#     大小写同名键共存会让 GitHub 把整个 workflow 判成无效，症状是 run 名
#     退化成 `.github/workflows/release.yml`、jobs 列表 total_count=0，
#     连 runner 都派不出去（v0.1.19 的 17a397e0 实测）。
PROXY_CLEARED="$(printf '%s\n' "$config" \
  | grep -cE '^[[:space:]]+(http_proxy|https_proxy):[[:space:]]*(""|'"''"')' )"
if [ "$PROXY_CLEARED" -eq 2 ]; then
  ok "job env clears http_proxy/https_proxy so asset upload bypasses the dead corporate proxy"
else
  bad "job env must clear exactly http_proxy and https_proxy (found $PROXY_CLEARED of 2)"
fi

# 11a) 大写形式不得出现。大小写重复键会让 GitHub 判 workflow 无效（0 jobs）。
PROXY_UPPER="$(printf '%s\n' "$config" \
  | grep -cE '^[[:space:]]+(HTTP_PROXY|HTTPS_PROXY):' )"
if [ "$PROXY_UPPER" -eq 0 ]; then
  ok "job env has no uppercase HTTP_PROXY/HTTPS_PROXY (case-duplicate keys invalidate the workflow)"
else
  bad "job env must not define HTTP_PROXY/HTTPS_PROXY alongside http_proxy/https_proxy (GitHub rejects the workflow, 0 jobs)"
  printf '%s\n' "$config" | grep -nE '^[[:space:]]+(HTTP_PROXY|HTTPS_PROXY):' | sed 's/^/       /'
fi

# 12) 重新引入任何指向该代理的 URL 都该被看见。
if printf '%s\n' "$config" | grep -q '10\.9\.0\.31:8838'; then
  bad "release.yml must not point at the dead corporate proxy 10.9.0.31:8838"
else
  ok "release.yml contains no reference to the dead corporate proxy"
fi

# 13) job 级 env 的空代理**不覆盖** actions/checkout。checkout 是 Node 动作，
#     跑在独立进程里、继承 runner 守护进程的环境（带着那个已死代理）。
#     v0.1.20 因此 checkout 295 秒超时（HTTP2 framing layer / Recv failure），
#     后续步骤全 skipped。必须在 checkout 之前用 $GITHUB_ENV 把代理清掉。
#     这里按行号比顺序：清代理步骤的行号必须小于第一个 `uses: actions/checkout`。
clear_line="$(printf '%s\n' "$config" | grep -n 'Clear the dead corporate proxy for Node actions' | head -1 | cut -d: -f1)"
checkout_line="$(printf '%s\n' "$config" | grep -n 'uses: actions/checkout' | head -1 | cut -d: -f1)"
if [ -n "$clear_line" ] && [ -n "$checkout_line" ] && [ "$clear_line" -lt "$checkout_line" ]; then
  ok "a proxy-clearing step runs before actions/checkout (Node action inherits the daemon env)"
else
  bad "release.yml must clear the proxy into GITHUB_ENV before actions/checkout (found clear=$clear_line checkout=$checkout_line)"
fi

# 14) 该步骤必须真的写进 $GITHUB_ENV（而不是只 echo 到自己的 shell）。
#     判据紧贴那一行 echo：变量名要覆盖大写与小写两类代理。
CLEAR_EXPORT="$(printf '%s\n' "$config" \
  | grep -cE 'echo "[^"]*(HTTP_PROXY|HTTPS_PROXY|http_proxy|https_proxy)[^"]*"[[:space:]]*>>[[:space:]]*"\$GITHUB_ENV"')"
has_upper="$(printf '%s\n' "$config" | grep -cE 'echo "[^"]*HTTP_PROXY[^"]*"[[:space:]]*>>[[:space:]]*"\$GITHUB_ENV"')"
has_lower="$(printf '%s\n' "$config" | grep -cE 'echo "[^"]*http_proxy[^"]*"[[:space:]]*>>[[:space:]]*"\$GITHUB_ENV"')"
if [ "$CLEAR_EXPORT" -ge 1 ] && [ "$has_upper" -ge 1 ] && [ "$has_lower" -ge 1 ]; then
  ok "the pre-checkout step exports cleared proxies through GITHUB_ENV for later steps"
else
  bad "the pre-checkout step must append clears for HTTP_PROXY/HTTPS_PROXY/http_proxy/https_proxy to GITHUB_ENV (found $CLEAR_EXPORT, upper=$has_upper lower=$has_lower)"
fi

# 15) 回环变量也要盖住，防止某些客户端只认 NO_PROXY。
if printf '%s\n' "$config" | grep -qE 'echo "no_proxy=\*"[[:space:]]*>>[[:space:]]*"\$GITHUB_ENV"'; then
  ok "the pre-checkout step also sets no_proxy=* for later steps"
else
  bad "the pre-checkout step must set no_proxy=* through GITHUB_ENV"
fi

echo
if [ "$failn" -eq 0 ]; then
  echo "$pass passed"
  exit 0
fi
echo "$pass passed, $failn failed"
exit 1
