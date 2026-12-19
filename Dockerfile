FROM rust:trixie AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=ring-target,target=/build/target \
    cargo build --locked --release && cp target/release/ring-recorder /recorder

# Keep the dynamic loader, shared libraries, and the zone used for clip names.
RUN mkdir /runtime && \
    cp --parents /usr/share/zoneinfo/America/Los_Angeles /runtime && \
    ldd /recorder | awk '{ for (i=1; i<=NF; i++) if ($i ~ /^\//) print $i }' | \
    xargs -r cp -L --parents -t /runtime

FROM scratch
COPY --from=builder /runtime/ /
COPY --from=builder /recorder /recorder
ENTRYPOINT ["/recorder"]
