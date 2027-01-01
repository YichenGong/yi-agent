#!/usr/bin/env python3
"""回收 cargo target 目录里的**可证明无用**的垃圾，而不是整体 `cargo clean`。

这是 `reclaim-target.sh` 的唯一实现真源：薄 bash 入口只负责检查 `python3`
并 `exec` 本文件。仅依赖 Python 3 标准库，单进程完成全部扫描与清理。

判据奇偶、输出字段、退出码与原来的 bash + 内嵌 Python 实现逐行对齐
（`test_reclaim_target.sh` 是零修改的行为验收基线）。
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

PROG = "reclaim-target"
UNITS = ("B", "KiB", "MiB", "GiB", "TiB")
HEX_DIGITS = set("0123456789abcdef")
# D6 无条件保留的最新 hash 数：覆盖 `cargo build` 与 `cargo test --all-features`
# 双组合，并 100% 保护稳定第三方依赖。
KEEP_HASHES = 2
_NONNEG_RE = re.compile(r"^[0-9]+$")

HELP = """\
回收 cargo target 目录里的**可证明无用**的垃圾，而不是整体 `cargo clean`。

为什么需要它（2026-11-07 实测，见 docs/superpowers/specs/
2026-11-07-build-disk-usage-design.md）：

  macOS 上 dev/test profile 默认 `split-debuginfo = "unpacked"`，rustc 把每个
  codegen unit 的 DWARF 留在 `deps/<crate>-<hash>.<mid>.<idx>.rcgu.o`。文件名
  带 hash，hash 随依赖图 / feature 组合变化，于是**旧 hash 的 `.o` 永久残留**：
  cargo 重编同 hash 的单元会覆盖同名文件，但换 hash 后就再也不碰旧文件。

  主仓库实测快照（20:40，未按 inode 去重）：`.rcgu.o` 268,571 个 47.1 GB、
  `.rlib` 3,517 个 30.7 GB、dSYM 339 个 27.6 GB（陈旧 19.8 GB）、二进制
  574 个 13.0 GB（陈旧 10.6 GB）。绝对值随构建历史大幅变化，不要当阈值。

  安全性的证据（实测，不是推断）：`find target/debug/deps -name '*.rcgu.o'
  -delete` 之后 `cargo build -p yi-agent-tools` **1.6 秒完成且不触发重编**。
  说明 cargo 从不读这些 `.o`——它们只在同一次编译的链接步骤里被用到，
  编译产物（rlib / 可执行文件）落盘后即可丢。

注意：这个脚本本身不是必需的修复。`[profile.dev] split-debuginfo = "packed"`
让新构建不再产生 `.o`；本脚本负责清理历史上已经堆积的存量。

六项判据：
  D1 旧增量会话 —— incremental/ 下每个单元目录只留最新会话
  D2 孤儿与未被引用 `.o` —— 无同名 rlib 即孤儿；否则按二进制 N_OSO 引用集判定
  D3 `--prune-units=N` —— 每个 crate 只留最新 N 个单元目录（默认关：
                          实测 27→1 会让重编从 0.85s 变 3.22s）
  D4 陈旧二进制与 dSYM —— 同一 (crate, 目标类型) 只留最新一个
  D5 `--max-age-days N` —— 过期增量单元目录（目录及内部文件最大 mtime >= N 天）
  D6 `--max-age-days N` —— 旧世代 `.rlib`/`.rmeta`/`build/`（同 crate 保留最新 2 个 hash）

用法：
  bash scripts/reclaim-target.sh                 # 预演（默认，只报告不删）
  bash scripts/reclaim-target.sh --apply         # 真的删
  （每个 target 自动带上隔离的 msrv 子目录 <target>/msrv-check，无需额外开关）
  --include-worktrees     同时清 .worktrees/* 与 .worktrees/kanban/* 的 target
  --target DIR            只清指定 target 目录
  --skip-incremental      跳过 D1
  --skip-deps             跳过 D2、D4 与 D6
  --skip-rcgu-o           仅跳过 D2（.rcgu.o 扫描），保留 D4 与 D6
  --max-age-days N        启用 D5/D6，清理超过 N 天的过期单元与旧世代库产物（默认 0 关闭）
  --auto                  自动回收预设：等价于 --apply --skip-rcgu-o --max-age-days 7
  --prune-units N         启用 D3，每个 crate 留最新 N 个单元目录
  --min-age N             跳过 mtime 在 N 秒以内的候选（默认 600）
  --force                 编译锁被持有时仍执行

退出码：0 = 正常（预演或清理成功）；1 = 有参数错误或被并发护栏拦下。"""


def say(message: str) -> None:
    print(message)


def human(num_bytes: int) -> str:
    """字节数转人类可读（与原 awk 实现一致：%.1f + 单位）。"""
    value = float(num_bytes)
    idx = 0
    while value >= 1024 and idx < len(UNITS) - 1:
        value /= 1024
        idx += 1
    return f"{value:.1f} {UNITS[idx]}"


def dir_mebibytes(path: str) -> int:
    """`du -sm` 的 MiB 数（失败按 0 处理）。"""
    try:
        out = subprocess.run(["du", "-sm", path], capture_output=True, text=True).stdout
    except OSError:
        return 0
    first = out.split("\t", 1)[0].strip()
    return int(first) if first.isdigit() else 0


def tree_size(path: str) -> int:
    """目录下所有普通文件（lstat，不跟随符号链接）的字节总和。"""
    total = 0
    for root_dir, _dirs, names in os.walk(path):
        for name in names:
            try:
                total += os.lstat(os.path.join(root_dir, name)).st_size
            except OSError:
                pass
    return total


def _walk_counts(path: str) -> tuple[int, int]:
    """(文件数, 字节数)。文件先计数、后 lstat —— 与 D1 原实现一致。"""
    files = 0
    size = 0
    for root_dir, _dirs, names in os.walk(path):
        for name in names:
            try:
                files += 1
                size += os.lstat(os.path.join(root_dir, name)).st_size
            except OSError:
                pass
    return files, size


# ---------------------------------------------------------------------------
# D1: incremental/<crate>-<hash>/s-<id> —— 每个「编译单元目录」内只留 mtime
# 最新的一个会话，其余整目录删。
#
# 注意层级：<crate>-<hash> 是编译单元（hash 覆盖 feature 组合/依赖/profile），
# s-<id> 才是会话。只删会话、不动单元目录本身，因此零重编代价（spec §7.3）。
# ---------------------------------------------------------------------------


def _stale_incremental_sessions(root: str):
    """D1 判据：每个编译单元目录里除最新会话之外的 s-* 会话目录。"""
    for prof in os.listdir(root):
        inc = os.path.join(root, prof, "incremental")
        if not os.path.isdir(inc):
            continue
        for unit in os.scandir(inc):
            if not unit.is_dir():
                continue
            sessions = [
                s for s in os.scandir(unit.path) if s.is_dir() and s.name.startswith("s-")
            ]
            if len(sessions) < 2:
                continue
            sessions.sort(key=lambda s: s.stat().st_mtime)
            yield from sessions[:-1]


def scan_incremental(root: str) -> tuple[int, int, int]:
    """D1 预演统计 -> (dirs, files, bytes)。"""
    dirs = files = size = 0
    for stale in _stale_incremental_sessions(root):
        dirs += 1
        f, b = _walk_counts(stale.path)
        files += f
        size += b
    return dirs, files, size


def apply_incremental(root: str) -> tuple[int, int]:
    """D1 实际删除 -> (removed_dirs, freed_bytes)。"""
    removed = freed = 0
    for stale in _stale_incremental_sessions(root):
        size = tree_size(stale.path)
        try:
            shutil.rmtree(stale.path)
            removed += 1
            freed += size
        except OSError:
            pass
    return removed, freed


# ---------------------------------------------------------------------------
# D5: --max-age-days N —— 清理超过 N 天未更新的 incremental/<unit>/ 整个单元目录。
# 活跃时间取目录本身及其全部子文件的最大 mtime，避免误删仍在写入的单元。
# ---------------------------------------------------------------------------


def _expired_units(root: str, max_days: int, min_age: int, mode: str) -> tuple[int, int, int]:
    now = time.time()
    cutoff = now - max_days * 86400
    dirs = files = size = 0
    if max_days <= 0:
        return dirs, files, size
    for prof in sorted(os.listdir(root)):
        inc = os.path.join(root, prof, "incremental")
        if not os.path.isdir(inc):
            continue
        for unit in os.scandir(inc):
            if not unit.is_dir(follow_symlinks=False):
                continue
            try:
                latest = unit.stat(follow_symlinks=False).st_mtime
            except OSError:
                continue
            u_files = 0
            u_bytes = 0
            for r, _ds, fs in os.walk(unit.path):
                try:
                    rmt = os.lstat(r).st_mtime
                    if rmt > latest:
                        latest = rmt
                except OSError:
                    pass
                for f in fs:
                    p = os.path.join(r, f)
                    try:
                        st = os.lstat(p)
                        u_files += 1
                        u_bytes += st.st_size
                        if st.st_mtime > latest:
                            latest = st.st_mtime
                    except OSError:
                        pass
            if latest > cutoff:
                continue
            if min_age > 0 and now - latest < min_age:
                continue
            if mode == "apply":
                try:
                    shutil.rmtree(unit.path)
                except OSError:
                    continue
            dirs += 1
            files += u_files
            size += u_bytes
    return dirs, files, size


def scan_expired_units(root: str, max_days: int, min_age: int) -> tuple[int, int, int]:
    return _expired_units(root, max_days, min_age, "dry")


def apply_expired_units(root: str, max_days: int, min_age: int) -> tuple[int, int, int]:
    return _expired_units(root, max_days, min_age, "apply")


# ---------------------------------------------------------------------------
# D6: --max-age-days N —— 清理旧世代库产物（deps/*.rlib|*.rmeta|*.d 及对应
# .fingerprint）与 build/<pkg>-<hash>/。
#
# 安全规则：同一 crate 前缀下按最大 mtime 降序，无条件保留最新 2 个 hash，
# 仅删除排名第 3 及之后且超过 N 天的旧世代。
# ---------------------------------------------------------------------------


@dataclass
class LibStats:
    hashes: int = 0
    files: int = 0
    files_bytes: int = 0
    bdirs: int = 0
    bdirs_bytes: int = 0


def _is_hash16(token: str) -> bool:
    return len(token) == 16 and all(c in HEX_DIGITS for c in token)


def _dir_stats(path: str) -> tuple[float, int]:
    """目录的最大 mtime（自身 + 全部子项）与总字节数。"""
    latest = 0.0
    total = 0
    try:
        latest = os.lstat(path).st_mtime
    except OSError:
        pass
    for r, _ds, fs in os.walk(path):
        try:
            rmt = os.lstat(r).st_mtime
            if rmt > latest:
                latest = rmt
        except OSError:
            pass
        for f in fs:
            p = os.path.join(r, f)
            try:
                st = os.lstat(p)
                total += st.st_size
                if st.st_mtime > latest:
                    latest = st.st_mtime
            except OSError:
                pass
    return latest, total


def _expire_library_generations(
    pdir: str, cutoff: float, min_age: int, mode: str, now: float, stats: LibStats
) -> None:
    """D6a: deps/ 下的 .rlib / .rmeta（连带同前缀 .d 及 .fingerprint/<pkg>-<hash>）。"""
    deps = os.path.join(pdir, "deps")
    if not os.path.isdir(deps):
        return
    froot = os.path.join(pdir, ".fingerprint")
    # 索引 fingerprint 目录：hash -> [dir_path, ...]
    fp_by_hash: dict[str, list[str]] = {}
    if os.path.isdir(froot):
        for ent in os.scandir(froot):
            if not ent.is_dir(follow_symlinks=False) or "-" not in ent.name:
                continue
            _pkg, _sep, h = ent.name.rpartition("-")
            if _is_hash16(h):
                fp_by_hash.setdefault(h, []).append(ent.path)

    # 收集库产物分组：stem -> hash -> {"latest": float, "files": [(path, size)]}
    groups: dict[str, dict[str, dict]] = {}
    d_files: dict[tuple[str, str], list[tuple[str, int, float]]] = {}
    for e in os.scandir(deps):
        if not e.is_file(follow_symlinks=False):
            continue
        name = e.name
        if name.endswith(".rlib"):
            base, kind = name[:-5], "lib"
        elif name.endswith(".rmeta"):
            base, kind = name[:-6], "lib"
        elif name.endswith(".d"):
            base, kind = name[:-2], "d"
        else:
            continue
        if "-" not in base:
            continue
        stem, _sep, h = base.rpartition("-")
        if not stem or not _is_hash16(h):
            continue
        try:
            st = e.stat(follow_symlinks=False)
        except OSError:
            continue
        if kind == "d":
            d_files.setdefault((stem, h), []).append((e.path, st.st_size, st.st_mtime))
        else:
            rec = groups.setdefault(stem, {}).setdefault(h, {"latest": 0.0, "files": []})
            rec["files"].append((e.path, st.st_size))
            if st.st_mtime > rec["latest"]:
                rec["latest"] = st.st_mtime

    for stem, by_hash in groups.items():
        # hash 的活跃时间取同前缀 .rlib/.rmeta/.d 的最大 mtime，因此排序前必须
        # 把 .d 的 mtime 也折叠进 rec["latest"] —— 否则刚写出的 .d 保护不了它
        # 所属的 hash，该 hash 会被当作过期旧世代连 .d 一起删掉（spec §3.1 D6a）。
        for h, rec in by_hash.items():
            for _dp, _dsz, dmt in d_files.get((stem, h), []):
                if dmt > rec["latest"]:
                    rec["latest"] = dmt
        ranked = sorted(by_hash.items(), key=lambda kv: -kv[1]["latest"])
        for h, rec in ranked[KEEP_HASHES:]:
            latest = rec["latest"]
            if latest > cutoff:
                continue
            if min_age > 0 and now - latest < min_age:
                continue
            victims = list(rec["files"])
            for dp, dsz, _dmt in d_files.get((stem, h), []):
                victims.append((dp, dsz))
            fp_dirs = fp_by_hash.get(h, [])
            if mode == "apply":
                rm_any = False
                for vp, vsz in victims:
                    try:
                        os.unlink(vp)
                        stats.files += 1
                        stats.files_bytes += vsz
                        rm_any = True
                    except OSError:
                        pass
                # 只有真的删掉了至少一个 deps 产物才删 .fingerprint：全失败时
                # 保留 fingerprint，避免留下「rlib 还在但 fingerprint 没了」的
                # 半删状态与计数不一致。
                if rm_any:
                    for fpd in fp_dirs:
                        if os.path.isdir(fpd):
                            _l, fsz = _dir_stats(fpd)
                            try:
                                shutil.rmtree(fpd)
                                stats.files_bytes += fsz
                            except OSError:
                                pass
                    stats.hashes += 1
            else:
                stats.hashes += 1
                stats.files += len(victims)
                stats.files_bytes += sum(vsz for _vp, vsz in victims)
                for fpd in fp_dirs:
                    if os.path.isdir(fpd):
                        _l, fsz = _dir_stats(fpd)
                        stats.files_bytes += fsz


def _expire_build_generations(
    pdir: str, cutoff: float, min_age: int, mode: str, now: float, stats: LibStats
) -> None:
    """D6b: build/<pkg>-<hash>/ 每个 pkg 只留最新 KEEP_HASHES 个且未过期的。"""
    broot = os.path.join(pdir, "build")
    if not os.path.isdir(broot):
        return
    bgroups: dict[str, list[tuple[float, int, str]]] = {}
    for e in os.scandir(broot):
        if not e.is_dir(follow_symlinks=False) or "-" not in e.name:
            continue
        pkg, _sep, h = e.name.rpartition("-")
        if not pkg or not _is_hash16(h):
            continue
        latest, sz = _dir_stats(e.path)
        bgroups.setdefault(pkg, []).append((latest, sz, e.path))
    for _pkg, items in bgroups.items():
        items.sort(key=lambda x: -x[0])
        for latest, sz, path in items[KEEP_HASHES:]:
            if latest > cutoff:
                continue
            if min_age > 0 and now - latest < min_age:
                continue
            if mode == "apply":
                try:
                    shutil.rmtree(path)
                    stats.bdirs += 1
                    stats.bdirs_bytes += sz
                except OSError:
                    pass
            else:
                stats.bdirs += 1
                stats.bdirs_bytes += sz


def _expired_libs(root: str, max_days: int, min_age: int, mode: str) -> LibStats:
    now = time.time()
    cutoff = now - max_days * 86400
    stats = LibStats()
    if max_days <= 0:
        return stats
    for prof in sorted(os.listdir(root)):
        pdir = os.path.join(root, prof)
        if not os.path.isdir(pdir):
            continue
        _expire_library_generations(pdir, cutoff, min_age, mode, now, stats)
        _expire_build_generations(pdir, cutoff, min_age, mode, now, stats)
    return stats


def scan_expired_libs(root: str, max_days: int, min_age: int) -> LibStats:
    return _expired_libs(root, max_days, min_age, "dry")


def apply_expired_libs(root: str, max_days: int, min_age: int) -> LibStats:
    return _expired_libs(root, max_days, min_age, "apply")


# ---------------------------------------------------------------------------
# D3: --prune-units=N —— 每个 crate 前缀下只保留 mtime 最新的 N 个单元目录。
#
# 为什么默认关闭（spec §7.3 实测）：把 yi_agent_core 的 27 个单元目录删到只剩
# 1 个后，touch 源码重编要 3.22 s；保留全部 27 个只要 0.85 s。所以这是「用
# 重编时间换磁盘」的选项，不能默认开。
#
# 前缀取法：单元目录名是 <crate_with_underscores>-<hash>，crate 名里的连字符
# 在目标名里已变成下划线，所以 rsplit('-', 1) 是安全的。
# ---------------------------------------------------------------------------


def prune_units(root: str, keep: int) -> tuple[int, int]:
    removed = freed = 0
    if keep <= 0:
        return removed, freed
    for prof in sorted(os.listdir(root)):
        inc = os.path.join(root, prof, "incremental")
        if not os.path.isdir(inc):
            continue
        groups: dict[str, list[os.DirEntry]] = {}
        for unit in os.scandir(inc):
            if not unit.is_dir():
                continue
            prefix = unit.name.rsplit("-", 1)[0]
            groups.setdefault(prefix, []).append(unit)
        for _prefix, units in groups.items():
            units.sort(key=lambda u: -u.stat().st_mtime)
            for u in units[keep:]:
                size = tree_size(u.path)
                try:
                    shutil.rmtree(u.path)
                    removed += 1
                    freed += size
                except OSError:
                    pass
    return removed, freed


# ---------------------------------------------------------------------------
# 并发编译锁探测：<target>/<profile>/.cargo-build-lock 被 lsof 命中即认为
# 有编译在跑。注意文件名：实测存在 .cargo-build-lock 与 .cargo-lock 两个，
# 前者才是编译期持有的那个。
# ---------------------------------------------------------------------------


def has_active_build(target: str) -> bool:
    try:
        profiles = os.listdir(target)
    except OSError:
        return False
    for name in profiles:
        if name.startswith("."):  # bash glob `*` 不匹配隐藏项
            continue
        lock = os.path.join(target, name, ".cargo-build-lock")
        if not os.path.exists(lock):
            continue
        try:
            completed = subprocess.run(
                ["lsof", lock], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
            )
        except OSError:
            continue  # lsof 不可用：退化为「未持锁」，与 bash 重定向后非零退出一致
        if completed.returncode == 0:
            return True
    return False


# ---------------------------------------------------------------------------
# D4: 陈旧二进制 + 对应 dSYM。
#
# 根因是 cargo 对「同一 crate 同一目标」在依赖或 profile 变化时新开一个
# -<hash> 文件名，旧二进制永不删除。
#
# 分组键必须是 (crate, 目标类型)：只用 crate 前缀会误删。目标类型从
# .fingerprint/<pkg>-<hash>/*.json 的**文件名**读（文件名即 "bin-demo" /
# "test-bin-demo" / "lib"），多个目标按排序拼成键。
#
# 安全阀：没有 fingerprint 证据的二进制**一律保留**。判不了就不动。
# ---------------------------------------------------------------------------


def _run_stale(root: str, min_age: int, mode: str) -> tuple[int, int, int, int]:
    now = time.time()
    sb = sby = sd = sdy = 0
    for prof in sorted(os.listdir(root)):
        deps = os.path.join(root, prof, "deps")
        froot = os.path.join(root, prof, ".fingerprint")
        if not os.path.isdir(deps) or not os.path.isdir(froot):
            continue

        # fingerprint 索引：hash -> "target1|target2"。
        # 只按 hash 索引，不按 (pkg, hash)：实测 .fingerprint 用连字符
        # （yi-agent-d89cb...），deps 里的二进制用下划线（yi_agent-d89cb...），
        # 哈希完全一致；按 pkg 拼键会让所有真实二进制匹配不上、D4 静默失效。
        fpmap: dict[str, str] = {}
        for ent in os.scandir(froot):
            if not ent.is_dir() or "-" not in ent.name:
                continue
            _pkg, _sep, h = ent.name.rpartition("-")
            if len(h) != 16:
                continue
            kinds = sorted({f[:-5] for f in os.listdir(ent.path) if f.endswith(".json")})
            if kinds:
                fpmap[h] = "|".join(kinds)

        bins = []
        for e in os.scandir(deps):
            if not e.is_file(follow_symlinks=False):
                continue
            if "." in e.name or not os.access(e.path, os.X_OK):
                continue
            pkg, _sep, h = e.name.rpartition("-")
            if len(h) != 16:
                continue
            kind = fpmap.get(h)
            if kind is None:
                continue  # 无证据，保留
            try:
                st = e.stat(follow_symlinks=False)
            except OSError:
                continue
            if min_age > 0 and now - st.st_mtime < min_age:
                continue
            bins.append((pkg, kind, e.name, e.path, st.st_mtime, st.st_size))

        groups: dict[tuple[str, str], list] = {}
        for item in bins:
            groups.setdefault((item[0], item[1]), []).append(item)

        for _key, items in groups.items():
            items.sort(key=lambda x: -x[4])  # 新 -> 旧
            for _pkg, _kind, _name, path, _mt, size in items[1:]:
                dsym = path + ".dSYM"
                ds = tree_size(dsym) if os.path.isdir(dsym) else 0
                if mode == "apply":
                    try:
                        os.unlink(path)
                        sb += 1
                        sby += size
                        if os.path.isdir(dsym):
                            shutil.rmtree(dsym)
                            sd += 1
                            sdy += ds
                    except OSError:
                        pass
                else:
                    sb += 1
                    sby += size
                    if os.path.isdir(dsym):
                        sd += 1
                        sdy += ds
    return sb, sby, sd, sdy


def scan_stale_bins(root: str, min_age: int) -> tuple[int, int, int, int]:
    return _run_stale(root, min_age, "dry")


def apply_stale_bins(root: str, min_age: int) -> tuple[int, int, int, int]:
    return _run_stale(root, min_age, "apply")


# ---------------------------------------------------------------------------
# D2: deps/ 下未被任何可执行二进制「引用」的 .o。
#
# 判据为什么是 N_OSO 而不是 mtime（spec §4.1 实测）：一次编译会在同一秒写出
# 该 key 的所有 mid，mtime 完全相同，无法排序。实测 915 个 OSO 引用里 906 个
# 指向「非最新 mid」——按 mtime 取舍会删掉当前二进制正在用的调试信息。
#
# 引用集来源：对 deps/ 下每个可执行文件跑 `nm -pa`，收集所有 `OSO` 行指向的
# .o basename。deps 里没有可执行文件时无法构造引用集，退化为只清孤儿 key。
# ---------------------------------------------------------------------------


@dataclass
class DepsScan:
    orphan_keys: int = 0
    orphan_files: int = 0
    orphan_bytes: int = 0
    unref_files: int = 0
    unref_bytes: int = 0
    total_keys: int = 0
    total_files: int = 0
    skipped: int = 0


def _referenced_os_names(deps_dir: str, report_progress: bool) -> tuple[int, set[str]]:
    """deps/ 里可执行二进制个数，以及 `nm -pa` 的 OSO 行引用的 .o basename 集合。"""
    bins = 0
    with os.scandir(deps_dir) as it:
        for e in it:
            if (
                e.is_file(follow_symlinks=False)
                and "." not in e.name
                and os.access(e.path, os.X_OK)
            ):
                bins += 1
    referenced: set[str] = set()
    if not bins:
        return bins, referenced
    if report_progress:
        print(f"   正在扫描 {bins} 个二进制（约 {bins * 0.17:.0f} 秒）…", file=sys.stderr)
    with os.scandir(deps_dir) as it:
        for e in it:
            if not e.is_file(follow_symlinks=False):
                continue
            if "." in e.name or not os.access(e.path, os.X_OK):
                continue
            try:
                out = subprocess.run(
                    ["nm", "-pa", e.path], capture_output=True, text=True, errors="replace"
                ).stdout
            except (OSError, subprocess.SubprocessError):
                continue
            for line in out.splitlines():
                if "OSO" in line:
                    referenced.add(os.path.basename(line.split()[-1]))
    return bins, referenced


def _is_live_reference_set(referenced: set[str], objs) -> tuple[bool, bool]:
    """代际自检：引用集与磁盘 .o 零交集时必须放弃引用判据。

    split-debuginfo 从 unpacked 切到 packed/off 之后，新一代二进制记录的 N_OSO
    名字与磁盘上存量 .o 的命名格式对不上（实测交集 = 0）。若照用引用判据，会把
    100% 的 .o 判成「未被引用」，一次 reclaim 删掉 47 GB。

    返回 (use_ref, skipped_flag)。
    """
    overlap = len(referenced & set(objs))
    use_ref = bool(referenced) and (overlap > 0 or not objs)
    skipped_flag = bool(referenced) and bool(objs) and overlap == 0
    return use_ref, skipped_flag


def scan_deps(root: str, min_age: int) -> DepsScan:
    now = time.time()
    deps_dirs = []
    for prof in sorted(os.listdir(root)):
        d = os.path.join(root, prof, "deps")
        if os.path.isdir(d):
            deps_dirs.append(d)
    agg = DepsScan()
    skipped_flag = False
    for d in deps_dirs:
        rlibs: set[str] = set()
        objs: dict[str, int] = {}
        with os.scandir(d) as it:
            for e in it:
                if not e.is_file(follow_symlinks=False):
                    continue
                if e.name.endswith(".rlib"):
                    base = e.name[:-5]
                    rlibs.add(base[3:] if base.startswith("lib") else base)
                elif e.name.endswith(".rcgu.o"):
                    try:
                        st = e.stat(follow_symlinks=False)
                        if min_age > 0 and now - st.st_mtime < min_age:
                            continue  # 太新，可能是正在进行的编译
                        objs[e.name] = st.st_size
                    except OSError:
                        pass

        bins, referenced = _referenced_os_names(d, report_progress=True)
        use_ref, skipped = _is_live_reference_set(referenced, objs)
        if skipped:
            skipped_flag = True

        by_key: dict[str, list[tuple[str, int]]] = {}
        for name, size in objs.items():
            by_key.setdefault(name.split(".")[0], []).append((name, size))

        for key, items in by_key.items():
            if key not in rlibs:
                agg.orphan_keys += 1
                agg.orphan_files += len(items)
                agg.orphan_bytes += sum(s for _n, s in items)

        # 未被引用只对「仍有 rlib 的 key」有意义，且仅在引用集可信（use_ref）时统计。
        if bins and use_ref:
            for key, items in by_key.items():
                if key not in rlibs:
                    continue  # already counted as orphan
                for name, size in items:
                    if name not in referenced:
                        agg.unref_files += 1
                        agg.unref_bytes += size

        agg.total_keys += len(by_key)
        agg.total_files += len(objs)
    agg.skipped = 1 if skipped_flag else 0
    return agg


def apply_clean(root: str, min_age: int) -> tuple[int, int]:
    now = time.time()
    removed = freed = 0
    for prof in sorted(os.listdir(root)):
        d = os.path.join(root, prof, "deps")
        if not os.path.isdir(d):
            continue
        rlibs: set[str] = set()
        with os.scandir(d) as it:
            for e in it:
                if e.is_file(follow_symlinks=False) and e.name.endswith(".rlib"):
                    base = e.name[:-5]
                    rlibs.add(base[3:] if base.startswith("lib") else base)

        # bins 必须在这里重算：扫描阶段 unref 在 bins==0 时正确保持 0，但若这里
        # 无条件套用「不在引用集里就删」，没有二进制时引用集为空，活跃单元的所有
        # .o 都会被删掉 —— 一次 reclaim 就让下次构建从零开始。
        _bins, referenced = _referenced_os_names(d, report_progress=False)

        objs: set[str] = set()
        with os.scandir(d) as it:
            for e in it:
                if e.is_file(follow_symlinks=False) and e.name.endswith(".rcgu.o"):
                    objs.add(e.name)
        # 代际自检：零交集时放弃引用判据，只清孤儿 key
        use_ref, _skipped = _is_live_reference_set(referenced, objs)

        victims = []
        with os.scandir(d) as it:
            for e in it:
                if not e.is_file(follow_symlinks=False):
                    continue
                if not e.name.endswith(".rcgu.o"):
                    continue
                try:
                    st = e.stat(follow_symlinks=False)
                except OSError:
                    continue
                if min_age > 0 and now - st.st_mtime < min_age:
                    continue
                key = e.name.split(".")[0]
                if key not in rlibs:
                    victims.append((e.path, st.st_size, st.st_nlink))  # 孤儿：无条件
                elif use_ref and e.name not in referenced:
                    victims.append((e.path, st.st_size, st.st_nlink))  # 活跃但未被引用

        for path, size, nlink in victims:
            try:
                os.unlink(path)  # 删除：nlink>1 也照删
            except OSError:
                continue
            removed += 1
            if nlink == 1:  # 计数：只有 nlink==1 才真正释放空间
                freed += size
    return removed, freed


# ---------------------------------------------------------------------------
# CLI 解析与主流程
# ---------------------------------------------------------------------------


@dataclass
class Options:
    mode: str = "dry-run"
    include_worktrees: bool = False
    explicit_target: str | None = None
    skip_deps: bool = False
    skip_incremental: bool = False
    prune_units: int = 0
    min_age: int = 600
    force: bool = False
    skip_rcgu_o: bool = False
    max_age_days: int = 0
    explicit_max_age_days: bool = False
    auto: bool = False


class CliError(Exception):
    """参数错误：消息原样打到 stderr，退出码 1。"""


def _parse_nonneg(flag: str, raw: str | None, suffix: str = "") -> int:
    if raw is None or not _NONNEG_RE.match(raw):
        raise CliError(f"{PROG}: {flag} 需要一个非负整数{suffix}（得到 '{raw or ''}'）")
    return int(raw)


def parse_args(argv: list[str]) -> Options | None:
    """解析 argv；`-h/--help` 打印帮助并返回 None（调用方以 0 退出）。"""
    opts = Options()
    i = 0
    while i < len(argv):
        arg = argv[i]
        if arg == "--apply":
            opts.mode = "apply"
        elif arg == "--include-worktrees":
            opts.include_worktrees = True
        elif arg == "--skip-deps":
            opts.skip_deps = True
        elif arg == "--skip-incremental":
            opts.skip_incremental = True
        elif arg == "--skip-rcgu-o":
            opts.skip_rcgu_o = True
        elif arg == "--force":
            opts.force = True
        elif arg == "--auto":
            opts.auto = True
        elif arg in ("-h", "--help"):
            print(HELP)
            return None
        elif arg == "--target":
            i += 1
            value = argv[i] if i < len(argv) else ""
            if not value:
                raise CliError(f"{PROG}: --target 需要一个目录参数")
            opts.explicit_target = value
        elif arg == "--max-age-days":
            i += 1
            opts.max_age_days = _parse_nonneg(
                "--max-age-days", argv[i] if i < len(argv) else None
            )
            opts.explicit_max_age_days = True
        elif arg == "--prune-units":
            i += 1
            opts.prune_units = _parse_nonneg("--prune-units", argv[i] if i < len(argv) else None)
        elif arg == "--min-age":
            i += 1
            opts.min_age = _parse_nonneg(
                "--min-age", argv[i] if i < len(argv) else None, "秒数"
            )
        else:
            raise CliError(f"{PROG}: unknown option '{arg}'（见 --help）")
        i += 1
    return opts


def _apply_auto_preset(opts: Options) -> None:
    if not opts.auto:
        return
    opts.mode = "apply"
    opts.skip_rcgu_o = True
    if not opts.explicit_max_age_days:
        opts.max_age_days = 7


def _append_target_with_msrv(targets: list[Path], seen: set[Path], target: Path) -> None:
    """把 target 及其隔离的 msrv 子 target（`<target>/msrv-check`）加入候选。

    `check-msrv.sh` 把 MSRV 构建落到这个子目录（另一个 rustc 的产物，主工具链
    永远不会覆盖它）。不跟着主 target 一起扫，它会只增不减。
    符号链接不跟：避免把外面的大目录当成我们的回收对象。
    """
    resolved = target.resolve() if target.exists() else target
    if resolved not in seen:
        seen.add(resolved)
        targets.append(target)
    msrv = target / "msrv-check"
    if msrv.exists() and not msrv.is_symlink() and msrv.is_dir():
        msrv_resolved = msrv.resolve()
        if msrv_resolved not in seen:
            seen.add(msrv_resolved)
            targets.append(msrv)


def _resolve_targets(opts: Options, rs_dir: Path, repo_root: Path) -> list[str]:
    """候选 target 目录：显式指定 > 主仓库 + （可选）各 worktree。

    每个 target 都自动带上隔离的 msrv 子目录；worktree 侧同时扫直接嵌套
    （`.worktrees/<name>/`）与两层嵌套（`.worktrees/kanban/<card>/`）——
    分支名带 `/` 时 worktree 路径就多一层，只扫一层会一个都匹配不到。
    """
    targets: list[Path] = []
    seen: set[Path] = set()
    if opts.explicit_target:
        _append_target_with_msrv(targets, seen, Path(opts.explicit_target))
        return [str(t) for t in targets]
    _append_target_with_msrv(targets, seen, rs_dir / "target")
    if opts.include_worktrees:
        wt_root = repo_root / ".worktrees"
        if wt_root.is_dir():
            found = sorted(wt_root.glob("*/yi-agent-rs/target")) + sorted(
                wt_root.glob("kanban/*/yi-agent-rs/target")
            )
            for wt in found:
                if wt.is_dir():
                    _append_target_with_msrv(targets, seen, wt)
    return [str(t) for t in targets]


def _attempt(failure_message: str, default, action):
    """对应原 bash 的 `cmd || { say "!! ... 失败：$t"; 回退零值; }`。"""
    try:
        return action()
    except Exception:  # noqa: BLE001 - 子进程失败时回退零值并继续后续判据是原有语义
        say(failure_message)
        return default


def _process_target(target: str, opts: Options) -> int:
    """扫描并（apply 模式下）清理单个 target 目录，返回该目录回收的字节数。"""
    if not os.path.isdir(target):
        return 0
    whole = dir_mebibytes(target)
    say("")
    say(f"== {target}")
    say(f"   目录总大小      : {human(whole * 1024 * 1024)}")

    # ---- D1: incremental 旧会话 ----
    d1_dirs = d1_files = d1_bytes = 0
    if not opts.skip_incremental:
        d1_dirs, d1_files, d1_bytes = _attempt(
            f"!! D1 扫描失败：{target}", (0, 0, 0), lambda: scan_incremental(target)
        )
        say(f"   incremental 旧会话: {d1_dirs} 个目录 / {d1_files} 个文件，{human(d1_bytes)}")
    else:
        say("   incremental 旧会话: 已跳过（--skip-incremental）")

    # ---- D5: incremental 过期单元目录 ----
    d5_dirs = d5_files = d5_bytes = 0
    if not opts.skip_incremental and opts.max_age_days > 0:
        d5_dirs, d5_files, d5_bytes = _attempt(
            f"!! D5 扫描失败：{target}",
            (0, 0, 0),
            lambda: scan_expired_units(target, opts.max_age_days, opts.min_age),
        )
        say(f"   过期增量单元    : {d5_dirs} 个目录 / {d5_files} 个文件，{human(d5_bytes)}")

    # ---- D2: deps 孤儿 + 未被引用的 .o ----
    deps_scan = DepsScan()
    if not opts.skip_deps and not opts.skip_rcgu_o:
        deps_scan = _attempt(
            f"!! 扫描失败：{target}",
            DepsScan(),
            lambda: scan_deps(target, opts.min_age),
        )
        say(
            f"   .rcgu.o 文件数  : {deps_scan.total_files}（属 {deps_scan.total_keys} 个编译单元）"
        )
        say(
            f"   孤儿 .o         : {deps_scan.orphan_files} 个文件 / "
            f"{deps_scan.orphan_keys} 个编译单元，{human(deps_scan.orphan_bytes)}"
        )
        if deps_scan.skipped == 1:
            say("   未被引用的 .o   : 已跳过（N_OSO 与磁盘 .o 无交集，可能是")
            say("                     split-debuginfo 切换前的存量；只清孤儿）")
        else:
            say(f"   未被引用的 .o   : {deps_scan.unref_files} 个文件，{human(deps_scan.unref_bytes)}")
    elif not opts.skip_deps:
        say("   .rcgu.o         : 已跳过（--skip-rcgu-o）")
    else:
        say("   deps            : 已跳过（--skip-deps）")

    # ---- D4: 陈旧二进制 + dSYM ----
    sb = sby = sd = sdy = 0
    if not opts.skip_deps:
        sb, sby, sd, sdy = _attempt(
            f"!! D4 扫描失败：{target}",
            (0, 0, 0, 0),
            lambda: scan_stale_bins(target, opts.min_age),
        )
        say(f"   陈旧二进制      : {sb} 个（含 dSYM {sd} 个），{human(sby + sdy)}")

    # ---- D6: 旧世代库产物 + build/ ----
    d6 = LibStats()
    if not opts.skip_deps and opts.max_age_days > 0:
        d6 = _attempt(
            f"!! D6 扫描失败：{target}",
            LibStats(),
            lambda: scan_expired_libs(target, opts.max_age_days, opts.min_age),
        )
        say(
            f"   过期旧世代库    : {d6.hashes} 个 hash（{d6.files} 个文件）+ "
            f"{d6.bdirs} 个 build 目录，{human(d6.files_bytes + d6.bdirs_bytes)}"
        )

    freed_total = 0
    if opts.mode == "apply":
        # D5 必须先于 D1 执行：D1 的 rmtree 会从 <unit>/ 下删掉旧会话目录，
        # POSIX 上这会刷新 <unit>/ 自身的 mtime 为 now；若先跑 D1，D5 随后读取
        # 单元目录的 mtime 会误判为活跃，导致「2+ 会话的过期单元」一个都删不掉。
        if d5_dirs > 0:
            rm5, _f5, fr5 = _attempt(
                f"!! D5 清理失败：{target}",
                (0, 0, 0),
                lambda: apply_expired_units(target, opts.max_age_days, opts.min_age),
            )
            say(f"   D5 已删除       : {rm5} 个过期增量单元，回收 {human(fr5)}")
            freed_total += fr5
        if d1_dirs > 0:
            rm1, fr1 = _attempt(
                f"!! D1 清理失败：{target}", (0, 0), lambda: apply_incremental(target)
            )
            say(f"   D1 已删除       : {rm1} 个会话目录，回收 {human(fr1)}")
            freed_total += fr1
        if deps_scan.orphan_files > 0 or deps_scan.unref_files > 0:
            rm2, fr2 = _attempt(
                f"!! 清理失败：{target}", (0, 0), lambda: apply_clean(target, opts.min_age)
            )
            say(f"   D2 已删除       : {rm2} 个，回收 {human(fr2)}")
            freed_total += fr2
        if sb > 0:
            rm4, fr4, d4n, d4b = _attempt(
                f"!! D4 清理失败：{target}",
                (0, 0, 0, 0),
                lambda: apply_stale_bins(target, opts.min_age),
            )
            say(f"   D4 已删除       : {rm4} 个二进制 + {d4n} 个 dSYM，回收 {human(fr4 + d4b)}")
            freed_total += fr4 + d4b
        if d6.hashes > 0 or d6.bdirs > 0:
            after6 = _attempt(
                f"!! D6 清理失败：{target}",
                LibStats(),
                lambda: apply_expired_libs(target, opts.max_age_days, opts.min_age),
            )
            say(
                f"   D6 已删除       : {after6.hashes} 个 hash（{after6.files} 个文件）+ "
                f"{after6.bdirs} 个 build 目录，回收 {human(after6.files_bytes + after6.bdirs_bytes)}"
            )
            freed_total += after6.files_bytes + after6.bdirs_bytes
        if opts.prune_units > 0:
            rm3, fr3 = _attempt(
                f"!! D3 清理失败：{target}",
                (0, 0),
                lambda: prune_units(target, opts.prune_units),
            )
            if rm3 > 0:
                say(f"   D3 已删除       : {rm3} 个多余单元目录，回收 {human(fr3)}")
                freed_total += fr3
        if (
            d1_dirs == 0
            and d5_dirs == 0
            and deps_scan.orphan_files == 0
            and deps_scan.unref_files == 0
            and opts.prune_units == 0
            and sb == 0
            and d6.hashes == 0
            and d6.bdirs == 0
        ):
            say("   结论            : 无需清理")
        else:
            after = dir_mebibytes(target)
            say(f"   目录现在        : {human(after * 1024 * 1024)}")
    return freed_total


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    try:
        opts = parse_args(argv)
    except CliError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    if opts is None:
        return 0
    _apply_auto_preset(opts)

    script_dir = Path(__file__).resolve().parent
    rs_dir = script_dir.parent
    repo_root = rs_dir.parent
    targets = _resolve_targets(opts, rs_dir, repo_root)

    # 并发护栏：--apply 且未 --force 时，若任一 target 上有编译持锁就拒绝执行。
    # 这是唯一一种「清理脚本导致构建失败」的路径（删掉刚写出、还没链接的 .o）。
    if opts.mode == "apply" and not opts.force:
        for target in targets:
            if not os.path.isdir(target):
                continue
            if has_active_build(target):
                name = os.path.basename(os.path.normpath(target))
                say(f"{PROG}: 检测到 {name} 上有 cargo 正在编译（锁被持有）。")
                say("               此时删除可能让正在进行的链接失败。")
                say("               等编译结束，或加 --force 强制执行。")
                return 1

    grand_freed = 0
    for target in targets:
        grand_freed += _process_target(target, opts)

    say("")
    if opts.mode == "apply":
        say(f"合计回收：{human(grand_freed)}")
        say("（重新编译不受影响：cargo 不读取已落盘产物之外的 .o）")
    else:
        say("预演模式，未删除任何文件。确认后加 --apply 执行。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
