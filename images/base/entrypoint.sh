#!/bin/sh
# Start the virtual display and its VNC server, then hand over to the
# image's CMD. Every velink desktop-app image uses this contract:
# ENTRYPOINT (this file) + a per-image CMD.
set -eu

: "${DISPLAY:=:99}"
: "${VNC_PORT:=5900}"
: "${SCREEN:=1920x1080x24}"

if [ $# -eq 0 ]; then
    echo "velink: no command; desktop images must set CMD" >&2
    exit 1
fi

# Writable runtime dir for dbus/xdg. The root filesystem may be
# read-only, so this lives on /tmp (a tmpfs under velink).
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/tmp/xdg-runtime}"
mkdir -p "$XDG_RUNTIME_DIR"
chmod 700 "$XDG_RUNTIME_DIR"

mkdir -p "$HOME"

# Xvfb refuses to create its socket directory as an unprivileged user;
# make it (1777) up front so the real socket path is used.
mkdir -p /tmp/.X11-unix
chmod 1777 /tmp/.X11-unix

# The container runs as an arbitrary uid with no /etc/passwd entry, and
# dbus (plus anything else calling getpwuid) fails without one. The root
# filesystem is read-only, so nss_wrapper serves a generated entry from
# /tmp instead.
uid="$(id -u)"
gid="$(id -g)"
if ! getent passwd "$uid" >/dev/null 2>&1; then
    export NSS_WRAPPER_PASSWD=/tmp/nss-passwd
    export NSS_WRAPPER_GROUP=/tmp/nss-group
    { cat /etc/passwd; echo "velink:x:$uid:$gid:velink:$HOME:/bin/sh"; } > "$NSS_WRAPPER_PASSWD"
    { cat /etc/group; echo "velink:x:$gid:"; } > "$NSS_WRAPPER_GROUP"
    if [ -f /usr/lib/x86_64-linux-gnu/libnss_wrapper.so ]; then
        export LD_PRELOAD="/usr/lib/x86_64-linux-gnu/libnss_wrapper.so${LD_PRELOAD:+:$LD_PRELOAD}"
    fi
fi

Xvfb "$DISPLAY" -screen 0 "$SCREEN" -nolisten tcp -ac &
socket="/tmp/.X11-unix/X${DISPLAY#:}"
for _ in $(seq 1 50); do
    [ -S "$socket" ] && break
    sleep 0.1
done
if [ ! -S "$socket" ]; then
    echo "velink: Xvfb did not start (no $socket)" >&2
    exit 1
fi

# Loopback-only port mapping already keeps this off the LAN; the server
# itself listens on every container interface so the mapping can reach it.
x11vnc -display "$DISPLAY" -rfbport "$VNC_PORT" -forever -shared -nopw \
    -quiet -bg -o /tmp/x11vnc.log

# Session bus: desktop apps (Telegram, Xfce, ...) expect one to exist.
if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
    eval "$(dbus-launch --sh-syntax)"
    export DBUS_SESSION_BUS_ADDRESS DBUS_SESSION_BUS_PID
fi

# Chromium/Electron sandboxing cannot work under --cap-drop=ALL +
# no-new-privileges, and the default 64 MB /dev/shm is too small for it;
# images pass --no-sandbox --disable-dev-shm-usage in their CMD.
exec "$@"
