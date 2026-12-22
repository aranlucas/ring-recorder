FROM rust:trixie AS deps
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
# Compile dependencies against an empty main, so source edits reuse this layer.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && \
    cargo build --locked --release && \
    cargo test --locked --release --no-run

FROM deps AS source
COPY src ./src
# The checkout can be older than the empty main's build, which Cargo would call fresh.
RUN touch src/main.rs

FROM source AS test
COPY tests ./tests
RUN cargo test --locked --release

FROM source AS builder
RUN cargo build --locked --release && cp target/release/ring-recorder /recorder

# Keep the dynamic loader, shared libraries, and the zone used for clip names.
RUN mkdir /runtime && \
    cp --parents /usr/share/zoneinfo/America/Los_Angeles /runtime && \
    ldd /recorder | awk '{ for (i=1; i<=NF; i++) if ($i ~ /^\//) print $i }' | \
    xargs -r cp -L --parents -t /runtime

FROM scratch
COPY --from=builder /runtime/ /
COPY --from=builder /recorder /recorder
ENTRYPOINT ["/recorder"]
