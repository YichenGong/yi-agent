# `main` 分支 `target/` 自动回收与 7 天过期清理设计

> 目标：把 `main` 分支的 `yi-agent-rs/target/` 从「靠人记住手动跑 `just reclaim`、实际无限膨胀」变成「每次合入 `main` 跑完 `just ci` 后自动回收，保持有界稳态且不触发全量重编」。
>
> 日期：2026-12-27
>
> 相关文件：`yi-agent-rs/scripts/reclaim-target.sh`、`yi-agent-rs/scripts/auto-reclaim-main.sh`、`yi-agent-rs/scripts/test_reclaim_target.sh`、`yi-agent-rs/justfile`、`docs/dev-ops.md`

## 1. 背景与现状（2026-12-27 本机实测）

`2026-11-07-build-disk-usage-design.md` 已通过 `split-debuginfo = "packed"` 止住了 `.rcgu.o` 的堆积，并提供了手动脚本 `just reclaim`（D1–D4）。但因为没有接入任何自动流程，且未覆盖 `incremental/` 过期单元目录和旧世代 `.rlib`/`.rmeta`/`build/`，主仓库 `yi-agent-rs/target/` 仍膨胀至 **427 GB**（其中 `target/debug` 419 GB）：

| 目录 / 类别 | 7 天以上（`mtime > 7d`） | 7 天以内（`mtime <= 7d`） | 合计 |
|---|---:|---:|---:|
| `deps/*.dSYM` | 59.9 GB（640 个） | 53.6 GB（535 个） | 113.5 GB |
| `deps/*.rlib` | 46.2 GB（2,783 个） | 11.6 GB（281 个） | 57.8 GB |
| `deps/<bin>` | 16.5 GB（584 个） | 17.2 GB（570 个） | 33.7 GB |
| `deps/*.rmeta` | 7.8 GB（11,636 个） | 1.1 GB（1,541 个） | 8.9 GB |
| `deps/*.rcgu.o` | 2.4 GB（1,624 个） | 0.0 GB（0 个） | 2.4 GB |
| `incremental/<unit>/` | 100.8 GB（2,168 个单元） | 127.4 GB（2,359 个单元） | 228.2 GB（表观） |
| `build/` | — | — | 16.0 GB |

对 `deps/` 中 `.rlib`/`.rmeta` 与 `build/` 按 crate 分组实测：

- 若每个 crate 保留最新 **2 个** hash，仅删除超出 2 个且 `mtime > 7 天` 的旧世代，可回收 **52.9 GB**（10,795 个 hash）+ `build/` **0.6 GB**（502 个目录）。
- 同时保留最新 2 个 hash 恰好能覆盖 `cargo build` 与 `cargo test --all-features` 两套常用 feature 组合，并 100% 保护长期未升级的第三方依赖（如 `tokio`、`serde`、`reqwest` 等只有 1–2 个 hash 的 crate），避免误删导致下次 `just ci` 退化为全量重编。

## 2. 设计原则与全局约束

1. **零全量重编代价**：严禁对 `deps/` 执行无条件的 `mtime > 7d` 删除；只有「同 crate 已有更新世代」的旧产物才允许按过期天数删除。
2. **零 CI 阻断风险**：自动回收挂在 `just ci` 末尾，任何并发持锁、分支不匹配、环境不满足或回收脚本内部异常，均只打提示并退出 `0`，绝不让已跑绿的 `just ci` 变红。
3. **秒级自动耗时**：`--auto` 模式跳过依赖 `nm -pa` 的 D2（`.rcgu.o` 引用扫描），常规稳态下自动回收控制在数秒内完成。手动 `just reclaim --apply` 保持原行为不变（仍包含 D2）。
4. **仅在本地 `main` 自动生效**：远端 CI 环境（`CI` / `GITHUB_ACTIONS` / `GITLAB_CI` 任一非空）和非 `main` 分支（包括 worktree 开发分支、detached HEAD）一律跳过；同时支持环境变量 `YI_SKIP_AUTO_RECLAIM=1` 显式关闭。
5. **跨平台与依赖约束**：沿用现有 `bash` + `python3` 实现，不引入 `cargo-sweep` 等额外外部工具；现有 `just reclaim` 参数与输出契约保持向后兼容。

## 3. 核心架构与组件

### 3.1 `yi-agent-rs/scripts/reclaim-target.sh` 扩展

在保留现有 D1–D4 判据不变的前提下，新增两项按过期天数判定的清理规则（D5、D6）和三个 CLI 选项：

#### 新增 CLI 选项

- `--skip-rcgu-o`：仅跳过 D2（`.rcgu.o` 扫描与清理），**不跳过** D4（陈旧二进制与 `.dSYM`）和 D6（旧世代库产物）。与已有的 `--skip-deps`（同时跳过 D2、D4、D6）职责分离。
- `--max-age-days N`：非负整数；`N > 0` 时启用 D5 与 D6，清理超过 `N` 天（`N * 86400` 秒）的过期编译单元与旧世代库产物；默认 `0`（关闭，保持手动 `just reclaim` 原默认行为不变）。
- `--auto`：自动回收预设开关，等价于同时开启 `--apply --skip-rcgu-o --max-age-days 7`（若用户同时显式传入 `--max-age-days M`，以显式值为准）。

#### 新增判据 D5：过期 `incremental/` 编译单元目录

- **扫描范围**：`<target>/<profile>/incremental/<unit>/` 下的每个一级子目录。
- **活跃时间定义**：取 `<unit>` 目录本身及其内部全部文件的最大 `st_mtime`（任一文件在最近 `N` 天内被写过即视为活跃）。
- **清理条件**：当 `max_age_days > 0` 且 `now - latest_mtime >= max_age_days * 86400` 且满足 `--min-age` 时，整目录删除 `<unit>`。
- **顺序**：在 D1（旧会话清理）之后执行；已由 D5 整目录删除的单元不再重复计数。

#### 新增判据 D6：旧世代库产物与构建脚本目录

- **扫描范围**：每个 `<target>/<profile>/` 下的 `deps/` 与 `build/`。
- **子项 D6a（`deps/` 库产物）**：
  - 匹配文件名形如 `<stem>-<16hex>.(rlib|rmeta)`（`len(hash) == 16` 且全为小写十六进制字符），按 `<stem>` 分组（同一 `<stem>` 下按 `<16hex>` 聚合该 hash 的最大 `mtime` 与所有同前缀关联文件：`<stem>-<16hex>.rlib`、`<stem>-<16hex>.rmeta`、`<stem>-<16hex>.d`）。
  - 每组内按 hash 的最大 `mtime` 降序排列，**无条件保留最新的 2 个 hash**（`KEEP_HASHES = 2`）。
  - 对排名第 3 及之后的 hash：若 `now - hash_latest_mtime >= max_age_days * 86400` 且满足 `--min-age`，删除该 hash 对应的 `.rlib`/`.rmeta`/`.d` 文件；若 `<profile>/.fingerprint/` 下存在以 `-<16hex>` 结尾的目录，一并删除。
- **子项 D6b（`build/` 构建脚本目录）**：
  - 匹配 `<target>/<profile>/build/<pkg>-<16hex>/` 目录，按 `<pkg>` 分组，计算每个目录及其子文件的最大 `mtime`。
  - 每组内按最大 `mtime` 降序排列，**无条件保留最新的 2 个 hash**。
  - 对排名第 3 及之后的目录：若 `now - dir_latest_mtime >= max_age_days * 86400` 且满足 `--min-age`，整目录删除。

### 3.2 新增入口脚本 `yi-agent-rs/scripts/auto-reclaim-main.sh`

负责 `just ci` 尾部的守卫判断与容错包装，与 `reclaim-target.sh` 解耦，便于单测直接注入环境变量和假 target 验证分支/CI/锁守卫。

执行逻辑：

1. 若 `YI_SKIP_AUTO_RECLAIM=1` → 静默跳过，退出 `0`。
2. 若 `CI`、`GITHUB_ACTIONS`、`GITLAB_CI` 任一变量非空 → 静默跳过，退出 `0`。
3. 检查当前 Git 分支（支持通过环境变量 `YI_AUTO_RECLAIM_BRANCH_OVERRIDE` 供测试注入，生产中调用 `git symbolic-ref --short HEAD 2>/dev/null || true`）：
   - 若不等于 `main` → 静默跳过，退出 `0`。
4. 确认目标目录存在（支持 `YI_AUTO_RECLAIM_TARGET_OVERRIDE` 供测试注入，默认 `$RS_DIR/target`）；不存在则跳过并退出 `0`。
5. 调用 `bash "$SCRIPT_DIR/reclaim-target.sh" --auto`（若指定了 `YI_AUTO_RECLAIM_TARGET_OVERRIDE` 则透传 `--target`）：
   - 若返回非零（如检测到 `.cargo-build-lock` 被占用或其他异常），打印一行可读提示到 stdout/stderr：`auto-reclaim-main: skipped (exit <code>)`，最终**强制退出 `0`**。

### 3.3 `yi-agent-rs/justfile` 集成

在 `ci:` recipe 的命令体中（所有检查项全部通过并打印 `CI passed` 之后）追加调用：

```just
ci: fmt-check lint test build bindings-check ... audit
    @echo "CI passed"
    bash scripts/auto-reclaim-main.sh
```

说明：
- `just ci` 里的任何前置检查失败时，recipe 体不会执行，因此不会在失败现场清理缓存。
- 只有在本地 `main` 分支 `just ci` 全绿后，`auto-reclaim-main.sh` 才会触发 `--auto` 回收。
- `reclaim-check` 已是 `ci` 依赖项，新增的 D5/D6 与 `auto-reclaim-main.sh` 测试都会随 `just ci` 自动受护。

## 4. 边界情况与错误处理

| 场景 | 预期行为 |
|---|---|
| `deps/` 中某稳定依赖只有一个 hash 且 `mtime` 已超过 30 天 | D6 保留最新 2 个 hash，该依赖完好保留，不触发重编 |
| 同一 crate 有 3 个 hash，其中第 3 个仅 2 天前生成 | 未满 7 天，D6 保留 |
| `incremental/<unit>/` 目录本身 `mtime > 7d`，但内部 `s-xxx/work-products.bin` 昨天刚更新 | D5 取目录及内部文件最大 `mtime`，判定为活跃并保留 |
| 另一个终端正在 `main` 上跑 `cargo build`（持有 `.cargo-build-lock`） | `reclaim-target.sh` 并发护栏返回 1；`auto-reclaim-main.sh` 打印跳过提示并退出 `0`，不阻断 `just ci` |
| worktree 开发分支上跑 `just ci` | 分支非 `main`，`auto-reclaim-main.sh` 直接跳过 |
| GitHub Actions / GitLab CI 跑 `just ci` | `CI` 非空，`auto-reclaim-main.sh` 直接跳过 |
| `just reclaim` 手动无参预演 | 默认 `max_age_days=0`，不开启 D5/D6，与原行为 100% 兼容 |

## 5. 测试策略

扩展 `yi-agent-rs/scripts/test_reclaim_target.sh`（全部使用临时目录 + 假文件 + `touch -t`，秒级完成、不编译 Rust）：

1. **D5 测试**：验证 `mtime > 7d` 的 `incremental/<unit>/` 在 `--max-age-days 7` 下被预演报告并被 `--apply` 删除；验证目录旧但内部文件新的单元被保留；验证未传 `--max-age-days` 时不删除。
2. **D6 测试**：
   - 稳定依赖（仅 1 个 hash 且 > 7 天）必须保留。
   - 双活跃组合（2 个 hash 且均 > 7 天）必须全部保留。
   - 同 crate 3 个 hash：最新 2 个保留，第 3 个若 > 7 天则连同 `.rlib`/`.rmeta`/`.d` 及对应 `.fingerprint/<pkg>-<hash>` 一起删除；若第 3 个 <= 7 天则保留。
   - `build/<pkg>-<hash>/` 同样保留最新 2 个、仅删第 3 个且 > 7 天的目录。
3. **`--skip-rcgu-o` 与 `--auto` 测试**：验证 `--skip-rcgu-o` 跳过 D2 但仍执行 D4；验证 `--auto` 直接执行 apply（含 D1/D4/D5/D6，跳过 D2）。
4. **`auto-reclaim-main.sh` 守卫测试**：
   - 非 `main` 分支跳过（不删文件，exit 0）。
   - `CI=true` / `GITHUB_ACTIONS=true` / `GITLAB_CI=true` 跳过（不删文件，exit 0）。
   - `YI_SKIP_AUTO_RECLAIM=1` 跳过（不删文件，exit 0）。
   - 本地 `main` 分支且无 CI 变量时真实执行清理并 exit 0。
   - 底层 `reclaim-target.sh` 遇到失败/持锁返回非零时，`auto-reclaim-main.sh` 仍 exit 0。
5. **`--help` 与参数校验测试**：验证 `--skip-rcgu-o`、`--max-age-days`、`--auto` 已出现在 `--help` 中，且 `--max-age-days` 拒绝非整数参数。

## 6. 文档同步

更新 `docs/dev-ops.md` 的「磁盘占用：`target/` 回收」章节，补充：
- 合入 `main` 跑完 `just ci` 后会自动触发 7 天过期 + 语义回收（`auto-reclaim-main.sh`）。
- 手动执行示例：`just reclaim --max-age-days 7`（预演）、`just reclaim --auto`（立即执行自动档回收）、`YI_SKIP_AUTO_RECLAIM=1 just ci`（临时跳过）。
