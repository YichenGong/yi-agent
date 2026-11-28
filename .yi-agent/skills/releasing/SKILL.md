---
name: releasing
description: Use when bumping the version and publishing a release to GitLab and GitHub - covers the version-truth files to sync, what must be green before tagging, how to diagnose the two pipelines, and what is unrecoverable once a tag is published. Also use when a release pipeline is red and you need to decide between rerunning, fixing forward, or re-tagging.
---

# 发版

## 先记住三条不可逆边界

发版最贵的错误不是流水线红，而是**发出去的东西回不来**。

1. **tag 一旦让 npm / GitHub Release 发出产物，这个 tag 就不能移动、不能删除、不能重打。**
   `v0.1.17` 的教训是反例的反面：GitLab 侧红了，但 npm 四个包和 GitHub Release 六个资产都已成功，
   于是只能重跑那条 job，不能靠「删 tag 重推」修。判断依据永远是**产物是否已存在**，不是流水线颜色。
2. **判定产物是否存在，查官方源，不查自己机器的 `~/.npmrc`。**
   开发机的 npm 常指向 npmmirror，镜像异步同步会把「已发布」误判成「缺失」。一律显式带
   `--registry=https://registry.npmjs.org`。
3. **版本号只能前进。** 为了修 CI 而发一个只含修复的新版本，代价是又一轮完整发布（4 个 npm 包 +
   Release + Homebrew）。先确认重跑旧 tag 是否可行，再决定要不要前进一版。

## 版本真源只有一个

`yi-agent-rs/Cargo.toml` 的 `[workspace.package] version`。其余全是它的投影，改完必须同步：

```bash
# 1. 改真源
[workspace.package] version = "X.Y.Z"

# 2. iOS 三处（project.yml / Info.plist / tauri.conf.json）由脚本同步，别手改
bash desktop/scripts/sync-ios-version.sh
bash desktop/scripts/sync-ios-version.sh --check    # 必须 ok

# 3. 两个 Cargo.lock 里 19 + 2 处 workspace 成员版本
cd yi-agent-rs && cargo update --workspace --offline
cd ../desktop/src-tauri && cargo update --workspace --offline

# 4. 版本门禁（都是 `just ci` 的既有项，可单独先跑）
just ios-version-check npm-version-check tag-gate-check
```

判据：`git diff --stat` 恰好 6 个文件、27 行；`Cargo.lock` 的改动只落在 `yi-agent*` 包上，
用 `git diff Cargo.lock | grep -E "^[-+]version" | sort | uniq -c` 应只看到两个计数。

## 什么时候可以打 tag

**只有两端 `main` 上的同一提交都跑绿了**才打。顺序固定：

```bash
# 1. 合并到 main 后在合并结果上跑全量（不是 worktree 里跑过就算）
cd yi-agent-rs && just ci          # 必须见 "CI passed"

# 2. 推 main，等 GitLab ci-push 绿（这是 tag pipeline 的预演）
git push origin main && git push github main
#    看 mini 的 runner 日志确认 job-status=success
ssh agenticlabs@10.103.132.15 'tail -1 ~/gitlab-runner.err.log | sed "s/\x1b\[[0-9;]*m//g"'

# 3. 打 annotated tag 并本地校验
git tag -a vX.Y.Z -m "yi-agent X.Y.Z"
bash yi-agent-rs/scripts/check-tag-on-main.sh vX.Y.Z origin/main   # 必须 ok

# 4. 推 tag，两端各自发版
git push origin vX.Y.Z && git push github vX.Y.Z
```

第 2 步不能省：**tag pipeline 和 main push pipeline 跑的是同一套 script，差别只在环境**
（detached HEAD、`CI_COMMIT_TAG` 而非分支、`GIT_DEPTH`）。main push 绿了，tag 才有意义。

## 两端各自在做什么

| | GitHub Actions `release.yml` | GitLab `release:macos-dmg` |
|---|---|---|
| 触发 | `v*.*.*` tag | `$CI_COMMIT_TAG` |
| 产物 | 三平台 tar.gz + `.app` 进 npm + 4 个 npm 包 + GitHub Release + Homebrew tap | macOS arm64 `.dmg` 挂 GitLab Release |
| 位置 | self-hosted（同一台 mini） | mini 上 shell executor |

两头都在 macOS 上编同一份桌面 App（一个出 `.app` 进 npm，一个出 `.dmg` 挂 GitLab Release），
在 14 核机器上串行跑，这是当前流程里最明确的重复劳动。

## 红了的诊断顺序

**先分清是哪一端、哪一步，再动手。** 两端的日志位置不同：

```bash
# GitHub：runner 日志按 worker 会话分文件，找最新的
ssh agenticlabs@10.103.132.15 'ls -t ~/actions-runner/_diag/Worker_*.log | head -1'
# 步骤名靠 stepContextName 反查（__run_N 与 workflow 里第 N 个 run 步骤对应），
# 不要只 grep "error"——runner 自身往代理传日志的 403 噪音会淹掉真正的失败。

# GitLab：runner 日志只有任务级状态，不存 trace。
ssh agenticlabs@10.103.132.15 'grep -a "<job_id>" ~/gitlab-runner.err.log | \
  sed "s/\x1b\[[0-9;]*m//g" | grep -E "job-status=(success|failed)"'
```

GitLab 要拿到具体失败点，唯一可靠办法是**让 job 把日志写进 `$HOME/ci-log/$CI_JOB_ID/`**：

```yaml
- mkdir -p "$HOME/ci-log/$CI_JOB_ID"
- set -o pipefail; just ci 2>&1 | tee "$HOME/ci-log/$CI_JOB_ID/1-justci.log"
```

用临时分支触发（不要用临时 tag，tag 会连带触发 dmg 发布；若必须用 tag，把 tag 名做成
`diag-*` 并在 dmg 的 rules 里排除）。诊断完把这段改动 revert 掉，别留在 main。

## 两类反复出现的失败

### 1. 负载敏感测试：全量并跑时超时

症状：**同一提交在 main push 绿、tag push 红**，失败的是 fork 子进程等就绪的那类测试，
耗时刚好等于测试自己的预算（5s / 90s 整），而同一时刻不相干的测试被拖慢几十倍，
单跑只要几秒。

判据：单跑该测试必绿；失败日志里别的测试耗时暴涨（正常 <1s 涨到 20~35s），说明机器被压满、
子进程排不到 CPU。**不是被测逻辑错。**

处理：进 `.config/nextest.toml` 的 `spawn-heavy` 组（`max-threads = 1`）串行；若组内串行仍不够
（组外几千条测试仍在抢 CPU），再给该用例单独的更大预算，并同步抬高它的 `slow-timeout`——
否则 nextest 会先在 180s 杀掉它，失败信息从断言变成「被终止」。

**必须验证断言强度没被削弱**：用变异测试（撤掉被测逻辑，确认仍在该预算下失败）。

### 2. 发布脚本的 curl 竞态与协议错误

- **注册表核对要轮询**：发布命令返回 0 只代表注册表**接受**了上传，包要几分钟才可见
  （实测 4 个包陆续出现，跨度约 3 分钟）。发布后立刻单次查询会把成功判成失败。
- **长连接走 HTTP/1.1**：`exit 16` 是 curl 的 HTTP/2 framing error，不是 4xx/5xx，
  `--retry` 默认也不重试它。发布脚本里的 curl 统一用 `--http1.1 --retry 5 --retry-all-errors`。
  实锤：`Update Homebrew tap` 就是这样红的——npm 和 Release 资产全都发好了，只差这一步。

## 收尾核对（每次都做，别靠流水线颜色）

把下面的 `X.Y.Z` 换成实际版本号再跑。**不要只看 GitHub workflow 的绿勾**。

```bash
# npm：四个包都得有，且 latest 指向新版本
# 必须显式 --registry：本机 ~/.npmrc 指向 npmmirror，镜像异步同步会把「已发布」
# 判成「缺失」。（实测本机 `npm config get registry` 就是 registry.npmmirror.com）
for p in yi-agent yi-agent-darwin-arm64 yi-agent-darwin-x64 yi-agent-linux-x64; do
  printf '%-28s ' "$p"
  curl -s "https://registry.npmjs.org/@yi-agent%2f$p" | python3 -c "
import json,sys; d=json.load(sys.stdin)
print('has:', 'X.Y.Z' in d['versions'], '| latest:', d['dist-tags']['latest'])"
done

# GitHub Release：资产数与 draft 状态
curl -s "https://api.github.com/repos/YichenGong/yi-agent/releases/tags/vX.Y.Z" | \
  python3 -c "import json,sys; d=json.load(sys.stdin); print(d['draft'], len(d['assets']))"

# Homebrew tap 是否真的 bump 了（workflow 里那步最容易红）
curl -s "https://raw.githubusercontent.com/YichenGong/homebrew-yi-agent/main/Formula/yi-agent.rb" | \
  grep -m1 'version "'
```

**「GitHub workflow 成功」≠「Homebrew 已更新」**：两者是不同步骤，Homebrew 在最后，最容易半途失败。

## 诊断常见误判

| 现象 | 真实原因 |
|---|---|
| 同一提交 main 绿 / tag 红 | tag pipeline 环境差异（detached HEAD、`CI_COMMIT_TAG`）或全量并跑的负载抖动，先单跑复现 |
| npm 四包「全缺失」 | 注册表传播延迟；查 `https://registry.npmjs.org` 而非本机 `~/.npmrc` |
| `exit 16` | curl HTTP/2 framing error，不是业务失败 |
| GitHub 日志里到处是 403 | runner 自己往代理传日志失败（已知问题），不影响步骤结果 |
| GitLab dmg 迟迟不跑 | 同 stage 里有个需要云端 runner 的 job 在 pending；shell executor 的 mini 领不走它 |
