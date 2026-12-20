#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "${1:-}" in
  --prebuilt) test -x target/release/khermes || { echo "Missing target/release/khermes" >&2; exit 1; } ;;
  "") cargo build --release --locked ;;
  *) echo "Usage: sh install.sh [--prebuilt]" >&2; exit 1 ;;
esac
bin="$HOME/.local/bin"
config="$HOME/.config/khermes"
umask 077
mkdir -p "$bin" "$config"
tmp=$(mktemp "$bin/.khermes.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
install -m 755 target/release/khermes "$tmp"
if [ ! -e "$config/khermes.toml" ] && [ ! -L "$config/khermes.toml" ]; then
    (set -C; cat khermes.current.toml > "$config/khermes.toml")
fi
if [ -d "$bin/khermes" ]; then
    echo "Destination is a directory: $bin/khermes" >&2
    exit 1
fi
mv -f "$tmp" "$bin/khermes"
printf 'Installed %s/khermes\nConfig: %s/khermes.toml\n' "$bin" "$config"
case ":$PATH:" in
    *":$bin:"*) ;;
    *) echo 'Add to your shell: export PATH="$HOME/.local/bin:$PATH"' ;;
esac
