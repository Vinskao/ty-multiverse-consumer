FROM lukemathwalker/cargo-chef:0.1.71-rust-1.88.0-slim-bookworm@sha256:18c601ef6fc3e0d4277984c3c0c6a1b9542f9a9d3ee8177a29a4922843150285 AS chef
WORKDIR /workspace/rust

FROM chef AS planner
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/rust-toolchain.toml ./
COPY rust/src/ src/
COPY rust/tests/ tests/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS contract-test
COPY --from=planner /workspace/rust/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/rust-toolchain.toml ./
COPY rust/src/ src/
COPY rust/tests/ tests/
COPY rust/migrations/ migrations/
COPY tests/fixtures/ /workspace/tests/fixtures/
RUN cargo test --release --locked

FROM chef AS builder
COPY --from=planner /workspace/rust/recipe.json recipe.json
RUN cargo chef cook --release --locked --bin ty-multiverse-consumer --recipe-path recipe.json
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/rust-toolchain.toml ./
COPY rust/src/ src/
COPY rust/migrations/ migrations/
RUN cargo build --release --locked --bin ty-multiverse-consumer

# Binary only: no shell, no package manager, runs as distroless "nonroot" (uid 65532).
# rustls everywhere, so only glibc/libgcc from the cc image are needed.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f AS runtime
COPY --from=builder /workspace/rust/target/release/ty-multiverse-consumer /usr/local/bin/ty-multiverse-consumer
USER 65532:65532
EXPOSE 8081
ENTRYPOINT ["/usr/local/bin/ty-multiverse-consumer"]
