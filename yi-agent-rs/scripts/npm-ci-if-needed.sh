#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ] || [ -z "$1" ]; then
    echo "Usage: npm-ci-if-needed.sh <dir>" >&2
    exit 2
fi

DIR="$1"
LOCK="$DIR/package-lock.json"
if [ ! -f "$LOCK" ]; then
    echo "npm-ci-if-needed: missing $LOCK" >&2
    exit 1
fi

compute_sha256() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        return 1
    fi
}

STAMP="$DIR/node_modules/.package-lock.sha256"
WANT_SHA=""
if WANT_SHA="$(compute_sha256 "$LOCK")"; then
    if [ "${YI_FORCE_NPM_CI:-0}" = "0" ] || [ -z "${YI_FORCE_NPM_CI:-}" ]; then
        if [ -d "$DIR/node_modules" ] \
            && [ -d "$DIR/node_modules/.bin" ] \
            && [ -f "$STAMP" ] \
            && [ "$(cat "$STAMP")" = "$WANT_SHA" ]; then
            echo "npm-ci: skip ($DIR, lock sha256 matched)"
            exit 0
        fi
    fi
fi

rm -f "$STAMP"
(cd "$DIR" && npm ci)

if [ -n "$WANT_SHA" ] && [ -d "$DIR/node_modules" ]; then
    printf '%s\n' "$WANT_SHA" > "$STAMP"
fi
