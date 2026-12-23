# microbox-base: the common layer of every agent image (ADR-0008).
# Debian slim, git, curl, CA trust for the runtime CA, process recorder, non-root
# user `agent`.
#
# The runtime CA (/.msb/tls/ca.pem) only exists inside a running box with TLS
# interception (ADR-0010), never at build time. The entrypoint adds it to the
# system trust store at box start, then drops to `agent` (INV-15).

# The process recorder (ADR-0014), a static binary so that it depends on nothing in the image.
# The named context `source` is this repository's root:
#   docker build --build-context source=. images/base
# rust:1.97.0-slim-trixie (multi-arch index digest)
FROM docker.io/library/rust:1.97.0-slim-trixie@sha256:686a437ead83701e8f871e66e838c3ec55f46b5fc235b025756396ac823bdc51 AS build-recorder
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends musl-tools; \
    rustup target add x86_64-unknown-linux-musl
WORKDIR /src
COPY --from=source Cargo.toml Cargo.lock ./
COPY --from=source crates crates
RUN cargo build --locked --release --package microbox-recorder --target x86_64-unknown-linux-musl

# Only the binary; the L2 tests take it from here (`--target recorder --output`).
FROM scratch AS recorder
COPY --from=build-recorder /src/target/x86_64-unknown-linux-musl/release/microbox-recorder /microbox-recorder

# debian:trixie-20261123-slim (multi-arch index digest)
FROM docker.io/library/debian:trixie-20261123-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

ARG AGENT_UID=1000

# Package versions follow the pinned Debian snapshot above; caches and apt lists
# are removed in the same layer.
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates curl git; \
    apt-get clean; \
    rm -rf /var/lib/apt/lists/* /var/cache/apt/* /var/cache/debconf/*-old /var/log/apt/* /var/log/dpkg.log; \
    useradd --uid "${AGENT_UID}" --user-group --create-home --shell /bin/bash agent; \
    install -d -o agent -g agent -m 0755 /workspace

COPY --chmod=0755 microbox-trust-ca microbox-entrypoint /usr/local/bin/
# Root only: the agent has no use for it.
COPY --from=recorder --chmod=0700 /microbox-recorder /usr/local/bin/microbox-recorder

WORKDIR /workspace

# The box starts as root only so that the entrypoint can install the runtime CA;
# every command it runs is executed as `agent` (see microbox-entrypoint).
USER root
ENTRYPOINT ["/usr/local/bin/microbox-entrypoint"]
CMD ["/bin/bash"]
