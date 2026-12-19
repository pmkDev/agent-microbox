# microbox-cli: the signed CLI image for consumers (ticket #28, ADR-0008).
#
# A carrier image: the `microbox` binary for linux x86_64 and nothing else (no
# shell, no libc, no CA bundle, no runtime). Consumers copy the binary into their
# own image, pinned by digest:
#
#   COPY --from=ghcr.io/pmkdev/microbox-cli:vX.Y.Z@sha256:<digest> \
#        /usr/local/bin/microbox /usr/local/bin/microbox
#
# The binary is built by `.github/workflows/release.yml` in a job without write
# access; the build context holds only that binary. It links glibc dynamically,
# so it runs in the consumer's image, not in this one.
FROM scratch
COPY --chmod=0755 microbox /usr/local/bin/microbox
