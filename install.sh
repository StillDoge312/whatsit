#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

chmod +x "$DIR/whts"
mkdir -p "$HOME/.local/bin"
ln -sf "$DIR/whts" "$HOME/.local/bin/whts"

if [ -d "$HOME/.config/fish/completions" ]; then
  ln -sf "$DIR/completions/whts.fish" "$HOME/.config/fish/completions/whts.fish"
fi

"$HOME/.local/bin/whts" --stop >/dev/null 2>&1 || true
echo "Installed: ~/.local/bin/whts -> $DIR/whts"
