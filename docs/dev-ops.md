# 开发运维与排障手册

本文件收纳从 `CLAUDE.md` 拆出的低频操作手册与排障指南，需要时按节查阅。

## 打包独立 app(不与主环境冲突)

想把改动打成第二个 `.app` 试用、又不污染正在用的正式版时,按下面做。这套流程来自 2026-10-25 打 `/Applications/yi-agent-nongit.app` 的实测踩坑。

### 1. 隔离实例状态:必须设 `YI_AGENT_HOME`

桌面壳与 sidecar 都按 `YI_AGENT_HOME` 解析实例根(`paths::instance_home`)。**不设就会共用 `~/.yi-agent`**:relay session、runtime sqlite、threads 全部撞车,两个 sidecar 连同一个 relay session,消息随机分流,表现为"daemon 时好时坏"。写入 `Info.plist`(注意 `LSEnvironment` 不展开 `~`,必须绝对路径):

```bash
P=/Applications/<新app>.app/Contents/Info.plist
/usr/libexec/PlistBuddy -c "Add :LSEnvironment dict" "$P"
/usr/libexec/PlistBuddy -c "Add :LSEnvironment:YI_AGENT_HOME string $HOME/.yi-agent-<实例名>" "$P"
```

### 2. 改 bundle 标识,否则与正式版互踢

```bash
/usr/libexec/PlistBuddy -c "Set :CFBundleIdentifier com.gongyichen.desktop.<实例名>" "$P"
/usr/libexec/PlistBuddy -c "Set :CFBundleName yi-agent-<实例名>" "$P"
/usr/libexec/PlistBuddy -c "Set :CFBundleDisplayName yi-agent-<实例名>" "$P"
```

### 3. worktree 里必须补 sidecar 二进制

`tauri.conf.json` 的 `bundle.externalBin` 要求 `desktop/src-tauri/binaries/yi-agent-aarch64-apple-darwin` 存在,否则 build script 直接报 `resource path doesn't exist`。worktree 里没有该文件,软链过来:

```bash
mkdir -p desktop/src-tauri/binaries
ln -sf <主仓库>/desktop/src-tauri/binaries/yi-agent-aarch64-apple-darwin \
       desktop/src-tauri/binaries/yi-agent-aarch64-apple-darwin
```

### 4. 必须先构建前端再 `tauri build`,否则白屏

`dist/` 缺失时 `cargo build --release` 出的是 **dev 版**(连 `http://localhost:1420`),装进 app 后 webview 报 `-1004` 白屏,且**前端不初始化 → `setup` 里的 sidecar 也不起**。正确顺序(注意 `node`/`cargo` 可能不在默认 PATH):

```bash
export PATH="/opt/homebrew/bin:$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
cd desktop && npm ci && npm run build          # 产出 dist/
npx tauri build --bundles app                  # 产物在 target/release/bundle/macos/
```

用产出的 bundle 作为源,不要手拼 app 目录。

### 5. 换二进制后三层重签

`cp` 覆盖 `MacOS/` 下任何二进制都会破坏签名,按 sidecar → desktop → app 的顺序重签:

```bash
codesign --force --sign - "$APP/Contents/MacOS/yi-agent"
codesign --force --sign - "$APP/Contents/MacOS/desktop"
codesign --force --sign - "$APP"
codesign -v "$APP"   # 应 exit 0
```

### 6. 验收方式

- 比对两个 sidecar 的 relay 参数,必须不同(新实例未配置 relay 时应**完全没有** `--relay` 参数):
  `ps axo command | grep "app-server --listen" | grep -o "session=[a-f0-9]*"`
- 确认独立目录生成:`ls ~/.yi-agent-<实例名>/.yi-agent/`
- **不要只用 `open -a` 验收 sidecar**:`setup` 里的 `bridge::spawn` 在 `open -a` 启动时不总拉起 sidecar(已有问题,与打包无关)。要可靠复现就在命令行直接跑 `Contents/MacOS/desktop`。
- 清理时注意监督循环会重启 sidecar:必须先杀 desktop 父进程,否则只杀 sidecar 会被立刻拉起。

## 磁盘占用:`target/` 回收

本地 `main` 分支跑完 `just ci` 后会自动触发 `scripts/auto-reclaim-main.sh`（等价于 `just reclaim --auto`）：清理旧增量会话（D1）、陈旧二进制与 dSYM（D4）、超过 7 天的增量单元目录（D5）以及同 crate 保留最新 2 个 hash 之外且超过 7 天的旧世代 `.rlib`/`.rmeta`/`build/`（D6）。远端 CI 与非 `main` 分支自动跳过，遇编译锁仅提示跳过且不阻断 `just ci`；临时关闭可加 `YI_SKIP_AUTO_RECLAIM=1`。

- **先看再删**:
  ```bash
  cargo clean --dry-run
  du -sh target .worktrees/*/yi-agent-rs/target
  df -h .
  ```
- **手动触发 `just reclaim`,不要整体 `cargo clean`**（六个判据：D1 旧增量会话、D2 孤儿与未引用 `.o`、D3 `--prune-units=N` 多余单元目录、D4 陈旧二进制与 dSYM、D5 `--max-age-days N` 过期增量单元目录、D6 `--max-age-days N` 旧世代库与 build 目录；自带 `--min-age 600` 和 `.cargo-build-lock` 并发护栏）:
  ```bash
  cd yi-agent-rs
  just reclaim                              # 预演（D1/D2/D4）
  just reclaim --max-age-days 7             # 预演（含 D5/D6 七天过期）
  just reclaim --auto                       # 立即执行自动档回收（跳过 nm 扫描）
  just reclaim --apply                      # 全量语义清理（含 D2 .rcgu.o）
  just reclaim --apply --include-worktrees  # 连 .worktrees/* 的 target 一起
  just reclaim --apply --prune-units 1      # 额外裁掉多余单元目录
  ```
- **按粒度清理**:`cargo clean --profile dev` / `cargo clean -p <crate>` / `cargo clean`。已合并的 worktree 直接 `git worktree remove <path>` 最省空间。
- **删之前确认无编译进程**:`ps aux | grep -v grep | grep -E "cargo|rustc|yi_agent"`。

## `cargo test` 并发、锁与卡住排查

### 并发与锁

cargo 在**编译阶段**持有两类文件锁,测试真正运行后即释放:
- `~/.cargo/.package-cache` / `.package-cache-mutate`(全局)→ `Blocking waiting for file lock on package cache`
- `<target>/{debug,release}/.cargo-lock`(单 target)→ `Blocking waiting for file lock on build directory`

看着"永远卡死"的常见原因:
1. 持锁进程被 `SIGSTOP`/Ctrl-Z 暂停(`stat=T`),`kill -CONT` 或杀掉即可恢复。
2. 前一个 cargo 在跑全量 workspace 编译。
3. 多个 worktree 共用同一个 `CARGO_TARGET_DIR`。

诊断命令:
```bash
ps ax -o pid=,stat=,etime=,command= | grep -E "cargo |rustc " | grep -v grep
lsof ~/.cargo/.package-cache-mutate 2>/dev/null
find . -name '.cargo-lock' 2>/dev/null | while read f; do
  printf '%-45s -> %s\n' "$f" "$(lsof "$f" 2>/dev/null | tail -n +2 | awk '{print $1"/"$2}' | tr '\n' ' ')"
done
```

同一仓库并行跑测试的三种方式:
1. 各自独立 target:`CARGO_TARGET_DIR=target/a cargo test -p ...`（注意 `crates/yi-agent/tests/` 有 5 处回退到相对路径 `target/debug/yi-agent`）。
2. 先 `cargo test --workspace --no-run`,再并发跑 `target/debug/deps/<binary>`。
3. 串行 `&&`。

### 排查具体测试卡住

- 先跑 `cargo test --no-run` 区分编译卡还是测试卡。
- cancel/interrupt 类测试卡住优先检查是否在 `agent.run()` 之前捕获了 cancel token(`Agent::run()` 会重置 token)。
- 定位死锁用 macOS `sample`:`ps ax -o pid=,command= | grep yi_agent` → `sample <pid> 2`,看 `Call graph` 线程名。
- 残留测试二进制(`yi_agent_*`)不持有 `.cargo-lock`,持锁的永远是 `cargo` 进程本身;不要随意 `find target -name "*.lock" -delete`。

## 测试分级设计与真实 LLM 测试

- 实现:`yi-agent-rs/scripts/test-tiers.sh`、`yi-agent-rs/scripts/test-live.sh`、`.config/nextest.toml`。
- 设计依据:`docs/superpowers/specs/2026-11-08-unified-test-tiers-design.md`。
- 关键不变量:
  - L0 必带 `--all-targets`(覆盖 108 个集成测试 target);L1/L2 必带 `--all-features`(`test-support` feature 门控测试钩子)。
  - L2 用 nextest 原生 `rdeps()`,基准为 merge-base 两点 diff,映射失败必须非零退出;判据自测 `just affected-check`。
  - `live` 必须走 `[profile.live]`(超时 600s > 测试自身 300s 预算);default profile 的 `default-filter` 必须用 `binary_id(...)` 限定排除 live 测试,避免误伤名称以 `real_` 开头的普通测试。
  - 真实 LLM 测试配置源为 `~/.yi-agent/models.json` 默认条目(`scripts/export-model-env.sh` 导出,入口会先 `unset` shell 全局 key),无 key 时打印 `SKIPPED` 并 exit 0,CI 不跑 live。
  - 已知 live 失败:`real_openai_*`(硬连 `api.openai.com`)、`e2e_auto_compact_triggers`(依赖 token 计数假设)。
  - 端到端测试载体为 `yi-agent run`(支持 `--json` 输出 JSONL)。

## 跨 worktree 共享编译缓存（可选 sccache）

多个 `.worktrees/kanban/*` 目录各自保留独立的 `target/` 以避免 `.cargo-lock` 争用，代价是**每个新 worktree 都要冷编译第三方 crate**。宿主装 `sccache` 可跨 worktree 复用第三方依赖的编译产物（此配置属于宿主机，**不要**提交进仓库）。

1. 安装：

   ```bash
   brew install sccache
   ```

2. 在 `~/.cargo/config.toml` 中加入：

   ```toml
   [build]
   rustc-wrapper = "sccache"
   ```

3. 可选的 shell 环境变量（缓存上限，默认按磁盘推断）:

   ```bash
   export SCCACHE_CACHE_SIZE="30G"
   ```

4. 查看命中情况：`sccache --show-stats`。

取舍：`sccache` 在 `CARGO_INCREMENTAL=1` 时不会缓存 workspace crate 的编译产物；若在 multi-worktree 自动化里想要更高的跨 worktree 命中率，可设 `CARGO_INCREMENTAL=0`，而单分支迭代仍保留默认的增量编译。
