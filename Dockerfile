# inkwell: the print and scan server, as one container.
#
#   podman build -t inkwell .
#   podman run --rm inkwell inkwell --help
#
# Runtime needs (docs/INSTALL.md): the printer's USB bus (/dev/bus/usb plus a device-cgroup rule
# for major 189), the config at /config/inkwell.json, a writable /var/lib/inkwell (the spool),
# the IPP/web port and, if used, SANE's 6566 and its data ports published as the same numbers.
# DNS-SD comes from the host's avahi-daemon: `serve --avahi-file` writes its service file.

# 1. The web app.
FROM docker.io/library/node:24-trixie-slim AS web
WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build

# 2. The server (glibc, the same Debian as the runtime). web/dist is embedded at compile time.
FROM docker.io/library/rust:1-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web /web/dist ./web/dist
RUN CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked -p inkwell \
 && cp target/release/inkwell /inkwell

# 3. The HP PPDs, made from the installed driver's own source (Debian ships hpcups.drv, not PPDs),
#    so a PPD always matches its hpcups: /ppd/hp-<model>.ppd.gz.
FROM docker.io/library/debian:trixie-slim AS ppd
RUN apt-get update && apt-get install -y --no-install-recommends cups-ppdc printer-driver-hpcups \
 && mkdir /ppd && ppdc -z -d /ppd /usr/share/cups/drv/hpcups.drv && ls /ppd | wc -l

# 4. Runtime: Ghostscript (render), hpcups (the HP driver and its PPDs), Tesseract
#    (searchable scans), Python with numpy/scipy (the scripted raster filters).
FROM docker.io/library/debian:trixie-slim
LABEL org.opencontainers.image.title="inkwell" \
      org.opencontainers.image.description="Print and scan server for HP USB printers" \
      org.opencontainers.image.source="https://github.com/Alneb/inkwell" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later"
ARG OCR_LANGUAGES="eng spa"
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates tzdata ghostscript printer-driver-hpcups \
      tesseract-ocr $(printf 'tesseract-ocr-%s ' $OCR_LANGUAGES) \
      python3 python3-numpy python3-scipy \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 1000 --home-dir /var/lib/inkwell --shell /usr/sbin/nologin inkwell \
 && mkdir -p /var/lib/inkwell /config && chown inkwell: /var/lib/inkwell
COPY --from=build /inkwell /usr/local/bin/inkwell
COPY --from=ppd /ppd /usr/share/ppd/hpcups
COPY filters /usr/share/inkwell/filters
COPY tests/fixtures /usr/share/inkwell/fixtures
COPY deploy/inkwell.example.json /usr/share/inkwell/inkwell.example.json
ENV RUST_LOG=info
USER inkwell
VOLUME ["/var/lib/inkwell"]
EXPOSE 8631 6566
ENTRYPOINT ["inkwell", "--config", "/config/inkwell.json"]
CMD ["serve"]
