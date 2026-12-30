# The systems that install/test/run.sh runs install.sh on (ticket #143).

# Supported: a fresh Ubuntu 24.04 with `curl`, which its server and desktop editions bring along,
# with `git`, which a run needs, and with a user who has no `sudo`. `ca.crt` is the test's own certificate authority: it lets a
# server beside this container answer as github.com.
FROM docker.io/library/ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09 AS supported
RUN apt-get update \
 && apt-get install --yes --no-install-recommends ca-certificates curl git \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home --shell /bin/bash user
COPY ca.crt /usr/local/share/ca-certificates/install-test.crt
RUN update-ca-certificates

# Not supported: its glibc is 2.35. It must stay at this version.
FROM docker.io/library/ubuntu:22.04@sha256:f8094bc50f643efc04935a4bc01e4050c7e117cfaefc6653c8215aa876f7762f AS old-glibc

# Not supported: no glibc at all.
FROM docker.io/library/alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f AS no-glibc
