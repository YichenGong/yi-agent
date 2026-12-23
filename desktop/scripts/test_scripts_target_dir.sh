#!/usr/bin/env bash
# 自测 desktop/scripts 下的脚本不得硬编码 target 目录。
#
# 背景：v0.1.10（run 39633766015）在 `Build macOS desktop app for npm`
# 编译成功（1m05s）之后失败于
#   cp: .../yi-agent-rs/target/release/yi-agent: No such file or directory
# workflow 为复用缓存把 CARGO_TARGET_DIR 指到 $HOME/cargo-target/github，
# 而 build-sidecar.sh 写死 $ROOT/yi-agent-rs/target。同一个洞在
# package-npm-app.sh 的 APP_SRC 上也存在（tauri 产物同样跟着
# CARGO_TARGET_DIR 走），只是没被这次失败暴露出来。
#
# 这类失败最难查：编译全绿、报错却长得像「文件丢了」。所以钉死这条
# 不变量：脚本里凡是拼 target 路径的，必须经 CARGO_TARGET_DIR 或
# cargo metadata 解析。
#
# 2026-12 起 sidecar 构建实现迁到跨平台的 build-sidecar.mjs（Node 22），
# build-sidecar.sh 只做兼容转发。断言随之覆盖新排布，并扫描 *.mjs。
set -uo pipefail

SCRIPTS_DIR="$(cd "$(dirname "$0")" && pwd)"
pass=0
failn=0
ok() { echo "ok   - $1"; pass=$((pass + 1)); }
bad() { echo "FAIL - $1"; failn=$((failn + 1)); }

# 只看非注释行：注释里解释历史写法时会引用旧路径，那不是配置。
scan() {
  local file="$1"
  grep -vE '^[[:space:]]*(#|//)' "$SCRIPTS_DIR/$file" 2>/dev/null
}

# 1) build-sidecar.mjs 必须用 cargo metadata 或 CARGO_TARGET_DIR 解析路径。
if scan build-sidecar.mjs | grep -qE 'cargo metadata|CARGO_TARGET_DIR|target_directory'; then
  ok "build-sidecar.mjs resolves the target dir dynamically"
else
  bad "build-sidecar.mjs must resolve target dir via cargo metadata or CARGO_TARGET_DIR"
fi

# 1b) build-sidecar.sh 是兼容包装器，必须转发到 build-sidecar.mjs。
if scan build-sidecar.sh | grep -qE 'build-sidecar\.mjs'; then
  ok "build-sidecar.sh forwards to build-sidecar.mjs"
else
  bad "build-sidecar.sh must forward to build-sidecar.mjs"
fi

# 2) package-npm-app.sh 同上。
if scan package-npm-app.sh | grep -qE 'cargo metadata|CARGO_TARGET_DIR'; then
  ok "package-npm-app.sh resolves the target dir dynamically"
else
  bad "package-npm-app.sh must resolve the target dir dynamically"
fi

# 3) 任何脚本（*.sh / *.mjs）都不得把 target 路径写死成字面量。
hardcoded=""
while IFS= read -r f; do
  case "$(basename "$f")" in
    test_scripts_target_dir.sh) continue ;;  # 本文件自身含有这些字面量
  esac
  if grep -vE '^[[:space:]]*(#|//)' "$f" \
      | grep -qE "[\"'\`][^\"'\`]*yi-agent-rs/target/(debug|release)|src-tauri/target/release"; then
    hardcoded="$hardcoded
       $(basename "$f") hardcodes a target path"
  fi
done < <(find "$SCRIPTS_DIR" -type f \( -name '*.sh' -o -name '*.mjs' \) | sort)
if [ -z "$hardcoded" ]; then
  ok "no script hardcodes a target directory"
else
  bad "scripts must not hardcode target paths (use CARGO_TARGET_DIR / cargo metadata)"
  printf '%s\n' "$hardcoded"
fi

# 4) 兜底逻辑必须在：解析失败时退回默认路径，而不是得到空串拼出 "/release/..."。
if scan build-sidecar.mjs | grep -qE 'targetDir.*target|TARGET_DIR=.*target'; then
  ok "build-sidecar.mjs falls back to the default target dir"
else
  bad "build-sidecar.mjs must fall back when cargo metadata yields nothing"
fi

# 5) sidecar 不应重复内嵌前端：Desktop .app 已通过 Tauri frontendDist 打包一份。
if scan build-sidecar.mjs | grep -qE -- '--no-default-features'; then
  ok "build-sidecar.mjs disables embed-web-ui via --no-default-features"
else
  bad "build-sidecar.mjs must pass --no-default-features so .app does not bundle frontend twice"
fi

echo
if [ "$failn" -eq 0 ]; then
  echo "$pass passed"
  exit 0
fi
echo "$pass passed, $failn failed"
exit 1
