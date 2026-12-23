# The Python toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): the interpreter of
# the official image, with every shared library it needs beside it, moved to its directory in
# the box. The image is one layer whose root is that directory.

# python:3.13.18-slim-trixie (multi-arch index digest), the image agent-microbox-platform
# builds on.
FROM docker.io/library/python:3.13.18-slim-trixie@sha256:608ead88b4be5e5f73e861b3fc7cc07076c9565a907051140a252e4d7be36534 AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless the
# interpreter is exactly this version.
ARG NAME=python
ARG VERSION=3.13.18

COPY relocate.sh /tmp/relocate.sh
RUN set -eux; \
    test "$(python3 -c 'import platform; print(platform.python_version())')" = "${VERSION}"; \
    apt-get update; \
    apt-get install -y --no-install-recommends patchelf; \
    bash /tmp/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}"; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
