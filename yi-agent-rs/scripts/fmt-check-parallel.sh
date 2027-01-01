#!/usr/bin/env bash
set -euo pipefail

if ! command -v python3 >/dev/null 2>&1; then
    exec cargo fmt --all -- --check
fi

detect_jobs() {
    if [ -n "${FMT_CHECK_JOBS:-}" ]; then
        echo "$FMT_CHECK_JOBS"
        return
    fi
    local cpus
    cpus="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"
    if [ "$cpus" -gt 8 ]; then
        echo 8
    elif [ "$cpus" -lt 1 ]; then
        echo 1
    else
        echo "$cpus"
    fi
}

JOBS="$(detect_jobs)"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

cargo metadata --no-deps --format-version 1 > "$TMP_DIR/metadata.json"

python3 - "$TMP_DIR/metadata.json" "$TMP_DIR" "$JOBS" <<'PY'
import json, os, sys

meta_path, out_dir, jobs = sys.argv[1], sys.argv[2], max(1, int(sys.argv[3]))
with open(meta_path, "r", encoding="utf-8") as f:
    meta = json.load(f)

buckets = {}
seen = set()
for pkg in meta.get("packages", []):
    pkg_ed = pkg.get("edition", "2021")
    for tgt in pkg.get("targets", []):
        src = tgt.get("src_path")
        if not src or src in seen:
            continue
        seen.add(src)
        ed = tgt.get("edition") or pkg_ed
        buckets.setdefault(ed, []).append(src)

manifest_lines = []
for ed, files in sorted(buckets.items()):
    files.sort()
    shard_count = min(jobs, len(files))
    shards = [[] for _ in range(shard_count)]
    for idx, path in enumerate(files):
        shards[idx % shard_count].append(path)
    for s_idx, shard in enumerate(shards):
        if not shard:
            continue
        shard_file = os.path.join(out_dir, f"shard-{ed}-{s_idx}.list")
        with open(shard_file, "w", encoding="utf-8", newline="\n") as sf:
            for p in shard:
                sf.write(p + "\n")
        manifest_lines.append(f"{ed}\t{shard_file}\n")

with open(os.path.join(out_dir, "shards.tsv"), "w", encoding="utf-8", newline="\n") as mf:
    mf.writelines(manifest_lines)
PY

if [ ! -s "$TMP_DIR/shards.tsv" ]; then
    exit 0
fi

pids=()
labels=()
logs=()
idx=0
while IFS=$'\t' read -r ed shard_file; do
    [ -z "$ed" ] && continue
    files=()
    while IFS= read -r f; do
        [ -n "$f" ] && files+=("$f")
    done < "$shard_file"
    [ "${#files[@]}" -eq 0 ] && continue
    log="$TMP_DIR/log-$idx.txt"
    rustfmt --edition "$ed" --check "${files[@]}" >"$log" 2>&1 &
    pids+=("$!")
    labels+=("edition=$ed shard=$idx")
    logs+=("$log")
    idx=$((idx + 1))
done < "$TMP_DIR/shards.tsv"

failed=0
for i in "${!pids[@]}"; do
    if ! wait "${pids[$i]}"; then
        echo "=== fmt-check FAILED (${labels[$i]}) ===" >&2
        cat "${logs[$i]}" >&2
        failed=1
    fi
done

exit "$failed"
