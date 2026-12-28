# Telegram Desktop as a velink "Desktop app (VNC)" on port 5901.
#
# Build from the repository root (base image must exist locally first):
#   docker build -t velink-telegram:dev images/telegram
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# Official tarball; it bundles its own Qt. Bump the version by following
# https://telegram.org/dl/desktop/linux (the redirect names the file).
RUN apt-get update \
    && apt-get install -y --no-install-recommends xz-utils \
    && curl -fsSL -o /tmp/telegram.tar.xz \
    "https://td.telegram.org/linux-x64/td-setup-linux-x64-7.5.1.tar.xz" \
    && mkdir -p /opt/telegram \
    && tar -xJf /tmp/telegram.tar.xz -C /opt/telegram --strip-components=1 \
    && rm -f /tmp/telegram.tar.xz \
    && rm -rf /var/lib/apt/lists/*

ENV VNC_PORT=5901
EXPOSE 5901

CMD ["/opt/telegram/Telegram"]
