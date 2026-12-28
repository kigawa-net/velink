# LibreOffice (Japanese UI) as a velink "Desktop app (VNC)" on port 5904.
#
# Build from the repository root (base image must exist locally first):
#   docker build -t velink-libreoffice:dev images/libreoffice
FROM harbor.kigawa.net/library/velink-desktop-base:latest

# GTK3 frontend plus the Japanese language pack; CJK glyphs come from
# fonts-noto-cjk in the base image. Documents open from and save to the
# persistent $HOME.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
    libreoffice-gtk3 libreoffice-l10n-ja libreoffice-help-ja \
    && rm -rf /var/lib/apt/lists/*

ENV VNC_PORT=5904
EXPOSE 5904

CMD ["soffice", "--nologo", "--nofirststartwizard"]
