# Configuration

> Status: target design for the PoC. Key names may change during M1; this page is updated in the same PR.

All configuration is TOML, versioned, reviewed, and validated against a schema. Unknown keys are errors.

## Profiles (this repo, `profiles/*.toml`)

Reusable building blocks. Example:

```toml
# profiles/llm-anthropic.toml
[egress]
allow = [
  { host = "api.anthropic.com", reason = "Claude Code model API" },
]

[secrets.CLAUDE_CODE_OAUTH_TOKEN]
hosts   = ["api.anthropic.com"]
headers = ["Authorization"]
reason  = "Claude Code subscription token (setup-token)"
```

Planned PoC profiles: `offline` (no egress), `llm-anthropic`.

## Project policy (consuming repo, `.microbox.toml`)

Read from the **base commit**, never from the working tree.

```toml
profiles = ["llm-anthropic"]

[egress]
allow = [
  { host = "index.crates.io", reason = "cargo fetch for tests" },
]

[secrets.CLAUDE_CODE_OAUTH_TOKEN]
source = "env"                 # CI; locally e.g. "keepassxc:llm/claude"

[limits]
wall_clock = "30m"

[hooks]
pre_start    = ["scripts/check-image-age"]
on_violation = ["scripts/notify"]
```

Rules enforced at load time:

- Hostname rules only. Wildcards, IP and CIDR rules and `all` are rejected.
- Every allow entry and every limit increase needs a non-empty `reason`.
- Secret entries hold references (`source`), never values; token-shaped strings are rejected.
- A project policy can select and narrow profiles and add entries; it cannot remove a profile's restrictions.

## Default limits

| Limit | Default |
|---|---|
| vCPU / RAM | 2 / 4 GB |
| Box disk (workspace copy and writes) | 5 GB |
| Wall clock | 30 min |
| Idle (no output, no network) | 5 min |
| Egress bandwidth | 10 MB/s |
| Patch size | 1 MB |
| Parallel boxes per host | 2 |

## Secret providers

| Provider | Where | Notes |
|---|---|---|
| `env` | CI | Set only for the CLI step. The CLI reads the value and removes it from its own environment. |
| `keepassxc` | local | `keepassxc-cli`; the database is unlocked once per run, all referenced entries are read in one pass. |

## Events

One JSONL file per run. Every record has `schema_version`, `run_id`, `ts`, `type`. Types (planned): `run_started`, `denial`, `secret_violation`, `hook_result`, `limit_reached`, `patch_rejected`, `run_finished`. Schema details are fixed in M1.

## Exit codes

Defined and documented in M1. They are part of the public interface.
