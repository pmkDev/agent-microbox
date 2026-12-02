# Limits

What agent-microbox does **not** protect against, and what the PoC deliberately leaves out. Knowing the edges is part of the security model.

## Security limits

- **Malicious but valid patches.** The patch validator rejects dangerous paths and symlinks, but a patch that is valid code with harmful intent is caught only by human PR review. Branch protection with a required human approval is the last line. This includes changes to files that steer tools on the host later, such as `.gitattributes`, `.gitmodules`, build scripts or CI configuration outside `.github/workflows/`.
- **UDP (other than DNS) and ICMP are not logged.** M0 showed: DNS denials and TCP/TLS denials (including raw TCP to an IP) are logged; non-DNS UDP produces no log line, and ICMP never leaves the box on GitHub-hosted runners (the runtime's ICMP relay is disabled there) without a per-packet log. That non-DNS UDP is blocked is proven by an L2 test, not by events. ([ADR-0003](adr/0003-egress-events-from-runtime-log.md))
- **Some TCP/TLS denials carry only an IP.** The event pipeline maps the IP to a name from preceding DNS answers; when there is none (direct IP connection), the event names the IP only. microsandbox 0.8.4 does not log DNS answers and the SDK does not expose them, so the microsandbox adapter has no names to feed into `RuntimeLogParser::learn_name`: IP-only denials (`source="sni"`/`"cache"`) name the IP. The SNI a guest sends is never used to name another connection, because the guest chooses it.
- **DNS denial duplicates are merged by timing.** The runtime logs each denied query twice; two identical lines less than 1 ms apart count as one query.
- **TLS interception sees allowed traffic.** For allowed hostnames the runtime terminates TLS with its own CA. That is required for hostname policy and secret substitution, and it means the runtime host can read that traffic.
- **Allowed destinations receive what they are sent.** A substituted secret reaches its bound host; that host can misuse or reflect it. Keep secret bindings to exactly one host and the narrowest header list.
- **Event format depends on the runtime's debug output.** Upgrades are gated by the contract test; an unnoticed format change is possible only between tests.
- **The guest can read the whole workspace.** Anything committed to the repository is visible to the agent.
- **Copy-in costs time and disk.** The workspace is copied into the box on every run (M0: 150k files / 1.8 GB in about 40 s) and counts against the box disk limit. A zero-copy overlay workspace is a later optimization.
- **Hooks run on the host with the CLI user's rights.** A hook is reviewed code from a profile or the base-commit project policy, not sandboxed. Its environment is cleared except `PATH` and `HOME`, but it can read whatever that user can. On timeout only the hook process itself is killed; processes it started may outlive it. Its stderr is recorded in `hook_result` events (capped at 1 KiB) after the redactor removed every loaded secret value.
- **The host is trusted.** A compromised host, runtime or CLI defeats the model.

- **One host share remains: the runtime's control channel `/.msb`.** microsandbox 0.8.4 always mounts a read-write virtiofs share (tag `msb_runtime`) at `/.msb`, backed by `<microsandbox home>/sandboxes/<box>/guest-state` on the host. The runtime writes the TLS CA (`tls/ca.pem`) and scripts into it and reads the guest agent's heartbeat from it; guest writes are capped at 16 MiB and the share is rooted at that per-box directory with symlink-safe root resolution. Neither the SDK nor the runtime config can make it read-only or remove it (it is hard-wired in the runtime). It is not a workspace or user path, but it is host filesystem reachable from the guest, so INV-30 holds only with this exception. The L2 contract test pins its properties: it is the only virtiofs mount, the unprivileged agent cannot change it, guest-root writes land only in that directory and are capped, no device node or set-id file appears on the host, nothing next to it is reachable, it holds no secret value, and destroy does not follow links planted in it. Whether to accept this permanently (ADR) is open.
- **Agent output is not kept.** The adapter counts the agent's stdout and stderr as activity for the idle limit and drops them (they are guest-controlled). Network traffic without output does not count as activity.
- **Secret values sit on disk while the box runs.** microsandbox 0.8.4 persists an inline secret value verbatim in its catalog database (`db/msb.db`, SQLite; deleted rows can stay in free pages and the WAL). Passing secrets as environment references instead is not possible: the SDK resolves them from the CLI's own process environment, which the CLI cannot change without `unsafe`, and values from KeePassXC are never there. So each box gets its own runtime home (`<microsandbox home>/mb/<id>`: catalog, sandbox directory, logs, TLS CA; only the image cache is shared), and `destroy` removes that home. L2 checks for the value in the whole microsandbox home after a normal run, a wall-clock limit, a failed agent and a rejected patch, and in the contract test after destroy. If the CLI itself is killed, the home stays until the next run destroys the leftover box (INV-42).

## Platform limits

- **KVM is required.** No KVM, no box: plain container platforms and hosts without nested virtualization cannot run boxes. There is no weaker fallback.
- **microsandbox cloud is not supported.** TLS inspection, the outbound proxy and host sockets are local-only there, and secret values would be sent to the provider.
- **WSL2** is planned after the PoC (M5) and depends on nested virtualization on the developer machine.

## Credential limits

- **Header-only, long-lived credentials.** API keys and Claude Code `setup-token` tokens work. Interactive OAuth logins that refresh inside the guest do not, by design. Agents with subscription logins and no long-lived token (e.g. Codex with ChatGPT login) need host-side refresh later.
- **The redactor matches exact values.** It replaces a loaded value as is and in its JSON-escaped form. A value the runtime or a tool transformed (base64, split across lines, partially printed) is not recognised.
- **The `env` provider cannot clear the CLI's own process environment.** Changing it is `unsafe` in Rust 2024 and `unsafe` is forbidden here. No child process inherits it instead: every child starts from an empty environment plus an allowlist (`PATH`, `HOME`, locale, `TMPDIR`) that secrets may not be read from. A new kind of child process must be started the same way (`child_env::command` or `HostEnv::command`); the L1 test `child_env` covers git, hooks and `keepassxc-cli`. The microsandbox adapter starts no process itself, but the SDK starts the runtime process (`msb`) with the CLI's full environment, which can include a value the `env` provider read. The runtime is trusted host code that receives every bound value anyway, and it does not pass the host environment into the guest; still, keep such variables scoped to the `microbox` step. In CI, set the variable only for the `microbox` step.
- **Secret violations depend on the runtime's warning format.** The microsandbox adapter parses the runtime's `WARN … secret violation` lines (only those naming one of the box's secrets with its exact placeholder); a destination that is not a well-formed hostname or IP is reported as `unknown`. The format is pinned by the L2 contract test. Only header substitution is configured; substitution itself is not yet checked against an echoing endpoint in L2.
- **Token-shape detection is a heuristic.** It catches common credential formats and long letter-digit runs; a value without either shape (e.g. a short password) in config is not detected.
- **The `keepassxc-cli` session protocol is tested against a fake.** Prompt and output handling of the real `keepassxc-cli open` session is to be confirmed in an L2 or L3 run.

## Not in the PoC

Codex image, broker VM, Docker-in-CI, OpenTelemetry export, time-to-first-token and cost metrics, per-destination traffic volume, own egress proxy.

## Exit path from microsandbox

If the runtime has to be replaced: implement another `SandboxRuntime` adapter (libkrun directly, Firecracker or Cloud Hypervisor) and move enforcement and event generation into an own egress proxy. The rest of the CLI is unaffected. ([ADR-0002](adr/0002-microsandbox-behind-an-adapter.md))
