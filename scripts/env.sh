# Local build helper for the sandboxed agent environment.
# The agent cannot write to ~/.cargo or ~/.rustup, so dependencies are cached
# inside the project and the installed stable toolchain is selected by name.
# On CI or a normal developer machine none of this is needed.
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-stable-aarch64-apple-darwin}"
export CARGO_HOME="${CARGO_HOME:-$ROOT/.cargo-home}"
