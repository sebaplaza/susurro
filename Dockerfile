# Web version: the gateway (static musl binary) and the built UI, in an empty image.

FROM node:22-alpine AS ui
WORKDIR /src
RUN corepack enable
COPY package.json pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY vite.config.js ./
COPY ui ui
RUN pnpm build

FROM rust:1-alpine AS gateway
# aws-lc-sys (rustls crypto) builds C code with the musl toolchain.
RUN apk add --no-cache musl-dev gcc g++ make cmake perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --release --locked -p susurro-gateway

FROM scratch
COPY --from=gateway /src/target/release/susurro-gateway /susurro-gateway
COPY --from=ui /src/ui-dist /ui-dist
ENV SUSURRO_UI=/ui-dist \
    SUSURRO_LISTEN=0.0.0.0:8080
EXPOSE 8080
USER 65534:65534
ENTRYPOINT ["/susurro-gateway"]
