# Runtime-only image. Build from the extracted Linux release directory.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates libgcc-s1 libssl3t64 libsqlite3-0 zlib1g \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0700 /data /home/navop
COPY --chmod=0755 navop-server /usr/local/bin/navop-server
ENV HOME=/home/navop NAVOP_DATA_DIR=/data NAVOP_MASTER_KEY_FILE=/run/secrets/navop-master-key
USER 10001:10001
WORKDIR /data
ENTRYPOINT ["/usr/local/bin/navop-server"]
CMD ["mcp", "--stdio"]
