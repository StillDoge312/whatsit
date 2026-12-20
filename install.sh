#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export PATH="$HOME/.cargo/bin:$PATH"

if ! command -v cargo >/dev/null 2>&1; then
  echo "Error: cargo not found. Install Rust via https://rustup.rs" >&2
  exit 1
fi

echo "Building whts (release)..."
cargo build --release --manifest-path "$DIR/Cargo.toml"

mkdir -p "$HOME/.local/bin"
"$HOME/.local/bin/whts" --stop >/dev/null 2>&1 || true
ln -sf "$DIR/target/release/whts" "$HOME/.local/bin/whts"

if [ -d "$HOME/.config/fish/completions" ]; then
  ln -sf "$DIR/completions/whts.fish" "$HOME/.config/fish/completions/whts.fish"
fi

echo "Installed: ~/.local/bin/whts -> $DIR/target/release/whts"
