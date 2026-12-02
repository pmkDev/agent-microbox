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

[secrets.CLAUDE_CODE_OAUTH_TOKEN]
source = "env"
hosts = ["api.anthropic.com"]
headers = ["Authorization"]
reason = "Claude Code setup-token for the model API (ADR-0006)"
```

| Key | Type | Meaning |
|---|---|---|
| `egress.allow` | array of `{ host, reason }` | Hostnames the box may reach. `reason` is required and non-empty. |
| `secrets.<NAME>` | table | A secret binding, see [Secrets](#secrets). |
| `hooks.pre_start`, `hooks.on_violation` | array of `{ command }` | Hooks, see [Hooks](#hooks). |

Profiles: `offline` (no egress, no secrets, the default when nothing selects a profile) and `llm-anthropic` (only `api.anthropic.com`, with the `CLAUDE_CODE_OAUTH_TOKEN` binding).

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

[limits]
wall_clock = { value = "60m", reason = "full integration suite" }   # raise: reason required
idle = "2m"                                                         # narrow: no reason needed

[secrets.EXAMPLE_TOKEN]
source = "env:CI_EXAMPLE_TOKEN"
hosts = ["index.crates.io"]
headers = ["Authorization"]
reason = "private registry token"
```

| Key | Type | Meaning |
|---|---|---|
| `profiles` | array of profile names | Profiles to merge, after those given with `--profile`. |
| `egress.allow` | array of `{ host, reason }` | Additional hostnames. `reason` is required and non-empty. |
| `egress.exclude` | array of hostnames | Narrows the selected profiles: removes these hostnames. Each must be allowed by a selected profile and must not also be in `egress.allow`. |
| `hooks.pre_start`, `hooks.on_violation` | array of `{ command }` | Hooks, see [Hooks](#hooks). |
| `limits.<name>` | value, or `{ value, reason }` | Sets one limit (also accepted in profiles). Names: `vcpus`, `memory_mib`, `disk_mib`, `wall_clock`, `idle` (durations `90s`, `30m`, `2h`), `egress_bytes_per_sec`, `patch_bytes`. Values must be positive. `parallel_boxes` is a host setting and is rejected. |
| `secrets.<NAME>` | table | An additional secret binding, see [Secrets](#secrets). |


### Merging

1. Profiles: those from `--profile` (repeatable), then those from the project policy's `profiles`, without duplicates. If none is selected, `offline` applies.
2. The allow entries of all selected profiles are combined (union).
3. The project policy's `egress.exclude` removes hostnames; its `egress.allow` adds entries. A hostname already allowed keeps its first entry.
4. Hooks: those of the selected profiles in selection order, then the project policy's. A hook whose `command` is already listed for the same event is kept once.
5. Limits start from the defaults; each profile's `[limits]`, then the project policy's, replaces the value in force. Raising a value above the one in force (the default, or what a profile set) needs a non-empty `reason`, so a project policy cannot undo a profile's narrowing without one (INV-12). `run_started` lists the resulting settings under `policy.limits` (`limit`, `value` with durations in ms, `reason` if given, `origin`); the key is absent when no policy sets a limit.
6. TLS interception is enabled whenever the result allows at least one hostname (INV-15, ADR-0010). There is no key to turn it off.
7. Secrets of all selected profiles are combined (first definition of a name wins). Hosts that `egress.exclude` removed are removed from the profiles' secret bindings too; a binding left without hosts is dropped. The project policy's secrets are added; a project secret may not redefine a profile's secret and may only bind hosts the merged policy allows.

A project policy can only select profiles, narrow them and add entries with a `reason` (INV-12). It has no key that removes a profile's restrictions or changes TLS interception or DNS behaviour.

### Rules enforced at load time

A violation rejects the run with `policy_rejected` (exit 4); no box is started.

- Unknown keys are errors, in profiles and project policies (INV-10).
- Hostname rules only: a fully qualified, lowercase hostname such as `api.example.com`, without scheme, port, path or trailing dot. Wildcards (`*.example.com`), IP addresses, CIDR ranges, `all` and runtime rule strings such as `allow@dns` are rejected (INV-10, INV-14).
- Every allow entry needs a non-empty `reason` (INV-12).
- Every limit increase needs a non-empty `reason` (INV-12); a blank `reason` is rejected even on a narrowing.
- Unknown profile names are rejected. On the command line this is a usage error (exit 2).
- Token-shaped strings are rejected anywhere in a profile or project policy, keys included (INV-21): well-known credential prefixes (`sk-`, `ghp_`, `github_pat_`, `glpat-`, `xoxb-`, `AKIA`, `AIza`, ...), JSON Web Tokens, PEM blocks (`-----BEGIN`), and any segment of 20 or more characters mixing letters and digits (segments are split at `-`, `_`, `/`, `.`, `:` and spaces). The error names the key, never the string. A commit SHA in a `reason` is rejected by this rule too.
- A secret entry has exactly `source`, `hosts`, `headers` and `reason`; any other key (e.g. `value`) is rejected with a message that does not quote it.

## Secrets

Config holds secret **references**, never values (ADR-0006, INV-21). Each `[secrets.<NAME>]` entry binds one secret:

| Key | Type | Meaning |
|---|---|---|
| `<NAME>` | table name | Upper-case variable name (`A-Z`, `0-9`, `_`). The guest sees this variable holding a placeholder. |
| `source` | string | `env` (the CLI's environment variable `<NAME>`), `env:<VAR>` (variable `VAR`), or `keepassxc:<entry path>` (the entry's password; no quotes, backslashes or control characters). |
| `hosts` | array of hostnames | At least one. The value is substituted only in requests to these hosts. Same hostname rules as `egress.allow`. |
| `headers` | array of header names | At least one. The value is substituted only in these HTTP headers. |
| `reason` | string | Required, non-empty. |

How a run uses them:

1. After preflight and before the box starts, every secret of the effective policy is loaded. A secret that cannot be loaded (variable not set, no KeePassXC database, wrong database password, missing entry) rejects the run with `policy_rejected` (exit 4) and no box starts. Values must be at least 8 characters long and free of control characters (line breaks), so they can be used in a header and redacted reliably.
2. Each secret gets a fresh placeholder per run (`microbox-placeholder-<name>-<random>`). The runtime receives the binding (placeholder, value, hosts, headers) through `BoxSpec`; the guest's environment holds only `<NAME>=<placeholder>` (INV-20). Substitution happens on the host, only in the bound headers, only for the bound hosts.
3. A redactor knows every loaded value and filters every event record, the `--json` summary and every error message: a value (raw or JSON-escaped) becomes `[redacted:<NAME>]` (INV-22). `run_started` records each secret's reference (`name`, `source`, `hosts`, `headers`, `reason`, `origin`) in `policy.secrets`, never its value.

### Providers

| Provider | Where | Notes |
|---|---|---|
| `env` | CI | Set only for the CLI step. The CLI reads the value from a snapshot of its environment and removes it there. The CLI's own process environment is not changed (Rust 2024 makes that `unsafe`, which this repository forbids); instead no child process inherits it, see below. |
| `keepassxc` | local | `keepassxc-cli` from `PATH`, database given with `--keepassxc-db <file>`. The CLI asks for the database password once on the terminal (input hidden), opens one `keepassxc-cli open` session and reads all referenced entries in it: one unlock per run. KeePassXC is not started when no secret references it. |

**Child processes.** Every process the CLI starts (`git` for the policy, the workspace and patch application, hooks, `keepassxc-cli`) gets an empty environment plus at most `PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE` and `TMPDIR` (hooks: `PATH` and `HOME` only). A secret may not be read from one of these variables (`env:PATH`, or a secret named `HOME` with `source = "env"`, is rejected at load time), so no child ever sees a loaded value.

`--secret-source <NAME>=<source>` (repeatable) reads a secret the policy defines from a different source on this host, e.g. `--secret-source CLAUDE_CODE_OAUTH_TOKEN=keepassxc:Dev/Claude` with `--keepassxc-db ~/vault.kdbx`. Hosts, headers and reason stay as the policy says. Naming a secret the effective policy does not have rejects the run (exit 4); a malformed value is a usage error (exit 2).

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
| `pre_start` | after preflight, cleanup of leftovers, the parallel slot and workspace creation; before the box starts | the `run_started` record | may block the start |
| `on_violation` | once per `denial` and `secret_violation` record, after the box is destroyed so a hook never delays its teardown | that record | notify only |

- `command` is an argv list: the program, then its arguments. It is spawned directly, **never through a shell**, so there is no quoting, globbing or variable expansion. The program must be an absolute path or a bare command name looked up in `PATH`; a relative path such as `./check.sh` is rejected at load time, as are an empty list, a string instead of a list and unknown keys.
- The triggering event is written to stdin as one line of JSON (the record exactly as in the event file) and stdin is closed. stdout is discarded.
- The hook's environment is cleared except for `PATH` and `HOME`, so nothing the CLI holds in its environment reaches it.
- Protocol: exit `0` continues; exit `2` blocks, with the reason on stderr (first 1 KiB kept). Any other exit code, death by a signal, a spawn failure (missing or not executable) or a timeout counts as a failure. The timeout is 10 s per hook; on timeout the hook process is killed (processes it started itself are not).
- `pre_start` hooks run in order. The first one that does not exit `0` (block, failure or timeout) stops the run before a box exists: the run ends `hook_blocked` (exit 8) and later hooks do not run (fail closed, INV-13).
- `on_violation` hooks can never block or fail the run: whatever they do is only recorded. A `pre_start` block ends the run like every other exit path: the workspace is removed and the parallel slot released.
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

Implemented so far: these defaults are the typed `Limits` struct (MB/GB read as MiB/GiB) handed to the runtime with every box, after the profiles' and project policy's `[limits]` are applied (see Merging). The host enforces two of them itself:

- **Wall clock** counts from the agent's start; **idle** from the last activity the runtime reports (with microsandbox: agent output only). As a backstop, the runtime itself stops a box 60 s after its wall-clock limit. Hitting either destroys the box at once, writes `limit_reached` and ends the run with exit code 5 and no patch. If the box cannot be destroyed the run is `internal_error` instead.
- **Parallel boxes**: a run waits for a free slot before it starts its box; the slot is released when the box is gone.

## Events

One JSONL file per run, `<events-dir>/<run_id>.jsonl`. Every record has `schema_version` (currently `1`), `run_id`, `ts` (RFC 3339 UTC with milliseconds) and `type`. Types (planned): `run_started`, `denial`, `secret_violation`, `hook_result`, `limit_reached`, `patch_rejected`, `run_finished`. Schema details are fixed in M1.

Implemented so far:

| Type | Fields besides the envelope |
|---|---|
| `run_started` | `policy` (the effective policy, see below), `cli_version`, `pinned_runtime_version` |
| `denial` | `kind` (`dns` or `tcp`), `destination` (hostname, or the IP when no name is known), `ip` and `port` (`tcp` only), `observed_at` (the runtime's own timestamp, RFC 3339 UTC with microseconds) |
| `egress_allowed` | `destination` (the allowed hostname, from the SNI), `ip`, `port`, `observed_at`: a TLS connection the runtime allowed and intercepted (ADR-0010) |
| `secret_violation` | `secret` (the secret's name, never a value), `destination` (host, or IP when no name is known), `observed_at` (the runtime's timestamp): a placeholder sent to a host or header its secret is not bound to, blocked by the runtime. Reported by the runtime adapter (`SandboxRuntime::secret_violations`) after the runtime log is read; `on-violation` hooks receive it |
| `hook_result` | `hook` (`pre-start` or `on-violation`), `command` (argv), `origin` (`profile:<name>` or `project`), `trigger` (type of the event on stdin), `result` (`continue`, `block`, `failed` or `timeout`), `exit_code` (only when the hook exited normally), `reason` (stderr for `block`, a description otherwise; absent for `continue`), `duration_ms` |
| `limit_reached` | `limit` (`wall_clock` or `idle`), `limit_ms` (the configured limit). Written after the egress events of the box, which are read before the box is destroyed |
| `patch_rejected` | `violations`: list of `{reason, path?, detail?}`, each (reason, path) once. `reason` is one of `too_large`, `git_dir`, `workflow`, `symlink`, `unsupported_mode`, `unsafe_path`, `malformed` (see "Patch rules") |
| `image_verified` | `image` (the pinned `<repository>@sha256:<hex>` the box boots), `identity`, `issuer` (the signature identity that was checked) |
| `image_unverified` | `image` (the `--dev-image` reference, booted without verification) |
| `image_rejected` | `image` (as requested: pinned name or dev reference), `reason` |
| `login_state_found` | `location` (`workspace` or `image`), `paths` (relative paths in the workspace, absolute guest paths in the image; at most 20, then `… and N more`): agent login state found before the agent ran (INV-24, see "Login state" below) |
| `run_finished` | `status`, `exit_code`, `error` (only when not successful), `duration_ms`, `denials` (`{"dns": n, "tcp": n, "secret_violation": n}`: how many `denial` events of each kind and `secret_violation` events this event file holds; all three keys always present, `0` included) |

`denial` and `egress_allowed` events are parsed on the host from the runtime's own log after the agent ran (ADR-0003, INV-50); nothing the guest writes becomes an event. Each denied DNS query yields one event although the runtime logs it twice. `kind` `tcp` covers raw TCP and TLS (a TLS connection refused for its SNI names the SNI); a TCP denial whose log line has only an IP is named from known DNS answers where possible (gaps: [limits](limits.md)). Lines the parser does not recognise exactly produce no event. The envelope `ts` is when the host wrote the record. Adding these types, and `denials` to `run_finished`, did not change the schema version: both are additive (INV-51).

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.002Z","type":"denial","kind":"dns","destination":"blocked.example.net","observed_at":"2026-12-01T21:55:44.317628Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.002Z","type":"denial","kind":"tcp","destination":"169.254.169.254","ip":"169.254.169.254","port":80,"observed_at":"2026-12-01T21:56:41.590679Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.003Z","type":"egress_allowed","destination":"example.org","ip":"104.20.26.136","port":443,"observed_at":"2026-12-01T22:06:13.121607Z"}
```

`policy` holds `profiles` (merged profile names), `project_policy` (`{"commit": "<sha>"}` or `null`), `egress_allow` (list of `{host, reason, origin}`; `origin` is `profile:<name>` or `project`), `tls_interception` (bool), only when any hook is configured, `hooks` (`{"pre_start": [...], "on_violation": [...]}`, each a list of `{command, origin}`), and `secrets` (list of `{name, source, hosts, headers, reason, origin}`; references only, see [Secrets](#secrets)).

The event file is created before the policy is loaded; a run whose event file cannot be created or written starts no box and exits `internal_error`. A rejected policy is recorded as `run_finished` with status `policy_rejected` (there is no `run_started`, because there is no effective policy). Preflight failures are recorded too.

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.123Z","type":"run_started","policy":{"profiles":["offline"],"project_policy":null,"egress_allow":[],"tls_interception":false},"cli_version":"0.1.0","pinned_runtime_version":"0.8.4"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.125Z","type":"run_finished","status":"preflight_failed","exit_code":3,"error":"KVM is not available: ...","duration_ms":2,"denials":{"dns":0,"tcp":0,"secret_violation":0}}
```

## Exit codes

Part of the public interface: numbers never change, new codes are only added. `--json` reports the number as `exit_code`. A test checks that every code the CLI knows appears in this table.

| Code | Name | Meaning |
|---|---|---|
| 0 | `success` | The run finished and the agent exited 0. |
| 1 | `internal_error` | Unexpected failure of the CLI or the runtime (base commit unknown, workspace not creatable or removable, box failed to start, copy-in, exec or patch collection failed, runtime log not readable, box could not be destroyed, event file not writable or, for `events`, not readable). Nothing about the result can be trusted. |
| 2 | `usage` | The command line could not be parsed (unknown command or option, missing value, unknown profile), or `events` names a run without an event file. No run happened. |
| 3 | `preflight_failed` | The host cannot run a box: `/dev/kvm` missing or not accessible (INV-01), or the runtime version differs from the pinned one or cannot be read (INV-03: the version embedded in the installed microsandbox `msb` binary must be exactly 0.8.4). No box was started. |
| 4 | `policy_rejected` | A profile or the project policy was rejected at load time, the project policy could not be read from the base commit, or a secret it references could not be loaded. No box was started. |
| 5 | `limit_reached` | A wall-clock or idle limit was hit. The box was destroyed; there is no patch. |
| 6 | `patch_rejected` | The patch from the box broke a patch rule (INV-32). A `patch_rejected` event names reason and paths; no patch file is written. |
| 7 | `agent_failed` | The agent inside the box exited non-zero. |
| 8 | `hook_blocked` | A `pre-start` hook blocked the start (exit 2), failed (any other exit, signal, spawn failure) or timed out (INV-13). No box was started. |
| 9 | `image_rejected` | The image was refused (INV-02): the name has no pinned digest in this build, its cosign signature identity is not this repository's `images.yml` on `main` (unsigned, wrongly signed, `cosign` missing or failing), or `--dev-image` was given while `CI` is set. An `image_rejected` event names the image and the reason. No box was started. |
| 10 | `login_state_found` | Agent login state was found (INV-24): in the workspace copy (no box was started) or in the image (the box was destroyed before the workspace was copied in and before the agent ran). A `login_state_found` event names location and paths. |

### Login state

No interactive login or long-lived credential file of an agent or the tools it drives may enter a box (INV-24). Checked on every run, with the rules of `images/check-no-login-state.sh` (module `login_state`):

- Files, at any depth: `.claude/.credentials.json`, `.codex/auth.json`, `.config/gh/hosts.yml`, `.git-credentials`, `.netrc`, `.docker/config.json`, `.config/gcloud/credentials.db`, `.config/gcloud/application_default_credentials.json`, `.aws/credentials`, and every file below `.anthropic/` or `.config/anthropic/`. Links with these names count too and are never followed.
- Configs with account data: `.claude.json` holding `"oauthAccount"`, `"primaryApiKey"`, `"apiKey"` or `"customApiKeyResponses"`; `.npmrc` holding `_authToken`, `_auth` or `_password`.

The **workspace copy** (the clean worktree of the base commit) is scanned on the host right after it is created, before the `pre-start` hooks and before any box starts. The **image** is scanned by the runtime inside the box as root right after it booted, before the workspace is copied in and the agent runs (microsandbox adapter: one `find` over the root filesystem, `/proc`, `/sys`, `/dev` and `/.msb` excluded). Either finding ends the run with `login_state_found` (exit 10); a scan that fails ends it with `internal_error`.

## Command line (walking skeleton)

```
microbox run --task <command> [--profile <name>]... [--base <rev>] [--events-dir <dir>]
             [--keepassxc-db <file>] [--secret-source <NAME>=<source>]... [--state-dir <dir>]
             [--image <name> | --dev-image <reference>] [--json]
microbox stop --all [--state-dir <dir>] [--json]
```

- `--task`: the command the agent runs inside the box.
- `--profile`: profile to merge into the effective policy; repeatable. Known: `offline`, `llm-anthropic`. Without any profile (here or in the project policy) `offline` applies.
- `--base`: revision of the base commit in the current repository; the project policy is read from it. Without it, no project policy applies. The workspace is a clean worktree of this commit (default `HEAD`): untracked files and uncommitted edits never reach the box.
- `--events-dir`: where the run's event file goes, and the patch (`<run_id>.patch`) of a successful run with a non-empty diff. Default `.microbox-runs/`.
- `--keepassxc-db`: the KeePassXC database for `keepassxc:` sources.
- `--secret-source`: read a policy secret from another source on this host; repeatable. See [Secrets](#secrets).
- `--json`: print a one-line JSON summary on stdout instead of human output:

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","status":"preflight_failed","exit_code":3,"events_file":".microbox-runs/20261201T221500Z-3f9a0c1d2e4b5a69.jsonl","patch_file":null,"error":"KVM is not available: ..."}
```

`status` is one of `succeeded`, `policy_rejected`, `preflight_failed`, `hook_blocked`, `agent_failed`, `limit_reached`, `patch_rejected`, `image_rejected`, `login_state_found`, `internal_error`. `error` is `null` on success. `patch_file` is the validated patch, or `null` for an empty diff (a successful, empty result) and for every unsuccessful run. The patch is validated against the effective `patch_bytes` limit (default 1 MiB, narrowable or raisable with a `reason` in `[limits]`).

- `--image <name>`: the pinned image to boot (default `microbox-claude`); see "Images" below.
- `--dev-image <reference>`: boot a local, unverified image instead (any reference, a tag is fine). Mutually exclusive with `--image`. Prints a loud warning, tags every event of the run with `"dev_image": true`, and is refused with `image_rejected` (exit 9) whenever the `CI` environment variable is set, whatever its value (empty included).
- `--state-dir`: host-wide state (running boxes, parallel slots). Default `$XDG_STATE_HOME/microbox`, else `~/.local/state/microbox`. Every run on a host and `stop --all` must use the same one.

`stop --all` destroys every box the state directory knows, running or left over (INV-41). A run whose box is stopped ends with `internal_error` ("stopped by `microbox stop --all`"). Exit code 0 when every box is gone, 1 when one could not be destroyed (it stays tracked). `--json` prints `{"schema_version":1,"stopped":["<box id>",…],"failed":[{"box_id":…,"error":…}]}`.

**Errors with `--json`.** When a command fails before it has a result of its own (arguments that do not parse, no state directory, the runtime adapter or the built-in pinned digests cannot be set up, `events` cannot find or read its event file), `--json` prints one line with the same `schema_version`, `status` (the exit code's name), `exit_code` and `error` fields on stdout, and the error on stderr:

```json
{"schema_version":1,"status":"usage","exit_code":2,"error":"unknown option `--bogus` for `run`"}
```

For arguments that do not parse, any `--json` among them counts.

Before a run starts its box it destroys leftovers of earlier runs (INV-23, INV-42): boxes whose run ended without destroying them (crash, kill, failed destroy), and boxes the runtime still holds host-side state for although no live process owns them (a CLI killed after the box started but before it was recorded; with microsandbox: a box runtime home `<microsandbox home>/mb/<id>` whose lock file `mb/<id>.lock` nobody holds). A leftover that cannot be destroyed, or a runtime that cannot list its leftovers, fails the run with `internal_error` before any box starts. The run's workspace worktree is removed on every exit path in the process (success, agent failure, limit, error, panic); a run holds the lock file `<worktrees dir>/<run_id>.lock` while its worktree exists, and the next run removes worktrees named like a run id whose lock nobody holds (a killed CLI) and unregisters them from the repository.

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

## Images

A box boots only an image whose digest is pinned in this build and whose cosign signature identity is this repository's release workflow on `main` (INV-02, ADR-0008):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main` (exact match)
- issuer: `https://token.actions.githubusercontent.com` (exact match)

**Pinned digests** live in `images/image-digests.json`, compiled into the binary, in the format the `publish` job of `.github/workflows/images.yml` writes to its job summary:

```json
{"commit": "<sha>", "images": {"microbox-claude": "ghcr.io/pmkdev/microbox-claude@sha256:<64 hex>"}}
```

Every value must be pinned by `sha256` digest without a tag, and its last path segment must equal the key; unknown keys are errors. The file is filled from that job summary (in a reviewed PR) after `images.yml` first published the images on `main`. Until then it pins nothing, so every run without `--dev-image` ends with `image_rejected`.

**Order:** a `--dev-image` in CI is refused right after the event file is created (nothing else runs). Otherwise the image is checked after preflight and loading the secrets, before leftovers are cleaned up, the `pre-start` hooks run and a box starts: the name is looked up in the pinned digests, then `cosign verify --certificate-identity <identity> --certificate-oidc-issuer <issuer> -- <repository>@<digest>` runs (no shell, fixed arguments, `cosign` from `PATH`, 120 s timeout, an empty environment plus the child allowlist `PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`, so proxy variables do not reach it). The image passes only when cosign exits 0 and every signature it reports is for exactly the pinned digest and, where it names them, for the expected subject and issuer. A missing `cosign`, a timeout or unreadable output fails closed. The box then boots exactly the verified `<repository>@<digest>`, never a tag. The verdict is recorded as `image_verified`, `image_unverified` (dev image) or `image_rejected`; like every event and the outcome, these pass the redactor (INV-22).

## Patch rules

The patch is `git diff --binary` against the base commit, produced inside the box and untrusted on the host (INV-31). It is rejected (exit 6) when it:

- is larger than the patch size limit (1 MB; `too_large`, checked before parsing),
- touches a `.git` path component in any case or depth, including `.git.`/`.git ` and `git~1` (`git_dir`), or anything under `.github/workflows/` (`workflow`), whether by edit, creation, deletion, rename or copy,
- creates a symlink or changes a symlink's target (mode `120000`, `symlink`), or sets any mode other than `100644`/`100755` (`unsupported_mode`, e.g. gitlinks),
- names an absolute path, a `.`, `..` or empty component, a backslash or a control character (`unsafe_path`),
- is anything but well-formed `git diff --binary` output (`malformed`): leading text, traditional `---`/`+++` patches without a `diff --git` header, hunks whose line counts do not match, text-only `Binary files differ` markers.

A validated patch is applied only by `apply_in_clean_checkout`: a new worktree of the base commit, `git apply --index` with `core.hooksPath=/dev/null` (INV-33), never in the directory the box saw.
