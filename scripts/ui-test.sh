#!/bin/bash
# Runs Muzik headless under GTK's Broadway backend and drives it with a
# MUZIK_SCRIPT (see src/ui/script.rs), e.g. to take screenshots:
#
#   scripts/ui-test.sh /path/to/home "wait 2; section albums; shot /tmp/a.png; quit"
#
# The first argument is a MUZIK_HOME (config, library and cache live there,
# never in the real ones). It and any screenshot paths must be under $HOME:
# the app runs in the Flatpak SDK sandbox, which has its own /tmp. Broadway only draws while a client is connected,
# so a headless Chrome is pointed at it. Audio goes to the PipeWire sink
# named by MUZIK_PW_TARGET (default: muzik-test, a null sink; create it with
#   pw-cli create-node adapter '{ factory.name=support.null-audio-sink
#     node.name=muzik-test media.class=Audio/Sink object.linger=true
#     audio.position=[FL FR] }'
# so tests stay silent).
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
home=$1
script=$2
display=${BROADWAY_DISPLAY_NUM:-7}
port=$((8080 + display))
size=${MUZIK_TEST_SIZE:-1280,860}
chrome_dir=$(mktemp -d)
trap 'kill $chrome_pid 2>/dev/null; wait $chrome_pid 2>/dev/null; rm -rf "$chrome_dir" 2>/dev/null || true' EXIT

google-chrome --headless=new --no-first-run --disable-gpu --user-data-dir="$chrome_dir" \
    --window-size="$size" "http://127.0.0.1:$port/" >/dev/null 2>&1 &
chrome_pid=$!

"$here/scripts/sdk.sh" bash -c "
    gtk4-broadwayd :$display >\${BROADWAY_LOG:-/dev/null} 2>&1 &
    bw=\$!
    sleep 1
    GDK_BACKEND=broadway BROADWAY_DISPLAY=:$display MUZIK_HOME='$home' \
    MUZIK_PW_TARGET=\${MUZIK_PW_TARGET:-muzik-test} MUZIK_SCRIPT='$script' \
    RUST_LOG=\${RUST_LOG:-muzik=info} timeout \${MUZIK_TEST_TIMEOUT:-90} target/debug/muzik
    status=\$?
    kill \$bw
    exit \$status
"
