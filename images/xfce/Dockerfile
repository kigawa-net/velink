# General-purpose Xfce desktop as a velink "Desktop app (VNC)" on
# port 5906: a full desktop you can run anything on.
#
# Build from the repository root (base image must exist locally first):
#   docker build -t velink-xfce:dev images/xfce
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# apt cannot install at run time: velink runs containers as an unprivileged
# user with --cap-drop=ALL + no-new-privileges. Add packages by extending
# this Dockerfile (or drop AppImages/portable tools into $HOME, which is
# persistent). Tools below cover the "download and run" workflow.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
    xfce4 xfce4-terminal thunar mousepad \
    git nano curl wget unzip file xz-utils \
    && rm -rf /var/lib/apt/lists/*

ENV VNC_PORT=5906
EXPOSE 5906

CMD ["startxfce4"]
