# The Rust toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): rustc and cargo of
# the official image, rustfmt and clippy of the same release, and Debian's C compiler and linker,
# moved to their directory in the box. The image is one layer whose root is that directory. Built
# by ../build.sh with images/toolchains as the context.

# rust:1.97.0-slim-trixie (multi-arch index digest), the image agent-microbox-platform and the
# process recorder build on. Only the Rust toolchain comes from it: its Debian packages are of
# July 2026 and have known vulnerabilities.
FROM docker.io/library/rust:1.97.0-slim-trixie@sha256:686a437ead83701e8f871e66e838c3ec55f46b5fc235b025756396ac823bdc51 AS rust

# rust:1.100.1-slim-trixie (multi-arch index digest) of 2026-12-19, for its Debian packages: gcc,
# binutils and glibc's development files. Its Rust is not used. Raise it when the scan finds a
# fixed vulnerability in them.
FROM docker.io/library/rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless the
# compiler is exactly this version.
ARG NAME=rust
ARG VERSION=1.97.0

# patchelf 0.18.0, a static binary of its release. ADD fails when the content is another one.
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
# rustfmt and clippy, which the image has not. Hashes from the release's manifest,
# https://static.rust-lang.org/dist/channel-rust-1.97.0.toml.
ADD --checksum=sha256:7b5d4b02c8d0f7c3be64d3bc2e0738ccb06dc0492f81a93c4fcb223ff93f8b38 \
    https://static.rust-lang.org/dist/2026-07-09/rustfmt-1.97.0-x86_64-unknown-linux-gnu.tar.gz /build/components/
ADD --checksum=sha256:b3fe2a650456f055f4163e7de8c230609a5daf72c204a4a64cc6b51b5eb72e3e \
    https://static.rust-lang.org/dist/2026-07-09/clippy-1.97.0-x86_64-unknown-linux-gnu.tar.gz /build/components/
COPY --from=rust /usr/local/rustup/toolchains/ /build/toolchains/
COPY debian.sh rust-1.97/relocate.sh /build/
RUN set -eux; \
    toolchain="/build/toolchains/${VERSION}-x86_64-unknown-linux-gnu"; \
    test "$("$toolchain/bin/rustc" --version | cut -d' ' -f2)" = "${VERSION}"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}" "$toolchain" \
        /build/components/*.tar.gz; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
