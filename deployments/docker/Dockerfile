# syntax=docker/dockerfile:1.7
#
# Jafari Storage — container image (standalone or cluster node).
#
#   docker build -f deployments/docker/Dockerfile -t jafari-storage:0.2.0 .
#
# Multi-stage build; the runtime image contains the binary, the web
# console, its config, a non-root user (jafari, uid/gid 10001 as in the Helm
# chart and deployments/kubernetes), and the Media Engine tools (libvips,
# FFmpeg; util-linux provides prlimit/unshare for the sandbox). Data lives
# in the /var/lib/jafari/data volume.

FROM node:22-trixie-slim AS console
WORKDIR /console
COPY console/package.json console/package-lock.json ./
RUN npm ci
COPY console/ ./
RUN npm run build

FROM rust:1.100-trixie AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p storage-server \
 && cp target/release/jafari-storage /usr/local/bin/jafari-storage

FROM debian:trixie-slim
ARG VERSION=0.2.0
LABEL org.opencontainers.image.title="Jafari Storage" \
      org.opencontainers.image.description="Self-hosted, S3-compatible object storage engine" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.source="https://github.com/startupjafari/jafari-storage" \
      org.opencontainers.image.licenses="Apache-2.0"
RUN apt-get update \
 && apt-get install -y --no-install-recommends libvips-tools libheif-plugin-aomenc ffmpeg util-linux ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd --gid 10001 jafari \
 && useradd --uid 10001 --gid 10001 --no-log-init --shell /usr/sbin/nologin \
      --home-dir /var/lib/jafari --create-home jafari \
 && mkdir -p /var/lib/jafari/data \
 && chown -R jafari:jafari /var/lib/jafari
COPY --from=build /usr/local/bin/jafari-storage /usr/local/bin/jafari-storage
COPY --from=console /console/dist /usr/share/jafari-storage/console
COPY config/standalone.toml /etc/jafari/config.toml
COPY LICENSE NOTICE /usr/share/doc/jafari-storage/

# Numeric, so Kubernetes can verify runAsNonRoot without runAsUser.
USER 10001:10001
ENV JAFARI_CONFIG=/etc/jafari/config.toml \
    JAFARI_STORAGE__DATA_DIR=/var/lib/jafari/data \
    JAFARI_LOGGING__FORMAT=json \
    JAFARI_ADMIN__CONSOLE_DIR=/usr/share/jafari-storage/console
VOLUME ["/var/lib/jafari/data"]
# 9000: S3 + JTP (data plane). 9001: admin, health, metrics, console
# (control plane). 9100: internal API between cluster nodes.
EXPOSE 9000 9001 9100
ENTRYPOINT ["/usr/local/bin/jafari-storage"]
CMD ["serve"]
