# The Python toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): the interpreter of
# the official image, with every shared library it needs beside it, moved to its directory in
# the box. The image is one layer whose root is that directory. Built by ../build.sh with
# images/toolchains as the context.

# python:3.13.18-slim-trixie (multi-arch index digest), the image agent-microbox-platform
# builds on.
FROM docker.io/library/python:3.13.18-slim-trixie@sha256:608ead88b4be5e5f73e861b3fc7cc07076c9565a907051140a252e4d7be36534 AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless the
# interpreter is exactly this version.
ARG NAME=python
ARG VERSION=3.13.18

# patchelf 0.18.0, a static binary of its release. ADD fails when the content is another one.
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
COPY debian.sh python-3.13/relocate.sh /build/
RUN set -eux; \
    test "$(python3 -c 'import platform; print(platform.python_version())')" = "${VERSION}"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}"; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
