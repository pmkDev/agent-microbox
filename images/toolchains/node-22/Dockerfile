# The Node toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): node of the
# official image, npm and a TypeScript compiler, with every shared library they need beside them,
# moved to their directory in the box. The image is one layer whose root is that directory. Built
# by ../build.sh with images/toolchains as the context.

# node:22.24.0-trixie-slim (multi-arch index digest). agent-microbox-platform pins Node 22.
FROM docker.io/library/node:22.24.0-trixie-slim@sha256:45721e27b64d8e502e2f73c1662ecc4ec1e21da6c750402cbff7b508b4e42298 AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless node is
# exactly this version.
ARG NAME=node
ARG VERSION=22.24.0

# patchelf 0.18.0, a static binary of its release. ADD fails when the content is another one.
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
# The TypeScript version agent-microbox-platform pins. A project's own one in node_modules wins.
ADD --checksum=sha256:33cd0ee1beaa8c9e9d15a9da836c62ddea4c34a42d7c2d349dbc80d94165d22a \
    https://registry.npmjs.org/typescript/-/typescript-6.0.3.tgz /build/typescript.tgz
# npm 11.21.3 instead of the image's 10.9.9, whose packages have fixed vulnerabilities. What is
# left in it: .grype.yaml in the repository root.
ADD --checksum=sha256:ee5fc68e724c4bdba38db9d96d9c661d4e736e4be7001ae44d2fbbaa52159514 \
    https://registry.npmjs.org/npm/-/npm-11.21.3.tgz /build/npm.tgz
COPY debian.sh node-22/relocate.sh /build/
RUN set -eux; \
    test "$(node --version)" = "v${VERSION}"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}" \
        /build/typescript.tgz /build/npm.tgz; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
