# prowl in a container: a static Rust build on Alpine. Directories such as Glama
# build this image, start it and read tools/list, which needs no browser: prowl
# downloads Chrome for Testing only on the first tool call. Chrome for Testing
# is built against glibc, so it does not run on Alpine: to use prowl, install it
# on your machine (README, Install).
FROM rust:1-alpine AS build
# aws-lc builds C and assembly: a C compiler (build-base) and musl-dev.
RUN apk add --no-cache musl-dev build-base
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM alpine:3
# rustls checks Google's certificate against the system's CA store when prowl downloads the browser.
RUN apk add --no-cache ca-certificates
COPY --from=build /src/target/release/prowl /usr/local/bin/prowl
ENV PROWL_HOME=/tmp/prowl
USER nobody
ENTRYPOINT ["prowl"]
