#!/usr/bin/env bash
# Builds Overture in release mode and installs it for the current user:
# binary, desktop entry and icons under $PREFIX (default ~/.local).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
ICONS="$PREFIX/share/icons/hicolor"

cd "$ROOT"
cargo build --release -p overture-desktop

install -Dm755 -s target/release/overture-desktop "$BIN/overture"
install -Dm644 assets/linux/overture.desktop "$APPS/overture.desktop"
install -Dm644 assets/linux/overture.svg "$ICONS/scalable/apps/overture.svg"

for size in 16 22 24 32 48 64 128 256 512; do
    dir="$ICONS/${size}x${size}/apps"
    mkdir -p "$dir"
    if command -v magick >/dev/null; then
        magick assets/linux/overture.png -resize "${size}x${size}" "$dir/overture.png"
    elif command -v rsvg-convert >/dev/null; then
        rsvg-convert -w "$size" -h "$size" assets/linux/overture.svg -o "$dir/overture.png"
    fi
done

command -v update-desktop-database >/dev/null && update-desktop-database -q "$APPS" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t -f "$ICONS" || true
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true

echo "Installed Overture to $BIN/overture"
