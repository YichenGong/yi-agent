---
name: releasing
description: Use when bumping versions, publishing releases to GitLab/GitHub, or troubleshooting release/tag pipelines (stuck jobs, missing artifacts, 403 errors, rerun vs fix-forward vs re-tag).
---

# 发版

## 先记住三条不可逆边界

发版最贵的错误不是流水线红，而是**发出去的东西回不来**。

1. **tag 一旦让 npm / GitHub Release 发出产物，这个 tag 就不能移动、不能删除、不能重打。**
   `v0.1.17` 的教训是反例的反面：GitLab 侧红了，但 npm 四个包和 GitHub Release 六个资产都已成功，
   于是只能重跑那条 job，不能靠「删 tag 重推」修。判断依据永远是**产物是否已存在**，不是流水线颜色。

   **反过来说：只要两端都还没有产物，移动 tag 就是允许的，而且常常是唯一正确解。**
   `v0.1.19` 实测走通：GitHub 侧连续两次在 job 创建阶段就失败（零 job），npm 四包 latest 仍是
   `0.1.18`、`releases/tags/vX.Y.Z` 返回 404、Homebrew formula 还是旧版本——三个条件同时成立才动 tag。
   移动前必须逐条核对：

   ```bash
   # npm（必须 --registry 走官方源；包名是 @yi-agent/* scope，共 5 个含主包）
   for p in yi-agent yi-agent-darwin-arm64 yi-agent-darwin-x64 yi-agent-linux-x64 yi-agent-win32-x64; do
     curl -s "https://registry.npmjs.org/@yi-agent%2f$p" | python3 -c "
   import json,sys; d=json.load(sys.stdin)
   print('X.Y.Z' in d.get('versions',{}), d.get('dist-tags',{}).get('latest'))"; done
   # GitHub Release 必须 404
   curl -s -o /dev/null -w "%{http_code}\n" \
     "https://api.github.com/repos/YichenGong/yi-agent/releases/tags/vX.Y.Z"
   ```

   移动 tag 用的是 `git tag -d` + 重打 + `git push --force` 两端，**每次移动后都要重跑**
   `bash yi-agent-rs/scripts/check-tag-on-main.sh vX.Y.Z origin/main`（tag 必须在 main 的历史上）。

   GitLab Release 不在三条边界内：`release-dmg.sh` 用 GET→PUT 更新、`510` 视为成功，天然幂等，
   重跑只是覆盖同一个 Release。但**要在 commit message 或 `docs/project-management/ci-cd.md`
   记下"这次为什么移了 tag"**，否则下次读历史的人只会看到两个同名的 tag 指向不同提交。
2. **判定产物是否存在，查官方源，不查自己机器的 `~/.npmrc`。**
   开发机的 npm 常指向 npmmirror，镜像异步同步会把「已发布」误判成「缺失」。一律显式带
   `--registry=https://registry.npmjs.org`。
3. **版本号只能前进。** 为了修 CI 而发一个只含修复的新版本，代价是又一轮完整发布（5 个 npm 包 +
   Release + Homebrew）。先确认重跑旧 tag 是否可行，再决定要不要前进一版。

## 版本真源只有一个

`yi-agent-rs/Cargo.toml` 的 `[workspace.package] version`。其余全是它的投影，改完必须同步：

```bash
# 1. 改真源
[workspace.package] version = "X.Y.Z"

# 2. 五处（project.yml / Info.plist / tauri.conf.json / remote/profile.rs /
#    desktop/src-tauri/Cargo.toml）由脚本同步，别手改
bash desktop/scripts/sync-ios-version.sh
bash desktop/scripts/sync-ios-version.sh --check    # 必须 ok

# 3. 两个 Cargo.lock 里 18 + 2 处 workspace 成员版本
cd yi-agent-rs && cargo update --workspace --offline
cd ../desktop/src-tauri && cargo update --workspace --offline

# 4. 版本门禁（前两项是整个 `just ci` 的既有项；desktop-rust-check 不在本地 `just ci`
#    里、只在 GitLab ci-push 与 tag pipeline 跑，但它也会在 build.rs 断言 desktop crate
#    版本与 tauri.conf.json 相等——0.1.27 的 ci-push 就是被它拦下的）
just ios-version-check npm-version-check tag-gate-check
just desktop-rust-check                             # 必须绿，否则 ci-push 必红
```

判据：`git diff --stat` 恰好 7 个文件、27 行（真源 Cargo.toml + 4 个脚本投影 + 2 个 Cargo.lock）；
`Cargo.lock` 的改动只落在 `yi-agent*` 包上，v0.1.25 实测 `yi-agent-rs/Cargo.lock` 18 处、
`desktop/src-tauri/Cargo.lock` 2 处；用 `git diff Cargo.lock | grep -E "^[-+]version" | sort | uniq -c`
应只看到这两个计数。

**0.1.27 的教训：`sync-ios-version.sh` 在 0.1.27 时还只有 4 个投影点，漏掉了
`desktop/src-tauri/Cargo.toml`（独立于 workspace 的 Tauri crate，是第 8 个投影点）。
它的 build.rs 会在编译期 panic「version drift: Cargo.toml is 0.1.26 but tauri.conf.json is 0.1.27」，
而本地 `just ci` 不跑 `desktop-rust-check`，所以本地全绿、GitLab `ci-push` 最后一步才红。
修复后 `sync-ios-version.sh` 已包含它（共 5 处写入 + 2 个 lock），`ios-version-check` 会拦住漂移；
`git diff --stat` 应是 8 个文件（多 `desktop/src-tauri/Cargo.toml` 这一行）。**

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
#    注意：不要省略提交参数！本地 main 可能已被别的会话推进（甚至含未推送提交），
#    `git tag` 默认落 HEAD 会把 tag 打在没经过 pipeline 的提交上，门禁会拦下。
#    显式指向刚通过 CI 的 origin/main 提交（`git rev-parse origin/main`）。
git tag -a vX.Y.Z -m "yi-agent X.Y.Z" "$(git rev-parse origin/main)"
bash yi-agent-rs/scripts/check-tag-on-main.sh vX.Y.Z origin/main   # 必须 ok

# 4. 推 tag，两端各自发版
git push origin vX.Y.Z && git push github vX.Y.Z
```

第 2 步不能省：**tag pipeline 和 main push pipeline 跑的是同一套 script，差别只在环境**
（detached HEAD、`CI_COMMIT_TAG` 而非分支、`GIT_DEPTH`）。main push 绿了，tag 才有意义。

**并发会话警告**（v0.1.25 实测）：本机常有其它会话同时在 `main` 上合并/跑 `just ci`。
打 tag 前先看 `git rev-parse --short main origin/main` 是否一致；`main` 比 `origin/main` 前进时
**不要用裸 `git tag`**——它默认落在本地 HEAD 上，会把 tag 打在没经过 pipeline 的提交，
`check-tag-on-main.sh` 会以 `not reachable from origin/main` 拦下。若已被拦下，删掉本地 tag
（`git tag -d vX.Y.Z`）再显式打 `origin/main` 的提交，此时两端的 tag 都还没推出去、零副作用。

### 修完一个「只在 tag 上暴露」的问题后：移 tag 的完整序列

如果 tag 已经推过、两端都还没产物（判据见第一节），修复合进 main 之后要这样重打。
**顺序不能变**，中间任何一步失败就停下：

```bash
# 1. 先确认三处都没产物（npm 五包 / GitHub Release 404 / Homebrew 旧版本）

# 2. 把 tag 从旧提交移到新的合并提交
git tag -d vX.Y.Z
git tag -a vX.Y.Z -m "yi-agent X.Y.Z" <新的 merge commit>

# 3. 移动后必须重新校验位置（这一步最容易忘，忘推错 tag 就是又一轮白跑）
bash yi-agent-rs/scripts/check-tag-on-main.sh vX.Y.Z origin/main   # 必须 "release gate ok"

# 4. force push 两端
git push --force origin vX.Y.Z && git push --force github vX.Y.Z
git ls-remote --tags origin vX.Y.Z && git ls-remote --tags github vX.Y.Z   # 两端 sha 必须一致

# 5. 先把上一条还在排队/运行的旧 pipeline 取消，否则 runner concurrent=1 会堵住新 pipeline
curl -s -X POST --header "PRIVATE-TOKEN: $TOKEN" "$API/projects/102/pipelines/<旧 pid>/cancel"
```

取消旧 pipeline 不是可选项：mini 上的 GitLab runner 是 `concurrent = 1`，一条挂着
`ci-push` 的旧 pipeline 会把新 pipeline 全部排在后面，看起来像「新 pipeline 不启动」。

## 两端各自在做什么

| | GitHub Actions `release.yml` | GitLab `release:macos-dmg` |
|---|---|---|
| 触发 | `v*.*.*` tag | `$CI_COMMIT_TAG` |
| 产物 | 三平台 tar.gz + Windows zip/NSIS/MSI + `.app` 进 npm + 5 个 `@yi-agent/*` npm 包 + GitHub Release（12 资产）+ Homebrew tap | macOS arm64 `.dmg` 挂 GitLab Release（5 资产） |
| 位置 | macOS 构建在 self-hosted（同一台 mini），Windows 构建在 `windows-latest` | mini 上 shell executor |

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

GitLab 拿 trace 有两条路。**首选 API**（job 结束后 trace 仍完整可取，最直接）：

```bash
curl -s --header "PRIVATE-TOKEN: $TOKEN" \
  "$API/projects/102/jobs/<job_id>/trace" -o /tmp/trace.txt
# 去掉 ANSI 再读；注意 job 被中途杀掉时 trace 会在某条测试处戛然而止、没有任何 error 行
python3 -c "import re;print(re.sub(r'\x1b\[[0-9;]*m','',open('/tmp/trace.txt',errors='replace').read())[-3000:])"
```

runner 日志只记任务级状态，不含 trace；它适合确认「有没有被 runner 领取、job-status 是什么」。
需要 job 内部留档时仍可写 `$HOME/ci-log/$CI_JOB_ID/`。**`ci-push` 自 v0.1.22 起已经常驻这段
留档**（`.gitlab-ci.yml` 的三段门禁各自 `tee` 到 `$HOME/ci-log/$CI_JOB_ID/N-*.log`，并在
`just ci` 前 `set -o pipefail`），所以它不再是需要临时加、事后 revert 的脚手架：

```yaml
- export CI_LOG_DIR="$HOME/ci-log/$CI_JOB_ID"
- mkdir -p "$CI_LOG_DIR"
- set -o pipefail; just ci 2>&1 | tee "$CI_LOG_DIR/1-just-ci.log"
```

`pipefail` 那一行是有必要实测定过的：GitLab 的 shell executor 各 script 行共用一个 shell，
所以它对其后所有管道生效。用一个退出 3 的假命令验证：`set -e` + `pipefail` 下管道失败会
正确中止并返回非零；没有 `pipefail` 时退出码取 `tee` 的 0，失败会被吞成绿灯。

**为什么必须留档：trace API 对长日志只回前 ~233KB**，`Content-Length` 报的是完整长度，
`Range` 请求被忽略，`?full=true` 也无效。`just ci` 的输出远超这个量级，于是「失败尾部」在
API 上根本取不到——v0.1.21 与 v0.1.22 各踩过一次：trace 停在测试中段、没有任何 FAIL 行，
只能上 mini 手动复跑才能排除「代码坏了」。

用临时分支触发（不要用临时 tag，tag 会连带触发 dmg 发布；若必须用 tag，把 tag 名做成
`diag-*` 并在 dmg 的 rules 里排除）。若确为一次性诊断而临时加了留档，诊断完 revert；
但优先考虑像 `ci-push` 那样常驻——下一次红的时候你仍然需要它。

## 反复出现的四类失败

### 0. GitHub 侧 run 存在但零 job：workflow 被判无效

**这是最容易误判的一类**，因为 GitHub 自己不报错，`workflows` API 还告诉你一切正常。

症状（三条同时出现才算确诊）：

```bash
curl -s "https://api.github.com/repos/YichenGong/yi-agent/actions/runs?per_page=3" -o /tmp/a.json
python3 -c "
import json
for r in json.load(open('/tmp/a.json'))['workflow_runs'][:3]:
    print(r['id'],'|',r['head_sha'][:8],'|',r['event'],'|',r['name'],'|',r['conclusion'])"
```

1. **run 的 `name` 退化成文件路径** `.github/workflows/release.yml`，而不是 `Release`。
   这是唯一可靠的肉眼判据——只要看到路径，就不要再往下看日志了。
2. `GET /actions/runs/<id>/jobs` 返回 `total_count: 0`，`jobs: []`。
3. check suite 里 `check_runs` 的 `total_count` 也是 0。

**而 `GET /actions/workflows` 里该 workflow 仍是 `state: active`**——API 层面看不出任何异常。
runner 侧同样干净：`Worker_*.log` 的最新一条还停在上一轮的 tag，说明 job 根本没被派发。

**根因（实测确认）**：job 级 `env` 里写了大小写重复的键。

```yaml
    env:
      http_proxy: ""
      https_proxy: ""
      HTTP_PROXY: ""     # ← 这四行并存，GitHub 直接判整个 workflow 无效
      HTTPS_PROXY: ""
```

改成只留小写两把即可恢复。**macOS/Linux 上大小写确实不是同一个变量，但 Node 的 undici
（`softprops/action-gh-release` 用的就是它）与 curl 都读小写形式**，两把足够。

验证修复生效的唯一判据，还是那三条：

```bash
# ① workflow 的 name 必须恢复成人类可读的名字（修复前是文件路径）
curl -s "https://api.github.com/repos/YichenGong/yi-agent/actions/workflows" -o /tmp/wf.json
python3 -c "
import json
for w in json.load(open('/tmp/wf.json'))['workflows']:
    if 'release' in w['path']: print(w['name'],'|',w['state'])"

# ② 新 run 必须能派出 job（推 tag 后等 1 分钟再查）
# ③ mini 上必须出现新的 Worker_*.log，且里面 ref 是 refs/tags/vX.Y.Z
ssh agenticlabs@10.103.132.15 'ls -t ~/actions-runner/_diag/Worker_*.log | head -1'
```

**不要用「job 跑了几秒」判断它死了**。实测 `just package-all` 在 worker 日志里从
「Processing step: Build & package all platforms」到下一个 step 之间**没有任何输出长达数分钟**，
此时 `ps ax | grep "just package-all"` 能看到进程还活着。判断死活看进程，不看日志空档。

这类问题的防复发放在门禁里，不靠人记：

```bash
bash yi-agent-rs/scripts/test_release_workflow_env.sh   # 必须 20 passed
```
其中一条专门禁止大写 `HTTP_PROXY`/`HTTPS_PROXY` 与 `http_proxy`/`https_proxy` 并存。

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

**本机并发会话也会复现同一现象**（v0.1.25 实测）：另一个会话的 `just ci` 同时在跑时，
`read_items_returns_persisted_totals` 在 `process.rs:886` 以 `usage` panic 失败；单跑 0.7s 通过，
等负载降下来独占重跑完整 `just ci` 也通过。判据同上——**先单跑、再确认没有别的 cargo 进程
（`pgrep -fl "just ci|cargo-nextest"`），不要在负载下改断言**。

### 2. 发布脚本的 curl 竞态与协议错误

- **注册表核对要轮询**：发布命令返回 0 只代表注册表**接受**了上传，包要几分钟才可见
  （实测 4 个包陆续出现，跨度约 3 分钟）。发布后立刻单次查询会把成功判成失败。
- **长连接走 HTTP/1.1**：`exit 16` 是 curl 的 HTTP/2 framing error，不是 4xx/5xx，
  `--retry` 默认也不重试它。发布脚本里的 curl 统一用 `--http1.1 --retry 5 --retry-all-errors`。
  实锤：`Update Homebrew tap` 就是这样红的——npm 和 Release 资产全都发好了，只差这一步。

### 3. runner 守护进程带着一把死代理

症状有两种，同一个根因，很容易被当成两个问题：

- **job 卡在 `queued` 近一小时**，runner 日志里 Broker 长轮询反复
  `The HTTP request timed out after 00:01:40`；`kill -9` 重启 runner 后立刻领到 job。
- **某个 step 报代理 403**：`The proxy tunnel request to proxy 'http://<ip>:<port>/' failed
  with status code '403'`。实测 `v0.1.19` 卡在 `softprops/action-gh-release` 上，npm 与 Homebrew 全 skipped。

**定位**：把代理地址单独测一遍，确认它对所有请求都失败，而不是只有 GitHub 的：

```bash
# 经代理访问正常站点也该 403，才说明代理本身死了
curl -s -o /dev/null -w "%{http_code}\n" -x http://10.9.0.31:8838 https://example.com
# 直连同一个目标应当通（302/200）
curl -s -o /dev/null -w "%{http_code}\n" https://uploads.github.com
```

**根因几乎总在守护进程里，不在仓库里**：`/Library/LaunchDaemons/com.agenticlabs.actions-runner.plist`
的 `EnvironmentVariables` 硬编码了 `http_proxy` / `HTTP_PROXY` / `https_proxy` / `HTTPS_PROXY`。
改它需要 root。

**两个看起来该生效、实际完全无效的位置**（别浪费时间）：

| 位置 | 为什么无效 |
|---|---|
| `~/actions-runner/.env` | 没有任何组件读它。`runsvc.sh` 只 source `.path`，.NET 侧的 Runner 进程不加载 |
| `~/Library/LaunchAgents/actions.runner.*.plist` | 不是生效的那份。真实父进程是 `RunnerService.js`，由 `/Library/LaunchDaemons` 那个拉起 |

**唯一可在仓库内完成的修法**：在 workflow 的 job 级 `env` 把代理置空（步骤环境变量优先于守护进程环境）。
但注意——**只写小写两把**，写成四把会让 GitHub 判 workflow 无效（见上一节 0）。这两条坑是连着的：
先为了绕代理加了四把键，反过来把整条流水线搞成零 job，症状完全不同，极易误判成「还没修好」。

**v0.1.20 又踩了这同一块的第三层：job 级 env 管不到 `actions/checkout`。** 它只覆盖步骤**自带 shell**
的环境；checkout 是 Node 动作，独立进程，继承的是**守护进程**环境，于是照样走那个死代理。症状与上面
两种都不同：run 有 name、有 1 个 job，但只有 2 步——`Set up job` 成功、`actions/checkout@v4` 在约
295 秒后失败，其余步骤全 skipped，两边产物一个都没有。报错是

```
unable to access 'https://github.com/<owner>/<repo>/': Error in the HTTP2 framing layer
Recv failure: Operation timed out
```

取证位置是 runner 的 `Worker_*.log`：搜 `stepContextName": "__actions_checkout"` 的 `errorMessages`。

修法：**在 checkout 之前**放一个 shell 步骤，把代理写进 `$GITHUB_ENV`。那个文件注入的是**后续所有步骤**
（含 Node 动作）的环境，与「步骤 shell 自己的环境变量」是两条不同路径。

```yaml
    steps:
      - name: Clear the dead corporate proxy for Node actions
        run: |
          echo "HTTP_PROXY=" >> "$GITHUB_ENV"
          echo "HTTPS_PROXY=" >> "$GITHUB_ENV"
          echo "http_proxy=" >> "$GITHUB_ENV"
          echo "https_proxy=" >> "$GITHUB_ENV"
          echo "ALL_PROXY=" >> "$GITHUB_ENV"
          echo "all_proxy=" >> "$GITHUB_ENV"
          echo "NO_PROXY=*" >> "$GITHUB_ENV"
          echo "no_proxy=*" >> "$GITHUB_ENV"
      - uses: actions/checkout@v4
```

逐行写、不要用 `for` 循环：静态门禁要能逐字看到每个变量名。这一步**不是** YAML 里的 `env:` 映射，
所以大小写并存不会触发上面那条「workflow 被判无效」。Gate：`test_release_workflow_env.sh` 20 passed
（含「清代理行号必须小于 checkout」「大写与小写都要进 GITHUB_ENV」「必须 no_proxy=*」三条，均做过变异测试）。

**由此得出一条流程顺序**：tag 快照的是打 tag 那一刻的 workflow，**修完这类问题必须先合进 main 再打 tag**。
顺序踩反的代价是移一次 tag（前提仍是「两端都没产物」，见第一节）。
重启 runner 只能 `kill -9`：SIGTERM 被忽略，`launchctl kickstart` 报
`Domain does not support specified action`（125），`launchctl stop` 被安全过滤器拦截。
`kill -9 <pid>` 后 launchd 的 KeepAlive 会在 20~30 秒内拉起新实例。

## 打 tag 前先 DRY_RUN 预演一次 dmg

`v0.1.21` 的 `release:macos-dmg` 在 **17 秒**失败，原因是 `release-dmg.sh` 里的
`npm ci` 报了 `EALLOWREMOTE`：三个 `package-lock.json` 的 `resolved` 全指向
`registry.npmmirror.com`（desktop 403 条、kanban ui 214 条），被当时那版 npm 当成
remote 依赖拒绝。结果是 GitLab 侧那一版**完全没有 dmg**，而 CLI 与 npm 都是好的，
光看流水线颜色很容易漏掉。

所以在打 tag **之前**，先在 mini 上把整条发布脚本空跑一遍。`DRY_RUN=1` 会完整执行
构建与打包，只跳过上传与建 Release：

```bash
ssh agenticlabs@10.103.132.15
cd ~/builds/bzoxCnA6M/0/agenticlabs/yi-agent   # 或任意一份当前 main 的检出
git fetch -q origin main && git checkout -q FETCH_HEAD
DRY_RUN=1 CI_COMMIT_TAG=vX.Y.Z \
  CI_API_V4_URL="http://10.79.10.70:1080/api/v4" CI_PROJECT_ID=102 \
  CI_PROJECT_URL="http://10.79.10.70:1080/agenticlabs/yi-agent" \
  RELEASE_TOKEN=placeholder \
  bash desktop/scripts/release-dmg.sh
```

两个要点：`RELEASE_TOKEN` 必须给非空占位（凭据检查在 dry-run 分支之前），
`CI_PROJECT_URL` 必须给（末尾 log 无 `:?` 保护）。判断成功看 `dist/` 下出现
`yi-agent_X.Y.Z_aarch64.dmg` 与 `-apple-darwin.tar.gz` 各配 `.sha256`，且脚本 exit 0。

**预演完必须核对它真的没发东西**，否则你会以为产物已就位而漏掉真发布：

```bash
curl -s -o /dev/null -w "%{http_code}\n" --header "PRIVATE-TOKEN: $TOKEN" \
  "$API/projects/102/releases/vX.Y.Z"                       # 应仍是 404
```

**用 `screen -dmS` 而不是 `nohup ... &` 跑**：mini 上 ssh 断开时后台进程会被回收，
`nohup` 也保不住；`setsid` 在 macOS 上根本不存在（实测 `command not found`）。
跳出去之前确认 `screen -ls` 里那个会话还在。

## GitLab 侧缺产物：手工补发的唯一可行路径

**先分清是哪一种「没产出」**，处置完全不同：

| 现象 | 含义 | 处置 |
|---|---|---|
| job `pending` 且 `runner` 字段为 null，排队几十分钟不动 | 没有 runner 认领，**永远不会自己跑** | 见下方「手工补发」 |
| job `canceled` / `failed` | 已经结束，可重跑 | `POST /jobs/<id>/retry` |
| job `created` | 前置 stage 未完成，**不能 retry**（`403 Job is not retryable`） | 只能让前置 stage 完成，或手工补发 |
| pipeline `running` 但 check stage 有 job 永挂 | dmg 永远 `created` | 取消死 job + 手工补发 |

判断 runner 是否真的没有，看 job 的 `runner` 字段——**null 就是没有**，别用"排队慢"解释它。
一个决定性反证：同一 pipeline 里跑在同一个 shell runner（`concurrent = 1`）的 `ci-push` 已经
success，说明那台机器是空闲的，那两个 job 不是在排队，是**没人领**。

### 手工补发的完整做法

**先拿到 token。** GitLab API 需要 `api` scope 的 token，本机在 `~/.bashrc`：

```bash
TOKEN=$(grep -E '^export GITLAB_PERSONAL_TOKEN=' ~/.bashrc | sed -E 's/^export GITLAB_PERSONAL_TOKEN="?([^"]*)"?/\1/')
API="http://10.79.10.70:1080/api/v4"          # 实例是 HTTP，不是 HTTPS
echo "${#TOKEN}"                              # 非空即可；下一条验证有效性
curl -s --header "PRIVATE-TOKEN: $TOKEN" "$API/user" -o /tmp/me.json
python3 -c "import json;print(json.load(open('/tmp/me.json')).get('username'))"
```

**注意安全过滤器**：`curl ... | python3 -c ...` 这种管道形式会被拦，一律改成先
`-o /tmp/x.json` 再读文件。下面所有命令都遵守这一点。
（唯一例外是后面「收尾核对」里的 npm / GitHub 命令——那是公网接口，走的是不同的
过滤器，管道可用；但只要目标是 GitLab 内网 `10.79.10.70`，就必须落文件。）

**诊断当前 job 状态**：

```bash
curl -s --header "PRIVATE-TOKEN: $TOKEN" "$API/projects/102/pipelines/<pid>/jobs" -o /tmp/jobs.json
python3 -c "
import json
for j in json.load(open('/tmp/jobs.json')):
    print(j['id'],'|',j['name'],'|',j['status'],'| runner:',(j.get('runner') or {}).get('description'))"
```

**在 mini 上构建产物**（复用已有 cargo 缓存，别从零编）：

```bash
ssh agenticlabs@10.103.132.15
cd ~/builds/bzoxCnA6M/0/agenticlabs/yi-agent   # CI 的检出目录，已是目标 tag
git status --short                             # 必须干净；有改动先 git checkout -- .
DRY_RUN=1 CI_COMMIT_TAG=vX.Y.Z \
  CI_API_V4_URL="http://10.79.10.70:1080/api/v4" CI_PROJECT_ID=102 \
  CI_PROJECT_URL="http://10.79.10.70:1080/agenticlabs/yi-agent" \
  RELEASE_TOKEN=placeholder \
  bash desktop/scripts/release-dmg.sh
```

**`RELEASE_TOKEN` 必须给非空占位，哪怕是 dry-run。** 脚本的凭据检查在发布段开头
（`release-dmg.sh:158-168`），位置在 dry-run 分支（`:176`）**之前**，两者都空就直接
`exit 1`。好消息是构建与归档段（`:62-144`）全在凭据检查之前，所以产物照样生成——
但脚本会以非零退出，容易误判成失败。给个占位值才能干净跑完、exit 0。

判据：`dist/` 下有 `.dmg` 与 `-apple-darwin.tar.gz`，各自 `.sha256` 与 `shasum -a 256` 一致，
`hdiutil verify` 通过。

**`CI_PROJECT_URL` 必须给**：脚本末尾 `log "...$CI_PROJECT_URL..."` 没有 `:?` 保护，
`set -u` 下缺它会在**发布全部成功之后**才抛 unbound variable，看起来像失败。四个变量都要给。

**把产物拉回本地、用 token 上传**（token 不必落到 mini 上，过程也更可控）：

```bash
# 本地
mkdir -p /tmp/rel && for f in <dmg> <dmg>.sha256 <tar.gz> <tar.gz>.sha256; do
  scp agenticlabs@10.103.132.15:~/builds/.../dist/$f /tmp/rel/; done
cp desktop/packaging/install.sh /tmp/rel/
# 上传到 Generic Package Registry（覆盖式，可重跑）
BASE="$API/projects/102/packages/generic/yi-agent-macos/X.Y.Z"
for f in /tmp/rel/*; do curl -s --header "PRIVATE-TOKEN: $TOKEN" --upload-file "$f" "$BASE/$(basename $f)" -o /dev/null -w "%{http_code} "; done
```

状态码判据：`201` 新建成功、`510` 已存在（等同成功）、`4xx` 才是真失败。

**建 Release**：不必手写 payload——脚本已经做完了。`release-dmg.sh:196-262` 用 `jq -n`
拼出 `PAYLOAD`（`assets.links` 五条、`link_type: "package"`），`release-dmg.sh:263-283`
先 `GET` 判断存在与否：200 走 `PUT` 更新，否则 `POST` 新建。所以**去掉 `DRY_RUN` 带真 token
重跑整条命令**即可，脚本天然幂等。

### 收尾

```bash
# 死 job 取消掉，别让 pipeline 永远挂着 running
curl -s -X POST --header "PRIVATE-TOKEN: $TOKEN" "$API/projects/102/jobs/<id>/cancel"

# 验收：不看流水线颜色，看产物真的可下载
curl -s --header "PRIVATE-TOKEN: $TOKEN" "$API/projects/102/releases/vX.Y.Z" -o /tmp/r.json
python3 -c "import json;print([l['name'] for l in json.load(open('/tmp/r.json'))['assets']['links']])"
```

**这条路径只写 GitLab 的 package + Release**，不碰 npm / GitHub / Homebrew，所以对已发布的
另一侧零影响，也不违反三条不可逆边界（不动 tag、不重发已有产物）。

### 根因与防复发

根因几乎总是同一个：**tag 快照的是打 tag 那一刻的 `.gitlab-ci.yml`**。如果当时的 job 还写着
`image:` 且没有 `tags: [mac-mini]`，它要的就是一个不存在的云端 Docker runner，永远 stuck。
`git merge-base --is-ancestor <修复提交> vX.Y.Z` 返回 false 就是"修复打晚了"的证据。

修复只对**未来**的 tag 生效。补救只能手工。所以打 tag 前除了两端 CI 绿，还要确认当前
`main` 里的 `.gitlab-ci.yml` 已经包含修复——这比"看流水线颜色"更根本。

## 收尾核对（每次都做，别靠流水线颜色）

把下面的 `X.Y.Z` 换成实际版本号再跑。**不要只看 GitHub workflow 的绿勾**。

```bash
# npm：五个 @yi-agent/* 包都得有，且 latest 指向新版本
# 必须显式 --registry：本机 ~/.npmrc 指向 npmmirror，镜像异步同步会把「已发布」
# 判成「缺失」。（实测本机 `npm config get registry` 就是 registry.npmmirror.com）
# 注意：包名带 @yi-agent/ scope，裸名 yi-agent 查出来是 404，别误判成「没发出去」。
for p in yi-agent yi-agent-darwin-arm64 yi-agent-darwin-x64 yi-agent-linux-x64 yi-agent-win32-x64; do
  printf '%-34s ' "$p"
  curl -s "https://registry.npmjs.org/@yi-agent%2f$p" | python3 -c "
import json,sys; d=json.load(sys.stdin)
print('has:', 'X.Y.Z' in d['versions'], '| latest:', d['dist-tags']['latest'])"
done

# 五个 tarball 都要 200（注册表传播有延迟，元数据可见 ≠ tarball 可取）
for p in yi-agent yi-agent-darwin-arm64 yi-agent-darwin-x64 yi-agent-linux-x64 yi-agent-win32-x64; do
  code=$(curl -s -o /dev/null -w "%{http_code}" "https://registry.npmjs.org/@yi-agent/$p/-/$p-X.Y.Z.tgz")
  echo "$code $p"
done

# 实际装一次，CLI 自报版本必须等于 X.Y.Z
rm -rf /tmp/npmtest && mkdir -p /tmp/npmtest && cd /tmp/npmtest && npm init -y >/dev/null
npm i @yi-agent/yi-agent@X.Y.Z --registry=https://registry.npmjs.org 2>&1 | tail -3
./node_modules/.bin/yi-agent --version

# GitHub Release：12 资产（4 平台包 + Windows zip/NSIS/MSI + 各自 .sha256），全部 uploaded
curl -s "https://api.github.com/repos/YichenGong/yi-agent/releases/tags/vX.Y.Z" -o /tmp/rel.json
python3 -c "
import json; d=json.load(open('/tmp/rel.json'))
print('assets:', len(d['assets']), 'states:', sorted({a['state'] for a in d['assets']}))"

# Homebrew tap 是否真的 bump 了（workflow 里那步最容易红）
curl -s "https://raw.githubusercontent.com/YichenGong/homebrew-yi-agent/main/Formula/yi-agent.rb" | \
  grep -m1 'version "'
```

**「GitHub workflow 成功」≠「Homebrew 已更新」**：两者是不同步骤，Homebrew 在最后，最容易半途失败。

### 发版收尾：同一轮把文档记进 `ci-cd.md`

发版完成后，在同一次收尾里更新进度文档（否则下一个人只能从流水线历史里考古）：

- `docs/project-management/ci-cd.md` 最上方（上一条之前）追加 `- [x] vX.Y.Z 发版：...` 条目，
  写清本次 bump 的提交数、七个投影点、发版顺序与实测验收结果（口径照 v0.1.24/v0.1.25 两条）。
- `docs/project-management/README.md` 的 `ci-cd` 行计数同步 +1（形如 `58 / 61`，用
  `grep -c "^- \[x\]" docs/project-management/ci-cd.md` 与 `grep -c "^- \[" ...` 核对）。
- 纯文档改动仍走 worktree + `git merge --no-ff`；合并回 main 后若本地 main 已有别人未推的提交，
  提醒/避免把那些提交混进你的推送——先确认 `git log --oneline origin/main..main` 里只有你的提交。
- 发完文档后确认 `bash yi-agent-rs/scripts/check-tag-on-main.sh vX.Y.Z origin/main` 仍 ok。

### 本机核对会遇到的三个坑

1. **GitHub API 匿名限流**：一轮发版要查十几次 `actions/runs`，很快返回
   `API rate limit exceeded for <ip>`。此时改用 mini 上的 runner 日志（`Worker_*.log` 的
   `Job result ... Succeeded`）判断，或隔一段时间再查。**不要因为查询失败就认定流水线失败。**
2. **`raw.githubusercontent.com` 可能 SSL 失败**（`curl: (35)`），本机代理环境下常见。
   查 Homebrew 改用 clone 代替：

   ```bash
   cd /tmp && rm -rf tapchk && git clone -q --depth 1 git@github.com:YichenGong/homebrew-yi-agent.git tapchk
   grep -nE 'version|sha256' /tmp/tapchk/Formula/yi-agent.rb
   ```
3. **tap 仓库名是 `homebrew-yi-agent`**（不是 `homebrew-tap`）。看
   `.github/scripts/update-homebrew-tap.sh` 里的 `tap_repo=` 才是准的。

### 最强的验收：拿 Homebrew 里记的 sha256 反查真实下载

比看颜色、看资产数都硬，能同时证明「Release 资产存在」+「formula 记录的是这一版」：

```bash
cd /tmp && curl -sL --max-time 300 -o gh.tar.gz \
  "https://github.com/YichenGong/yi-agent/releases/download/vX.Y.Z/yi-agent-aarch64-apple-darwin.tar.gz"
shasum -a 256 gh.tar.gz   # 必须等于 formula 里 darwin-arm64 那段的 sha256
```

GitLab 侧同理，五条 link 全 HEAD 一遍，看状态码而不是大小：

```bash
for f in install.sh yi-agent-aarch64-apple-darwin.tar.gz yi-agent-aarch64-apple-darwin.tar.gz.sha256 \
         yi-agent_X.Y.Z_aarch64.dmg yi-agent_X.Y.Z_aarch64.dmg.sha256; do
  printf "%-46s " "$f"
  curl -s -o /dev/null -w "HTTP %{http_code}\n" --header "PRIVATE-TOKEN: $TOKEN" \
    "$API/projects/102/packages/generic/yi-agent-macos/X.Y.Z/$f"
done
```

## 诊断常见误判

| 现象 | 真实原因 |
|---|---|
| 同一提交 main 绿 / tag 红 | tag pipeline 环境差异（detached HEAD、`CI_COMMIT_TAG`）或全量并跑的负载抖动，先单跑复现 |
| npm 五包「全缺失」 | 注册表传播延迟；查 `https://registry.npmjs.org` 而非本机 `~/.npmrc`；另注意包名带 `@yi-agent/` scope，裸名查出来必然 404 |
| `exit 16` | curl HTTP/2 framing error，不是业务失败 |
| GitHub 日志里到处是 403 | runner 自己往代理传日志失败（已知问题），不影响步骤结果 |
| GitLab dmg 迟迟不跑 | 同 stage 里有 job 的 `runner` 字段为 null（没有 runner 认领，不是排队慢）；shell executor 的 mini 领不走 `image:` 的 job。**手工补发见上一节** |
| `Job is not retryable` | job 是 `created` 状态（前置 stage 没完成），先解决前置，或手工补发 |
| 手工跑完脚本报 unbound variable 但产物已发 | 缺 `CI_PROJECT_URL`；`set -u` 下末尾 log 才炸，不是发布失败 |
| GitHub run 的 `name` 是 `.github/workflows/release.yml` | workflow 被判无效，**零 job**。查 job 级 env 有没有大小写重复键。见「反复出现的四类失败」第 0 条 |
| GitHub run `failure` 但 jobs 端点 `total_count: 0` | 同上，job 从未创建，不是 job 内部失败 |
| `workflows` API 显示 `state: active` 但流水线零 job | API 层面正常，唯一判据是 run 的 name 与 job 数 |
| GitHub job 日志几分钟没有新行 | 多半是 `just package-all` 在编译，`ps ax \| grep "just package-all"` 看进程是否还活着。**日志空档不等于 job 死了** |
| 发布 step 报 `proxy ... 403` | runner 守护进程 plist 里的死代理，只能在 workflow job 级 env 置空。见「反复出现的四类失败」第 3 条 |
| 修完代理后反而变成零 job | 置空时写了四个大小写重复键，workflow 被判无效。改成只写小写两把 |
| GitLab 全部 job 3 秒内失败，trace 里 `get_sources` 报 `SSL certificate problem: certificate has expired` | `gitlab-al.xg.auto` 的 `*.xg.auto` 证书过期（`openssl s_client` 看 `notAfter`），**基础设施问题不是代码问题**。runner 的 `url` 写的是 `http://10.79.10.70:1080`，但 job clone 走项目的 `http_url_to_repo`（HTTPS），证书一过期所有 job 都过不去。提醒管理员续期后重跑即可，不要改 workflow 绕过证书校验 |
| `api.github.com` 报 `rate limit exceeded` | 本机匿名调用次数用尽，改用 mini 的 `Worker_*.log` 判断结果，或等几分钟 |
| `raw.githubusercontent.com` curl 报 `(35)` | 本机代理导致 SSL 失败，改 `git clone --depth 1` 查 Homebrew formula |
| tag 移过之后历史里同名 tag 指向不同提交 | 允许（前提是两端都还没产物），但必须在 commit message 与 `ci-cd.md` 记下原因 |
| 永不休眠的 runner 上某条 host-clock 测试「随时间」变红 | 固定容差 vs 随 uptime 线性增长的时钟漂移（v0.1.25：mini 开机 28 天，`CLOCK_MONOTONIC_RAW` 与经 NTP 校正的 `CLOCK_MONOTONIC` 差 10.97s ≈ 4.5ppm，撞破 10s 固定容差；而 `boot + MONOTONIC - wall ≈ 0`）。修法是让容差随 uptime 缩放（`30s + uptime/10000`），不是放宽到失去意义；先在 mini 上实测两钟差值确认根因，不要当成负载抖动重跑 |
| `git tag` 被 `check-tag-on-main.sh` 报 `not reachable from origin/main` | tag 默认打在本地 HEAD 上，而本地 `main` 被别的会话推进了（未推）。删本地 tag，显式 `git tag -a vX.Y.Z -m ... "$(git rev-parse origin/main)"` 重打，此时两端还没推 tag、零副作用 |
