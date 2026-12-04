#!/usr/bin/env bash
# Per-item isolation for parallel agent work.
#
#   scripts/orchestrate/worktree.sh new <name> [base]
#   scripts/orchestrate/worktree.sh list
#   scripts/orchestrate/worktree.sh rm <name>
#   scripts/orchestrate/worktree.sh env <name>
#
# Each item gets its own worktree under .worktrees/<name>, its own branch
# wt/<name>, and its own CARGO_TARGET_DIR so parallel builds never contend on
# one target-dir lock. The shared crate cache (.cargo-home) is read-mostly and
# safe to share.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WT_ROOT="$ROOT/.worktrees"

usage() {
    sed -n '3,10p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 1
}

env_block() {
    local name="$1"
    cat <<EOF
export PATH="\$HOME/.cargo/bin:\$PATH"
export RUSTUP_TOOLCHAIN=stable-aarch64-apple-darwin
export CARGO_HOME="$ROOT/.cargo-home"
export CARGO_TARGET_DIR="$WT_ROOT/$name/target"
EOF
}

cmd_new() {
    local name="${1:-}" base="${2:-HEAD}"
    [ -n "$name" ] || usage
    case "$name" in
        *[!A-Za-z0-9._-]*|.|..) echo "invalid worktree name: $name" >&2; exit 1 ;;
    esac
    local dir="$WT_ROOT/$name"
    if [ -e "$dir" ]; then
        echo "worktree already exists: $dir" >&2
        exit 1
    fi
    mkdir -p "$WT_ROOT"
    git -C "$ROOT" worktree add -b "wt/$name" "$dir" "$base" >/dev/null
    local hash
    hash="$(git -C "$dir" rev-parse --short HEAD)"
    echo "worktree: $dir"
    echo "branch:   wt/$name (base $hash)"
    echo "target:   $dir/target"
    echo
    echo "# source this before any cargo command in that worktree:"
    env_block "$name"
}

cmd_list() {
    [ -d "$WT_ROOT" ] || { echo "no worktrees"; exit 0; }
    git -C "$ROOT" worktree list
}

cmd_rm() {
    local name="${1:-}"
    [ -n "$name" ] || usage
    local dir="$WT_ROOT/$name"
    if [ -d "$dir" ]; then
        git -C "$ROOT" worktree remove --force "$dir" 2>/dev/null || {
            rm -rf "$dir"
            git -C "$ROOT" worktree prune
        }
    fi
    if git -C "$ROOT" show-ref --verify --quiet "refs/heads/wt/$name"; then
        git -C "$ROOT" branch -D "wt/$name" >/dev/null
    fi
    echo "removed worktree wt/$name"
}

cmd_env() {
    local name="${1:-}"
    [ -n "$name" ] || usage
    [ -d "$WT_ROOT/$name" ] || { echo "no such worktree: $name" >&2; exit 1; }
    env_block "$name"
}

case "${1:-}" in
    new) shift; cmd_new "$@" ;;
    list) cmd_list ;;
    rm) shift; cmd_rm "$@" ;;
    env) shift; cmd_env "$@" ;;
    *) usage ;;
esac
