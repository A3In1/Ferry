# Ferry's self-hosted relay (P13.1). Build from the repository root:
#   docker build -f relay/Dockerfile -t ferry-relay .
#   docker run -d -p 443:443 -p 80:80 -v ferry-relay:/data ferry-relay --name relay.example.com
# The first start prints the address and pin; add device ids to /data/allowed.txt.
FROM rust:1-slim AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p ferry-relay

FROM debian:stable-slim
RUN useradd --system --home /data ferry && mkdir /data && chown ferry /data
COPY --from=build /src/target/release/ferry-relay /usr/local/bin/ferry-relay
USER ferry
VOLUME /data
EXPOSE 80 443
ENTRYPOINT ["ferry-relay", "--dir", "/data"]
