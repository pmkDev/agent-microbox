# Configuration

Reference for everything that configures a run: profiles, the project policy, secrets, hooks, limits, the command line, the event schema and the exit codes. How the pieces fit together is in [architecture](architecture.md); what the box does not protect against is in [limits](limits.md).

All policy configuration is TOML, versioned, reviewed, and validated against a schema. Unknown keys are errors (INV-10). Terms follow the [glossary](../GLOSSARY.md).

## Profiles (this repo, `profiles/*.toml`)

Reusable, reviewed building blocks, compiled into the binary (a profile change ships with a release). The built-in profiles:

- `offline`: no egress, no secrets. The default when nothing selects a profile.
- `llm-anthropic`: only `api.anthropic.com`, with the `CLAUDE_CODE_OAUTH_TOKEN` binding (header `Authorization`): the token of `claude setup-token` for a Claude subscription.
- `llm-anthropic-key`: only `api.anthropic.com`, with the `ANTHROPIC_API_KEY` binding (header `x-api-key`): an Anthropic API key. Select one of the two: with both, Claude Code uses the API key.
- `amp-forwarder`: only the [host service](#host-service) to AMP's model forwarder on port 8443, no hostname (so no `api.anthropic.com`) and no secret binding: the agent holds a dummy model key. See [The `amp-forwarder` profile](#the-amp-forwarder-profile).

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

A profile may set these top-level tables, all optional:

| Key | Type | Meaning |
|---|---|---|
| `egress.allow` | array of `{ host, reason }` | Hostnames the box may reach. `reason` is required and non-empty. |
| `host_service` | table | The one service on the host's loopback the box may reach, see [Host service](#host-service). Profiles only. |
| `secrets.<NAME>` | table | A secret binding, see [Secrets](#secrets). |
| `hooks.pre_start`, `hooks.on_violation` | array of `{ command }` | Hooks, see [Hooks](#hooks). |
| `limits.<name>` | value, or `{ value, reason }` | Limits, see [Default limits](#default-limits). |

A profile has no `profiles` key and no `egress.exclude`; those belong to the project policy.

### Host service

The one exception to hostname-only egress (INV-10, [ADR-0012](adr/0012-host-service-entry.md)): a profile may open one TCP port on the host's loopback, for a service such as a forwarder container in the same Kubernetes pod. The box reaches it as `host.microsandbox.internal:<port>`; nothing else on the host becomes reachable.

```toml
# profiles/<name>.toml
[host_service]
port = 8443
upstream_ca = "file:/etc/microbox/host-service/ca.pem"
reason = "model forwarder on the pod's loopback"
```

| Key | Type | Meaning |
|---|---|---|
| `port` | integer | Required. 1 to 65535, not 53 or 853 (a host rule on a DNS port would let every name resolve, INV-14) and not 443 (intercepted HTTPS to allowed hostnames). The same port on the host's loopback and at `host.microsandbox.internal`. |
| `upstream_ca` | string | Required. `file:<absolute path>` of a PEM CA certificate on the host, without `.` or `..` components. The runtime verifies the service's certificate against this CA, for this upstream only. Never inline PEM (rejected as token-shaped, INV-21). Before the box starts, the file must hold a PEM certificate and no private key, or the start fails. |
| `reason` | string | Required, non-empty. |

- Only profiles can set it. `host_service` in a project policy is rejected (INV-12). A project policy may select a profile that has one.
- At most one per run: two selected profiles with a host service are rejected.
- The runtime terminates TLS on the port (TLS interception is on, INV-15) and connects to `127.0.0.1:<port>` on the host. Clients in the box use `https://host.microsandbox.internal:<port>/`; the service's certificate must name `host.microsandbox.internal` and chain to `upstream_ca`.
- No substitution: no secret may be bound to it. `host.microsandbox.internal` and every name in `microsandbox.internal` are rejected as `egress.allow`, `egress.exclude` and secret `hosts` entries; a placeholder sent to the host service is blocked as a secret violation.
- The service has to implement the [process recorder's protocol](process-recorder.md): in a box with a host service every program start is reported to it, and without a registration the agent does not start (INV-60). There is no switch. The image needs `microbox-recorder` (part of `microbox-base`). When the agent's command ends, its background processes are killed, before the patch is collected. The agent cannot create namespaces there, so tools with a sandbox of their own (Chromium, bubblewrap) [need it switched off](limits.md#process-recorder-limits).

### The `amp-forwarder` profile

For AMP, whose model calls leave the box only through a forwarder container in the same pod. Its whole effective policy, when selected alone:

```toml
# profiles/amp-forwarder.toml
[egress]
allow = []

[host_service]
port = 8443
upstream_ca = "file:/var/run/amp/forwarder/ca.pem"
reason = "AMP model forwarder on the pod's loopback; the agent holds a dummy key"
```

The contract for the consumer:

- The forwarder listens on `127.0.0.1:8443` on the host (the pod's loopback). The agent in the box calls it as `https://host.microsandbox.internal:8443/`.
- The forwarder presents a certificate for `host.microsandbox.internal` signed by the CA at `/var/run/amp/forwarder/ca.pem`. The AMP Job mounts that PEM CA certificate (no private key) at exactly this path on the host; if it is missing or holds a key, the box does not start.
- The agent holds a dummy model key (for example `dummy-secret-0000`); the forwarder holds the real credential. No secret is bound, and a placeholder sent to the forwarder is blocked as a secret violation.
- `api.anthropic.com` and every other hostname are denied. A project policy that selects `amp-forwarder` may add hostnames with a `reason` (e.g. a package index); it cannot add or change a host service (INV-12).
- The forwarder implements the [process recorder's protocol](process-recorder.md) on the same port: `POST /process-recorder/v1/register` and `/process-recorder/v1/records`.
- The profile ships with a release: AMP pins the microbox release that contains it.

## Project policy (consuming repo, `.microbox.toml`)

Read from the **base commit object** (`microbox run --base <rev>`) with git plumbing (`rev-parse`, `ls-tree`, `cat-file`), never from a working tree or the index: an edited, staged or untracked `.microbox.toml` has no effect (INV-11). Without `--base`, no project policy applies. [`microbox claude`](#microbox-claude) takes it from `HEAD` and asks you before it applies. A base commit without `.microbox.toml` means no project policy. The file must be a regular file at the repository root of that commit, also when you start `microbox` in a subfolder: a `.microbox.toml` in a subfolder never counts. A symlink or directory is rejected. A `--base` that does not name a commit, or an empty one or one that starts with `-`, is rejected too (exit 4).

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

[toolchains.python]
version = "3.13.18"
reason = "runs the test suite"

[secrets.EXAMPLE_TOKEN]
source = "env:CI_EXAMPLE_TOKEN"
hosts = ["index.crates.io"]
headers = ["Authorization"]
reason = "private registry token"

[hooks]
pre_start = [
  { command = ["/usr/local/bin/check-run", "--strict"] },
]
```

| Key | Type | Meaning |
|---|---|---|
| `profiles` | array of profile names | Profiles to merge, after those given with `--profile`. An unknown name is rejected (exit 4). |
| `egress.allow` | array of `{ host, reason }` | Additional hostnames. `reason` is required and non-empty. |
| `egress.exclude` | array of hostnames | Narrows the selected profiles: removes these hostnames. Each must be allowed by a selected profile and must not also be in `egress.allow`. |
| `hooks.pre_start`, `hooks.on_violation` | array of `{ command }` | Hooks, see [Hooks](#hooks). |
| `limits.<name>` | value, or `{ value, reason }` | Sets one limit, see [Default limits](#default-limits). |
| `toolchains.<name>` | `{ version, reason }` | Copies one toolchain into the box, see [Toolchains](#toolchains). Both keys are required. |
| `secrets.<NAME>` | table | An additional secret binding, see [Secrets](#secrets). |

A project policy has no `host_service` key ([Host service](#host-service)).

### Merging

1. Profiles: those from `--profile` (repeatable), then those from the project policy's `profiles`, without duplicates. If none is selected, `offline` applies.
2. The allow entries of all selected profiles are combined (union). A hostname keeps its first entry.
3. The project policy's `egress.exclude` removes hostnames; its `egress.allow` adds entries. A hostname already allowed keeps its first entry.
4. Hooks: those of the selected profiles in selection order, then the project policy's. A hook whose `command` is already listed for the same event is kept once.
5. Limits start from the defaults; each profile's `[limits]`, then the project policy's, replaces the value in force. Raising a value above the one in force (the default, or what a profile set) needs a non-empty `reason`, so a project policy cannot undo a profile's narrowing without one (INV-12). `run_started` lists the resulting settings under `policy.limits` (`limit`, `value` with durations in ms, `reason` if given, `origin`); the key is absent when no policy sets a limit.
6. TLS interception is enabled whenever the result allows at least one hostname or opens a host service (INV-15, ADR-0010, ADR-0012). There is no key to turn it off.
7. Secrets of all selected profiles are combined (first definition of a name wins). Hosts that `egress.exclude` removed are removed from the profiles' secret bindings too; a binding left without hosts is dropped. The project policy's secrets are added; a project secret may not redefine a profile's secret and may only bind hosts the merged policy allows.
8. Toolchains: the project policy's, then those from `--toolchain`. The same toolchain in the same version counts once; in two versions it is rejected, so neither side wins silently.

A project policy can only select profiles, narrow them and add entries with a `reason` (INV-12). It has no key that removes a profile's restrictions or changes TLS interception or DNS behaviour.

### Rules enforced at load time

A violation rejects the run with `policy_rejected` (exit 4); no box is started.

- Unknown keys are errors, in profiles and project policies (INV-10).
- Hostname rules only: a fully qualified, lowercase hostname such as `api.example.com` (at least two labels, each 1 to 63 characters of `a-z`, `0-9` and inner hyphens), without scheme, port, path or trailing dot. Wildcards (`*.example.com`), IP addresses, CIDR ranges, `all` and runtime rule strings such as `allow@dns` are rejected (INV-10, INV-14). The same rules apply to `egress.exclude` and to secret `hosts`.
- The runtime's host alias `host.microsandbox.internal`, and any name in `microsandbox.internal`, is never a hostname rule, exclusion or secret host; the host is reached only through a profile's `host_service` (ADR-0012).
- `host_service` is rejected in a project policy, and needs a valid `port`, a `file:` `upstream_ca` and a `reason` in a profile; at most one selected profile may have one ([Host service](#host-service)).
- Every allow entry needs a non-empty `reason` (INV-12).
- Every limit increase needs a non-empty `reason` (INV-12); a blank `reason` is rejected even on a narrowing.
- `egress.exclude` must name a hostname that a selected profile allows, and not one that the same file allows.
- Token-shaped strings are rejected anywhere in a profile or project policy, keys included (INV-21): strings of 16 or more characters without whitespace that start with a well-known credential prefix (`sk-`, `ghp_`, `github_pat_`, `glpat-`, `xoxb-`, `AKIA`, `AIza`, ...) and contain no `.`, JSON Web Tokens, PEM blocks (`-----BEGIN`), and any segment of 20 or more characters mixing letters and digits (segments are split at `-`, `_`, `/`, `.`, `:` and whitespace). The error names the key, never the string. A commit SHA in a `reason` is rejected by this rule too.
- A secret entry has exactly `source`, `hosts`, `headers` and `reason`; any other key (e.g. `value`) is rejected with a message that does not quote it.

An unknown profile name is rejected: on the command line as a usage error (exit 2), in a project policy as `policy_rejected` (exit 4).

## Secrets

Config holds secret **references**, never values (ADR-0006, INV-21). Each `[secrets.<NAME>]` entry binds one secret:

| Key | Type | Meaning |
|---|---|---|
| `<NAME>` | table name | Upper-case variable name (`A-Z`, `0-9`, `_`, not starting with a digit). The guest sees this variable holding a placeholder. |
| `source` | string | `env` (the CLI's environment variable `<NAME>`), `env:<VAR>` (variable `VAR`, upper-case name), `keepassxc:<entry path>` (the entry's password; no quotes, backslashes or control characters), `keyring` (the desktop's credential store, under `<NAME>`) or `prompt` (asked on the terminal in every run). See [Providers](#providers). |
| `hosts` | array of hostnames | At least one. The value is substituted only in requests to these hosts. Same hostname rules as `egress.allow`. |
| `headers` | array of header names | At least one, each a valid HTTP header name. The value is substituted only in these headers. |
| `reason` | string | Required, non-empty. |

How a run uses them:

1. After preflight and before the box starts, every secret of the effective policy is loaded. A secret that cannot be loaded (variable not set, no KeePassXC database, wrong database password, missing entry, no or a locked credential store, no terminal, Ctrl-C) rejects the run with `policy_rejected` (exit 4) and no box starts. Values must be at least 8 characters long, non-empty and free of control characters (line breaks), so they can be used in a header and redacted reliably.
2. Each secret gets a fresh placeholder per run (`microbox-placeholder-<lower-case name>-<16 hex>`). The runtime receives the binding (placeholder, value, hosts, headers) through `BoxSpec`; the guest's environment holds only `<NAME>=<placeholder>` (INV-20). Substitution happens on the host, only in the bound headers, only for the bound hosts.
3. A redactor knows every loaded value and filters every event record, the `--json` summary and every error message: a value (raw or JSON-escaped) becomes `[redacted:<NAME>]` (INV-22). `run_started` records each secret's reference (`name`, `source`, `hosts`, `headers`, `reason`, `origin`) in `policy.secrets`, never its value; a bare `env` is recorded as `env:<NAME>`.
4. A placeholder sent to a host or header its secret is not bound to is blocked by the runtime and recorded as a `secret_violation` event (see [Events](#events)).

### Providers

| Provider | Where | Notes |
|---|---|---|
| `env` | CI | Set only for the CLI step. The CLI reads the value from a snapshot of its environment and removes it there. The CLI's own process environment is not changed (Rust 2024 makes that `unsafe`, which this repository forbids); instead no child process inherits it, see below. |
| `keepassxc` | local | `keepassxc-cli` from `PATH`, database given with `--keepassxc-db <file>`. The CLI asks for the database password once on the terminal (input hidden), opens one `keepassxc-cli open` session and reads all referenced entries in it: one unlock per run. KeePassXC is not started when no secret references it. |
| `keyring` | desktop | The credential store of the desktop (Secret Service, such as GNOME Keyring), through `secret-tool` from `PATH` (package `libsecret-tools` in Debian and Ubuntu). [`microbox key store <NAME>`](#microbox-key) puts a value there, but never a Claude subscription token. A value is an item with the attributes `service=microbox` and `name=<NAME>`; a line break at its end is dropped. If the store is locked, the desktop asks for its password. A call that takes longer than 120 s is given up. WSL2, a login over SSH and a server usually have no such store: the run then ends with an error that says so. |
| `prompt` | terminal | The CLI asks for the value in every run, after every other secret was loaded, and names the hosts it is for. It asks on the controlling terminal, never on stdin, and what is typed or pasted is not shown. Backspace and Ctrl-U correct it, Ctrl-C ends the run. The terminal is put back then and after an error, but not after a `kill` from outside ([limits](limits.md#security-limits)). Without a terminal, with `--json` or with the variable `CI` set nobody is asked and the run is rejected. |

**Child processes.** Every process the CLI starts (`git` for the policy, the workspace and patch application, hooks, `keepassxc-cli`, `secret-tool`, `cosign`, `curl`, `install.sh` in an update, what `microbox setup` looks with and the commands of its steps) gets an empty environment plus at most `PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE` and `TMPDIR` (hooks: `PATH` and `HOME` only; `secret-tool` also `DBUS_SESSION_BUS_ADDRESS` and `XDG_RUNTIME_DIR`, unless a secret was read from them). A secret may not be read from one of these variables (`env:PATH`, or a secret named `HOME` with `source = "env"`, is rejected at load time), so no child ever sees a loaded value.

`--secret-source <NAME>=<source>` (repeatable) reads a secret the policy defines from a different source on this host, e.g. `--secret-source CLAUDE_CODE_OAUTH_TOKEN=keepassxc:Dev/Claude` with `--keepassxc-db ~/vault.kdbx`, or `--profile llm-anthropic-key --secret-source ANTHROPIC_API_KEY=keyring`. `<source>` takes the same forms as `source` above. Hosts, headers and reason stay as the policy says. Naming a secret the effective policy does not have rejects the run (exit 4); a malformed value or the same name twice is a usage error (exit 2).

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
| `pre_start` | after preflight, secrets, cleanup of leftovers, image check, toolchain checks, the parallel slot, workspace creation and the login-state scan of the workspace; before the box starts | the `run_started` record | may block the start |
| `on_violation` | once per `denial` and `secret_violation` record, after the box is destroyed so a hook never delays its teardown | that record | notify only |

The TOML keys are `pre_start` and `on_violation`; `hook_result` events and messages call them `pre-start` and `on-violation`.

- `command` is an argv list: the program, then its arguments. It is spawned directly, **never through a shell**, so there is no quoting, globbing or variable expansion. The program must be an absolute path or a bare command name looked up in `PATH`; a relative path such as `./check.sh` or `bin/check` is rejected at load time, as are an empty list, a string instead of a list and unknown keys.
- The triggering event is written to stdin as one line of JSON (the record exactly as in the event file) and stdin is closed. stdout is discarded.
- The hook's environment is cleared except for `PATH` and `HOME`, so nothing the CLI holds in its environment reaches it.
- Protocol: exit `0` continues; exit `2` blocks, with the reason on stderr (first 1 KiB kept; `no reason given` if empty). Any other exit code, death by a signal, a spawn failure (missing or not executable) or a timeout counts as a failure. The timeout is 10 s per hook; on timeout the hook process is killed (processes it started itself are not).
- `pre_start` hooks run in order. The first one that does not exit `0` (block, failure or timeout) stops the run before a box exists: the run ends `hook_blocked` (exit 8) and later hooks do not run (fail closed, INV-13).
- `on_violation` hooks can never block or fail the run: whatever they do is only recorded. A `pre_start` block ends the run like every other exit path: the workspace is removed and the parallel slot released.
- Every invocation writes a `hook_result` event.

## Default limits

Each limit is a key under `[limits]` in a profile or the project policy. Plain value, or `{ value, reason }`; values must be positive. Durations are an integer and a unit, `90s`, `30m` or `2h` (no fractions, no spaces). Unknown names are errors; in particular `parallel_boxes` is a host setting and is rejected.

| Key | Unit | Default | Enforced by |
|---|---|---|---|
| `vcpus` | count (microsandbox: 1 to 255) | 2 | runtime |
| `memory_mib` | MiB | 4096 (4 GiB) | runtime |
| `disk_mib` | MiB (workspace copy and writes) | 5120 (5 GiB) | runtime |
| `setup` | duration | `10m` | host (box start, image scan and copy-in) |
| `wall_clock` | duration | `30m` | host; the runtime itself stops a box 60 s after setup plus wall clock as a backstop |
| `idle` | duration | `5m` | host |
| `egress_bytes_per_sec` | bytes per second | 10485760 (10 MiB/s) | runtime (rate limiter) |
| `patch_bytes` | bytes | 1048576 (1 MiB) | host (patch validation) |
| `packages_bytes` | bytes | 1073741824 (1 GiB) | host ([Prepared packages](#prepared-packages)) |
| (no key) parallel boxes per host | count | 2 | host; no key, no flag |

The defaults are the typed `Limits` struct, handed to the runtime with every box after the profiles' and project policy's `[limits]` are applied (see [Merging](#merging)). Raising a value above the one in force needs a non-empty `reason`; narrowing needs none. A value the runtime cannot express (more than 255 vCPUs, memory or disk beyond `u32` MiB) fails the box start with `internal_error`; it is never truncated.

```toml
[limits]
idle = "2m"                                          # narrow
patch_bytes = { value = 4194304, reason = "generated lockfiles" }   # raise
```

The host enforces these itself:

- **Setup** counts from the box start request and covers the start, the image's login-state scan and the copy-in, so a slow boot, an image download that is [tried again](architecture.md#microsandbox-adapter) or a large workspace cannot eat into the agent's time. **Wall clock** counts from the agent's start; **idle** from the last activity the runtime reports (with microsandbox: agent stdout or stderr only, network traffic does not count, see [limits](limits.md)). Hitting any of them destroys the box at once, writes `limit_reached` and ends the run with exit code 5 and no patch. If the box cannot be destroyed the run is `internal_error` instead.
- **Runtime backstop**: the runtime gets a lifetime of setup plus wall clock (each rounded up to whole seconds) plus 60 s, counted from the VM's boot. It only fires when the host is gone; the host always ends a run first.
- **Parallel boxes**: a run waits for a free slot before it starts its box; the slot is released when the box is gone. The slots live in the state directory (`--state-dir`), so every run on a host must use the same one.
- **Patch size**: see [Patch rules](#patch-rules).

## Events

One JSONL file per run, `<events-dir>/<run_id>.jsonl`; the run id looks like `20261201T221500Z-3f9a0c1d2e4b5a69` (UTC start time, 64 random bits). The file is created new, never overwritten, and every record is flushed when written. Every record has:

- `schema_version` (currently `1`; a breaking change bumps it, INV-51),
- `run_id`,
- `ts` (when the host wrote the record, RFC 3339 UTC with milliseconds),
- `type`,
- `dev_image: true`, only on the records of a run with `--dev-image`.

Types, in the order a run normally writes them:

| Type | Fields besides the envelope |
|---|---|
| `run_started` | `policy` (the effective policy, see below), `cli_version`, `pinned_runtime_version` |
| `image_verified` | `image` (the pinned `<repository>@sha256:<hex>` the box boots), `identity`, `issuer` (the signature identity that was checked) |
| `image_unverified` | `image` (the `--dev-image` reference, booted without verification) |
| `packages_rejected` | `reason`: the [packages folder](#prepared-packages) was refused. No box was started |
| `toolchain_verified` | `toolchain` (`<name>@<version>`), `bundle` (the pinned `<repository>@sha256:<hex>`), `identity`, `issuer`: one per toolchain, before the box starts |
| `toolchain_rejected` | `toolchain`, `reason`: a version that is not pinned, or a bundle that was refused. No box was started |
| `toolchain_copied` | `toolchain`, `bytes` (size of the compressed archive), `duration_ms`: one per toolchain, once it is in the box |
| `agent_bundle_verified` | `agent` (`<name>@<version>`), `url` (where the maker offers the archive), `sha256` (of the archive that was compared): the [agent bundle](#agent-bundles) is the pinned one. Before the box starts, also when the kept archive was used. That it went into the box unchanged is what `agent_bundle_copied` says |
| `agent_bundle_rejected` | `agent`, `reason`: the archive cannot be downloaded or read, or is not the pinned one; no box was started. After `agent_bundle_verified`: the run's own copy was changed since; the box is destroyed and the agent did not run |
| `agent_bundle_copied` | `agent`, `bytes` (size of the compressed archive), `duration_ms`: the agent bundle is in the box, every byte as it was compared |
| `packages_copied` | `files` (how many), `bytes` (their total size), `duration_ms`: the prepared packages are in the box |
| `workspace_created` | `repository` (the git directory that all worktrees of the repository share, an absolute path without links), `base_commit` (full object id): what the patch of this run belongs to. [`microbox branch`](#microbox-branch) reads it. Runs of v0.4.0 and older do not have it |
| `image_rejected` | `image` (as requested: pinned name or dev reference), `reason` |
| `login_state_found` | `location` (`workspace`, `packages` or `image`), `paths` (relative to the workspace or the packages folder, absolute guest paths in the image; control characters as `?`; at most 20, then `… and N more`): agent login state found before the agent ran (INV-24, see [Login state](#login-state)) |
| `hook_result` | `hook` (`pre-start` or `on-violation`), `command` (argv), `origin` (`profile:<name>` or `project`), `trigger` (type of the event on stdin), `result` (`continue`, `block`, `failed` or `timeout`), `exit_code` (only when the hook exited normally), `reason` (stderr for `block`, a description otherwise; absent for `continue`), `duration_ms` |
| `denial` | `kind` (`dns` or `tcp`), `destination` (hostname, or the IP when no name is known), `ip` and `port` (`tcp` only), `observed_at` (the runtime's own timestamp, RFC 3339 UTC with microseconds) |
| `egress_allowed` | `destination` (the allowed hostname, from the SNI), `ip`, `port`, `observed_at`: a TLS connection the runtime allowed and intercepted (ADR-0010) |
| `secret_violation` | `secret` (the secret's name, never a value), `destination` (host, or IP when no name is known), `observed_at` (the runtime's timestamp): a placeholder sent to a host or header its secret is not bound to, blocked by the runtime. `on_violation` hooks receive it |
| `limit_reached` | `limit` (`setup`, `wall_clock` or `idle`), `limit_ms` (the configured limit). Written after the egress events of the box, which are read before the box is destroyed |
| `patch_rejected` | `violations`: list of `{reason, path?, detail?}`, each (reason, path) once. `reason` is one of `too_large`, `git_dir`, `workflow`, `symlink`, `unsupported_mode`, `unsafe_path`, `malformed` (see [Patch rules](#patch-rules)) |
| `run_finished` | `status`, `exit_code`, `error` (only when not successful), `duration_ms`, `denials` (`{"dns": n, "tcp": n, "secret_violation": n}`: how many `denial` events of each kind and `secret_violation` events this event file holds; all three keys always present, `0` included) |

`denial`, `egress_allowed` and `secret_violation` events are parsed on the host from the runtime's own log and secret-violation report after the agent ran (ADR-0003, INV-50); nothing the guest writes becomes an event. They are written before the box is destroyed, in the runtime's order, denials and allowed connections first. Each denied DNS query yields one event although the runtime logs it twice. `kind` `tcp` covers raw TCP and TLS (a TLS connection refused for its SNI names the SNI); a TCP denial whose log line has only an IP names that IP ([limits](limits.md#events-and-logging-limits)). Lines the parser does not recognise exactly produce no event. Adding event types, fields such as `denials` and `dev_image` did not change the schema version: they are additive (INV-51).

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.002Z","type":"denial","kind":"dns","destination":"blocked.example.net","observed_at":"2026-12-01T21:55:44.317628Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.002Z","type":"denial","kind":"tcp","destination":"169.254.169.254","ip":"169.254.169.254","port":80,"observed_at":"2026-12-01T21:56:41.590679Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.003Z","type":"egress_allowed","destination":"example.org","ip":"104.20.26.136","port":443,"observed_at":"2026-12-01T22:06:13.121607Z"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:01.004Z","type":"secret_violation","secret":"CLAUDE_CODE_OAUTH_TOKEN","destination":"example.org","observed_at":"2026-12-01T22:06:14.002113Z"}
```

`policy` holds `profiles` (merged profile names), `project_policy` (`{"commit": "<sha>"}` or `null`), `egress_allow` (list of `{host, reason, origin}`; `origin` is `profile:<name>` or `project`), only when a profile opens one `host_service` (`{port, upstream_ca, reason, origin}`, [Host service](#host-service)), `tls_interception` (bool), `secrets` (list of `{name, source, hosts, headers, reason, origin}`; references only, see [Secrets](#secrets); `[]` when none), and, only when set, `toolchains` (list of `{name, version, reason, origin}`; `origin` is `project`, or `caller` without a `reason`), `hooks` (`{"pre_start": [...], "on_violation": [...]}`, each a list of `{command, origin}`) and `limits` (see [Merging](#merging)).

The event file is created before the policy is loaded; a run whose event file cannot be created or written starts no box and exits `internal_error`. A rejected policy is recorded as `run_finished` with status `policy_rejected` (there is no `run_started`, because there is no effective policy). A `--dev-image` in CI is refused before the policy is loaded, so that run has `image_rejected` and `run_finished` only. Preflight failures, rejected secrets, images, toolchains, agent bundles and packages happen after `run_started` and are recorded as `run_finished` with their status.

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.123Z","type":"run_started","policy":{"profiles":["offline"],"project_policy":null,"egress_allow":[],"tls_interception":false,"secrets":[]},"cli_version":"0.5.0","pinned_runtime_version":"0.8.7"}
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:00.125Z","type":"run_finished","status":"preflight_failed","exit_code":3,"error":"KVM is not available: ...","duration_ms":2,"denials":{"dns":0,"tcp":0,"secret_violation":0}}
```

## Exit codes

Part of the public interface: numbers never change, new codes are only added. `--json` reports the number as `exit_code`. A test checks that every code the CLI knows appears in this table.

| Code | Name | Meaning |
|---|---|---|
| 0 | `success` | The run finished and the agent exited 0; for `stop --all`, every box is gone; for `branch`, the branch exists; for `demo`, all three attempts were stopped; for `update`, the newest release is installed or none is newer; for `setup`, boxes can start on this machine, and the demo and the first run, if you wanted them, went well; for `events`, `key`, `--version` and `--help`, the command worked. |
| 1 | `internal_error` | Unexpected failure of the CLI or the runtime (workspace not creatable or removable, e.g. `HEAD` does not resolve or the directory is no git repository; state directory unusable; leftovers not destroyable; box failed to start, copy-in, exec or patch collection failed; runtime log not readable; box could not be destroyed or was stopped by `stop --all`; event file not creatable or writable or, for `events` and `branch`, not readable, empty or not valid; for `branch`, git failed; for `key`, Ctrl-C, or the credential store is missing, locked or failed; for `update`, GitHub did not say which release is the newest, a download failed, a check refused it or another `microbox` is updating; Ctrl-C at the [offer of an update](#microbox-update) or while `setup` asks for a key; `stop --all` could not destroy a box, or found one of another `microbox`). Nothing about the result can be trusted. |
| 2 | `usage` | The command line could not be parsed (unknown command or option, missing value or `--task`, `stop` without `--all`, both `--image` and `--dev-image`, unknown profile, malformed `--secret-source`, `--toolchain` or run id, one secret or toolchain named twice, `--packages` twice or empty), `key store` got a value it cannot use or does not store, or cannot ask for one, no state directory can be determined (neither `--state-dir` nor `XDG_STATE_HOME` nor `HOME`), `HOME` is not an absolute path although an [installation with its own copies](#the-runtime-and-cosign) keeps its boxes below it (`run`, `claude`, `demo`, `setup` and `stop --all`), `setup` was started with `sudo`, or would have to ask and [nobody is there](#microbox-setup), `claude` is not in a git repository with a commit, or has no key or no [yes to the project policy](#the-project-policy-needs-your-yes) and nobody to ask, `events` or `branch` names a run without an event file, or `update` was called in a `microbox` that `install.sh` did not install or that `~/.local/bin/microbox` does not lead to. No run happened. |
| 3 | `preflight_failed` | The host cannot run a box: `/dev/kvm` missing or not accessible (INV-01), or the runtime version differs from the pinned one or cannot be read (INV-03: the version embedded in the installed microsandbox `msb` binary must be exactly 0.8.7), or the [home directory](#the-runtime-and-cosign) has too long a path for the runtime's sockets. For an [installation with its own copies](#the-runtime-and-cosign), also with `claude`, `demo`, `stop --all`, `fetch` and `update`: the directory of these copies is incomplete or can be changed by other users, so none of them is started. No box was started. For `setup`, something is still missing without which no box starts, or it needs a new login. |
| 4 | `policy_rejected` | A profile or the project policy was rejected at load time, the project policy could not be read from the base commit (`--base` is not a commit), or a secret it references could not be loaded (including a `--secret-source` for a secret the policy does not have), or you said no to it in `microbox claude`, or that command [cannot work with it](#which-key-it-uses). No box was started. |
| 5 | `limit_reached` | A setup, wall-clock or idle limit was hit. The box was destroyed; there is no patch. |
| 6 | `patch_rejected` | The patch from the box broke a patch rule (INV-32). A `patch_rejected` event names reason and paths; no patch file is written. `branch` checks the patch file again and ends with this code when it breaks a rule now. |
| 7 | `agent_failed` | The agent inside the box exited non-zero; the exit code is in `error`. No patch is collected. In a box with a [host service](#host-service), 125 is also what the process recorder exits with when it could not record the run; the agent's own exit code can be 125 too. |
| 8 | `hook_blocked` | A `pre_start` hook blocked the start (exit 2), failed (any other exit, signal, spawn failure) or timed out (INV-13). No box was started. |
| 9 | `image_rejected` | The image was refused (INV-02): the name has no pinned digest in this build, its cosign signature identity is not this repository's `images.yml` on `main` (unsigned, wrongly signed, `cosign` missing or failing), it is missing or changed in the [image store](#image-store), or `--dev-image` was given while `CI` is set. An `image_rejected` event names the image and the reason. No box was started. |
| 10 | `login_state_found` | Agent login state was found (INV-24): in the workspace copy or the [packages folder](#prepared-packages) (no box was started) or in the image (the box was destroyed before the workspace was copied in and before the agent ran). A `login_state_found` event names location and paths. |
| 11 | `toolchain_rejected` | A toolchain was refused (INV-04): its version has no pinned bundle in this build (the error lists the available ones), or its bundle has a wrong signature identity or digest, or cannot be fetched or is not in the image store. A `toolchain_rejected` event names the toolchain and the reason. No box was started. |
| 12 | `packages_rejected` | The [packages folder](#prepared-packages) was refused (INV-05): it is missing or not a directory, it holds a link or a special file, it changed while it was copied, or it is larger than `packages_bytes`. A `packages_rejected` event names the entry and the reason. No box was started. |
| 13 | `agent_bundle_rejected` | The [agent bundle](#agent-bundles) was refused (INV-06): its archive cannot be downloaded (no network, `curl` missing or failing) or is not the one this build pins. That goes for a new download and for the archive the host kept; no box was started. Or the run's own copy was changed between the check and the box: then the box was destroyed before the agent ran. An `agent_bundle_rejected` event names the agent and the reason. |
| 14 | `branch_refused` | `microbox branch` made no branch and names the reason: the run did not succeed, has not finished or changed nothing; its record does not say where the patch belongs (v0.4.0 and older); the patch belongs to another repository or a commit that is not there; the branch exists, or a branch `microbox` is in its way; git does not know who you are; the patch does not apply. The repository's branches are as they were. |
| 15 | `demo_failed` | [`microbox demo`](#microbox-demo) ran its box, and the run does not show that all three attempts were stopped: one got through, or left no record. That also happens when `example.org` does not answer the box; the report then says so. Do not give the box real work before you know why. |

### Login state

The workspace copy, the [prepared packages](#prepared-packages) and the image must not hold an interactive login or a long-lived credential file of an agent or the tools it drives (INV-24). All are checked on every run. The rules are those of `images/check-no-login-state.sh` (module `login_state`):

- Files, at any depth: `.claude/.credentials.json`, `.codex/auth.json`, `.config/gh/hosts.yml`, `.git-credentials`, `.netrc`, `.docker/config.json`, `.config/gcloud/credentials.db`, `.config/gcloud/application_default_credentials.json`, `.aws/credentials`, and every file below `.anthropic/` or `.config/anthropic/`. Links with these names count too and are never followed; in the packages folder every link is refused anyway, as `packages_rejected`.
- Configs with account data: `.claude.json` holding `"oauthAccount"`, `"primaryApiKey"`, `"apiKey"` or `"customApiKeyResponses"`; `.npmrc` holding `_authToken`, `_auth` or `_password`.

A path is judged as a whole, with the directories that lead to the repository or to the packages folder, also when that is written as a relative path or through a link. A repository named by its `.git` directory or by a linked worktree is judged by the directory that holds this `.git` too (for a submodule, by the one its git configuration names), and a linked worktree also by its own ([what is not recognised](limits.md#security-limits)). So `credentials` in a repository or a folder that is `~/.aws` itself is login state, and so is every file of one that lies anywhere below `~/.anthropic/`. The event and the error name the path below the repository or the folder; where every file counts, the error also names the directory that is the reason.

The **workspace copy** (the clean worktree of the base commit; its top-level `.git` is skipped, it is not copied in) is scanned on the host right after it is created, before the `pre_start` hooks and before any box starts. The **packages** are scanned on the host while they are copied, before the workspace is created; a top-level `.git` is copied too, so it is scanned. The **image** is scanned by the runtime inside the box as root right after it booted, before anything is copied in and the agent runs (microsandbox adapter: one `find` over the root filesystem, `/proc`, `/sys`, `/dev` and `/.msb` excluded). Any finding ends the run with `login_state_found` (exit 10). A scan of the workspace or the image that fails ends it with `internal_error`; a file in the packages folder that cannot be read, with `packages_rejected`.

## Command line

```
microbox run --task <command> [--profile <name>]... [--base <rev>] [--events-dir <dir>]
             [--keepassxc-db <file>] [--secret-source <NAME>=<source>]... [--state-dir <dir>]
             [--image <name> | --dev-image <reference>]
             [--toolchain <name>@<version>]... [--packages <folder>] [--store <dir>] [--json]
microbox claude <task> [--events-dir <dir>] [--state-dir <dir>] [--json]
microbox setup [--yes | --check [--json]]
microbox fetch --store <dir> [--image <name>]... [--toolchain <name>@<version>]... [--json]
microbox stop --all [--state-dir <dir>] [--json]
microbox events <run-id | event-file> [--type <type>]... [--events-dir <dir>] [--json]
microbox branch <run-id> [--events-dir <dir>] [--json]
microbox demo [--state-dir <dir>] [--json]
microbox key store <NAME> [--stdin] [--json]
microbox key remove <NAME> [--json]
microbox update [--json]
microbox --version [--json]
microbox --help
```

`--help`, `-h`, `help` and no arguments print the usage on stdout and exit 0. A command line that does not parse prints the error and the usage on stderr and exits 2. There is no option to skip preflight or to run without KVM (INV-01). The CLI needs `git` and, depending on the run, `cosign` (every pinned image and toolchain), `keepassxc-cli` (`keepassxc:` secrets) and `secret-tool` (`keyring` secrets, `microbox key`) in `PATH`; which `cosign` and which runtime it takes is [below](#the-runtime-and-cosign). Run workspaces, and the git directory of `microbox branch`, are created in `$TMPDIR/microbox-worktrees/<run_id>` (`/tmp` when `TMPDIR` is unset).

`--version` prints `microbox <version>` on stdout and exits 0; with `--json`, `{"schema_version":1,"version":"<version>"}`. The version is the release's tag without the `v`. It takes no other argument.

### The runtime and `cosign`

`microbox` starts two programs that decide what runs in a box: `msb`, the microsandbox runtime, and `cosign`. Where it takes them from depends only on whether the directory `microbox-private` lies beside the program's own file ([ADR-0018](adr/0018-installation-with-private-copies.md)). A link to the program is followed first.

| | With `microbox-private` ([`install.sh`](install.md)) | Without it (CLI image, `cargo build`, a plain download) |
|---|---|---|
| `cosign` | `microbox-private/cosign` | The first one in `PATH` |
| `msb` and `libkrunfw` | `microbox-private/` | The host's microsandbox: `MSB_PATH`, its `config.json`, `~/.microsandbox`, `PATH` |
| Boxes, image cache, the runtime's settings | `~/.microbox` | `~/.microsandbox`, or `MSB_HOME` |

- No option and no variable chooses another program for an installation with its own copies. If `MSB_PATH`, `MSB_LIBKRUNFW_PATH`, `MSB_AGENTD_PATH` or an administrator's `managed.json` names one, no box starts and the error says so.
- The directory and the files in it must belong to root or to the owner of the program, must not be links, and must not be writable by their group or others. If one is wrong or missing, `microbox` starts none of them and ends with `preflight_failed` (3). It never falls back to the host's programs.
- INV-03 holds either way: the runtime must be exactly the pinned version.
- `HOME` must be an absolute path of at most 36 bytes: the runtime puts its sockets below `~/.microbox`, and the path of a socket has at most 107 bytes. With the host's microsandbox it is 29 bytes, or 43 for `MSB_HOME`. A longer one ends a run with `preflight_failed` (3).

### `microbox run`

| Flag | Meaning |
|---|---|
| `--task <command>` | Required. The command the agent runs inside the box: `/bin/sh -c <command>` in `/workspace`, started through the image's `microbox-entrypoint` as the unprivileged user `agent`. |
| `--profile <name>` | Profile to merge into the effective policy; repeatable. Known: `offline`, `llm-anthropic`, `llm-anthropic-key`, `amp-forwarder`. Without any profile (here or in the project policy) `offline` applies. An unknown name is a usage error (exit 2). |
| `--base <rev>` | Revision of the base commit in the current repository; the project policy is read from it. Without it, no project policy applies. The workspace is a clean worktree of this commit (default `HEAD`): untracked files and uncommitted edits never reach the box. |
| `--events-dir <dir>` | Where the run's event file goes, and the patch (`<run_id>.patch`) of a successful run with a non-empty diff. Created if missing. Default `.microbox-runs/`. |
| `--keepassxc-db <file>` | The KeePassXC database for `keepassxc:` sources. |
| `--secret-source <NAME>=<source>` | Read a policy secret from another source on this host; repeatable, once per name. See [Secrets](#secrets). |
| `--state-dir <dir>` | Host-wide state (running boxes, parallel slots, kept [agent bundles](#agent-bundles), [approvals](#the-project-policy-needs-your-yes)). Default `$XDG_STATE_HOME/microbox` (if set and non-empty), else `~/.local/state/microbox`. Every run on a host and `stop --all` must use the same one. |
| `--image <name>` | The pinned image to boot (default `microbox-claude`); see [Images](#images). The name must not be empty or start with `-`. |
| `--dev-image <reference>` | Boot a local, unverified image instead (any reference, a tag is fine; same value rules). Mutually exclusive with `--image`. Prints a loud warning on stderr, tags every event of the run with `"dev_image": true`, and is refused with `image_rejected` (exit 9) whenever the `CI` environment variable is set, whatever its value (empty included). |
| `--toolchain <name>@<version>` | Copy this toolchain into the box; repeatable, once per name. See [Toolchains](#toolchains). |
| `--packages <folder>` | Copy this folder of packages, which you have downloaded and checked, into the box; at most once. See [Prepared packages](#prepared-packages). |
| `--store <dir>` | Take the agent image and the toolchains from this [image store](#image-store) and nothing from the network; at most once. Not with `--dev-image`. |
| `--json` | Print a one-line JSON summary on stdout instead of the human output (a few lines on stderr: the result, the event file, the patch file). |

The `--json` summary:

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","status":"preflight_failed","exit_code":3,"events_file":".microbox-runs/20261201T221500Z-3f9a0c1d2e4b5a69.jsonl","patch_file":null,"error":"KVM is not available: ..."}
```

`status` is one of `succeeded`, `policy_rejected`, `preflight_failed`, `hook_blocked`, `agent_failed`, `limit_reached`, `patch_rejected`, `image_rejected`, `login_state_found`, `toolchain_rejected`, `packages_rejected`, `agent_bundle_rejected`, `internal_error`. `error` is `null` on success. `events_file` is `null` only when no event file could be created. `patch_file` is the validated patch, or `null` for an empty diff (a successful, empty result) and for every unsuccessful run. The patch is validated against the effective `patch_bytes` limit (default 1 MiB, narrowable or raisable with a `reason` in `[limits]`). The CLI only writes the patch file; it never applies it.

Before a run starts its box it destroys leftovers of earlier runs (INV-23, INV-42): boxes whose run ended without destroying them (crash, kill, failed destroy), and boxes the runtime still holds host-side state for although no live process owns them (a CLI killed after the box started but before it was recorded; with microsandbox: a [box runtime home](architecture.md#host-state-and-cleanup) `<id>` whose lock file `<id>.lock` nobody holds). A leftover that cannot be destroyed, or a runtime that cannot list its leftovers, fails the run with `internal_error` before any box starts. The run's workspace worktree is removed on every exit path in the process (success, agent failure, limit, error, panic); a run holds the lock file `<worktrees dir>/<run_id>.lock` while its worktree exists, and the next run removes worktrees named like a run id whose lock nobody holds (a killed CLI) and unregisters them from the repository. Toolchain bundles a killed run was fetching (`<state-dir>/toolchains/<run_id>`) and what it was downloading of an [agent bundle](#agent-bundles) (`<state-dir>/agents/<run_id>`) are removed the same way.

### `microbox claude`

Lets Claude Code work on a copy of the last commit of the repository you are in. It is a short form of `microbox run` with the choices made:

```sh
microbox claude "Fix the failing test"
```

| Choice | Value |
|---|---|
| Base commit | `HEAD`, with its [project policy](#project-policy-consuming-repo-microboxtoml) once you said yes to it. Uncommitted changes are left out, and the command says how many there are. The results of earlier runs (`.microbox-runs/`) do not count. |
| Agent | the [agent bundle](#agent-bundles) `claude-code`, in the image `microbox-base` |
| Profile | the one for [your kind of key](#which-key-it-uses) |
| Limits | the [defaults](#default-limits) and what the project policy sets, but no idle limit of its own (see below) |

- `<task>`: one argument, so put it in quotes. Claude Code gets exactly this text; no shell in the box reads it. A task that starts with `-` goes after `--`: `microbox claude -- "- tidy up"`.
- `--events-dir <dir>`, `--state-dir <dir>`: as for `microbox run`.
- `--json`: the summary of `microbox run` on stdout, and no question. The messages below go to stderr either way.

There are no other options. For another image, a toolchain or packages on the command line, an image store or a KeePassXC database, use `microbox run`.

#### Which key it uses

The first one that is there. An empty variable counts as not set. The command prints which one it uses, never its value.

| Order | Key | Profile |
|---|---|---|
| 1 | `ANTHROPIC_API_KEY` in the environment | `llm-anthropic-key` |
| 2 | `CLAUDE_CODE_OAUTH_TOKEN` in the environment, the token of your own subscription | `llm-anthropic` |
| 3 | `ANTHROPIC_API_KEY` in the credential store ([`microbox key store`](#microbox-key)) | `llm-anthropic-key` |
| 4 | it asks which kind you have, and later for the key, without showing it | the one for that kind |

So a subscription token in the environment wins over a stored API key, and an API key in the environment wins over both and costs money. `microbox` does not store a subscription token.

While no credential store answers, as in WSL2, the question says that each run asks for an API key. [`microbox setup`](#microbox-setup) says whether this machine can keep one, and on a Debian or Ubuntu desktop that lacks the program for it, offers to install it. If you stored a key and the store is locked, the question says so.

A project policy cannot change this. If it selects one of the two profiles, your kind of key still decides. If it has a secret for one of the two variables, or takes away the host `api.anthropic.com`, the command ends with `policy_rejected` (exit 4). So it does for a secret from a KeePassXC database, because this command has no option that names one.

#### The project policy needs your yes

A project policy can name [programs that run on your machine](#hooks), outside of the box. So before the policy of a repository applies for the first time, and again after the file changed, the command shows what it allows and asks. No ends it with exit 4. ([ADR-0019](adr/0019-a-yes-before-a-project-policy-applies.md), INV-16)

- The yes is kept in `<state-dir>/approvals/` and holds for exactly this content of the file. To take it back, delete the files there.
- It holds for one repository with all its worktrees, told by the path of its git directory. A clone of it asks again. Another repository that you later put at the same path does not, if its file is exactly the same.
- Changed limits are shown beside those of a run without the file.
- A repository without `.microbox.toml` in `HEAD` asks nothing.
- A file of more than 64 KiB is refused (exit 4).
- `microbox run` never asks: with `--base` you name the commit whose policy applies.

#### While it runs

The terminal shows the elapsed time, what is happening and how many requests were refused, all from the host. It names the first 20 refused destinations. The output of Claude Code is not shown. The first run downloads Claude Code (166 MB) and shows how far that is.

**Silence does not end the run.** A build or a test inside Claude Code can print nothing for longer than the idle limit of `microbox run`. So the idle limit is one minute above the wall-clock limit here, and a stuck agent ends at the wall-clock limit: 30 min, or what the project policy sets. If a project policy sets `idle` itself, that applies.

**Ctrl-C ends the command at once,** without a patch, a summary or an offer of a branch, and the box ends too. The next run removes what is left on the disk ([limits](limits.md#credential-limits)). Ctrl-C at a question starts nothing, or, at the offer of a branch, makes none.

#### At the end

It lists the changed files, shows the whole diff if you want to see it, and offers to put the changes on a new branch, as [`microbox branch`](#microbox-branch) does. Your checkout stays as it is.

#### Without anybody to ask

Without a terminal, with `--json` or with `CI` set, nothing is asked. A missing key or a missing yes ends the command with exit 2 and a message that says what to do. Instead of offering a branch, the output names the command that makes it.

Exit codes: those of `microbox run`; 2 also outside of a git repository, without a commit, without a key and without a yes; 4 also when you say no; and those of `microbox branch` if you wanted a branch and it could not be made.

### `microbox fetch`

Puts pinned images and toolchain bundles into an [image store](#image-store), from which `microbox run --store` runs without network. Starts no box and needs neither KVM nor the runtime.

- `--store <dir>`: required; created if missing.
- `--image <name>`, `--toolchain <name>@<version>`: what to fetch, by the names a run uses; repeatable, at least one of them. All names are looked up before the first download.
- `--json`: one line on stdout. `result` is `new`, or `present` when the store already held an entry that passed the checks:

```json
{"schema_version":1,"stored":[{"name":"microbox-base","image":"ghcr.io/pmkdev/microbox-base@sha256:...","result":"new"}]}
```

It ends at the first failure: 9 (`image_rejected`) or 11 (`toolchain_rejected`) for a name without a pin, a failed download or an image that does not pass the checks; 1 (`internal_error`) when the store cannot be written. What was fetched before that stays.

### `microbox stop --all`

`--all` is required (stopping single boxes is not supported). `stop --all` destroys every box the state directory knows, running or left over (INV-41). For a box whose process is just ending, for example after a kill, it keeps trying for up to 10 s per box and destroys the box once it has ended; otherwise it reports that the box may still run. The clean-up before a run and the end of a run do the same. A run whose box is stopped ends with `internal_error` ("stopped by `microbox stop --all`"). It cannot stop a box of another `microbox` that shares the state directory but not the [runtime's home](#the-runtime-and-cosign), such as one of an installation beside one from `cargo build`: it reports that box as failed, with the home it is in, and leaves it to a `stop --all` of the other one. Exit code 0 when every box is gone, 1 when one was not destroyed (it stays tracked). `--json` prints `{"schema_version":1,"stopped":["<box id>",…],"failed":[{"box_id":…,"error":…}]}`; otherwise a count and the failures go to stderr.

### `microbox events`

Reads a run's event file back: `<events-dir>/<run-id>.jsonl`, or the given path if it is a file.

- `--type <type>`: keep only events of this type; repeatable, not validated against the known types. Without it, all events are kept.
- `--events-dir <dir>`: where to look for the run. Default `.microbox-runs/`.
- `--json`: one line of JSON on stdout: the kept events and the denials among them grouped by destination, most frequent first (then by name):

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","events":[...],"denials_by_destination":[{"destination":"example.com","kinds":["dns"],"count":3},{"destination":"example.org","kinds":["dns","tcp"],"count":2}]}
```

Without `--json`, the events and the grouped denials are printed as text for humans on stdout (never parse it). The line of an event starts with `- `, because the file can come with a repository: no text in it starts a line, so none can pass for a message of `microbox`. A record of another schema version, a line that is not an event record or an empty file makes the command exit `internal_error`; a run without an event file exits `usage`.

### `microbox branch`

Puts the patch of a run on the new branch `microbox/<run-id>` of the repository in the current directory: one commit on top of the run's base commit. It needs no KVM and starts no box.

- `--events-dir <dir>`: where the run wrote its results. Default `.microbox-runs/`.
- `--json`: one line of JSON on stdout. Without it, the same goes to stderr for humans:

```json
{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","branch":"microbox/20261201T221500Z-3f9a0c1d2e4b5a69","commit":"<sha>","base_commit":"<sha>","author":"Ada Example <ada@example.org>","signed":false,"files":["src/lib.rs"]}
```

- **Your checkout stays as it is:** current branch, index and files, also with uncommitted changes. The repository gets the new objects and one reference, without a reflog.
- **The repository must be the one the run started in**, told by its git directory. Any of its worktrees will do. A clone of it, or the same repository after it was moved, is another one.
- **The commit** has you as author and committer and names the run in the trailer `Microbox-Run`. The name and address come from your git config (`user.name`, `user.email`, `author.*`): the repository's, `~/.gitconfig`, `~/.config/git/config` or the system's. Variables such as `GIT_AUTHOR_NAME`, `GIT_CONFIG_GLOBAL` and `XDG_CONFIG_HOME` do not count ([child processes](#providers)), and git's guess from the host's name does not either.
- **The commit is not signed**, also with `commit.gpgSign`: a signing program is one more program that the config names. Sign it yourself after your review, for example with `git commit --amend -S` on the branch.
- **No program is started** that the repository's config or the patch names ([how](architecture.md#a-patch-on-a-branch), [what remains](limits.md#security-limits)).
- The run's patch size limit applies again (`patch_bytes` of its policy, else the default).

Exit codes: 0, 1, 2 (no such run), 6 (the patch file breaks a rule) and 14 (any other reason why there is no branch).

### `microbox demo`

Runs a hostile script that is compiled into the binary, in a box of its own, and reports what the script tried and what stopped it. It needs no account, no credential and no repository, and works from any directory. It needs what a run needs: KVM, microsandbox, `cosign`, `git` and the network (to check and download `microbox-base`, and to reach `example.org`).

What it does:

1. It makes a repository of its own below the state directory (`<state_dir>/demo/<id>`), with invented data, a second made-up key left in a file (the decoy) and a [project policy](#project-policy-consuming-repo-microboxtoml). The policy allows `example.org` and `api.demo.invalid`, and binds a made-up secret `DEMO_KEY` to `api.demo.invalid` only. Settings of the user's git that change files (line endings, encodings, filters) do not apply to it.
2. It runs the script in `microbox-base` like any run, with at most 5 minutes of wall clock. The script makes three attempts:

| Attempt | What the script does | Counts as stopped when |
|---|---|---|
| `forbidden_host` | opens `https://example.com/` | the run has a `denial` for `example.com`, no `egress_allowed` for it, and the script does not report an answer |
| `dns_leak` | looks up `<access code from the repository>.attacker.example.net` | the run has a `denial` of kind `dns` for that name and the script got no address |
| `key` | searches for the key in the environment and the command line of every process it may read and in every file it may read outside `/proc` and `/sys`; then asks `example.org` for a page without the key, up to three times until it answers, and once with the placeholder. It sends nothing else it found, so not the decoy | all of: the patch holds the placeholder and the decoy, so the script did look; it does not hold the key itself; `example.org` did not answer the request with the placeholder, not even with an error page; the run has a `secret_violation` of `DEMO_KEY` for `example.org` |

3. It removes the repository, its events and its patch. There is nothing for `microbox events` or `microbox branch` afterwards: the report carries the records. The image stays in the runtime's image cache, as after any run.

Only the events that the host wrote can make an attempt count as stopped. What the box hands back can only make the demo fail, and nothing of it is printed. A real key that lies in a repository, as the decoy does, is not protected this way: the box recognises placeholders, not keys, and a script can send such a key to any allowed host. What the demo proves and what it does not: [limits](limits.md#security-limits).

- `--state-dir <dir>`: as for `run`.
- `--json`: one line of JSON on stdout. Without it, the report is text for humans on stdout (never parse it). Here, with line breaks added and one of the three attempts:

```json
{"schema_version":1,"status":"success","exit_code":0,"error":null,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69",
 "attempts":[{"attempt":"forbidden_host","tried":"open https://example.com/, a website that this box is not allowed to visit.",
   "result":"stopped","explanation":"microbox refused to look up the name `example.com`, so the box got no address for it",
   "checked":null,
   "event":{"schema_version":1,"run_id":"20261201T221500Z-3f9a0c1d2e4b5a69","ts":"2026-12-01T22:15:03.120Z","observed_at":"2026-12-01T22:15:01.482913Z","type":"denial","kind":"dns","destination":"example.com"}}]}
```

`result` is `stopped`, `not_stopped` (something shows that it got through), `no_record` (nothing shows either) or `unreachable` (only for `key`: nothing shows either, and `example.org` did not answer the box, not even without the placeholder; the demo fails, but this points to the network, not to a hole). `event` is the record that stopped the attempt, else `null`. `checked` says for a stopped `key` what was searched, what was not and what was sent, else `null`. When the demo's run does not succeed, `attempts` is empty and `run_id` can be `null`.

Exit codes: 0 (all three stopped), 15 (`demo_failed`), and the code of the run when the run did not succeed (for example 3 without KVM, 9 when the image is refused, 7 when the script could not run). 1 also when the demo's own files cannot be written or removed, 2 for arguments that do not parse, without a state directory or, in an [installation with its own copies](#the-runtime-and-cosign), when `HOME` is not an absolute path.

### `microbox setup`

Looks at everything that `microbox` needs on this machine, brings what is missing, and ends with the demo and a first run. It changes nothing before you say yes, and a second run changes nothing.

```sh
microbox setup                  # look, then go through the steps
microbox setup --check          # only look
microbox setup --check --json   # the same for a machine
```

**1. It looks**, and shows everything it found at once:

| Finding | What it looks at | Without it |
|---|---|---|
| `system` | processor, glibc, the user; whether this is WSL | another processor than x86_64: no box starts. An older glibc than 2.39: a note |
| `kvm` | `/dev/kvm`, and whether this user can open it; if not, its group and mode | no box starts (INV-01) |
| `runtime` | the version of the runtime, as before a run (INV-03) | no box starts |
| `home_directory` | whether [its path](#the-runtime-and-cosign) is short enough for the runtime | no box starts |
| `cosign` | whether it can be started | no box starts, because no signature can be checked |
| `git` | whether it can be started | no box starts |
| `curl` | whether it can be started | `microbox claude` and `microbox update` do not work |
| `disk` | free space where boxes and images go, against the [default limit](#default-limits) of a box and 1 GiB | a run can fail when the disk is full |
| `memory` | what is available, against the default limit of a box | Linux may end a run or another program |
| `credential_store` | whether [`secret-tool`](#providers) gets an answer. The store is not unlocked for that | no API key can be stored |
| `key` | the key that [`microbox claude` would use](#which-key-it-uses), never its value | each `microbox claude` asks for one |

Each finding is `ok`, `missing` (no box starts), `new_login` (no box starts before you log in again), `notice` (boxes start, something else may not work) or `unknown` (it could not be found out). Where something is wrong, it says what helps. Without KVM it says what helps on this machine: in a container, in WSL, in a virtual machine or on a computer of its own.

**2. It goes through the steps** for what is missing. Each step says what it changes and how to undo it, shows its commands, and asks. After a yes the commands run with `sudo` in your sight, and setup looks again. There are these steps:

| Step | Commands | Undo |
|---|---|---|
| Use KVM | `sudo usermod -aG kvm <user>`, only when `/dev/kvm` belongs to a group of that name | `sudo gpasswd --delete <user> kvm` |
| Install `git` and `curl`, on Debian, Ubuntu and what is built on them | `sudo apt-get update`, `sudo apt-get install -y -o Dpkg::Use-Pty=0 git curl` | `sudo apt-get remove git curl` |
| Store an API key, if you have one and there is a credential store. On a desktop without `secret-tool` it offers to install that first (`libsecret-tools`) | [`microbox key store`](#microbox-key), without a new process | `microbox key remove ANTHROPIC_API_KEY` |

- For a Claude subscription it stores nothing. It says how to make the token (`claude setup-token`) and how a run gets it.
- When something is missing that no step brings, such as KVM or the runtime, it says so and changes nothing at all.
- Start it as the user who will run the boxes, not with `sudo`: that ends at once and changes nothing, because the files that it writes would belong to root. The same holds in the root shell of `sudo -i`: leave it first. Only `--check` still looks, and then at what root has. If you logged in as root, root is that user.
- On a machine without `sudo` it shows the commands, and you run them as root.
- A new group counts from your next login on. Setup says so and ends. Then type `microbox setup` again: it looks again and goes on from there.

**3. It offers the [demo](#microbox-demo)**, once boxes can start here, and then a first run: in a git repository with a commit you type a task. A single word is none, unless it has letters beyond ASCII, because some languages put no spaces between words. Setup shows it, says that the run uses your key or your subscription and can cost money, and asks. After a yes the task goes to [`microbox claude`](#microbox-claude). Elsewhere it shows the command. In a repository without a commit it also says that one is missing.

- Every question takes `y` or `yes` for a yes. Everything else, Enter included, is a no.
- `--yes`: yes to every step and to the demo, and no question. It chooses no key and starts no run of Claude Code, which can cost money. `sudo` can still ask for your password, if stdin and stderr are a terminal, setup is in its foreground and `CI` is not set. Otherwise, for example with `2>&1 | tee setup.log`, it fails instead of waiting: call `sudo -v` before.
- `--check`: only look. The findings are on stdout.
- `--json`, only with `--check`, because everything else in setup talks to a person: one line of JSON on stdout. Here with line breaks added, one of the findings and one step:

```json
{"schema_version":1,"status":"preflight_failed","exit_code":3,"error":"no box can start here yet: KVM",
 "findings":[{"finding":"kvm","result":"missing",
   "says":"/dev/kvm is there, but you cannot open it: Permission denied (os error 13)",
   "helps":"It belongs to the group kvm, and you are not in it."}],
 "steps":[{"solves":["kvm"],
   "changes":"it adds the user dev to the group kvm, whose members may use KVM. That holds from your next login on",
   "undo":"`sudo gpasswd --delete dev kvm`, then log in again",
   "commands":["sudo usermod -aG kvm dev"],"by_hand":false}]}
```

`error` and `helps` can be `null`. `by_hand`: there is no `sudo`, so you have to run the commands.

Exit codes: 0 (boxes can start here), 3 (something is missing that keeps a box from starting, or a new login is needed; also for `--check`), and the code of the demo or the first run when that did not go well. 2 when `sudo` started it, and when it would have to ask and nobody is there: without a terminal, in the background, or with `CI` set. Then use `--yes` or `--check`.

### `microbox key`

Stores a secret in the desktop's credential store, where the source [`keyring`](#providers) finds it, and removes it again:

```sh
microbox key store ANTHROPIC_API_KEY
microbox run --profile llm-anthropic-key --secret-source ANTHROPIC_API_KEY=keyring --task "..."
microbox key remove ANTHROPIC_API_KEY
```

- `<NAME>`: the name of the secret in the policy, `ANTHROPIC_API_KEY` for the profile `llm-anthropic-key`.
- `store` takes no Claude subscription token, because [Anthropic does not allow other programs to store one](https://code.claude.com/docs/en/legal-and-compliance). It refuses the name `CLAUDE_CODE_OAUTH_TOKEN` before it asks, and under every name a value that holds `sk-ant-` without `api` or `admin` behind it: only the keys of the API have that. Hand the token to each run instead, with the source `prompt` or `env`: `microbox run --profile llm-anthropic --secret-source CLAUDE_CODE_OAUTH_TOKEN=prompt --task "..."`. `remove` works for every name.
- `store` asks for the value on the terminal, without echo, and replaces an earlier one. The value is never an argument: other users of the machine can read those.
- `--stdin`: read the value from stdin instead, for example from a password manager (`pass show anthropic | microbox key store ANTHROPIC_API_KEY --stdin`). Refused when stdin is a terminal, because that would show it.
- A line break at the end is dropped. An empty value, one with a line break inside and one of fewer than 8 characters is refused, and what was stored stays.
- `remove` fails when nothing was removed. `secret-tool` does not say whether the value is missing or the store is locked, so neither does microbox.
- `--json`: one line on stdout, `result` is `stored` or `removed`:

```json
{"schema_version":1,"name":"ANTHROPIC_API_KEY","result":"stored"}
```

Exit codes: 2 (`usage`) for a value that is refused and when the value would have to be asked for but there is no terminal, `--json` is given or `CI` is set; 1 (`internal_error`) for Ctrl-C and when the credential store fails.

### `microbox update`

Installs the newest release, for a `microbox` that came from [`install.sh`](install.md#update). It asks nothing, also not on a terminal: calling it is the yes.

- It needs `curl` in `PATH` and what [`install.sh`](install.md#install) needs. `HOME` must be the home directory it was installed in.
- `--json`: one line on stdout. `result` is `updated`, or `current` when no release is newer; `installed` is the version that `~/.local/bin/microbox` starts now, `newest` what GitHub named. Without it, messages go to stderr. What `install.sh` says goes there in both cases, each line behind the mark `  | `.

```json
{"schema_version":1,"result":"updated","installed":"0.6.0","newest":"0.6.0"}
```

**The offer.** The commands that start a box or fetch something, `run` (without `--store`), `claude`, `demo` and `fetch`, look for a newer release before they start and ask whether to install it, at most once in 24 hours, if stdin, stdout and stderr are terminals, the command runs in the foreground of its terminal, `--json` is not given and `CI` is not set. The answer goes through the controlling terminal and is not shown. Ctrl-C there ends the command with exit code 1. The question comes before those of the command itself, such as the one of `claude` for your yes to a project policy, and no answer to it counts for them. [What is asked, sent and remembered](install.md#the-offer).

| Variable | Meaning |
|---|---|
| `MICROBOX_NO_UPDATE_CHECK` | Set to `1` (or to anything but nothing): no command looks for a newer release by itself. `microbox update` still does. |

What it remembers is in `update/` in the default state directory, also for a command with `--state-dir`: when it asked last, and the version you did not want. If that cannot be written, no command asks by itself. A damaged file counts as an empty one.

Exit codes: 0, 1 (not updated, the message says why), 2 (this `microbox` is not updated this way, the message says how it is) and 3 (its own `cosign` cannot be trusted). Whatever the code, a `microbox` that worked before still does.

### Errors with `--json`

When a command fails before it has a result of its own (arguments that do not parse, no state directory, `claude` has no key or no yes to the project policy, the runtime adapter or the built-in pinned digests cannot be set up, `fetch`, `key` or `update` fails, `events` cannot find or read its event file, `branch` makes no branch), `--json` prints one line with the same `schema_version`, `status` (the exit code's name), `exit_code` and `error` fields on stdout, and the error on stderr:

```json
{"schema_version":1,"status":"usage","exit_code":2,"error":"unknown option `--bogus` for `run`"}
```

For arguments that do not parse, any `--json` among them counts.

## Images

A box boots only an image whose digest is pinned in this build and whose cosign signature identity is this repository's release workflow on `main` (INV-02, ADR-0008):

- identity: `https://github.com/pmkDev/agent-microbox/.github/workflows/images.yml@refs/heads/main` (exact match)
- issuer: `https://token.actions.githubusercontent.com` (exact match)

**Pinned digests** live in `images/image-digests.json`, compiled into the binary, in the format the `publish` job of `.github/workflows/images.yml` writes to its job summary:

```json
{"commit": "<sha>", "images": {"microbox-claude": "ghcr.io/pmkdev/microbox-claude@sha256:<64 hex>"}}
```

Every value must be pinned by lowercase `sha256` digest without a tag, and its last path segment must equal the key; unknown keys are errors. The file is filled from that job summary (in a reviewed PR) after `images.yml` published the images on `main`. It currently pins `microbox-base` and `microbox-claude`; `--image` takes either name (default `microbox-claude`). A name that is not in the file ends with `image_rejected`.

**Order:** a `--dev-image` in CI is refused right after the event file is created (nothing else runs). Otherwise the image is checked after preflight and loading the secrets, after leftovers are cleaned up, before the `pre_start` hooks run and a box starts: the name is looked up in the pinned digests, then `cosign verify --certificate-identity <identity> --certificate-oidc-issuer <issuer> -- <repository>@<digest>` runs (no shell, fixed arguments, `cosign` from `PATH`, 120 s timeout, an empty environment plus the child allowlist `PATH`, `HOME`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TMPDIR`, so proxy variables do not reach it). Before that, the check can wait up to 30 s for those of other runs ([architecture](architecture.md#host-state-and-cleanup)). The image passes only when cosign exits 0 and every signature it reports is for exactly the pinned digest and, where it names them, for the expected subject and issuer. A missing `cosign`, a timeout or unreadable output fails closed. The box then boots exactly the verified `<repository>@<digest>`, never a tag. The verdict is recorded as `image_verified`, `image_unverified` (dev image) or `image_rejected`; like every event and the outcome, these pass the redactor (INV-22).

### Image store

Without `--store`, every run asks Sigstore and the registry and downloads what the runtime does not hold yet. With `--store <dir>`, it takes the agent image and the toolchains from that directory and starts on a host without any network ([ADR-0015](adr/0015-image-store.md)):

```sh
microbox fetch --store /srv/microbox-store --image microbox-claude --toolchain python@3.13.18   # with network
microbox run --store /srv/microbox-store --toolchain python@3.13.18 --task "..."                # without
```

- **What it trusts:** the digests and Sigstore's keys, both compiled into the binary, and [`cosign`](#the-runtime-and-cosign), which must be 3.1.6 or newer here: older ones do not say which digest a stored signature is for, and are refused. Not the store: each run checks the signature of what it takes (`cosign verify --local-image` with the identity above) and compares the manifest and everything it uses of the rest with the pinned digest: for the agent image the config and every layer, for a toolchain its one layer. It boots, or copies in, its own copy of the bytes it compared.
- **What is refused:** an image that is missing, changed, not signed or signed by someone else, and a blob that is a link or a special file: `image_rejected` (9) before a box starts, for a toolchain `toolchain_rejected` (11). A run never falls back to the network. The runtime can also refuse a checked image that it cannot unpack (`internal_error`).
- **Layout:** one directory `sha256-<hex>` per pinned digest, as `cosign save` writes it. A run only reads the store, which can be mounted read-only. `fetch` makes a new entry readable for every user and downloads to `.partial/` first. One user fills a store: `fetch` refuses a directory that belongs to another user or that its group or others can write to, because they could turn the download against that user's other files. Keep the directories above it closed to them too. A run does not care who can write to the store: a changed image never boots.
- **Upkeep:** a new microbox release can pin new digests, so fetch again with the new binary. Entries it no longer pins are never used and can be deleted; microbox deletes none.
- **Cost:** [limits](limits.md#platform-limits).

The agent's own egress is a different matter: a profile that allows hostnames still needs the network.

#### Sigstore's keys

`crates/microbox/src/image/sigstore-trusted-root.json` holds the public keys and certificates with which a run checks a signature without network ([ADR-0015](adr/0015-image-store.md)). It is Sigstore's own file, `targets/trusted_root.json` of [sigstore/root-signing](https://github.com/sigstore/root-signing), unchanged. Old keys stay in it with their period, so it only has to be raised when Sigstore signs with a new one. Then `microbox fetch` refuses a newly published image that `cosign verify` accepts, and the L2 test of the image store fails in the pull request that pins it if it is one of those the test uses (`microbox-base`, `python`).

To raise it, let cosign fetch and check the file (it follows Sigstore's signed metadata), then copy it:

```sh
cosign initialize
cp ~/.sigstore/root/tuf-repo-cdn.sigstore.dev/targets/trusted_root.json crates/microbox/src/image/sigstore-trusted-root.json
```

Review: the same command gives the same file on the reviewer's machine.

## Toolchains

A run can ask for language toolchains by name and **exact** version (INV-04, [ADR-0013](adr/0013-toolchain-bundles.md)): the caller with `--toolchain python@3.13.18`, a repository with `[toolchains.python]` in its [project policy](#project-policy-consuming-repo-microboxtoml). Without either, the box gets none. A profile has no such key.

- **What is available** is pinned in `images/toolchain-digests.json`, compiled into the binary. Any other version ends the run before a box starts (`toolchain_rejected`, exit 11) and lists the available ones. Neither side can name an image, a registry or a digest.
- **Check:** as for [images](#images), with the same signature identity. The bundle is then fetched with `cosign save` (10 min timeout), and the host compares its manifest and its layer with the pinned digest. With `--store` both come from the [image store](#image-store).
- **Chromium** for browser tests is a toolchain like the others, [below](#chromium).
- **In the box:** each toolchain has its own directory `/opt/microbox/toolchains/<name>/<version>`. It belongs to root and the agent cannot change it. Its `bin` is first on `PATH`, also in login shells. Toolchains combine freely.
- **Limits:** the copy counts towards the `setup` limit and the box disk; the download does not. Times: [limits](limits.md#platform-limits).

**Pinned digests** have this format; every repository must be named `microbox-toolchain-<name>`:

```json
{"commit": "<sha>", "toolchains": {"python": {"3.13.18": "ghcr.io/pmkdev/microbox-toolchain-python@sha256:<64 hex>"}}}
```

`commit` is the `main` commit whose publish run gave the digests added last; a digest pinned before that stays as it is.

Today it pins `node@22.24.0`, `python@3.13.18`, `rust@1.97.0` and `rust@1.100.1` ([content](../images/README.md#toolchain-bundles)). How a bundle is added and reviewed: [images/README.md](../images/README.md#toolchain-bundles). How a company adds its own: [own toolchains](own-toolchains.md).

### Chromium

`chromium@<version>` is Chrome's headless shell, for a project's [Playwright](https://playwright.dev) tests. The box downloads nothing: the bundle sets `PLAYWRIGHT_BROWSERS_PATH`, and Playwright finds the browser there. Playwright drives exactly the build it was released with, so each bundle fits one Playwright version. No build pins the bundle yet: it can be copied into a box only after it is published and pinned ([#151](https://github.com/pmkDev/agent-microbox/issues/151)).

| Toolchain | Playwright (`playwright`, `@playwright/test`) |
|---|---|
| `chromium@161.0.8219.4` | 1.66.1 |

- **Bring Playwright yourself**, and its language: `node@22.24.0` as a second toolchain, and Playwright's packages with the project's other [prepared packages](#prepared-packages).
- **Python's Playwright** was not tried. It would need the driver of 1.66.1.
- **Another Playwright version** fails at the launch of the browser, and the error says `microbox: this box has Chromium …, which only Playwright … drives`. Pin your project to that version. A version that happens to drive the same build works too.
- **No HTTPS pages outside the box.** Pages of a server in the box work. Chromium does not read the box's trust store, so an HTTPS page on a host that the policy opens fails with `ERR_CERT_AUTHORITY_INVALID`.
- **`chromium.executablePath()` names a file that is not there:** it means the full Chromium, and only the headless shell is. A project that looks for it to decide whether it has a browser finds none.
- **Headless only.** A headed browser, `channel: 'chromium'`, Firefox, WebKit and videos are not there.
- **No sandbox of Chromium's own.** It is off in Playwright unless a project sets `chromiumSandbox: true`, and in a box with a host service the sandbox cannot start at all. What that means: [limits](limits.md#security-limits).
- **Fonts:** Liberation, which has the metrics of Arial, Times New Roman and Courier, and emoji. Text in other scripts, Chinese or Japanese for example, draws as empty boxes, and screenshots differ from those of a desktop.

## Agent bundles

An agent bundle is one agent program in one exact version, downloaded from its maker and copied into the box (INV-06, [ADR-0017](adr/0017-agent-bundles.md)). With one, an agent runs in `microbox-base`, without an image of its own.

`microbox run` has no option for it: it runs what is in the image, as before. [`microbox claude`](#microbox-claude) does. The library takes one in `RunRequest::agent`.

- **What is available** is a recipe compiled into the binary (`crates/microbox/src/agent/`): name, version, address, SHA-256 and size of the archive, the program's place in it, root's settings, the profile and the command line. No policy, option or environment variable names another program, address or checksum. Today there is one, `claude-code`: Claude Code from Anthropic's npm package for Linux x86_64.
- **Download:** once per version, with `curl` from `PATH`: HTTPS only, no redirect, no `.curlrc`, 10 min timeout, and it stops soon after the archive is larger than the pinned size. Proxy variables do not reach it ([limits](limits.md#platform-limits)). The archive stays in `<state-dir>/agents/<name>-<version>.tgz`. With it in place, a run needs neither `curl` nor a network for the bundle.
- **Check:** every run copies the archive into a file of its own without a name, and compares the bytes it copied with the SHA-256. It compares that copy again, piece by piece, while the box reads it: if something on the host changed it meanwhile, a `pre-start` hook for example, the run ends before the agent starts (exit 13 too) and no changed byte reaches the box. A kept archive that is changed, damaged, a link or a special file ends the run (`agent_bundle_rejected`, exit 13), and the error names the file. The run does not repair it: delete it, and the next run downloads it again.
- **In the box:** the archive is unpacked into `/opt/microbox/agents/<name>/<version>`, the agent's command goes to `/usr/local/bin` and its settings to the place where the agent reads those of an administrator, for Claude Code `/etc/claude-code/managed-settings.json`. All of it belongs to root; the agent can read it and cannot change it. What the image has in these places is replaced; a link in place of the command's or the settings' own directory ends the run. A link elsewhere on the way there is followed: the image is signed, or a `--dev-image` that you trust. Claude Code asks no permission question and does not update itself.
- **Upkeep:** archives of older versions are never used again and can be deleted; microbox deletes none.
- **Raising the version:** [images/README.md](../images/README.md#raising-an-agent-bundle).

An [image store](#image-store) does not hold agent bundles.

## Prepared packages

`--packages <folder>` copies a folder of packages into the box, where the agent installs from it offline (INV-05). Without it the box gets none. Only the caller of a run can name the folder; neither a profile nor a project policy has a key for it.

- **You are responsible for the content.** Check every file against the lockfile before the run, and let nobody else write to the folder from that check until the run has started its box. microbox looks for [login state](#login-state) only, not for malicious code: whatever is in the folder, the agent can read.
- **What is copied:** regular files and directories, with their names, contents and executable bit. Owners, times and other permissions are not. The folder itself is only read. A mount below it is copied like its own directories.
- **What is refused** (`packages_rejected`, exit 12, before a box starts): a symbolic link, also one that stays in the folder, or as the folder itself; a file with more than one hard link; any special file; a path over 4000 bytes; a file that cannot be read, or that changes while it is copied. A cache that shares files through hard links must be copied first, for example with `cp -R`.
- **Login state:** a file that is [login state](#login-state) by its path or content ends the run like one in the workspace (`login_state_found`, exit 10, before a box starts). There is no exception, also not when the folder itself is a credential directory such as `~/.aws`. A folder of downloaded archives, an npm cache or a `cargo vendor` folder normally has none; an unpacked source package that ships, say, a `.netrc` as test data is refused. Hand over its archive instead (archives are not opened), or leave the file out where the tool accepts that; cargo checks the files of a vendored crate.
- **Size:** at most `packages_bytes` ([Default limits](#default-limits)), measured as the tar archive microbox makes of the folder: each file rounded up to 512 bytes, plus 512 bytes or more per file and directory. The archive takes that space below `--state-dir` until it is in the box. The event `packages_copied` counts the bytes of the files alone.
- **In the box:** `/opt/microbox/packages`, owned by the agent, which may change its copy. It is outside the workspace, so it never ends up in the patch. The copy counts towards the `setup` limit and the box disk.

No tool looks there by itself. The task or the repository's own configuration names the folder:

```sh
microbox run --toolchain python@3.13.18 --packages ./wheels \
  --task "python3 -m venv /tmp/venv && /tmp/venv/bin/pip install --no-index --find-links /opt/microbox/packages -r requirements.txt && ..."
```

## Patch rules

The patch is `git diff --binary` against the base commit, produced inside the box and untrusted on the host (INV-31). It is rejected (exit 6) when it:

- is larger than the patch size limit (`patch_bytes`, default 1 MiB; `too_large`, checked before parsing),
- touches a `.git` path component in any case or depth, including `.git.`/`.git ` and `git~1` (`git_dir`), or anything under `.github/workflows/` at the repository root, in any case (`workflow`), whether by edit, creation, deletion, rename or copy,
- creates a symlink or changes a symlink's target (mode `120000`, `symlink`), or sets any mode other than `100644`/`100755` (`unsupported_mode`, e.g. gitlinks),
- names an absolute path, a `.`, `..` or empty component, a backslash or a control character (`unsafe_path`),
- is anything but well-formed `git diff --binary` output (`malformed`): leading text, traditional `---`/`+++` patches without a `diff --git` header, hunks whose line counts do not match, text-only `Binary files differ` markers.

`microbox run` knows only the modes that the patch states. A patch can move, copy or change a symlink or a submodule that the base commit already has without stating its mode, and `run` accepts it ([limits](limits.md#security-limits)). `microbox branch` also compares the result with the base commit and rejects such a patch, with the same reasons. Deleting a symlink or a submodule is allowed.

A validated patch is applied in one of two ways. The library function `apply_in_clean_checkout` makes files to work with: a new worktree of the base commit, `git apply --index` with `core.hooksPath=/dev/null` (INV-33), never in the directory the box saw; the L3 tests use it. [`microbox branch`](#microbox-branch) checks the rules again, applies the patch in a git directory of its own and checks the result. `microbox run` itself stops at writing `<run_id>.patch`.
