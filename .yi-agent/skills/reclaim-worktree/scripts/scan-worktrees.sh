#!/usr/bin/env bash
# 扫描仓库内所有 worktree，输出「大小 / 是否已合入 main / 是否脏 / 卡片状态 / 是否有进程占用」。
# 只读，不做任何删除。可在主仓库或任意 worktree 里运行（自动解析主仓库根）。
set -uo pipefail

main_root="$(dirname "$(git rev-parse --path-format=absolute --git-common-dir)")"
board="$main_root/.yi-agent/superpowers-kanban/board.json"
holder="$main_root/.yi-agent/superpowers-kanban/merge.lock.holder"

python3 - "$main_root" "$board" "$holder" <<'PY'
import json, os, subprocess, sys

root, board_path, holder_path = sys.argv[1], sys.argv[2], sys.argv[3]

cards = {}
if os.path.isfile(board_path):
    for c in json.load(open(board_path)).get("cards", []):
        cards[c["id"]] = c.get("state", "?")

locker = ""
if os.path.isfile(holder_path):
    try:
        locker = json.load(open(holder_path)).get("card_id", "")
    except Exception:
        pass

# 每个 worktree cwd 上的进程（lsof 一次扫完，按路径前缀匹配）
cwd_procs = []
try:
    out = subprocess.run(["lsof", "-d", "cwd", "-Fn"], capture_output=True, text=True).stdout
    pid = None
    for line in out.splitlines():
        if line.startswith("p"):
            pid = line[1:]
        elif line.startswith("n") and root in line:
            cwd_procs.append((pid, line[1:]))
except FileNotFoundError:
    pass

wts = subprocess.run(["git", "worktree", "list", "--porcelain"], capture_output=True, text=True, cwd=root).stdout
print(f"{'大小':>6} | {'合入':4} | {'工作区':4} | {'卡片':12} | {'锁':2} | {'进程':4} | 路径")
for block in wts.strip().split("\n\n"):
    lines = block.splitlines()
    if not lines:
        continue
    path = lines[0][len("worktree "):]
    if path == root:
        continue
    branch = next((l[len("branch refs/heads/"):] for l in lines if l.startswith("branch ")), "(detached)")
    merged = subprocess.run(["git", "merge-base", "--is-ancestor", branch, "main"], cwd=root).returncode == 0 if branch != "(detached)" else False
    dirty = bool(subprocess.run(["git", "-C", path, "status", "--porcelain"], capture_output=True, text=True).stdout.strip())
    size = subprocess.run(["du", "-sh", path], capture_output=True, text=True).stdout.split("\t")[0] if os.path.isdir(path) else "MISSING"
    rel = os.path.relpath(path, root)
    state = next((st for cid, st in cards.items() if cid[:36] in rel), "-")
    locked = "Y" if locker and locker[:36] in rel else "-"
    procs = len({p for p, c in cwd_procs if c.startswith(path + "/") or c == path})
    print(f"{size:>6} | {'Y' if merged else 'N':4} | {'DIRTY' if dirty else 'clean':4} | {state:12} | {locked:2} | {procs:<4} | {rel}")
PY

if [ -f "$holder" ]; then
  echo "-- merge.lock.holder: $(tr -d '\n' < "$holder")"
fi
