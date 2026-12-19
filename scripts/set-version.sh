#!/usr/bin/env bash
# Set the workspace version in Cargo.toml and every workspace member's entry in Cargo.lock.
# Usage: scripts/set-version.sh YY.M.N (0.0.0 marks a build from a checkout)
set -euo pipefail
cd "$(dirname "$0")/.."

version=${1:?usage: set-version.sh VERSION}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "$version is not a version (YY.M.N)" >&2; exit 1; }

sed -i.bak "/^\[workspace.package\]/,/^\[/s/^version = \".*\"/version = \"$version\"/" Cargo.toml
rm Cargo.toml.bak

# Workspace members are the lockfile packages with no source line. The first pass finds them, the
# second rewrites the version line that follows each one's name.
tmp=$(mktemp)
awk -v version="$version" '
    FNR == NR { if (/^name = /) { member[$3] = 1; last = $3 } if (/^source = /) delete member[last]; next }
    /^name = / { name = $3 }
    /^version = / && name in member { $0 = "version = \"" version "\"" }
    { print }' Cargo.lock Cargo.lock > "$tmp"
mv "$tmp" Cargo.lock
