# Slack as a velink "Desktop app (VNC)" on port 5903.
#
# Build from the repository root (base image must exist locally first):
#   docker build -t velink-slack:dev images/slack
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# Official .deb. Bump by taking the current link from
# https://slack.com/downloads/linux (the instructions page carries it).
RUN apt-get update \
    && curl -fsSL -o /tmp/slack.deb \
    "https://downloads.slack-edge.com/desktop-releases/linux/x64/4.53.292/slack-desktop-4.53.292-amd64.deb" \
    && apt-get update \
    && apt-get install -y --no-install-recommends /tmp/slack.deb \
    && rm -f /tmp/slack.deb \
    && rm -rf /var/lib/apt/lists/*

ENV VNC_PORT=5903
EXPOSE 5903

CMD ["slack", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu"]
