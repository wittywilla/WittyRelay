# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright (C) 2026 WittyWilla and contributors
#
# A static musl binary on distroless: no shell, no package manager, runs as an
# unprivileged user. Built once on the build machine's own platform and
# cross-compiled for each platform buildx asks for (amd64, arm64) with zig as
# the linker, so no emulation is needed.

FROM --platform=$BUILDPLATFORM rust:1.100-alpine AS build
ARG TARGETARCH
ARG VERSION=0.3.0
RUN apk add --no-cache musl-dev zig cmake make perl \
 && cargo install --locked cargo-zigbuild --version 0.25.1
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY code ./code
COPY file ./file
COPY quic ./quic
COPY stream ./stream
COPY web-transport ./web-transport
COPY flow ./flow
COPY scripts/build.sh scripts/no-paths.sh ./scripts/
ENV WITTYRELAY_VERSION=${VERSION} CARGO_TARGET_DIR=/target
RUN case "$TARGETARCH" in \
      amd64) t=x86_64-unknown-linux-musl ;; \
      arm64) t=aarch64-unknown-linux-musl ;; \
      *) echo "unsupported architecture $TARGETARCH"; exit 1 ;; \
    esac \
 && rustup target add "$t" \
 && sh scripts/build.sh "$t" zigbuild \
 && sh scripts/no-paths.sh "/target/$t/release/wittyrelay" \
 && install -D "/target/$t/release/wittyrelay" /out/wittyrelay \
 && mkdir -p /out/data

FROM gcr.io/distroless/static-debian13:nonroot
COPY --from=build /out/wittyrelay /usr/local/bin/wittyrelay
COPY --from=build --chown=65532:65532 /out/data /data
USER 65532:65532
ENV WITTYRELAY_DATA_DIR=/data
VOLUME ["/data"]
# Docker lets a program without rights open port 443 in a container of its own. 8081 is the admin page: off unless
# WITTYRELAY_ADMIN is set (docs/ADMIN.md).
EXPOSE 443/udp 443/tcp 8081/tcp
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s CMD ["/usr/local/bin/wittyrelay", "health"]
ENTRYPOINT ["/usr/local/bin/wittyrelay"]
