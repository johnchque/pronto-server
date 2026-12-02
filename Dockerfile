# syntax=docker/dockerfile:1

# ---- build: fully static binary (musl) ----
FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev gcc
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p pronto-server \
 && cp target/release/pronto /pronto
RUN mkdir /data && chown 65532:65532 /data

# ---- runtime: nothing but the binary ----
FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/
COPY --from=build /pronto /pronto
COPY --from=build --chown=65532:65532 /data /data
USER 65532:65532
ENV PRONTO_DATA_DIR=/data \
    PRONTO_BIND=0.0.0.0:8080
EXPOSE 8080
VOLUME /data
ENTRYPOINT ["/pronto"]
