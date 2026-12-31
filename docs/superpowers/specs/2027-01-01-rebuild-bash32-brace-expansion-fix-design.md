# `rebuild.sh` 在 macOS bash 3.2 下无花括号变量紧跟非 ASCII 字符触发 `unbound variable` 修复 — 设计规格

- **日期**：2027-01-01
- **模块**：`tooling`（`scripts/rebuild.sh`、`scripts/test_rebuild_global_link.sh`）
- **关联设计**：[2026-12-31-rebuild-reopen-desktop-design.md](./2026-12-31-rebuild-reopen-desktop-design.md)

## 1. 问题现象与根因分析

### 1.1 故障现象

在 macOS 上运行 `./scripts/rebuild.sh`（停掉正在运行的 Desktop App 后自动后台重新打开阶段）报错中止：

```text
scripts/rebuild.sh: line 484: APP_DEST: unbound variable
```

### 1.2 直接根因（macOS `/bin/bash` 3.2.57 变量名解析缺陷）

1. `scripts/rebuild.sh` 使用 `#!/usr/bin/env bash`（macOS 默认解析为 `/bin/bash`，GNU bash 3.2.57），且第 47 行开启了 `set -euo pipefail`。
2. 第 484 行源码为：
   ```bash
   echo "已重新打开 -> $APP_DEST（后台启动）"
   ```
   其中 `$APP_DEST` 未用花括号界定边界，且紧跟全角左括号 `（`（UTF-8 编码 `0xEF 0xBC 0x88`）。
3. bash 3.2 在扫描无花括号变量名（`$VAR`）时不具备 UTF-8 多字节字符边界意识：遇到紧随标识符后的非 ASCII 首字节（如 `0xEF`）会将其吞入变量名，使变量名被解析为 `APP_DEST\xef`（单独的 `0xEF` 为非法 UTF-8 字节，终端渲染为替换符 ``）。
4. 在 `set -u`（`nounset`）开启下，引用未定义变量 `APP_DEST\xef` 立即触发 `unbound variable` 并使脚本非零退出；即便在 `set +u` 下，也会静默展开为空串并输出残缺字节（`0xBC 0x88` 乱码），丢失原本路径。

### 1.3 同类隐患全量排查

对全仓库所有 `.sh` 文件的非注释行扫描正则 `\$[A-Za-z_][A-Za-z0-9_]*[^\x00-\x7f]`，共命中 **6 处**，全部位于 `scripts/rebuild.sh`：

| 行号 | 所属函数 | 现状代码 |
|---|---|---|
| 484 | `reopen_desktop_app_if_killed` | `echo "已重新打开 -> $APP_DEST（后台启动）"` |
| 710 | `cleanup_legacy_kanban` | `warn "保留 $LEGACY_KANBAN_BIN：以下监督清单仍指向它，删了看板就起不来（重装/升级 App 后由 harness 自动改写清单）："` |
| 716 | `cleanup_legacy_kanban` | `echo "遗留清理 -> $LEGACY_KANBAN_BIN（看板已并入 yi-agent kanban）"` |
| 718 | `cleanup_legacy_kanban` | `warn "遗留清理失败：$LEGACY_KANBAN_BIN（权限不足？不影响本次构建）"` |
| 726 | `cleanup_legacy_kanban` | `echo "遗留清理 -> $LEGACY_KANBAN_SKILL（下次启动 yi-agent 时释放内置版到系统层）"` |
| 728 | `cleanup_legacy_kanban` | `warn "遗留清理失败：$LEGACY_KANBAN_SKILL（权限不足？不影响本次构建）"` |

### 1.4 为什么现有测试未能拦截（测试盲区根因）

`scripts/test_rebuild_global_link.sh` 第 12 行本来声明了 `set -uo pipefail`，但其 `load_script()` 函数（第 68 行）在 source `rebuild.sh` 后执行了：

```bash
set +e +u +o pipefail
```

注释原意只是关闭 `-e`（防止「预期失败」的用例让测试进程静默退出），却一并关闭了 `-u` 和 `-o pipefail`。结果所有被测函数在子 shell 中运行时都处于 `set +u` 状态：上述 6 处代码在测试时虽然已经被 bash 3.2 错误展开为空串与残缺乱码，但因为不触发 `unbound variable` 且输出被重定向到 `>/dev/null 2>&1`，测试全部绿灯通过。

## 2. 修复方案与行为规范

### 2.1 修复 `scripts/rebuild.sh` 全部 6 处无花括号变量展开

将 `scripts/rebuild.sh` 中上述 6 处 `$VAR` 统一改为花括号形式 `${VAR}`：

- 第 484 行：`echo "已重新打开 -> ${APP_DEST}（后台启动）"`
- 第 710 行：`warn "保留 ${LEGACY_KANBAN_BIN}：以下监督清单仍指向它，删了看板就起不来（重装/升级 App 后由 harness 自动改写清单）："`
- 第 716 行：`echo "遗留清理 -> ${LEGACY_KANBAN_BIN}（看板已并入 yi-agent kanban）"`
- 第 718 行：`warn "遗留清理失败：${LEGACY_KANBAN_BIN}（权限不足？不影响本次构建）"`
- 第 726 行：`echo "遗留清理 -> ${LEGACY_KANBAN_SKILL}（下次启动 yi-agent 时释放内置版到系统层）"`
- 第 728 行：`warn "遗留清理失败：${LEGACY_KANBAN_SKILL}（权限不足？不影响本次构建）"`

### 2.2 恢复 `scripts/test_rebuild_global_link.sh` 的 `-u` 与 `pipefail` 护栏

- 将 `load_script()` 第 68 行由 `set +e +u +o pipefail` 改为 `set +e`（与文件顶部第 12 行 `set -uo pipefail` 保持一致），使测试进程及各子 shell 均在 `nounset`（`-u`）与 `pipefail` 开启的环境下运行被测函数。
- 若恢复 `-u` 后测试脚手架本身存在未初始化变量引用，仅在测试脚手架处补齐默认值，不得重新关闭 `-u`。

### 2.3 新增静态门禁与输出断言

在 `scripts/test_rebuild_global_link.sh` 中补充两类防回归门禁：

1. **静态模式门禁（紧接用例 0 `sh -n` 门禁之后）**：
   - 使用 `python3`（若不可用则降级失败并明确提示）扫描 `scripts/*.sh` 的所有非注释行，检查是否存在 `\$[A-Za-z_][A-Za-z0-9_]*[^\x00-\x7f]`（未加花括号的变量名紧跟非 ASCII 字符）。
   - 命中任何一行即 `bad` 并打印命中的 `file:line` 与原文，彻底防止后续在任意 `scripts/*.sh` 中再次引入同类 bash 3.2 问题。
2. **`reopen_desktop_app_if_killed` 输出验证**：
   - 在用例 11b 中捕获标准输出，验证在 `set -euo pipefail` 子 shell 下退出码为 `0`，且标准输出精确包含 `已重新打开 -> ${fake_app}（后台启动）`（确认路径未被吞掉且无乱码）。

### 2.4 项目进度同步

在 `docs/project-management/tooling.md` 的 `rebuild.sh` 相关条目或新增条目中记录该次 bash 3.2 兼容性修复与静态门禁判据，并按规范同步 `docs/project-management/README.md` 计数（若新增条目）。

## 3. 全局约束

- **POSIX `sh -n` 兼容性**：`scripts/rebuild.sh` 必须持续通过 `sh -n scripts/rebuild.sh`（macOS `/bin/sh` 为 bash 3.2 POSIX 模式），严禁引入 `[[ ]]` 或进程替换 `< <(...)`。
- **bash 3.2 + `set -euo pipefail` 兼容**：所有修复与测试必须在 macOS 系统默认 `/bin/bash`（GNU bash 3.2.57）下以 `set -u` 开启运行通过。
- **不触碰真实本机环境**：所有自动化测试必须继续使用临时目录与 `REBUILD_*` 环境变量隔离，不得修改 `/Applications/yi-agent.app`、`/opt/homebrew/bin/yi-agent` 或真实 `$HOME`。
- **最小改动范围**：仅修复变量花括号边界、恢复测试 `-u` 护栏并添加静态门禁，不顺手重构 `rebuild.sh` 其他无关逻辑。

## 4. 验证标准

1. `sh -n scripts/rebuild.sh` 退出码为 `0`。
2. `/bin/bash scripts/test_rebuild_global_link.sh` 全部用例通过（含新增的静态门禁与输出断言），0 失败。
3. 在 `/bin/bash -euo pipefail` 下直接 source 并调用 `reopen_desktop_app_if_killed` 与 `cleanup_legacy_kanban`（隔离 fixture），退出码均为 `0` 且输出含完整路径、无替换符 `` 或残缺 UTF-8 字节。
