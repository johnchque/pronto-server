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

# ---- runtime: nothing but the binary ----
FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/
COPY --from=build /pronto /pronto
USER 65532:65532
# Configure with PRONTO_DATABASE_URL (required); see docs/DEPLOY.md.
ENV PRONTO_BIND=0.0.0.0:8080
EXPOSE 8080
# No shell or curl in this image: the binary checks itself.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["/pronto", "healthcheck"]
ENTRYPOINT ["/pronto"]
