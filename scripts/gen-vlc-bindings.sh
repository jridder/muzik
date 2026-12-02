#!/bin/sh
# Regenerate crates/vlc-sys/src/bindings.rs from VLC's public headers.
# Usage: scripts/gen-vlc-bindings.sh [path to VLC include dir]
# Needs bindgen-cli (cargo install bindgen-cli) and a libclang
# (set LIBCLANG_PATH if it isn't found on its own).
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
inc=${1:-"$here/vlc-master/include"}
bindgen "$here/crates/vlc-sys/wrapper.h" \
    --allowlist-function 'libvlc_.*' \
    --allowlist-type 'libvlc_.*' \
    --allowlist-var 'LIBVLC_.*|libvlc_.*' \
    --blocklist-type 'FILE|_IO_.*' \
    --blocklist-function 'libvlc_log_set_file|libvlc_log_set|libvlc_log_get_.*' \
    --default-enum-style rust_non_exhaustive \
    --no-layout-tests \
    -o "$here/crates/vlc-sys/src/bindings.rs" \
    -- -I"$inc"
echo "wrote crates/vlc-sys/src/bindings.rs"
