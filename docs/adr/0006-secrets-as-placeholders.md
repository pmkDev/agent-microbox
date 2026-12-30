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

## Amendment: credential store, terminal and API key (#139, 2026-12-30)

- Two more providers: `keyring` (the desktop's credential store, through `secret-tool`) and `prompt` (asked on the terminal in every run). Like `keepassxc`, `keyring` starts a program with fixed arguments; the library gets no D-Bus client. The runtime SDK's own `keyring` feature stays off: it would put the values of a box there, where they outlive it (INV-23, [limits](../limits.md)).
- `microbox key store` is the only place where microbox writes a value outside a box, and only because the user asks for it. It goes to the credential store, never to a file of microbox. Without a store there is no substitute file; `prompt` is for that.
- `microbox key store` refuses the token of a Claude subscription (maintainer, 2026-12-30). [Anthropic's page](https://code.claude.com/docs/en/legal-and-compliance) says that developers may not "collect, store, or intermediate Claude.ai credentials or session tokens". The user makes the token with `claude setup-token` and hands it to each run, through `prompt` or `env`.
- An API key has a profile of its own, `llm-anthropic-key`: `ANTHROPIC_API_KEY`, header `x-api-key`, bound to `api.anthropic.com`. Anthropic's API also takes an API key in `Authorization`, but Claude Code sends it in `x-api-key` ([its documentation](https://code.claude.com/docs/en/env-vars), and tried with 2.1.358). So only that header is bound. One profile for both credentials would need both to be there in every run.
