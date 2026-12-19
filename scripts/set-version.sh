#!/usr/bin/env bash
# Set the workspace version in Cargo.toml and every workspace member's entry in Cargo.lock.
# Usage: scripts/set-version.sh YY.M.N (0.0.0 marks a build from a checkout)
set -euo pipefail
cd "$(dirname "$0")/.."

version=${1:?usage: set-version.sh VERSION}
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "$version is not a version (YY.M.N)" >&2; exit 1; }

sed -i.bak "/^\[workspace.package\]/,/^\[/s/^version = \".*\"/version = \"$version\"/" Cargo.toml
rm Cargo.toml.bak

# Workspace members are the overture-* packages in the lockfile; the patched GPUI crates have no
# source line either but keep their own versions.
tmp=$(mktemp)
awk -v version="$version" '
    /^name = / { name = $3 }
    /^version = / && name ~ /^"overture-/ { $0 = "version = \"" version "\"" }
    { print }' Cargo.lock > "$tmp"
mv "$tmp" Cargo.lock
