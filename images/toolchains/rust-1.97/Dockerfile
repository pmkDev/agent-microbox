# The Rust toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): rustc, cargo, rustfmt
# and clippy of the official image, with its C compiler and linker, moved to their directory in
# the box. The image is one layer whose root is that directory. Built by ../build.sh with
# images/toolchains as the context.

# rust:1.97.0-slim-trixie (multi-arch index digest), the image agent-microbox-platform and the
# process recorder build on.
FROM docker.io/library/rust:1.97.0-slim-trixie@sha256:686a437ead83701e8f871e66e838c3ec55f46b5fc235b025756396ac823bdc51 AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless the
# compiler is exactly this version.
ARG NAME=rust
ARG VERSION=1.97.0

# patchelf 0.18.0, a static binary of its release. ADD fails when the content is another one.
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
COPY debian.sh rust-1.97/relocate.sh /build/
RUN set -eux; \
    test "$(rustc --version | cut -d' ' -f2)" = "${VERSION}"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}"; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
