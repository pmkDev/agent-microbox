# microbox-cli: the signed CLI image for consumers (ticket #28, ADR-0008).
#
# A carrier image: the `microbox` binary for linux x86_64, the licences of the
# third-party crates in it and nothing else (no shell, no libc, no CA bundle, no
# runtime). Consumers copy both into their own image, pinned by digest:
#
#   COPY --from=ghcr.io/pmkdev/microbox-cli:vX.Y.Z@sha256:<digest> \
#        /usr/local/bin/microbox /usr/local/bin/microbox
#   COPY --from=ghcr.io/pmkdev/microbox-cli:vX.Y.Z@sha256:<digest> \
#        /usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt \
#        /usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt
#
# The binary is built by `.github/workflows/release.yml` in a job without write
# access; the build context holds only these two files. It links glibc dynamically,
# so it runs in the consumer's image, not in this one.
FROM scratch
COPY --chmod=0755 microbox /usr/local/bin/microbox
COPY --chmod=0644 THIRD-PARTY-LICENSES.txt /usr/share/doc/microbox/THIRD-PARTY-LICENSES.txt
