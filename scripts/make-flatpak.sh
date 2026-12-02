#!/bin/bash
# Builds the Muzik Flatpak, installs it for this user, and writes a bundle.
#   scripts/make-flatpak.sh            # build + install + bundle
#   scripts/make-flatpak.sh --no-install
# The libVLC module (VLC master, pinned in the manifest) is cached by
# flatpak-builder after the first build, which takes a while.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
manifest="$here/build-aux/flatpak/io.github.jridder.Muzik.json"
work=${MUZIK_FLATPAK_DIR:-$HOME/.cache/muzik-dev/flatpak}
out=${MUZIK_PACKAGES:-$HOME/muzik-packages}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/Cargo.toml" | head -1)
mkdir -p "$work" "$out"

install=(--install --user)
[ "${1:-}" = "--no-install" ] && install=()

flatpak-builder --force-clean --ccache --state-dir="$work/state" \
    --repo="$work/repo" "${install[@]}" "$work/build" "$manifest"
flatpak build-bundle "$work/repo" "$out/Muzik-$version.flatpak" io.github.jridder.Muzik
echo "bundle: $out/Muzik-$version.flatpak"
