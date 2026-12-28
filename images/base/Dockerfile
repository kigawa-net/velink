# Common base for velink "Desktop app (VNC)" images: virtual display,
# VNC server, session dbus, fonts (including CJK) and the libraries
# Chromium/Qt desktop apps link against. Each application image builds
# on this, installs its client and sets CMD.
#
# Build first (from the repository root):
#   docker build -t harbor.kigawa.net/library/velink-desktop-base:latest images/base
FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    xvfb x11vnc dbus-x11 x11-utils imagemagick libnss-wrapper \
    ca-certificates curl procps \
    fonts-dejavu-core fonts-noto-cjk fonts-noto-color-emoji \
    libasound2 libatk-bridge2.0-0 libatk1.0-0 libatspi2.0-0 \
    libcairo2 libdbus-1-3 libdrm2 libegl1 libexpat1 libgbm1 libgl1 \
    libglib2.0-0 libgtk-3-0 libnotify4 libnspr4 libnss3 libpango-1.0-0 \
    libsecret-1-0 libx11-6 libxcb1 libxcb-icccm4 libxcb-image0 \
    libxcb-keysyms1 libxcb-randr0 libxcb-render-util0 libxcb-shape0 \
    libxcb-shm0 libxcb-sync1 libxcb-util1 libxcb-xfixes0 libxcb-xkb1 \
    libxcomposite1 libxdamage1 libxext6 libxfixes3 libxi6 \
    libxkbcommon-x11-0 libxkbcommon0 libxrandr2 libxrender1 \
    libxshmfence1 libxss1 libxtst6 \
    && rm -rf /var/lib/apt/lists/*

COPY entrypoint.sh /usr/local/bin/velink-entrypoint
RUN chmod 755 /usr/local/bin/velink-entrypoint

# velink mounts a persistent directory at HOME and publishes VNC_PORT on
# the host loopback only. Application images override VNC_PORT when they
# listen on a different port (one port per app so several can run at
# once).
ENV DISPLAY=:99 \
    HOME=/home/velink \
    VNC_PORT=5900

EXPOSE 5900
ENTRYPOINT ["/usr/local/bin/velink-entrypoint"]
