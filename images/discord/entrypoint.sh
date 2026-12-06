#!/bin/sh
# Start a virtual display, publish it over VNC, then run the desktop app.
#
# velink connects with `vnc://127.0.0.1:<VNC_PORT>`; the port is published
# on the host loopback only, so x11vnc must listen on every container
# interface (the port mapping already keeps it off the LAN).
set -eu

: "${DISPLAY:=:99}"
: "${VNC_PORT:=5900}"
: "${SCREEN:=1920x1080x24}"

mkdir -p "$HOME"

Xvfb "$DISPLAY" -screen 0 "$SCREEN" -nolisten tcp -ac &
xvfb_pid=$!

# Wait for the display socket before anything draws on it.
socket="/tmp/.X11-unix/X${DISPLAY#:}"
for _ in $(seq 1 50); do
    [ -S "$socket" ] && break
    sleep 0.1
done
if [ ! -S "$socket" ]; then
    echo "velink: Xvfb did not start (no $socket)" >&2
    exit 1
fi

x11vnc -display "$DISPLAY" -rfbport "$VNC_PORT" -forever -shared -nopw \
    -quiet -bg -o /tmp/x11vnc.log

# Chromium's setuid sandbox cannot work under `--cap-drop=ALL` +
# `no-new-privileges`, and the default 64 MB /dev/shm is too small for it;
# both flags are handled here so the manifest needs no special casing.
trap 'kill $xvfb_pid 2>/dev/null || true' EXIT INT TERM
exec /usr/bin/discord \
    --no-sandbox \
    --disable-dev-shm-usage \
    --disable-gpu \
    "$@"
