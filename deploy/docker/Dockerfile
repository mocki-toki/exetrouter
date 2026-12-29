# Native multi-stage build; no runtime Rust toolchain or build credentials.
FROM rust:1.90-bookworm AS build
WORKDIR /source
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY scripts/install.sh ./scripts/install.sh
RUN --mount=type=cache,target=/source/target,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    cargo build --locked --release --bins && mkdir -p /out && cp target/release/exrd target/release/exr /out/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/exrd /usr/local/bin/exrd
COPY --from=build /out/exr /usr/local/bin/exr
ADD --checksum=sha256:238afb57e498990742f84b9ce6167b4e256ac06104a9938ce953bc41c14bea51 --chmod=0444 https://raw.githubusercontent.com/Ikaleio/dubias/fec1f13a4a747eddbe6b787dd07d4d70a6eb5c08/LICENSE /usr/local/share/exetrouter/dubias/LICENSE
ADD --checksum=sha256:3910a6041914fdcee18b55bbd7e210a1d59164087365d81e934023549a8b0a82 --chmod=0444 https://raw.githubusercontent.com/Ikaleio/dubias/fec1f13a4a747eddbe6b787dd07d4d70a6eb5c08/data/shared_detector.bin /usr/local/share/exetrouter/dubias/shared_detector.bin
ADD --checksum=sha256:1968cc40427d4f6b437c7630975fe60e58eb010bd53ae15e325bf34eaaae7899 --chmod=0444 https://raw.githubusercontent.com/Ikaleio/dubias/fec1f13a4a747eddbe6b787dd07d4d70a6eb5c08/data/unified_bank.json /usr/local/share/exetrouter/dubias/unified_bank.json
# Host gateway and optional compatibility helpers are shipped with the same image.
COPY deploy/docker/update-host deploy/docker/exrd-host /usr/local/share/exetrouter/
ARG EXETROUTER_VERSION=development
ARG EXETROUTER_REVISION=unknown
LABEL org.opencontainers.image.source="https://github.com/mocki-toki/exetrouter" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.version="$EXETROUTER_VERSION" \
      org.opencontainers.image.revision="$EXETROUTER_REVISION" \
      io.exetrouter.schema-version="25"
USER 10001:10002
ENTRYPOINT ["/usr/local/bin/exrd"]
CMD ["serve", "--allow-container-listen"]
