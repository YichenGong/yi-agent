# CLI 安装后 PATH 自愈与跨渠道防冲突设计

**日期**：2026-11-28
**状态**：设计定稿

## 1. 背景与问题

用户通过 `npm install -g @yi-agent/yi-agent` 或 `brew install YichenGong/yi-agent/yi-agent` 安装完成后，在终端直接执行 `yi-agent` 可能遇到 `command not found` 或命中旧版本二进制：

1. **npm 渠道**：npm 全局可执行文件落在 `<npm prefix>/bin/yi-agent`。当用户通过 nvm / fnm / volta 或自定义 `~/.npmrc`（如 `prefix=~/.npm-global`）配置了全局 prefix 时，`<npm prefix>/bin` 经常不在默认 `PATH` 中。此外，npm 7+ 在全局安装时会抑制 `postinstall` 的 stdout/stderr 输出，且不提供任何 PATH 缺失提示，导致用户看到 `added 2 packages` 以为安装成功，但执行 `yi-agent` 失败。
2. **Homebrew 渠道**：正常情况下 `brew shellenv` 已将 `$(brew --prefix)/bin` 放入 `PATH`，但存在两类边缘失效：(a) shell 未加载 `brew shellenv`；(b) `$(brew --prefix)/bin/yi-agent` 已被非 brew 文件（如本地开发软链或 Homebrew node 下 `npm i -g` 写入的同名软链）占用，导致 `brew link` 跳过链接。
3. **跨渠道互踩**：在 macOS Apple Silicon 上使用 Homebrew node 且未自定义 prefix 时，npm 的全局 bin 与 brew 的 bin 同为 `/opt/homebrew/bin`。若缺乏归属判定护栏，两渠道会互相覆盖，或覆盖用户的本地开发软链。

## 2. 目标与非目标

### 目标

- **npm 渠道自愈**：全局安装 `@yi-agent/yi-agent` 后，若 `<npm prefix>/bin` 不在 `PATH` 且 `PATH` 中尚未存在其他渠道可用的 `yi-agent`，自动在 `PATH` 里已存在且当前用户可写的标准目录中创建软链，使 `yi-agent` 开箱可用。
- **跨渠道防覆盖护栏**：npm 的自愈逻辑绝不覆盖真实文件、Homebrew Cellar 软链、cargo 二进制或本地开发版软链；仅在目标不存在、目标为悬空软链、或目标明确指向 npm 安装的 `@yi-agent/yi-agent` 时才创建/更新。
- **Homebrew 渠道官方提示**：在 `.github/scripts/update-homebrew-tap.sh` 生成的 `Formula/yi-agent.rb` 中增加 `def caveats`，遵守 Homebrew 沙箱约束（不越界写 prefix 外目录），安装后直接给出 `brew shellenv` 与 `brew link --overwrite yi-agent` 的排查指引。
- **文档补齐**：在 `README.md`、`README.en.md` 和 `docs/guide.md` 中补充 `command not found: yi-agent` 的简短排查命令。
- **失败安全**：npm `postinstall` 任何异常都必须捕获并以退出码 `0` 结束，绝不拖垮 CLI 主安装流程（与 `platforms/darwin-arm64/install-app.js` 保持同一不变量）。

### 非目标

- 不修改用户的 `~/.zshrc` / `~/.bashrc` / `~/.profile` 等 shell 启动脚本。
- 不支持 Windows（`win32`）；当前 CLI 仅支持 `darwin-arm64`、`darwin-x64`、`linux-x64`。
- 不在 Homebrew Formula 中越界写入 `HOMEBREW_PREFIX` 之外的目录。
- 不解决用户漏打 `-g`（本地安装到 `./node_modules/.bin`）的场景，只在文档中说明。

## 3. 架构与核心设计

### 3.1 npm 渠道：`yi-agent-rs/yi-agent-cli/link-bin.js`

放在主包 `@yi-agent/yi-agent`（而非单个平台子包），使 `darwin-arm64`、`darwin-x64`、`linux-x64` 三个平台统一生效。在 `yi-agent-rs/yi-agent-cli/package.json` 中：

- `scripts.postinstall` 设为 `"node link-bin.js"`
- `files` 更新为 `["entry.js", "link-bin.js"]`

#### 核心函数与职责划分

为保证逻辑可独立单测（使用 Node 内置 `node:test`，无新增依赖），`link-bin.js` 拆分为纯判定函数与薄 IO 入口，并导出给 `test-link-bin.js`：

1. `shouldRun(env, platform)` -> `{ ok: boolean, reason: string }`
   - 仅当 `env.npm_config_global === 'true'` 且 `platform !== 'win32'` 时返回 `{ ok: true, reason: 'ok' }`。
   - 其它情况返回 `{ ok: false, reason }`，入口静默退出 `0`。

2. `resolveNpmBinDir(env, pkgDir)` -> `string | null`
   - 优先从 `env.npm_config_prefix` 推导：`path.join(env.npm_config_prefix, 'bin')`。
   - 若 `npm_config_prefix` 缺失，从 `pkgDir`（通常是 `<prefix>/lib/node_modules/@yi-agent/yi-agent`）向上反推：检查 `path.resolve(pkgDir, '..', '..', '..', 'bin')` 是否存在且含 `yi-agent`。
   - 若找不到则返回 `null`。

3. `normalizeDir(dir)` -> `string`
   - 先做 `path.resolve`，若目录存在则尝试 `fs.realpathSync` 归一化（解决 macOS `/var` -> `/private/var` 或软链目录重复比较问题），失败则退回 `path.resolve(dir)`。

4. `isDirInPath(targetDir, pathEnv)` -> `boolean`
   - 按 `path.delimiter` 拆分 `pathEnv`，逐项做 `normalizeDir` 后与 `normalizeDir(targetDir)` 比对。

5. `isNpmOwnedLink(linkPath)` -> `boolean`
   - 使用 `fs.lstatSync(linkPath)` 确认是符号链接（非符号链接一律返回 `false`）。
   - 读取 `fs.readlinkSync(linkPath)` 解析为绝对路径 `resolvedTarget`。
   - 判断依据满足以下任一即视为「可安全替换」：
     - 目标不存在（悬空软链，broken symlink）：`!fs.existsSync(resolvedTarget)`
     - 目标路径指向 npm 安装的 `yi-agent`：路径包含 `@yi-agent/yi-agent`（例如 `node_modules/@yi-agent/yi-agent/entry.js`），或目标本身也是软链且最终 `realpath` 包含 `@yi-agent/yi-agent`。
   - 其余情形（真实可执行文件、指向 `/opt/homebrew/Cellar/...`、指向 `~/.cargo/bin/...`、指向 `~/.local/bin/yi-agent-dev` 等）均返回 `false`。

6. `findExistingInPath(pathEnv, excludeDir)` -> `{ path: string, ownedByNpm: boolean, broken: boolean } | null`
   - 按 `PATH` 顺序扫描每个目录（跳过与 `excludeDir` 归一化后相同的目录）。
   - 检查 `<dir>/yi-agent` 是否存在（用 `lstatSync` 捕获悬空软链）：
     - 若存在且不是悬空软链：返回 `{ path: candidate, ownedByNpm: isNpmOwnedLink(candidate), broken: false }`。
     - 若是悬空软链：跳过不视为「已有可用命令」，继续扫描后续目录。

7. `pickWritableCandidateDir(pathEnv, homeDir, excludeDir)` -> `string | null`
   - 将 `pathEnv` 拆分为目录列表（去空、保留顺序），过滤掉不存在或不可写（`fs.accessSync(dir, fs.constants.W_OK)` 失败）或等于 `excludeDir` 的目录。
   - 按以下固定优先级选第一个命中的目录：
     1. `path.join(homeDir, '.local', 'bin')`（若在 `PATH` 中且存在可写）
     2. `/opt/homebrew/bin`（若在 `PATH` 中且存在可写）
     3. `/usr/local/bin`（若在 `PATH` 中且存在可写）
     4. `PATH` 中其它位于 `homeDir` 之下、已存在且可写的目录（排除路径段包含 `node_modules` 的目录）
   - 若全部不命中则返回 `null`。

8. `ensureSymlink(sourceBin, targetDir)` -> `{ action: 'linked' | 'updated' | 'skipped', target: string, reason: string }`
   - 目标路径 `dest = path.join(targetDir, 'yi-agent')`。
   - 若 `dest` 不存在（`lstatSync` 抛 `ENOENT`）：直接 `fs.symlinkSync(sourceBin, dest)`，返回 `linked`。
   - 若 `dest` 存在：
     - 若 `isNpmOwnedLink(dest)` 为 `false`：返回 `skipped`（`existing non-npm entry`），绝不动目标文件。
     - 若 `isNpmOwnedLink(dest)` 为 `true`：采用原子替换（先建临时软链 `${dest}.tmp-${process.pid}`，再 `fs.renameSync` 覆盖 `dest`），返回 `updated`。

9. `run(options)`（可依赖注入 `env`、`platform`、`homeDir`、`pkgDir`，便于端到端单测）
   - 步骤 1：`shouldRun(env, platform)` 不通过 -> 返回 `{ action: 'skipped', reason }`。
   - 步骤 2：定位 `npmBinDir = resolveNpmBinDir(env, pkgDir)` 与 `sourceBin = path.join(npmBinDir, 'yi-agent')`；若不存在 -> 返回 `skipped`。
   - 步骤 3：若 `isDirInPath(npmBinDir, env.PATH)` 为 `true` -> 返回 `skipped`（`npm bin already in PATH`）。
   - 步骤 4：检查 `existing = findExistingInPath(env.PATH, npmBinDir)`：
     - 若存在且 `!existing.ownedByNpm` -> 返回 `skipped`（`another yi-agent already in PATH`），尊重 brew / cargo / 本地 dev。
     - 若存在且 `existing.ownedByNpm` -> 若其所在目录可写，直接原地更新该软链，返回 `updated`；否则走步骤 5。
   - 步骤 5：调用 `pickWritableCandidateDir(env.PATH, homeDir, npmBinDir)`：
     - 若返回 `null` -> 返回 `skipped`（`no writable candidate dir in PATH`）。
     - 否则调用 `ensureSymlink(sourceBin, targetDir)`。
   - `main()` 外层 `try/catch` 兜底，任何未预期错误只记警告、永远 `process.exit(0)`。

### 3.2 Homebrew 渠道：`.github/scripts/update-homebrew-tap.sh`

在脚本生成的 `Formula/yi-agent.rb` 模板中，位于 `def install` 与 `test do` 之间增加 `def caveats`：

```ruby
  def caveats
    <<~EOS
      If `yi-agent` is not found in your shell, ensure Homebrew is in your PATH:
        eval "$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"

      If `brew link` skipped linking because another `yi-agent` (e.g. from npm or a local build) already exists at #{HOMEBREW_PREFIX}/bin/yi-agent, switch to the Homebrew-managed binary with:
        brew link --overwrite yi-agent
    EOS
  end
```

说明：
- 注意脚本中使用的是非引号 heredoc `cat > "$FORMULA_FILE" <<EOF`，因此在 shell 模板里 `$(...)` 必须转义为 `\$(...)`，`#{HOMEBREW_PREFIX}` 不含 `$` 无需转义，但要通过自动化测试验证最终生成的 `.rb` 文件字面内容准确无误、且不被 shell 误展开。
- 为便于离线单测且不依赖网络和 `TAP_REPO_TOKEN`，在 `.github/scripts/update-homebrew-tap.sh` 中将 Formula 渲染逻辑抽为独立函数 `render_formula <version> <repo> <base_url> <intel_sha> <arm_sha> <linux_sha>`（或在支持 `--render-only` / `source` 时可直接调用），让测试脚本直接验证渲染出的 Ruby Formula 内容。

### 3.3 文档更新

在以下三处补充简短的 PATH 排查指引：
- `README.md`：「安装」小节命令后补一段提示，说明若装完提示 `command not found: yi-agent`，npm 渠道执行 `export PATH="$(npm prefix -g)/bin:$PATH"`，Homebrew 渠道执行 `brew link --overwrite yi-agent` 或确认 `brew shellenv` 已加载。
- `README.en.md`：对应英文段落。
- `docs/guide.md`：在安装方式部分补充同等排查说明。

## 4. 测试与 CI 门禁策略

1. **npm `link-bin.js` 单元测试**（`yi-agent-rs/yi-agent-cli/test-link-bin.js`）：
   - 使用 Node 内置 `node:test` + `node:assert` + `fs.mkdtempSync` 临时目录，零外部依赖，运行耗时 < 1s。
   - 覆盖场景：
     - 非全局安装（无 `npm_config_global`）跳过
     - Windows（`win32`）跳过
     - `npm_prefix/bin` 已在 `PATH` 中（含经软链目录归一化）跳过
     - `PATH` 缺失且 `~/.local/bin` 在 `PATH` 中可写 -> 成功创建软链指向 `<prefix>/bin/yi-agent`
     - `PATH` 中已存在真实二进制文件 -> 不覆盖、返回 `skipped`
     - `PATH` 中已存在指向 brew Cellar 或本地 `yi-agent-dev` 的软链 -> 不覆盖、返回 `skipped`
     - `PATH` 中已存在悬空软链 -> 允许更新为指向 npm `yi-agent`
     - `PATH` 中已存在指向旧 npm `@yi-agent/yi-agent` 的软链 -> 原地更新为新 prefix 路径
     - 优先级验证：`~/.local/bin` 优先于其它 `$HOME` 下目录；排除 `node_modules/.bin`
     - 无任何可写候选目录 -> 静默跳过、不抛错
2. **Homebrew Formula 渲染测试**（`yi-agent-rs/scripts/test_homebrew_formula.sh`）：
   - 校验 `.github/scripts/update-homebrew-tap.sh` 渲染出的 `Formula/yi-agent.rb` 包含：
     - `def caveats` 块
     - `eval "$(#{HOMEBREW_PREFIX}/bin/brew shellenv)"`（未被 shell 误展开）
     - `brew link --overwrite yi-agent`
     - 正确的版本号与三个平台 SHA256
   - 若本机存在 `ruby`，额外执行 `ruby -c` 语法检查。
3. **CI 集成**：
   - `yi-agent-rs/scripts/test_homebrew_formula.sh` 是纯 bash 脚本（不依赖 Node），可安全加入 `yi-agent-rs/justfile` 的 `ci:` 依赖列表（新增 recipe `homebrew-formula-check`）。
   - `yi-agent-rs/yi-agent-cli/test-link-bin.js` 依赖 Node，与 `desktop-check` / `magpie-agent-yi-agent-check` 同类（GitLab MR 的 `rust:latest` 镜像不含 Node，不能直接塞进 `ci:`），新增独立 recipe `npm-link-bin-check`（运行 `node --test yi-agent-cli/test-link-bin.js`），并在 `.github/workflows/ci.yml` 或本地验收中运行；同时确保 `yi-agent-rs/scripts/test_sync_npm_versions.sh` 继续全绿（主包新增 `link-bin.js` 与 `scripts.postinstall` 不破坏版本同步脚本）。

## 5. 风险与回滚

- **风险**：`postinstall` 写用户 PATH 目录可能引起对文件系统副作用敏感的用户担忧。
  - **缓解**：只在「全局安装 + npm bin 不在 PATH + PATH 里没有其它 `yi-agent`」三条件同时满足时才动手；绝不覆盖非 npm 文件；优先写用户级 `~/.local/bin`；任何异常兜底退出 `0`。
- **回滚**：从主包 `package.json` 移除 `scripts.postinstall` 与 `files` 中的 `link-bin.js`，删掉 `link-bin.js` 与 `test-link-bin.js`；从 `update-homebrew-tap.sh` 移除 `def caveats`。无数据迁移成本。
