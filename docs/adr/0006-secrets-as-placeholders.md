# ADR-0006: Secrets as placeholders, header-only long-lived tokens

- Status: accepted
- Date: 2026-12-01

## Context

Agents need a model-provider credential, the most valuable secret in the box. microsandbox substitutes placeholders on the host, by default only in HTTP headers. Interactive OAuth logins refresh tokens from inside the guest, which would put a real credential into the box.

## Decision

- The guest sees placeholders only; values are substituted for bound hosts and named headers only.
- PoC credentials: API keys and Claude Code `setup-token` tokens (`CLAUDE_CODE_OAUTH_TOKEN`, `Authorization` header, bound to `api.anthropic.com`). Interactive logins with in-guest refresh are excluded.
- Config holds secret references, never values. Providers: `env` (CI, set only for the CLI step and removed from the CLI's own environment after reading), `keepassxc` (local, unlocked once per run).
- Every sandbox is destroyed after the run, because the runtime persists SDK-passed values in its host-side config.
- A redactor that knows all loaded values filters every event.

## Consequences

Subscription-based agents without a long-lived header token (e.g. Codex with ChatGPT login) need host-side refresh later.
