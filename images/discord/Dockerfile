# Discord as a velink "Desktop app (VNC)".
#
# Build from the repository root (base image must exist locally first):
#   docker build -t harbor.kigawa.net/library/velink-desktop-base:latest images/base
#   docker build -t velink-discord:dev images/discord
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# The official client. Discord ships a small launcher that downloads the
# application into $HOME on first start, so the image stays small and the
# login state lives on the workspace's persistent storage.
RUN apt-get update \
    && curl -fsSL -o /tmp/discord.deb \
    "https://discord.com/api/download?platform=linux&arch=x64" \
    && apt-get update \
    && apt-get install -y --no-install-recommends /tmp/discord.deb \
    && rm -f /tmp/discord.deb \
    && rm -rf /var/lib/apt/lists/*

CMD ["/usr/bin/discord", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu"]
