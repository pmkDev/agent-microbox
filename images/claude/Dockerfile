# check=skip=InvalidDefaultArgInFrom
# microbox-claude: microbox-base plus Node.js and Claude Code (ADR-0008).
#
# BASE_IMAGE has no default on purpose: CI passes the digest of the
# microbox-base image it just built, so the layering is pinned, never "latest".
ARG BASE_IMAGE

# node:26.15.1-trixie-slim (multi-arch index digest); only the runtime is copied.
FROM docker.io/library/node:26.15.1-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e AS node

FROM ${BASE_IMAGE}

# Exact Claude Code version. Updates arrive as dependency PRs, never in the box.
# renovate: datasource=npm depName=@anthropic-ai/claude-code
ARG CLAUDE_CODE_VERSION=2.1.358

COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules/npm /usr/local/lib/node_modules/npm

# The node binary needs libatomic since Node 26, and the base image does not have it. As a
# Debian package, so that a scanner sees it. Caches are removed as in the base image.
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends libatomic1; \
    apt-get clean; \
    rm -rf /var/lib/apt/lists/* /var/cache/apt/* /var/cache/debconf/*-old /var/log/apt/* /var/log/dpkg.log; \
    node --version

# npm verifies every tarball against the registry integrity hash. npm does not
# run the package's postinstall script by default; the native binary comes from
# the platform optional dependency, and `claude --version` proves it works. The
# npm cache and any state written during the install are removed in this layer.
RUN set -eux; \
    ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm; \
    ln -s ../lib/node_modules/npm/bin/npx-cli.js /usr/local/bin/npx; \
    npm install --global --no-fund --no-audit --no-update-notifier "@anthropic-ai/claude-code@${CLAUDE_CODE_VERSION}"; \
    npm cache clean --force; \
    rm -rf /root/.npm /root/.config /tmp/*; \
    test "$(claude --version | cut -d' ' -f1)" = "${CLAUDE_CODE_VERSION}"; \
    rm -rf /root/.claude /root/.claude.json /root/.cache

# Claude Code configuration, root-owned so the agent can read but not change it:
# /etc/claude-code/managed-settings.json is the managed (highest precedence)
# settings file on Linux. It sets
#   permissions.defaultMode = bypassPermissions  -> no permission prompts; the box
#                                                   is the boundary (ADR-0001)
#   skipDangerousModePermissionPrompt = true      -> no interactive confirmation
#                                                   of bypass mode on first start
#   sandbox.enabled = false                      -> Claude Code's own sandbox off;
#                                                   it would duplicate the box
#   env.DISABLE_AUTOUPDATER = 1                   -> no self-update (ADR-0008)
# The folder first: COPY would create it with the file's mode, and without the
# execute bit the agent could not enter it.
RUN install -d -m 0755 /etc/claude-code
COPY --chmod=0644 managed-settings.json /etc/claude-code/managed-settings.json

# Also set as image environment, so they hold even before settings are read:
# - DISABLE_AUTOUPDATER: no auto-update.
# - CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: no telemetry, error reporting or
#   update checks; egress is default-deny anyway, this avoids pointless denials.
# - NODE_EXTRA_CA_CERTS: Claude Code ships its own CA store; point it at the
#   system bundle, which holds the runtime CA after the entrypoint ran (INV-15).
ENV DISABLE_AUTOUPDATER=1 \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    NODE_EXTRA_CA_CERTS=/etc/ssl/certs/ca-certificates.crt \
    NPM_CONFIG_UPDATE_NOTIFIER=false

# No credentials or login files are baked in: the API key reaches the box only
# as a placeholder at run time (ADR-0006); images/check-no-login-state.sh
# enforces INV-24 in CI.
