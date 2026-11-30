FROM rust:1.85-bookworm AS chef
RUN cargo install cargo-chef --version 0.1.71 --locked
WORKDIR /workspace/rust

FROM chef AS planner
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/src/ src/
COPY rust/tests/ tests/
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS contract-test
COPY --from=planner /workspace/rust/recipe.json recipe.json
RUN cargo chef cook --release --locked --recipe-path recipe.json
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/src/ src/
COPY rust/tests/ tests/
COPY tests/fixtures/ /workspace/tests/fixtures/
RUN cargo test --release --locked
