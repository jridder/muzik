#!/bin/bash
# Build libVLC from a VLC master source tree into ~/.cache/muzik-dev/vlc,
# inside the GNOME SDK, for development. (The Flatpak build has its own
# module in the manifest.) Usage: scripts/build-vlc.sh [vlc source dir]
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
src=$(cd "${1:-$here/vlc-master}" && pwd)
dev=${MUZIK_DEV:-$HOME/.cache/muzik-dev}
mkdir -p "$dev"

flatpak run --filesystem=home --env=DEV="$dev" --env=SRC="$src" \
    --command=bash org.gnome.Sdk//51 -c '
    set -eu
    cd "$SRC"
    opts=(--prefix="$DEV/vlc" --libdir=lib --buildtype=release
          -Dvlc=false -Dtests=disabled -Dqt=disabled -Dskins2=disabled
          -Drust=disabled -Dnls=disabled -Dupdate-check=disabled -Dlua=disabled)
    if [ -d "$DEV/vlc-build/meson-private" ]; then
        meson configure "$DEV/vlc-build" "${opts[@]}"
    else
        meson setup "$DEV/vlc-build" . "${opts[@]}"
    fi
    ninja -C "$DEV/vlc-build" install
'
