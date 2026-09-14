FROM rust:1.98.1-alpine3.24 AS rust-deps
WORKDIR /src

# Build only dependencies while Cargo.toml and Cargo.lock stay unchanged.
RUN apk add --no-cache build-base
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && \
    printf 'fn main() {}\n' > src/main.rs && \
    cargo build --release --locked --bin task-notifier && \
    rm -rf src && \
    rm -f target/release/task-notifier target/release/deps/task_notifier-* && \
    rm -rf target/release/.fingerprint/task-notifier-*

FROM rust-deps AS rust-build
COPY src ./src
# Force the real binary to rebuild while retaining compiled dependencies.
RUN touch src/main.rs && \
    cargo build --release --locked --bin task-notifier

FROM alpine:3.24 AS runtime
WORKDIR /app
RUN apk add --no-cache ca-certificates git openssh-client-default && \
    mkdir -p /app/data
ENV GIT_TERMINAL_PROMPT=0
COPY --from=rust-build /src/target/release/task-notifier /usr/local/bin/task-notifier
VOLUME ["/app/data"]
ENTRYPOINT ["/usr/local/bin/task-notifier"]
