# The Rust toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): rustc and cargo of
# the official image, rustfmt and clippy of the same release, and Debian's C compiler and linker,
# moved to their directory in the box. The image is one layer whose root is that directory. Built
# by ../build.sh with images/toolchains as the context.

# rust:1.100.1-slim-trixie (multi-arch index digest) of 2026-12-19. The Rust toolchain comes from
# it, and its Debian packages: gcc, binutils and glibc's development files. Renovate raises the
# digest behind this version. When the scan finds a vulnerability that only the image of a newer
# Rust has fixed, take the packages from that one, as ../rust-1.97/Dockerfile does, with its rule in renovate.json.
FROM docker.io/library/rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless the
# compiler is exactly this version.
ARG NAME=rust
ARG VERSION=1.100.1

# patchelf 0.18.0, a static binary of its release. ADD fails when the content is another one.
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
# rustfmt and clippy, which the image has not. Hashes from the release's manifest,
# https://static.rust-lang.org/dist/channel-rust-1.100.1.toml.
ADD --checksum=sha256:e73a3fd54bc05f9924f8ba7307409aede3ce58752f70f58582ed6f2e0f44cb16 \
    https://static.rust-lang.org/dist/2026-11-27/rustfmt-1.100.1-x86_64-unknown-linux-gnu.tar.gz /build/components/
ADD --checksum=sha256:ff6f7b4a63c62382e26d5cf7c85e73d95a53014851086034aa0ed1c0cf815160 \
    https://static.rust-lang.org/dist/2026-11-27/clippy-1.100.1-x86_64-unknown-linux-gnu.tar.gz /build/components/
COPY debian.sh rust-1.100/relocate.sh /build/
RUN set -eux; \
    toolchain="/usr/local/rustup/toolchains/${VERSION}-x86_64-unknown-linux-gnu"; \
    test "$("$toolchain/bin/rustc" --version | cut -d' ' -f2)" = "${VERSION}"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}" "$toolchain" \
        /build/components/*.tar.gz; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
