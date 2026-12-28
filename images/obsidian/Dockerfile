# Obsidian as a velink "Desktop app (VNC)" on port 5905.
# Create or open vaults under $HOME so they survive container removal.
#
# Build from the repository root (base image must exist locally first):
#   docker build -t velink-obsidian:dev images/obsidian
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# Official .deb from the GitHub release. Bump by taking the latest
# release from https://github.com/obsidianmd/obsidian-releases.
RUN apt-get update \
    && curl -fsSL -o /tmp/obsidian.deb \
    "https://github.com/obsidianmd/obsidian-releases/releases/download/v1.15.1/obsidian_1.15.1_amd64.deb" \
    && apt-get update \
    && apt-get install -y --no-install-recommends /tmp/obsidian.deb \
    && rm -f /tmp/obsidian.deb \
    && rm -rf /var/lib/apt/lists/*

ENV VNC_PORT=5905
EXPOSE 5905

CMD ["obsidian", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu"]
