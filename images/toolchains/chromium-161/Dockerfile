# The Chromium toolchain bundle (ADR-0013, images/README.md#toolchain-bundles): the headless
# shell that Playwright 1.66.1 drives, with every shared library and a few fonts beside it, moved
# to its directory in the box. The image is one layer whose root is that directory. Built by
# ../build.sh with images/toolchains as the context.

# mcr.microsoft.com/playwright:v1.66.1-noble (multi-arch index digest), the image that
# agent-microbox-platform renders its evidence with. A Playwright version drives exactly the
# build of Chromium it was released with, so raising this is a new version of the bundle.
FROM mcr.microsoft.com/playwright:v1.66.1-noble@sha256:6e51ecafc37cbc4a35e851b5610767561f89e7f0de7d2e91032b74a24f854199 AS build

# What the bundle is called in images/toolchain-digests.json. The build fails unless the
# browser is exactly this version.
ARG NAME=chromium
ARG VERSION=161.0.8219.4
# The Playwright of the image, and the number it gives this build of Chromium
# (browsers.json of playwright-core): relocate.sh puts the browser where Playwright looks.
ARG PLAYWRIGHT=1.66.1
ARG REVISION=1260

# patchelf 0.18.0, a static binary of its release. ADD fails when the content is another one.
ADD --checksum=sha256:ce84f2447fb7a8679e58bc54a20dc2b01b37b5802e12c57eece772a6f14bf3f0 \
    https://github.com/NixOS/patchelf/releases/download/0.18.0/patchelf-0.18.0-x86_64.tar.gz /build/patchelf.tar.gz
COPY debian.sh chromium-161/relocate.sh /build/
RUN set -eux; \
    "/ms-playwright/chromium_headless_shell-${REVISION}/chrome-headless-shell-linux64/chrome-headless-shell" --version \
        | grep -wF "${VERSION}"; \
    tar -xzf /build/patchelf.tar.gz -C /usr ./bin/patchelf; \
    bash /build/relocate.sh "/opt/microbox/toolchains/${NAME}/${VERSION}" "${PLAYWRIGHT}" "${REVISION}"; \
    mv "/opt/microbox/toolchains/${NAME}/${VERSION}" /bundle

FROM scratch
COPY --from=build /bundle/ /
