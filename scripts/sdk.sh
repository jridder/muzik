#!/bin/bash
# Run a command inside the GNOME SDK with Rust, LLVM (for bindgen) and the
# development build of libVLC master. Examples:
#   scripts/sdk.sh cargo build
#   scripts/sdk.sh cargo run
#   scripts/sdk.sh                 # interactive shell
#
# libVLC master is built once with scripts/build-vlc.sh into
# ~/.cache/muzik-dev/vlc (a path without spaces: pkg-config can't handle them).
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
dev=${MUZIK_DEV:-$HOME/.cache/muzik-dev}
runtime=${MUZIK_SDK:-org.gnome.Sdk//51}

if [ $# -eq 0 ]; then set -- bash; fi

exec flatpak run \
    --filesystem=home \
    --share=network \
    --share=ipc \
    --socket=wayland \
    --socket=fallback-x11 \
    --socket=pulseaudio \
    --socket=session-bus \
    --filesystem=xdg-run/pipewire-0 \
    --device=dri \
    --env=MUZIK_DEV="$dev" \
    --env=GIO_USE_PROXY_RESOLVER=dummy \
    --env=MUZIK_SRC="$here" \
    --command=bash "$runtime" -c '
        source /usr/lib/sdk/rust-stable/enable.sh
        source /usr/lib/sdk/llvm23/enable.sh
        export CARGO_HOME="$MUZIK_DEV/cargo"
        export PKG_CONFIG_PATH="$MUZIK_DEV/vlc/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
        export LD_LIBRARY_PATH="$MUZIK_DEV/vlc/lib:$MUZIK_DEV/vlc/lib/vlc${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        export VLC_PLUGIN_PATH="$MUZIK_DEV/vlc/lib/vlc/plugins"
        export LIBCLANG_PATH=/usr/lib/sdk/llvm23/lib
        cd "$MUZIK_SRC"
        exec "$@"
    ' muzik-sdk "$@"
