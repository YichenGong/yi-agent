#!/usr/bin/env python3
"""Prefill 估算精度回归工具。

按真实请求体结构（system + tools schema + 历史消息）重构每一轮 provider 请求，
比对本地估算与 provider 返回的真实 prompt token 数。

设计依据：docs/superpowers/specs/2026-11-27-prefill-cot-accounting-design.md §5.2

四条必须遵守的方法学（顺序即踩坑顺序）：

1. 配对规则 —— `usage` 对应本轮**最后一次** provider 调用。其请求历史是本轮
   `messages` 快照**去掉末尾连续的 Assistant**。用"上一轮快照"会严重错配：
   含工具循环的轮次里，本轮最后一次调用的 prompt 比上一轮末尾大出一大截。

2. 固定开销必须重构 —— TUI 的 estimate_prefill_tokens 包含 system、tools
   schema、项目指令、skills catalog。日志不记录这些，只统计 messages 会得到
   约 0.755 的假象（真实口径约 0.881）。

3. 只评价 cache_read == 0 的 turn —— 此时 input_tokens 就是纯未缓存 prompt
   大小，没有"input 是否含缓存"的口径干扰。cache_read > 0 的 turn 单独统计，
   不能混入精度评价。

4. ASCII 与 CJK 分开计数 —— 合成"总字符数"会掩盖 CJK 单价偏差（实测 CJK
   密度约 1.13 字符/token，而代码假定 1.5，偏差 25%，被 ASCII 的高占比稀释）。

用法:
    python3 scripts/prefill_accuracy.py [--json] [--quiet]

退出码: 0 全部达标; 1 有分组未达标。
"""

from __future__ import annotations

import argparse
import glob
import json
import os
import re
import statistics
import subprocess
import sys
from dataclasses import dataclass, field
from pathlib import Path

# ---------------------------------------------------------------------------
# 估算常数（与 yi-agent-core/src/token_estimate.rs 保持一致）
# ---------------------------------------------------------------------------

IMAGE_TOKEN_ESTIMATE = 1844

# 新常数（本设计的校准结果）
NEW_ASCII_NUM, NEW_ASCII_DEN = 18, 5  # 3.6
NEW_CJK_NUM, NEW_CJK_DEN = 13, 10  # 1.3

# 旧常数（修复前，用于给出基线对比）
OLD_ASCII_NUM, OLD_ASCII_DEN = 4, 1
OLD_CJK_NUM, OLD_CJK_DEN = 3, 2  # 1.5


def div_ceil(a: int, b: int) -> int:
    return -(-a // b)


def estimate_text(text: str, ascii_ratio, cjk_ratio) -> int:
    if not isinstance(text, str):
        return 0
    a = n = 0
    for ch in text:
        if ord(ch) < 0x80:
            a += 1
        else:
            n += 1
    an, ad = ascii_ratio
    cn, cd = cjk_ratio
    return div_ceil(a * ad, an) + div_ceil(n * cd, cn)


# ---------------------------------------------------------------------------
# 日志解析
# ---------------------------------------------------------------------------


def split_block(block):
    """把一个 ContentBlock 拆成 (kind, value)。"""
    if isinstance(block, dict) and len(block) == 1:
        kind = next(iter(block))
        return kind, block[kind]
    return None, None


@dataclass
class Counts:
    """一段内容的字符/图片计数。"""

    ascii: int = 0
    cjk: int = 0
    images: int = 0
    encrypted_blocks: int = 0
    encrypted_chars: int = 0

    def add(self, other: "Counts") -> None:
        self.ascii += other.ascii
        self.cjk += other.cjk
        self.images += other.images
        self.encrypted_blocks += other.encrypted_blocks
        self.encrypted_chars += other.encrypted_chars

    def chars(self, text: str) -> None:
        if not isinstance(text, str):
            return
        for ch in text:
            if ord(ch) < 0x80:
                self.ascii += 1
            else:
                self.cjk += 1


def count_block(block, acc: Counts, *, price_encrypted: bool = False) -> None:
    """递归统计一个块的字符数。

    `price_encrypted=False` 是生产口径：加密 CoT 不计入（实测上游不为其计费）。
    """
    kind, value = split_block(block)
    if kind == "Text":
        acc.chars(value)
    elif kind == "ToolUse":
        acc.chars(value.get("name", ""))
        acc.chars(json.dumps(value.get("input"), ensure_ascii=False))
    elif kind == "ToolResult":
        # 递归：图片与文本一视同仁。这是本设计修的缺陷之一
        # （旧实现只认 Text，view_image 产出的 Image 被漏算）。
        for inner in value.get("content") or []:
            count_block(inner, acc, price_encrypted=price_encrypted)
    elif kind == "Image":
        acc.images += 1
    elif kind == "Thinking":
        token = value.get("token")
        if isinstance(token, dict) and "Encrypted" in token:
            enc = token["Encrypted"]
            blob = enc.get("encrypted_content") if isinstance(enc, dict) else enc
            acc.encrypted_blocks += 1
            acc.encrypted_chars += len(blob or "")
            if price_encrypted:
                acc.chars(blob or "")
        else:
            acc.chars(value.get("text") or "")


def request_messages(messages):
    """本轮最后一次调用的 prompt = 轮末快照去掉末尾连续的 Assistant。

    方法学要求 1。含工具循环的轮次里，末尾可能连续多条 Assistant，
    全部去掉才是那次调用的真实请求历史。
    """
    end = len(messages)
    while end > 0 and messages[end - 1].get("role") == "Assistant":
        end -= 1
    return messages[:end] if end > 0 else messages


@dataclass
class Turn:
    thread: str
    real_input: int
    cache_read: int
    cache_creation: int
    counts: Counts
    message_count: int

    @property
    def uncached_prompt(self) -> int:
        """真实 prompt 大小，仅在 cache_read == 0 时有意义。"""
        return self.real_input


def load_turns(log_dirs) -> list[Turn]:
    turns: list[Turn] = []
    for directory in log_dirs:
        pattern = os.path.join(os.path.expanduser(directory), "*.jsonl")
        for path in sorted(glob.glob(pattern)):
            thread = os.path.basename(path)
            try:
                handle = open(path, encoding="utf-8", errors="replace")
            except OSError:
                continue
            with handle:
                for line in handle:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        record = json.loads(line)
                    except json.JSONDecodeError:
                        continue
                    if not isinstance(record, dict) or record.get("type") != "turn":
                        continue
                    usage = record.get("usage") or {}
                    real = usage.get("input_tokens") or 0
                    cache_read = usage.get("cache_read_input_tokens") or 0
                    cache_creation = usage.get("cache_creation_input_tokens") or 0
                    messages = record.get("messages") or []
                    if real <= 0 or not messages:
                        continue
                    req = request_messages(messages)
                    if not req:
                        continue
                    acc = Counts()
                    for message in req:
                        for block in message.get("content") or []:
                            count_block(block, acc)
                    turns.append(
                        Turn(
                            thread=thread,
                            real_input=real,
                            cache_read=cache_read,
                            cache_creation=cache_creation,
                            counts=acc,
                            message_count=len(req),
                        )
                    )
    return turns


# ---------------------------------------------------------------------------
# 固定开销重构
# ---------------------------------------------------------------------------


def _read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def _skill_catalog(roots) -> str:
    """skills catalog = 每个 SKILL.md 的 frontmatter（name + description）。

    只取 frontmatter 是因为 catalog 只把名字与描述注入 system prompt。
    """
    chunks = []
    for root in roots:
        for path in glob.glob(
            os.path.join(os.path.expanduser(root), "**", "SKILL.md"), recursive=True
        ):
            text = _read(Path(path))
            match = re.search(r"^---\n(.*?)\n---", text, re.S)
            if match:
                chunks.append(match.group(1))
    return "".join(chunks)


def _tools_payload(repo: Path) -> str:
    """tools 的 description() 与 schema() 字面量。

    从上界角度看足够：源码字面量略多于实际 JSON（含 Rust 语法噪声），
    但量级正确，且这是在不启动 agent 的前提下唯一可复现的方式。
    """
    chunks = []
    pattern = os.path.join(
        repo, "yi-agent-rs", "crates", "yi-agent-tools", "src", "**", "*.rs"
    )
    for path in glob.glob(pattern, recursive=True):
        text = _read(Path(path))
        for match in re.finditer(
            r"fn description\(&self\) -> &(?:'static )?str \{(.*?)\n    \}", text, re.S
        ):
            chunks.append(match.group(1))
        for match in re.finditer(r"fn schema\(&self\) -> Value \{(.*?)\n    \}", text, re.S):
            chunks.append(match.group(1))
    return "".join(chunks)


def fixed_overhead(repo: Path, extra_skill_roots) -> Counts:
    """system prompt + 项目指令 + skills catalog + tools schema。"""
    acc = Counts()

    prompt_src = _read(repo / "yi-agent-rs/crates/yi-agent-core/src/system_prompt.rs")
    match = re.search(
        r'DEFAULT_SYSTEM_PROMPT: &str = r#"(.*?)"#;', prompt_src, re.S
    )
    if match:
        acc.chars(match.group(1))

    for name in ("CLAUDE.md", "AGENTS.md"):
        # 两者在本仓库是同一份内容（软链），只算一次
        path = repo / name
        if path.exists():
            acc.chars(_read(path))
            break

    roots = [".yi-agent/skills", "~/.yi-agent/skills", *extra_skill_roots]
    acc.chars(_skill_catalog(roots))
    acc.chars(_tools_payload(repo))
    return acc


# ---------------------------------------------------------------------------
# 评价
# ---------------------------------------------------------------------------


@dataclass
class Stats:
    label: str
    n: int
    median: float
    p10: float
    p90: float = 0.0
    minimum: float = 0.0
    maximum: float = 0.0


def summarize(label: str, values: list[float]) -> Stats | None:
    if not values:
        return None
    v = sorted(values)
    return Stats(
        label=label,
        n=len(v),
        median=statistics.median(v),
        p10=v[len(v) // 10],
        p90=v[9 * len(v) // 10],
        minimum=v[0],
        maximum=v[-1],
    )


TARGET_LO, TARGET_HI = 0.90, 1.15


def ratio(turn: Turn, fixed: Counts, ascii_ratio, cjk_ratio, *, tui: bool) -> float:
    """估算 / 真实。

    `tui=True` 表示按 TUI 的实际口径（含固定开销）；False 只统计消息，
    用于展示"漏掉固定开销"这个假象有多大。
    """
    base = fixed if tui else Counts()
    a = base.ascii + turn.counts.ascii
    n = base.cjk + turn.counts.cjk
    i = base.images + turn.counts.images
    an, ad = ascii_ratio
    cn, cd = cjk_ratio
    est = div_ceil(a * ad, an) + div_ceil(n * cd, cn) + i * IMAGE_TOKEN_ESTIMATE
    return est / turn.real_input if turn.real_input else 0.0


def resolve_roots(extra_log_dirs) -> tuple[Path, list[str]]:
    """定位仓库根与日志目录。

    脚本可能从 worktree 里运行，而会话日志在主仓库的 `.yi-agent/threads`。
    用 `git rev-parse --git-common-dir` 找到主仓库根，避免只扫到 worktree
    自己的（通常为空或极少的）日志，得出样本量不足的错误结论。
    """
    script_repo = Path(__file__).resolve().parent.parent
    candidates = [Path.cwd(), script_repo]

    try:
        out = subprocess.run(
            ["git", "-C", str(script_repo), "rev-parse", "--path-format=absolute",
             "--git-common-dir"],
            capture_output=True, text=True, timeout=10,
        )
        if out.returncode == 0:
            common = Path(out.stdout.strip())
            # <repo>/.git → <repo>
            candidates.append(common.parent if common.name == ".git" else common)
    except (OSError, subprocess.SubprocessError):
        pass

    repo = next((c for c in candidates if (c / "yi-agent-rs").is_dir()), script_repo)

    log_dirs: list[str] = []
    for c in {repo, *candidates}:
        d = str(c / ".yi-agent/threads")
        if d not in log_dirs:
            log_dirs.append(d)
    log_dirs.append("~/.yi-agent/threads")
    log_dirs.extend(extra_log_dirs)
    return repo, log_dirs


def report(args) -> int:
    repo, log_dirs = resolve_roots(args.log_dir or [])
    turns = load_turns(log_dirs)

    if not turns:
        print("未找到可用的会话日志。", file=sys.stderr)
        return 1

    fixed = fixed_overhead(repo, [])

    # 方法学要求 3：只评价未缓存 turn。
    uncached = [t for t in turns if t.cache_read == 0 and t.real_input >= 2000]
    cached = [t for t in turns if t.cache_read > 0]

    has_cot = [t for t in uncached if t.counts.encrypted_blocks > 0]
    no_cot = [t for t in uncached if t.counts.encrypted_blocks == 0]

    groups: list[Stats] = []
    groups.append(
        summarize(
            "old /4,/1.5 · messages only（假象）",
            [ratio(t, fixed, (OLD_ASCII_NUM, OLD_ASCII_DEN), (OLD_CJK_NUM, OLD_CJK_DEN), tui=False) for t in uncached],
        )
    )
    groups.append(
        summarize(
            "old /4,/1.5 · TUI 口径（修复前基线）",
            [ratio(t, fixed, (OLD_ASCII_NUM, OLD_ASCII_DEN), (OLD_CJK_NUM, OLD_CJK_DEN), tui=True) for t in uncached],
        )
    )
    groups.append(
        summarize(
            "new /3.6,/1.3 · TUI 口径（修复后）",
            [ratio(t, fixed, (NEW_ASCII_NUM, NEW_ASCII_DEN), (NEW_CJK_NUM, NEW_CJK_DEN), tui=True) for t in uncached],
        )
    )
    groups.append(
        summarize(
            "  ├─ 无加密 CoT",
            [ratio(t, fixed, (NEW_ASCII_NUM, NEW_ASCII_DEN), (NEW_CJK_NUM, NEW_CJK_DEN), tui=True) for t in no_cot],
        )
    )
    groups.append(
        summarize(
            "  └─ 含加密 CoT",
            [ratio(t, fixed, (NEW_ASCII_NUM, NEW_ASCII_DEN), (NEW_CJK_NUM, NEW_CJK_DEN), tui=True) for t in has_cot],
        )
    )
    groups = [g for g in groups if g]

    # CoT 是否被计费的直接检验（差分回归的简化版：组间对比）
    cot_delta = None
    if has_cot and no_cot:
        old_med = statistics.median(
            ratio(t, fixed, (OLD_ASCII_NUM, OLD_ASCII_DEN), (OLD_CJK_NUM, OLD_CJK_DEN), tui=False)
            for t in no_cot
        )
        with_med = statistics.median(
            ratio(t, fixed, (OLD_ASCII_NUM, OLD_ASCII_DEN), (OLD_CJK_NUM, OLD_CJK_DEN), tui=False)
            for t in has_cot
        )
        cot_delta = with_med - old_med

    if args.json:
        payload = {
            "log_dirs": log_dirs,
            "turns_total": len(turns),
            "turns_uncached": len(uncached),
            "turns_cached": len(cached),
            "fixed_overhead": {
                "ascii": fixed.ascii,
                "cjk": fixed.cjk,
                "images": fixed.images,
                "at_new_constants": div_ceil(fixed.ascii * NEW_ASCII_DEN, NEW_ASCII_NUM)
                + div_ceil(fixed.cjk * NEW_CJK_DEN, NEW_CJK_NUM),
            },
            "groups": [g.__dict__ for g in groups],
            "target": [TARGET_LO, TARGET_HI],
            "cot_group_delta": cot_delta,
            "failures": [g.label for g in groups if g.label.startswith("new") and not (TARGET_LO <= g.median <= TARGET_HI)],
        }
        print(json.dumps(payload, ensure_ascii=False, indent=2))
    elif not args.quiet:
        print(f"仓库根: {repo}")
        print(f"日志目录: {', '.join(log_dirs)}")
        print(
            f"轮次: 总计 {len(turns)} / 未缓存且可评价 {len(uncached)} / 有缓存 {len(cached)}"
        )
        print(
            f"固定开销: ascii {fixed.ascii:,} chars, cjk {fixed.cjk:,} chars "
            f"(新常数下 {div_ceil(fixed.ascii * NEW_ASCII_DEN, NEW_ASCII_NUM) + div_ceil(fixed.cjk * NEW_CJK_DEN, NEW_CJK_NUM):,} tokens)"
        )
        print()
        print(f"{'分组':<36}{'n':>6}{'中位':>9}{'p10':>8}{'p90':>8}  判定")
        print("-" * 78)
        for g in groups:
            verdict = ""
            if g.label.startswith("new"):
                verdict = "PASS" if TARGET_LO <= g.median <= TARGET_HI else "FAIL"
            print(f"{g.label:<36}{g.n:>6}{g.median:>9.3f}{g.p10:>8.3f}{g.p90:>8.3f}  {verdict}")
        print()
        print(f"目标区间: [{TARGET_LO}, {TARGET_HI}]")
        if cot_delta is not None:
            print(
                f"含 CoT 组与无 CoT 组的 est/real 中位差: {cot_delta:+.3f} "
                f"（接近 0 证明加密 CoT 不占 prompt token）"
            )

    failures = [
        g.label
        for g in groups
        if g.label.startswith("new") and not (TARGET_LO <= g.median <= TARGET_HI)
    ]
    if failures and not args.json:
        print(f"\n未达标: {', '.join(failures)}")
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--json", action="store_true", help="输出 JSON")
    parser.add_argument("--quiet", action="store_true", help="只在失败时输出")
    parser.add_argument("--log-dir", action="append", help="额外的会话日志目录（可重复）")
    args = parser.parse_args()
    return report(args)


if __name__ == "__main__":
    sys.exit(main())
