# Visual Studio Code as a velink "Desktop app (VNC)" on port 5902.
# Extensions and settings live under $HOME (persistent storage).
#
# Build from the repository root (base image must exist locally first):
#   docker build -t velink-vscode:dev images/vscode
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# Stable redirect: always the current x64 .deb.
RUN apt-get update \
    && curl -fsSL -o /tmp/code.deb \
    "https://code.visualstudio.com/sha/download?os=linux-deb-x64" \
    && apt-get update \
    && apt-get install -y --no-install-recommends /tmp/code.deb \
    && rm -f /tmp/code.deb \
    && rm -rf /var/lib/apt/lists/*

ENV VNC_PORT=5902
EXPOSE 5902

# Run the Electron main process directly: the `code` CLI wrapper spawns
# it detached and exits 0, which would take PID1 (and the container) with
# it.
CMD ["/usr/share/code/code", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu"]
