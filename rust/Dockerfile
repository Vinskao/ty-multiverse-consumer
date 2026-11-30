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
