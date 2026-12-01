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

Implemented so far: `offline`, built into the CLI and the default when no profile is given. Loading profiles from `profiles/*.toml` follows with ticket 03.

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

One JSONL file per run, `<events-dir>/<run_id>.jsonl`. Every record has `schema_version` (currently `1`), `run_id`, `ts` (RFC 3339 UTC with milliseconds) and `type`. Types (planned): `run_started`, `denial`, `secret_violation`, `hook_result`, `limit_reached`, `patch_rejected`, `run_finished`. Schema details are fixed in M1.

Implemented so far:

| Type | Fields besides the envelope |
|---|---|
| `run_started` | `profile`, `egress_allow` (list of hostnames), `cli_version`, `pinned_runtime_version` |
| `patch_rejected` | `violations`: list of `{reason, path?, detail?}`, each (reason, path) once. `reason` is one of `too_large`, `git_dir`, `workflow`, `symlink`, `unsupported_mode`, `unsafe_path`, `malformed` (see "Patch rules") |
| `run_finished` | `status`, `exit_code`, `error` (only when not successful), `duration_ms` |

The event file is created before preflight; a run whose event file cannot be created or written starts no box and exits `internal_error`. Preflight failures are recorded too.

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.123Z","type":"run_started","profile":"offline","egress_allow":[],"cli_version":"0.1.0","pinned_runtime_version":"0.8.4"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.125Z","type":"run_finished","status":"preflight_failed","exit_code":3,"error":"KVM is not available: ...","duration_ms":2}
```

## Exit codes

Part of the public interface: numbers never change, new codes are only added. `--json` reports the number as `exit_code`. A test checks that every code the CLI knows appears in this table.

| Code | Name | Meaning |
|---|---|---|
| 0 | `success` | The run finished and the agent exited 0. |
| 1 | `internal_error` | Unexpected failure of the CLI or the runtime (base commit unknown, workspace not creatable or removable, box failed to start, copy-in, exec or patch collection failed, box could not be destroyed, event file not writable). Nothing about the result can be trusted. |
| 2 | `usage` | The command line could not be parsed (unknown command or option, missing value, unknown profile). No run happened. |
| 3 | `preflight_failed` | The host cannot run a box: `/dev/kvm` missing or not accessible (INV-01), or the runtime version differs from the pinned one or cannot be read (INV-03). No box was started. |
| 4 | `policy_rejected` | Reserved: the policy was rejected at load time (ticket 03). |
| 5 | `limit_reached` | Reserved: a wall-clock or idle limit was hit (ticket 06). |
| 6 | `patch_rejected` | The patch from the box broke a patch rule (INV-32). A `patch_rejected` event names reason and paths; no patch file is written. |
| 7 | `agent_failed` | The agent inside the box exited non-zero. |

## Command line (walking skeleton)

```
microbox run --task <command> [--profile offline] [--repo <dir>] [--base <rev>]
             [--events-dir <dir>] [--json]
```

- `--task`: the command the agent runs inside the box.
- `--profile`: profile to run with. Only `offline` exists so far; it is the default.
- `--repo`: the git repository the workspace comes from. Default: the current directory.
- `--base`: the base commit (any revision git resolves to a commit). Default `HEAD`. Only the committed tree is used: untracked files and uncommitted edits never reach the box.
- `--events-dir`: where the run's event file goes, and the patch (`<run_id>.patch`) of a successful run with a non-empty diff. Default `.microbox-runs/`.
- `--json`: print a one-line JSON summary on stdout instead of human output:

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","status":"preflight_failed","exit_code":3,"events_file":".microbox-runs/20261201T221500Z-3f9a0c1d2e4b5a69.jsonl","patch_file":null,"error":"KVM is not available: ..."}
```

`status` is one of `succeeded`, `preflight_failed`, `agent_failed`, `patch_rejected`, `internal_error` (more follow with the reserved exit codes). `error` is `null` on success. `patch_file` is the validated patch, or `null` for an empty diff (a successful, empty result) and for every unsuccessful run.

There is no option to skip preflight or to run without KVM (INV-01).

## Patch rules

The patch is `git diff --binary` against the base commit, produced inside the box and untrusted on the host (INV-31). It is rejected (exit 6) when it:

- is larger than the patch size limit (1 MB; `too_large`, checked before parsing),
- touches a `.git` path component in any case or depth, including `.git.`/`.git ` and `git~1` (`git_dir`), or anything under `.github/workflows/` (`workflow`), whether by edit, creation, deletion, rename or copy,
- creates a symlink or changes a symlink's target (mode `120000`, `symlink`), or sets any mode other than `100644`/`100755` (`unsupported_mode`, e.g. gitlinks),
- names an absolute path, a `.`, `..` or empty component, a backslash or a control character (`unsafe_path`),
- is anything but well-formed `git diff --binary` output (`malformed`): leading text, traditional `---`/`+++` patches without a `diff --git` header, hunks whose line counts do not match, text-only `Binary files differ` markers.

A validated patch is applied only by `apply_in_clean_checkout`: a new worktree of the base commit, `git apply --index` with `core.hooksPath=/dev/null` (INV-33), never in the directory the box saw.
