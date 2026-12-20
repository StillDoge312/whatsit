#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

chmod +x "$DIR/whatsit"
mkdir -p "$HOME/.local/bin"
ln -sf "$DIR/whatsit" "$HOME/.local/bin/whatsit"

if [ -d "$HOME/.config/fish/completions" ]; then
  ln -sf "$DIR/completions/whatsit.fish" "$HOME/.config/fish/completions/whatsit.fish"
fi

"$HOME/.local/bin/whatsit" --stop >/dev/null 2>&1 || true
echo "Installed: ~/.local/bin/whatsit -> $DIR/whatsit"
