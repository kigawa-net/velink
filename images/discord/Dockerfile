# Discord as a velink "Desktop app (VNC)": Xvfb provides the display,
# x11vnc serves it on 5900, and the official Discord client runs on top.
#
# Build from the repository root:
#   docker build -t velink-discord:dev images/discord
FROM debian:bookworm-slim

# X server, VNC server and the libraries the Discord client links against.
RUN apt-get update && apt-get install -y --no-install-recommends \
    xvfb x11vnc dbus-x11 x11-utils \
    ca-certificates curl \
    fonts-dejavu-core fonts-noto-color-emoji \
    libasound2 libatk-bridge2.0-0 libatk1.0-0 libatspi2.0-0 \
    libcairo2 libdbus-1-3 libdrm2 libexpat1 libgbm1 libglib2.0-0 \
    libgtk-3-0 libnotify4 libnspr4 libnss3 libpango-1.0-0 \
    libx11-6 libxcb1 libxcomposite1 libxdamage1 libxext6 libxfixes3 \
    libxkbcommon0 libxkbcommon-x11-0 libxrandr2 \
    && rm -rf /var/lib/apt/lists/*

# The official client. Discord ships a small launcher that downloads the
# application into $HOME on first start, so the image stays small and the
# login state lives on the workspace's persistent storage.
RUN curl -fsSL -o /tmp/discord.deb \
    "https://discord.com/api/download?platform=linux&arch=x64" \
    && apt-get update \
    && apt-get install -y --no-install-recommends /tmp/discord.deb \
    && rm -f /tmp/discord.deb \
    && rm -rf /var/lib/apt/lists/*

COPY entrypoint.sh /usr/local/bin/velink-desktop-entrypoint
RUN chmod 755 /usr/local/bin/velink-desktop-entrypoint

# velink mounts a persistent directory here and sets HOME to it, so the
# downloaded client and the Discord session survive restarts.
ENV DISPLAY=:99 \
    HOME=/home/velink \
    VNC_PORT=5900

EXPOSE 5900
ENTRYPOINT ["/usr/local/bin/velink-desktop-entrypoint"]
