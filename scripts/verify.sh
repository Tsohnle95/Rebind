#!/usr/bin/env bash
# Reproduce the Mac release checks locally.
#
#   ./scripts/verify.sh
#
# On the sandboxed development host, run `source scripts/env.sh` first so the
# installed toolchain and the in-project crate cache are used.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "== toolchain =="
rustc -vV
cargo -V

echo "== format =="
cargo fmt --all --check

echo "== clippy (workspace, all targets) =="
cargo clippy --workspace --all-targets --locked -- -D warnings

echo "== hardware-free tests =="
cargo test --workspace --locked

echo "== release build =="
cargo build --workspace --release --locked

echo "== app bundle (ad-hoc signed) =="
./scripts/package-macos.sh

echo "== bundle verification =="
codesign --verify --verbose=2 "dist/Peripheral Configurator.app"
echo "verify: ok"
