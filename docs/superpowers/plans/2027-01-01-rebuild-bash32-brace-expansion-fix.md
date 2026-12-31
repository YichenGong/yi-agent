# `rebuild.sh` macOS bash 3.2 无花括号变量紧跟非 ASCII 字符修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 `scripts/rebuild.sh` 中全部 6 处未加花括号的 `$VAR` 紧跟非 ASCII 字符在 macOS bash 3.2 + `set -u` 下报 `unbound variable` 的故障，同时恢复测试脚本的 `-u`/`pipefail` 护栏并新增 `scripts/*.sh` 静态防回归门禁。

**Architecture:** 先在 `scripts/test_rebuild_global_link.sh` 中恢复 `load_script` 的 `set -u` 与 `pipefail` 护栏、补充 `reopen_desktop_app_if_killed` 输出断言及 `scripts/*.sh` 静态模式扫描门禁，在修复前确认精准红灯；再将 `scripts/rebuild.sh` 中 6 处 `$VAR` 改为 `${VAR}`，验证 `/bin/bash` 与 `sh -n` 全绿；最后同步更新 `docs/project-management/` 记录。

**Tech Stack:** macOS `/bin/bash` (GNU bash 3.2.57), POSIX `/bin/sh`, Python 3 (test static gate).

## Global Constraints

- `scripts/rebuild.sh` 必须持续通过 `sh -n scripts/rebuild.sh`（macOS `/bin/sh` 为 bash 3.2 POSIX 模式），严禁引入 `[[ ]]` 或进程替换 `< <(...)`。
- 所有修复与测试必须在 macOS 系统默认 `/bin/bash`（GNU bash 3.2.57）下以 `set -u` 开启运行通过。
- 所有自动化测试必须继续使用临时目录与 `REBUILD_*` 环境变量隔离，不得修改 `/Applications/yi-agent.app`、`/opt/homebrew/bin/yi-agent` 或真实 `$HOME`。
- 仅修复变量花括号边界、恢复测试 `-u` 护栏并添加静态门禁，不顺手重构 `rebuild.sh` 其他无关逻辑。

---

### Task 1: 恢复测试 `set -uo pipefail` 护栏、补充输出断言与静态门禁，并修复 `scripts/rebuild.sh` 全部 6 处变量展开

**Files:**
- Modify: `scripts/test_rebuild_global_link.sh:36-70`
- Modify: `scripts/test_rebuild_global_link.sh:433-443`
- Modify: `scripts/rebuild.sh:484`
- Modify: `scripts/rebuild.sh:710-728`

**Interfaces:**
- Consumes: `scripts/rebuild.sh` 中的 `reopen_desktop_app_if_killed`、`cleanup_legacy_kanban`；`scripts/test_rebuild_global_link.sh` 中的 `ok`、`bad`、`expect_exit`、`load_script`、`HERE`。
- Produces: 修复后的 `scripts/rebuild.sh`（全部 6 处 `${VAR}` 展开）及开启 `-u` 护栏与静态门禁的 `scripts/test_rebuild_global_link.sh`。

- [ ] **Step 1: 在 `scripts/test_rebuild_global_link.sh` 中添加静态模式门禁、恢复 `load_script` 的 `-u -o pipefail`，并在用例 11b 中验证输出内容**

在 `scripts/test_rebuild_global_link.sh` 第 36 行（用例 0 `sh -n` 门禁）后添加用例 0b（扫描 `scripts/*.sh` 非注释行中无花括号 `$VAR` 紧跟非 ASCII 字符）：

```bash
# --- 用例 0b：禁止 scripts/*.sh 出现无花括号 $VAR 紧跟非 ASCII 字符 -----------
# macOS 默认 /bin/bash 为 bash 3.2.57，解析无花括号变量名时不识别 UTF-8 多字节
# 边界：`$VAR（` 或 `$VAR：` 会把首字节（如 0xEF）吞进变量名，在 `set -u` 下直接
# 报 `VAR: unbound variable`，在 `set +u` 下静默展开为空串与乱码。
unbraced_non_ascii="$(
  python3 - "$HERE" <<'PY'
import os, re, sys
scripts_dir = sys.argv[1]
pat = re.compile(r"\$[A-Za-z_][A-Za-z0-9_]*[^\x00-\x7f]")
hits = []
for fn in sorted(os.listdir(scripts_dir)):
    if not fn.endswith(".sh"):
        continue
    p = os.path.join(scripts_dir, fn)
    if not os.path.isfile(p):
        continue
    with open(p, "r", encoding="utf-8") as f:
        for i, line in enumerate(f, 1):
            if line.lstrip().startswith("#"):
                continue
            if pat.search(line):
                hits.append(f"{fn}:{i}: {line.rstrip()}")
if hits:
    print("\n".join(hits))
    sys.exit(1)
PY
)"
if [ $? -eq 0 ]; then
  ok "scripts/*.sh have no unbraced \$VAR followed by non-ASCII chars"
else
  bad "scripts/*.sh have unbraced \$VAR followed by non-ASCII chars (breaks macOS bash 3.2 under set -u):
$unbraced_non_ascii"
fi
```

将 `scripts/test_rebuild_global_link.sh` 第 63–69 行的 `load_script()` 从 `set +e +u +o pipefail` 改为仅关闭 `-e`（保留 `-u` 与 `-o pipefail`）：

```bash
load_script() { # load_script <profile>
  PROFILE="$1"
  # shellcheck source=/dev/null
  . "$SCRIPT"
  PROFILE="$1"
  # 只关 -e（预期失败的用例不能让测试进程静默退出），保留 -u -o pipefail，
  # 否则 bash 3.2 下的 unbound variable（如 $VAR 紧跟中文标点）会被测试漏掉。
  set +e
}
```

将 `scripts/test_rebuild_global_link.sh` 第 433–443 行的用例 11b 改为在 `set -euo pipefail` 子 shell 中捕获输出并断言完整中文提示：

```bash
# 11b) reopen_desktop_app_if_killed：KILLED_DESKTOP_APP=1 时后台拉起（open -g）
rm -f "$open_log"
KILLED_DESKTOP_APP=1
reopen_out="$( ( set -euo pipefail; reopen_desktop_app_if_killed ) 2>&1 )"
expect_exit "reopen: exits 0 when KILLED_DESKTOP_APP=1" 0 $?
if [ -f "$open_log" ] && [ "$(cat "$open_log")" = "-g $fake_app" ]; then
  ok "reopen: invokes open -g <APP_DEST>"
else
  bad "reopen: expected '-g $fake_app' in log, got '$(cat "$open_log" 2>/dev/null)'"
fi
if [ "$reopen_out" = "已重新打开 -> ${fake_app}（后台启动）" ]; then
  ok "reopen: prints intact path with fullwidth parens under set -euo pipefail"
else
  bad "reopen: unexpected output under set -euo pipefail: '$reopen_out'"
fi
```

- [ ] **Step 2: 运行测试确认在修复前精准失败**

Run: `/bin/bash scripts/test_rebuild_global_link.sh`
Expected: FAIL，至少报出：
- `scripts/*.sh have unbraced $VAR followed by non-ASCII chars`（列出 `rebuild.sh` 的 6 处行号：484, 710, 716, 718, 726, 728）
- `cleanup_legacy_kanban` 相关用例因 `LEGACY_KANBAN_BIN: unbound variable` / `LEGACY_KANBAN_SKILL: unbound variable` 失败
- `reopen: exits 0 when KILLED_DESKTOP_APP=1` 与 `reopen: prints intact path ...` 因 `APP_DEST: unbound variable` 失败

- [ ] **Step 3: 修复 `scripts/rebuild.sh` 中的全部 6 处无花括号变量展开**

修改 `scripts/rebuild.sh` 第 484 行：

```bash
  if "$OPEN_CMD" -g "$APP_DEST"; then
    echo "已重新打开 -> ${APP_DEST}（后台启动）"
  else
```

修改 `scripts/rebuild.sh` 第 704–731 行 `cleanup_legacy_kanban` 中的 5 处：

```bash
cleanup_legacy_kanban() {
  if [ -e "$LEGACY_KANBAN_BIN" ] || [ -L "$LEGACY_KANBAN_BIN" ]; then
    local stale
    stale="$(stale_manifests_referencing_legacy_bin)"
    if [ -n "$stale" ]; then
      # 清单还指着它 -> 不删。告诉用户要么重启 App（新版会自动改写），要么重装 App。
      warn "保留 ${LEGACY_KANBAN_BIN}：以下监督清单仍指向它，删了看板就起不来（重装/升级 App 后由 harness 自动改写清单）："
      local m
      while IFS= read -r m; do
        printf '  %s\n' "$m"
      done <<< "$stale"
    elif rm -f "$LEGACY_KANBAN_BIN" 2>/dev/null; then
      echo "遗留清理 -> ${LEGACY_KANBAN_BIN}（看板已并入 yi-agent kanban）"
    else
      warn "遗留清理失败：${LEGACY_KANBAN_BIN}（权限不足？不影响本次构建）"
    fi
  fi

  if [ -f "$LEGACY_KANBAN_SKILL" ]; then
    if rm -f "$LEGACY_KANBAN_SKILL" 2>/dev/null; then
      # 只在目录空了才删；目录里还有用户自己的东西（备份、草稿）就留着。
      rmdir "$(dirname "$LEGACY_KANBAN_SKILL")" 2>/dev/null || true
      echo "遗留清理 -> ${LEGACY_KANBAN_SKILL}（下次启动 yi-agent 时释放内置版到系统层）"
    else
      warn "遗留清理失败：${LEGACY_KANBAN_SKILL}（权限不足？不影响本次构建）"
    fi
  fi
}
```

- [ ] **Step 4: 运行语法检查与完整测试确认全部通过**

Run: `sh -n scripts/rebuild.sh && /bin/bash scripts/test_rebuild_global_link.sh`
Expected:
- `sh -n scripts/rebuild.sh` 退出码 `0`
- `/bin/bash scripts/test_rebuild_global_link.sh` 全部通过（46 passed，0 failed）

- [ ] **Step 5: 提交代码改动**

```bash
git add scripts/rebuild.sh scripts/test_rebuild_global_link.sh
git commit -m "fix(scripts): brace-expand vars before non-ASCII chars for macOS bash 3.2"
```

---

### Task 2: 更新项目进度文档并做最终验证

**Files:**
- Modify: `docs/project-management/tooling.md`
- Modify: `docs/project-management/README.md`（若在 `tooling.md` 中新增条目则同步计数）

**Interfaces:**
- Consumes: Task 1 提交的修复与 `/bin/bash scripts/test_rebuild_global_link.sh` 通过计数。
- Produces: 更新后的 `docs/project-management/tooling.md`（及必要时的 `README.md` 计数）。

- [ ] **Step 1: 在 `docs/project-management/tooling.md` 中记录修复与静态门禁**

在 `docs/project-management/tooling.md` 的 `## Features` 末尾补充一条已完成项（状态 `[x]`，附可验证判据与设计链接）：

```markdown
- [x] `rebuild.sh` macOS bash 3.2 无花括号变量紧跟非 ASCII 字符修复与防回归门禁 — macOS 默认 `/bin/bash`（bash 3.2.57）解析 `$VAR` 时不识别 UTF-8 多字节边界，紧跟全角括号/冒号等非 ASCII 字符会把首字节吞入变量名并在 `set -u` 下报 `unbound variable`；现已将 `scripts/rebuild.sh` 全部 6 处改为 `${VAR}`，并在 `scripts/test_rebuild_global_link.sh` 中恢复 `load_script` 的 `set -u -o pipefail` 护栏及新增 `scripts/*.sh` 静态扫描门禁。判据：`sh -n scripts/rebuild.sh && /bin/bash scripts/test_rebuild_global_link.sh`（46 passed） — [设计](../superpowers/specs/2027-01-01-rebuild-bash32-brace-expansion-fix-design.md)
```

若 `docs/project-management/README.md` 中 `tooling.md` 的已完成/总计条目数发生变化，同步将对应计数加 1，保持与 `tooling.md` 中 `[x]` / `[ ]` 条数严格一致。

- [ ] **Step 2: 最终验证并提交**

Run:
```bash
sh -n scripts/rebuild.sh && /bin/bash scripts/test_rebuild_global_link.sh
```
Expected: 退出码 `0`，46 passed，0 failed。

然后提交文档更新：
```bash
git add docs/project-management/tooling.md docs/project-management/README.md
git commit -m "docs(tooling): record rebuild.sh bash 3.2 brace-expansion fix"
```
