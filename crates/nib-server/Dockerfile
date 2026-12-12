# syntax=docker/dockerfile:1
# nib-server. Build from the repository root (it needs the whole workspace):
#   docker build -f crates/nib-server/Dockerfile -t nib-server .

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
# Check queries against the saved descriptions in .sqlx/: no database at build time.
ENV SQLX_OFFLINE=true
# The workspace's release profile (fat LTO, one codegen unit) is tuned for the
# tablet binary; the server doesn't need it, and builds much faster without.
ENV CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
RUN --mount=type=cache,target=/usr/local/cargo/registry     --mount=type=cache,target=/src/target     cargo build --release --locked -p nib-server --bin nib-server     && cp target/release/nib-server /nib-server

# Just glibc and CA certificates: no shell, runs as an unprivileged user.
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /nib-server /usr/local/bin/nib-server
ENV BIND_ADDR=0.0.0.0:3000
EXPOSE 3000
ENTRYPOINT ["nib-server"]
