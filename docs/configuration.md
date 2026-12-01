# Configuration

> Status: target design for the PoC. Key names may change during M1; this page is updated in the same PR.

All configuration is TOML, versioned, reviewed, and validated against a schema. Unknown keys are errors.

## Profiles (this repo, `profiles/*.toml`)

Reusable, reviewed building blocks, compiled into the binary (a profile change ships with a release). Implemented keys:

```toml
# profiles/llm-anthropic.toml
[egress]
allow = [
  { host = "api.anthropic.com", reason = "Claude Code model API" },
]
```

| Key | Type | Meaning |
|---|---|---|
| `egress.allow` | array of `{ host, reason }` | Hostnames the box may reach. `reason` is required and non-empty. |
| `hooks.pre_start`, `hooks.on_violation` | array of `{ command }` | Hooks, see [Hooks](#hooks). |

Profiles: `offline` (no egress, the default when nothing selects a profile) and `llm-anthropic` (only `api.anthropic.com`). The secret binding for the model API token (`[secrets.*]`) follows with the secrets ticket; until then that key is rejected like any other unknown key.

## Project policy (consuming repo, `.microbox.toml`)

Read from the **base commit object** (`microbox run --base <rev>`) with git plumbing, never from a working tree or the index: an edited, staged or untracked `.microbox.toml` has no effect (INV-11). Without `--base`, no project policy applies. A base commit without `.microbox.toml` means no project policy. The file must be a regular file at the repository root of that commit (a symlink is rejected).

Implemented keys:

```toml
profiles = ["llm-anthropic"]

[egress]
allow = [
  { host = "index.crates.io", reason = "cargo fetch for tests" },
]
exclude = []                   # hostnames to remove from the selected profiles
```

| Key | Type | Meaning |
|---|---|---|
| `profiles` | array of profile names | Profiles to merge, after those given with `--profile`. |
| `egress.allow` | array of `{ host, reason }` | Additional hostnames. `reason` is required and non-empty. |
| `egress.exclude` | array of hostnames | Narrows the selected profiles: removes these hostnames. Each must be allowed by a selected profile and must not also be in `egress.allow`. |
| `hooks.pre_start`, `hooks.on_violation` | array of `{ command }` | Hooks, see [Hooks](#hooks). |

Planned keys (not accepted yet, rejected as unknown): `[secrets.<NAME>] source = "env"` (secrets ticket), `[limits]` with a `reason` for every increase (limits ticket).

### Merging

1. Profiles: those from `--profile` (repeatable), then those from the project policy's `profiles`, without duplicates. If none is selected, `offline` applies.
2. The allow entries of all selected profiles are combined (union).
3. The project policy's `egress.exclude` removes hostnames; its `egress.allow` adds entries. A hostname already allowed keeps its first entry.
4. Hooks: those of the selected profiles in selection order, then the project policy's. A hook whose `command` is already listed for the same event is kept once.
5. TLS interception is enabled whenever the result allows at least one hostname (INV-15, ADR-0010). There is no key to turn it off.

A project policy can only select profiles, narrow them and add entries with a `reason` (INV-12). It has no key that removes a profile's restrictions or changes TLS interception or DNS behaviour.

### Rules enforced at load time

A violation rejects the run with `policy_rejected` (exit 4); no box is started.

- Unknown keys are errors, in profiles and project policies (INV-10).
- Hostname rules only: a fully qualified, lowercase hostname such as `api.example.com`, without scheme, port, path or trailing dot. Wildcards (`*.example.com`), IP addresses, CIDR ranges, `all` and runtime rule strings such as `allow@dns` are rejected (INV-10, INV-14).
- Every allow entry needs a non-empty `reason` (INV-12).
- Unknown profile names are rejected. On the command line this is a usage error (exit 2).

## Hooks

External commands the CLI runs **on the host** at lifecycle events. They come only from profiles and the project policy read from the base commit, never from a working tree (INV-13).

```toml
[hooks]
pre_start = [
  { command = ["/usr/local/bin/check-run", "--strict"] },
]
on_violation = [
  { command = ["forward-denial", "--channel", "alerts"] },
]
```

| Event | Runs | Receives on stdin | Effect |
|---|---|---|---|
| `pre_start` | after preflight, before the box starts | the `run_started` record | may block the start |
| `on_violation` | after each `denial` (and, with the secrets ticket, `secret_violation`) record | that record | notify only |

- `command` is an argv list: the program, then its arguments. It is spawned directly, **never through a shell**, so there is no quoting, globbing or variable expansion. The program must be an absolute path or a bare command name looked up in `PATH`; a relative path such as `./check.sh` is rejected at load time, as are an empty list, a string instead of a list and unknown keys.
- The triggering event is written to stdin as one line of JSON (the record exactly as in the event file) and stdin is closed. stdout is discarded.
- The hook's environment is cleared except for `PATH` and `HOME`, so nothing the CLI holds in its environment reaches it.
- Protocol: exit `0` continues; exit `2` blocks, with the reason on stderr (first 1 KiB kept). Any other exit code, death by a signal, a spawn failure (missing or not executable) or a timeout counts as a failure. The timeout is 10 s per hook; on timeout the hook process is killed (processes it started itself are not).
- `pre_start` hooks run in order. The first one that does not exit `0` (block, failure or timeout) stops the run before a box exists: the run ends `hook_blocked` (exit 8) and later hooks do not run (fail closed, INV-13).
- `on_violation` hooks can never block or fail the run: whatever they do is only recorded.
- Every invocation writes a `hook_result` event.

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
| `run_started` | `policy` (the effective policy, see below), `cli_version`, `pinned_runtime_version` |
| `denial` | `kind` (`dns` or `tcp`), `destination` (hostname, or the IP when no name is known), `ip` and `port` (`tcp` only), `observed_at` (the runtime's own timestamp, RFC 3339 UTC with microseconds) |
| `egress_allowed` | `destination` (the allowed hostname, from the SNI), `ip`, `port`, `observed_at`: a TLS connection the runtime allowed and intercepted (ADR-0010) |
| `hook_result` | `hook` (`pre-start` or `on-violation`), `command` (argv), `origin` (`profile:<name>` or `project`), `trigger` (type of the event on stdin), `result` (`continue`, `block`, `failed` or `timeout`), `exit_code` (only when the hook exited normally), `reason` (stderr for `block`, a description otherwise; absent for `continue`), `duration_ms` |
| `patch_rejected` | `violations`: list of `{reason, path?, detail?}`, each (reason, path) once. `reason` is one of `too_large`, `git_dir`, `workflow`, `symlink`, `unsupported_mode`, `unsafe_path`, `malformed` (see "Patch rules") |
| `run_finished` | `status`, `exit_code`, `error` (only when not successful), `duration_ms` |

`denial` and `egress_allowed` events are parsed on the host from the runtime's own log after the agent ran (ADR-0003, INV-50); nothing the guest writes becomes an event. Each denied DNS query yields one event although the runtime logs it twice. `kind` `tcp` covers raw TCP and TLS; a TCP denial whose log line has only an IP is named from known DNS answers where possible (gaps: [limits](limits.md)). Lines the parser does not recognise exactly produce no event. The envelope `ts` is when the host wrote the record. Adding these types did not change the schema version.

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.002Z","type":"denial","kind":"dns","destination":"blocked.example.net","observed_at":"2026-12-01T21:55:44.317628Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.002Z","type":"denial","kind":"tcp","destination":"169.254.169.254","ip":"169.254.169.254","port":80,"observed_at":"2026-12-01T21:56:41.590679Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.003Z","type":"egress_allowed","destination":"example.org","ip":"104.20.26.136","port":443,"observed_at":"2026-12-01T22:06:13.121607Z"}
```

`policy` holds `profiles` (merged profile names), `project_policy` (`{"commit": "<sha>"}` or `null`), `egress_allow` (list of `{host, reason, origin}`; `origin` is `profile:<name>` or `project`), `tls_interception` (bool) and, only when any hook is configured, `hooks` (`{"pre_start": [...], "on_violation": [...]}`, each a list of `{command, origin}`).

The event file is created before the policy is loaded; a run whose event file cannot be created or written starts no box and exits `internal_error`. A rejected policy is recorded as `run_finished` with status `policy_rejected` (there is no `run_started`, because there is no effective policy). Preflight failures are recorded too.

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.123Z","type":"run_started","policy":{"profiles":["offline"],"project_policy":null,"egress_allow":[],"tls_interception":false},"cli_version":"0.1.0","pinned_runtime_version":"0.8.4"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.125Z","type":"run_finished","status":"preflight_failed","exit_code":3,"error":"KVM is not available: ...","duration_ms":2}
```

## Exit codes

Part of the public interface: numbers never change, new codes are only added. `--json` reports the number as `exit_code`. A test checks that every code the CLI knows appears in this table.

| Code | Name | Meaning |
|---|---|---|
| 0 | `success` | The run finished and the agent exited 0. |
| 1 | `internal_error` | Unexpected failure of the CLI or the runtime (base commit unknown, workspace not creatable or removable, box failed to start, copy-in, exec or patch collection failed, runtime log not readable, box could not be destroyed, event file not writable or, for `events`, not readable). Nothing about the result can be trusted. |
| 2 | `usage` | The command line could not be parsed (unknown command or option, missing value, unknown profile), or `events` names a run without an event file. No run happened. |
| 3 | `preflight_failed` | The host cannot run a box: `/dev/kvm` missing or not accessible (INV-01), or the runtime version differs from the pinned one or cannot be read (INV-03). No box was started. |
| 4 | `policy_rejected` | A profile or the project policy was rejected at load time, or the project policy could not be read from the base commit. No box was started. |
| 5 | `limit_reached` | Reserved: a wall-clock or idle limit was hit (ticket 06). |
| 6 | `patch_rejected` | The patch from the box broke a patch rule (INV-32). A `patch_rejected` event names reason and paths; no patch file is written. |
| 7 | `agent_failed` | The agent inside the box exited non-zero. |
| 8 | `hook_blocked` | A `pre-start` hook blocked the start (exit 2), failed (any other exit, signal, spawn failure) or timed out (INV-13). No box was started. |

## Command line (walking skeleton)

```
microbox run --task <command> [--profile <name>]... [--base <rev>] [--events-dir <dir>] [--json]
```

- `--task`: the command the agent runs inside the box.
- `--profile`: profile to merge into the effective policy; repeatable. Known: `offline`, `llm-anthropic`. Without any profile (here or in the project policy) `offline` applies.
- `--base`: revision of the base commit in the current repository; the project policy is read from it. Without it, no project policy applies. The workspace is a clean worktree of this commit (default `HEAD`): untracked files and uncommitted edits never reach the box.
- `--events-dir`: where the run's event file goes, and the patch (`<run_id>.patch`) of a successful run with a non-empty diff. Default `.microbox-runs/`.
- `--json`: print a one-line JSON summary on stdout instead of human output:

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","status":"preflight_failed","exit_code":3,"events_file":".microbox-runs/20261201T221500Z-3f9a0c1d2e4b5a69.jsonl","patch_file":null,"error":"KVM is not available: ..."}
```

`status` is one of `succeeded`, `policy_rejected`, `preflight_failed`, `hook_blocked`, `agent_failed`, `patch_rejected`, `internal_error` (more follow with the reserved exit codes). `error` is `null` on success. `patch_file` is the validated patch, or `null` for an empty diff (a successful, empty result) and for every unsuccessful run.

There is no option to skip preflight or to run without KVM (INV-01).

### `microbox events`

```
microbox events <run-id | event-file> [--type <type>]... [--events-dir <dir>] [--json]
```

Reads a run's event file back: `<events-dir>/<run-id>.jsonl`, or the given path if it is a file.

- `--type`: keep only events of this type; repeatable. Without it, all events are kept.
- `--events-dir`: where to look for the run. Default `.microbox-runs/`.
- `--json`: one line of JSON on stdout: the kept events and the denials among them grouped by destination, most frequent first:

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","events":[...],"denials_by_destination":[{"destination":"example.com","kinds":["dns"],"count":3},{"destination":"example.org","kinds":["dns","tcp"],"count":2}]}
```

Without `--json`, the events and the grouped denials are printed as text for humans. A record of another schema version or a line that is not an event record makes the command exit `internal_error`; a run without an event file exits `usage`.

## Patch rules

The patch is `git diff --binary` against the base commit, produced inside the box and untrusted on the host (INV-31). It is rejected (exit 6) when it:

- is larger than the patch size limit (1 MB; `too_large`, checked before parsing),
- touches a `.git` path component in any case or depth, including `.git.`/`.git ` and `git~1` (`git_dir`), or anything under `.github/workflows/` (`workflow`), whether by edit, creation, deletion, rename or copy,
- creates a symlink or changes a symlink's target (mode `120000`, `symlink`), or sets any mode other than `100644`/`100755` (`unsupported_mode`, e.g. gitlinks),
- names an absolute path, a `.`, `..` or empty component, a backslash or a control character (`unsafe_path`),
- is anything but well-formed `git diff --binary` output (`malformed`): leading text, traditional `---`/`+++` patches without a `diff --git` header, hunks whose line counts do not match, text-only `Binary files differ` markers.

A validated patch is applied only by `apply_in_clean_checkout`: a new worktree of the base commit, `git apply --index` with `core.hooksPath=/dev/null` (INV-33), never in the directory the box saw.
