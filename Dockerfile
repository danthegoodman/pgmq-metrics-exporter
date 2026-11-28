# syntax=docker/dockerfile:1

# Keep in step with `rust` in mise.toml.
ARG RUST_VERSION=1.98.1

FROM rust:${RUST_VERSION}-slim-trixie AS build
WORKDIR /src

# Build the dependencies first, against placeholder sources, so this layer is
# cached until Cargo.toml or Cargo.lock change.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo 'fn main() {}' > src/main.rs \
    && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src

# Then the crate itself. COPY keeps the files' original timestamps, which can be
# older than the placeholders' build, so touch them to make cargo rebuild.
COPY src src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /src/target/release/pgmq-metrics-exporter /usr/local/bin/pgmq-metrics-exporter
EXPOSE 9090
USER nonroot:nonroot
ENTRYPOINT ["/usr/local/bin/pgmq-metrics-exporter"]
