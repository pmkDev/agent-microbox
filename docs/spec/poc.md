# Spec: agent-microbox proof of concept

Status: implemented
Date: 2026-12-01
Revised: 2026-12-01 after the M0 spike (#4): workspace by copy-in instead of a read-only mount with overlay; DNS only for allowed names; TLS interception mandatory for hostname allows; corrected logging coverage.
Revised: 2026-12-02 after implementation: event schema v1 and exit codes as built (see Implementation Decisions); the runtime channel `/.msb` accepted as the one exception to INV-30 ([ADR-0011](../adr/0011-runtime-channel-msb.md)); image login state scan in the booted box, OOM residue untested and residue after a CLI crash until the next run accepted as limits.

Milestones M0–M4. Builds on [ADR-0001 to ADR-0011](../adr/) and [SECURITY_INVARIANTS.md](../../SECURITY_INVARIANTS.md); terms as in [GLOSSARY.md](../../GLOSSARY.md).

## Problem Statement

I want coding agents to work on real repository tasks autonomously, without permission prompts and without me watching, but I cannot trust them: anything they read (code, issues, web pages, package metadata) can carry a prompt injection, and a hijacked agent can exfiltrate credentials, reach arbitrary hosts, tamper with my machine or CI, or smuggle changes past review. The protections agents ship with (permission modes, agent hooks, agent sandboxes) are controlled by the agent itself and differ per vendor, so they cannot be my security boundary. Hosted agent sandboxes tie me to one vendor and rely on guarantees I cannot inspect or test.

I need an isolation layer I own, that works the same for any agent, whose every security claim is enforced from the host and proven by an automated test suite that runs in CI, and whose configuration is versioned and reviewed like code.

## Solution

A Rust CLI, `microbox`, that runs one agent per task inside a microVM (a **box**) using microsandbox as the runtime. The box is the only security boundary; inside it the agent has full permissions.

From the host, the CLI:

- boots only pinned, signature-verified agent images, and refuses to run at all without KVM;
- builds the **effective policy** from reviewed **profiles** and the **project policy** read from the **base commit**, never from the agent's working tree;
- allows egress only to reviewed hostnames (resolving no other names, intercepting TLS for allowed ones), and turns every **denial** the runtime reports into a structured **event** on the host;
- gives the agent **placeholders** instead of secrets; real values are substituted by the runtime only in named headers for bound hosts, and never appear in logs or on disk after the run;
- copies a clean **workspace** of the base commit into the box, so the box has no host mount at all;
- enforces resource, wall-clock and idle limits, runs `pre-start` and `on-violation` **hooks**, and always destroys the box and its residue;
- hands back exactly one artefact, a validated **patch** against the base commit, which a trusted path applies outside the box.

The PoC proves all of this for Claude Code (subscription `setup-token`) on GitHub-hosted runners, with a three-layer test suite (L1 unit, L2 integration with a real VM, L3 end-to-end with a real agent), signed images on GHCR, and documentation of architecture, configuration and limits.

## User Stories

### Running a task

1. As a developer, I want to run `microbox run` with a base commit, a task and a project policy, so that an agent works on the task inside a box without further input from me.
2. As a developer, I want the agent to run with maximum permissions inside the box, so that it never stalls on permission prompts.
3. As a developer, I want the run to end with a patch file against the base commit, so that I can review and apply the agent's work like any other change.
4. As a developer, I want a run that produced no changes to end successfully with an empty result, so that "nothing to do" is distinguishable from failure.
5. As a developer, I want a machine-readable summary at the end of every run (`--json`), so that scripts and a future factory can act on the result.
6. As a developer, I want stable, documented exit codes, so that callers can distinguish success, policy rejection, limit reached, patch rejected, preflight failure and internal error.
7. As a developer, I want to stop every running box with one command, so that I can kill a runaway run immediately.
8. As a developer, I want a clear error when `/dev/kvm` is missing, so that I know why nothing starts and that there is no weaker mode to fall back to.
9. As a developer, I want a clear error when the installed runtime version differs from the pinned one, so that I never run against untested runtime behaviour.

### Policy

10. As a maintainer, I want reusable profiles (`offline`, `llm-anthropic`) in this repository, so that projects compose reviewed building blocks instead of writing allow lists from scratch.
11. As a project owner, I want a `.microbox.toml` in my repository that selects profiles and adds narrowly scoped entries, so that each project gets exactly the access it needs.
12. As a security reviewer, I want every allow entry and limit increase to carry a non-empty `reason`, so that every opening is justified in review.
13. As a security reviewer, I want wildcards, IP and CIDR rules, `all` and a blanket DNS allow (`allow@dns`) rejected at load time, so that allowed traffic always passes DNS/TLS where denials are logged, and no name outside the allow list can even be resolved.
14. As a security reviewer, I want unknown configuration keys rejected, so that typos never silently weaken a policy.
15. As a security reviewer, I want the project policy read from the base commit only, so that an agent editing `.microbox.toml` in its workspace cannot grant itself access.
16. As a security reviewer, I want a project policy to be unable to remove a profile's restrictions, so that profiles are a reliable floor.
17. As a developer, I want the effective policy of a run recorded in its events, so that I can see afterwards exactly what the agent was allowed.

### Egress and events

18. As a developer, I want egress denied by default, so that the agent reaches nothing I did not open.
19. As a developer, I want every denied DNS lookup and every denied TCP/TLS connection recorded as an event with destination, time and type, so that I can derive missing allow entries from real runs.
19a. As a security reviewer, I want a lookup of any name outside the allow list to fail and be recorded, including lookups sent directly to external resolvers, so that a hijacked agent cannot exfiltrate data through DNS queries.
19b. As a developer, I want allowed TLS connections recorded as well, so that unused allow entries can be found later.
20. As a developer, I want a command that groups a run's denials by destination with counts, so that the deny-by-default loop (run, review denials, open narrowly, repeat) is quick.
21. As a security reviewer, I want events produced only on the host, so that a hijacked agent cannot forge or suppress them.
22. As a maintainer, I want a contract test that provokes every denial type against the real runtime and checks the resulting event, so that a runtime update that changes log formats fails CI instead of silently blinding us.
23. As a consumer of events, I want every event to carry a schema version, so that downstream tools (the future observability stack and factory) can rely on the format.
24. As a developer, I want one JSONL event file per run, uploaded as a CI artefact with a short job summary, so that I can inspect runs without extra infrastructure.

### Secrets

25. As a developer, I want the agent to authenticate to its model provider with a placeholder, so that the real token never exists inside the box.
26. As a developer, I want each secret bound to exactly the hosts and headers in its policy entry, so that the value is substituted nowhere else.
27. As a developer, I want a placeholder sent to an unbound host to be blocked and recorded as a secret violation, so that exfiltration attempts are visible.
28. As a developer, I want secrets referenced in configuration (`source`), never stored there, and token-shaped values rejected at load time, so that no secret is committed by accident.
29. As a CI user, I want the `env` provider to read the secret from the CLI step's environment and remove it from the CLI's own environment, so that child processes never inherit it.
30. As a local user, I want a `keepassxc` provider that unlocks my database once per run and reads all referenced entries in one pass, so that no secret lives in plain text on my disk.
31. As a security reviewer, I want every event, error message and summary passed through a redactor that knows all loaded secret values, so that no secret appears in output even by accident.
32. As a security reviewer, I want no secret value left anywhere in the runtime's data directory after a run, on every exit path, so that secrets do not persist on disk.
33. As a security reviewer, I want images and mounts checked for agent login state (interactive OAuth credential files), so that no refreshable credential enters the box.

### Workspace and patch

34. As a developer, I want the workspace created as a clean worktree of the base commit, so that untracked files from my checkout (such as `.env`) never reach the box.
35. As a security reviewer, I want the workspace copied into the box instead of mounted, so that the box has no host mount at all and cannot modify anything on the host.
36. As a developer, I want copy-in to stay fast for typical repositories (M0: 150k files / 1.8 GB in about 40 s), so that it does not dominate run time.
37. As a security reviewer, I want patches touching `.git/` or `.github/workflows/`, creating symlinks or exceeding the size limit rejected, so that the box cannot plant hooks, git config, workflow changes or path tricks.
38. As a developer, I want a rejected patch reported with the reason and the offending paths, so that I understand what the agent tried.
39. As a security reviewer, I want patches applied only in a separate clean checkout with git hooks disabled, so that the directory the box saw is never trusted.

### Limits and lifecycle

40. As a developer, I want default limits for CPU, memory, box disk, wall clock, idle time, egress bandwidth, patch size and parallel boxes, so that a hijacked or stuck agent cannot exhaust my quota, runner or disk.
41. As a project owner, I want to raise a limit in my project policy only with a `reason`, so that bigger tasks stay possible and reviewed.
42. As a developer, I want a run that hits the wall-clock or idle limit destroyed with a `limit_reached` event and no patch, so that partial work is never mistaken for a result.
43. As a developer, I want leftovers of earlier runs (boxes, worktrees, secret residue) cleaned up when the CLI starts, so that a crash never leaves state behind.
44. As a developer, I want at most the configured number of boxes running in parallel per host, with further runs waiting, so that the host is not overloaded.

### Hooks

45. As a developer, I want a `pre-start` hook that receives the run as JSON on stdin and can block the start with exit code 2 and a reason on stderr, so that I can add local checks without changing the CLI.
46. As a developer, I want an `on-violation` hook that is notified of denials and secret violations, so that I can forward them (e.g. to Slack).
47. As a security reviewer, I want hooks loaded only from profiles or the base-commit project policy, so that the agent cannot make the host execute its code.
48. As a security reviewer, I want a hook failure or timeout to block the start, so that a broken hook fails closed.

### Images

49. As a maintainer, I want a base image and a Claude Code image built in CI, so that boxes start from known, reproducible contents.
50. As a maintainer, I want agent versions pinned and agent auto-update disabled, so that agent behaviour only changes through reviewed PRs.
51. As a security reviewer, I want images signed keyless with cosign and published with SBOM and provenance, so that anyone can verify where they came from.
52. As a security reviewer, I want the CLI to boot an image only if its digest is pinned and its signature identity is this repository's release workflow on `main`, so that tampered or foreign images never run.
53. As a developer, I want an explicit `--dev-image` mode for local image work that warns loudly, tags every event and is refused in CI, so that iteration is possible without weakening CI.

### Tests and CI

54. As a maintainer, I want L1 tests that run anywhere without KVM, so that most behaviour is verified on every push in seconds.
55. As a maintainer, I want L2 tests with a real VM on GitHub-hosted runners for every PR, so that each security invariant is proven against the real runtime.
56. As a maintainer, I want L2 to fail, never skip, when KVM is missing, so that a green run always means the security tests ran.
57. As a maintainer, I want an L3 end-to-end run in which Claude Code solves a small task in a fixture repository and produces a patch, gated by the protected `e2e` environment, so that the whole path is proven with a real agent without exposing the token to forks.
58. As a maintainer, I want L3 tasks and their expected outcomes stored as data, so that they can grow into factory evals.
59. As a maintainer, I want an architecture test that forbids runtime SDK types outside the runtime adapter, so that switching runtimes stays cheap.
60. As a maintainer, I want an L2 test in which the agent, with full permissions, tries to reach a forbidden host, exfiltrate through DNS, reach host paths and read real secrets from its process environment, so that "the box is the boundary" is demonstrated, not claimed.

### Documentation and the deny-by-default loop

61. As a reader, I want architecture, configuration and limits documented in the repository and updated with every behaviour change, so that the docs describe what the code does.
62. As a reader, I want the security limits stated plainly (malicious valid patches, unlogged non-DNS UDP and ICMP, allowed destinations receiving what they are sent), so that nobody overestimates the protection.
63. As the owner, I want to complete the deny-by-default loop once on a real task, with at least one allow entry added by PR with a `reason` and one documented rejection, so that the workflow is proven, not just the mechanism.

### M0 gate

64. As the owner, I want a KVM spike on a GitHub-hosted runner that boots a default-deny box, shows a blocked request and its runtime log line, checks overlayfs in the guest and measures copy-in for three repository sizes, so that the platform assumptions are confirmed before any other work starts.

## Implementation Decisions

- **Two test seams.** (1) The library entry point `run(RunRequest, &dyn SandboxRuntime) -> RunOutcome` is the main seam: L1 drives it with a scripted fake runtime (log lines, workspace diff, hang, crash), L2 with the real adapter, using the same tests where possible. (2) The `SandboxRuntime` contract, tested only in L2 against the real adapter, pins the runtime behaviour the fake assumes (denial events, placeholder substitution, read-only mount, no residue after destroy). The binary is a thin shell over `run()`, covered by a few L2 smoke tests and by L3.
- **Modules** (deep, small interfaces): policy (load, merge, validate, base-commit read), secrets (providers, placeholders, redactor), image verification, workspace (worktree, mount description), runtime adapter (only place that knows the microsandbox SDK), event pipeline (runtime-log parser, JSONL writer, summary), patch (collect, validate), hooks (spawn, JSON stdin, exit-code protocol, timeout), lifecycle (preflight, limits, parallelism, cleanup).
- **`SandboxRuntime` interface**, shaped by our model: start (image, effective policy, secret bindings, limits), copy workspace in, event stream, exec, collect patch, destroy. No runtime types leak through it.
- **Runtime:** microsandbox Rust SDK pinned exactly to 0.8.4; host runtime version checked at preflight. Runtime started with debug tracing so denials reach `runtime.log`.
- **Policy model:** TOML, schema-validated, unknown keys rejected. Profiles merge with the project policy; the project policy can add (with `reason`) and narrow, never widen a profile's restrictions. Egress rules are hostname-only. The project policy is read from the base commit object, not from any checkout.
- **Secret binding:** each secret has a `source` (provider reference), bound `hosts`, bound `headers`, a `reason`. Substitution happens only in headers; query and body substitution stay disabled. Secret violation action: block and log.
- **Event schema v1:** JSONL, one file per run; every record has `schema_version`, `run_id`, `ts`, `type`. Types: `run_started` (incl. effective policy, versions), `image_verified`, `image_unverified` (`--dev-image`), `image_rejected`, `login_state_found`, `denial` (kind: `dns` or `tcp`; destination), `egress_allowed` (allowed, intercepted TLS connection), `secret_violation`, `hook_result`, `limit_reached`, `patch_rejected`, `run_finished` (status, exit code, duration, denial counts by kind). Every record passes the redactor before writing. Field details: [configuration.md](../configuration.md#events).
  *Revised after implementation:* M0 showed the runtime logs TLS denials as TCP denials (TLS is folded into `tcp`, a refused SNI names the destination) and logs neither non-DNS UDP nor ICMP, so `tls`, `udp` and `icmp` are not denial kinds ([limits](../limits.md)). The image verdict, login-state findings and allowed connections (ADR-0010) became event types of their own; all additions were additive, so the version stays 1 (INV-51).
- **Workspace:** host creates a worktree at the base commit and streams it into the box as a tar archive; the box gets no host mount. M0 showed overlayfs over a read-only virtiofs mount is not usable as-is (writes fail with `Permission denied`); an overlay-based zero-copy workspace is a later optimization.
- **Egress specifics (from M0):** domain rules only, never `allow@dns`; allowed names resolve through domain rules, all others get NXDOMAIN, also when queried at external resolvers. TLS interception is enabled whenever a hostname is allowed (strict mode otherwise fails closed); images must trust the runtime CA (`/.msb/tls/ca.pem`). Some TCP/TLS denial lines carry only the IP; such events name the IP, because microsandbox 0.8.4 exposes no DNS answers to map it to a name.
- **Patch:** `git diff --binary` against the base commit, produced inside the box from its copy of the workspace and treated as untrusted data on the host; validated against path rules (`.git/`, `.github/workflows/`), symlink creation and size limit before it leaves the run.
- **Limits defaults:** 2 vCPU, 4 GB RAM, 5 GB box disk, 10 min setup (box start, image scan, copy-in; added after the PoC by #24), 30 min wall clock, 5 min idle, 10 MB/s egress, 1 MB patch, 2 parallel boxes per host. The 5 GB disk limit covers the workspace copy and the agent's writes.
- **Hooks:** external commands, event JSON on stdin, exit 0 continue, exit 2 block with reason on stderr, any other result or timeout blocks. PoC events: `pre-start` (may block), `on-violation` (notify only).
- **Images:** `microbox-base` (Debian slim, git, runtime CA trust, non-root user) and `microbox-claude` (pinned Claude Code, auto-update off, permissions bypassed, own sandbox off). Built and signed in CI (cosign keyless via GitHub OIDC, SBOM and provenance), pushed to `ghcr.io/pmkdev/`. Verification identity: this repository, release workflow, `main`.
- **Commands (PoC):** `run`, `stop --all`, `events` (filter and group a run's events). All support `--json`, errors included. Exit codes documented ([configuration.md](../configuration.md#exit-codes)) and tested: 0 `success`, 1 `internal_error`, 2 `usage`, 3 `preflight_failed`, 4 `policy_rejected`, 5 `limit_reached`, 6 `patch_rejected`, 7 `agent_failed`, 8 `hook_blocked`, 9 `image_rejected`, 10 `login_state_found`.
  *Revised after implementation:* user story 6 named six outcomes; a non-zero agent exit, a blocking hook, a refused image and found login state each got their own code (7 to 10) so that callers can tell them apart.
- **CI:** L1 on every push; L2 on every PR on GitHub-hosted `ubuntu-latest` with KVM enabled; L3 on `main` and manual dispatch through the `e2e` environment. Actions pinned by commit SHA; minimal `permissions` per job; `id-token: write` and `packages: write` only in the image release job. No `pull_request_target`.

## Testing Decisions

- **Good tests** assert external behaviour at the two seams: what `run()` returns, which events it writes, which patch it produces or rejects, and what the real runtime does. They never assert internal call sequences.
- **Every invariant in SECURITY_INVARIANTS.md has at least one test at the layer it names.** A PR that adds or changes an invariant adds or changes its test.
- **L1 (no KVM):** policy loading, merging and every rejection rule; base-commit-only reading (working-tree edits ignored); secret reference validation and token-shaped value rejection; redactor; runtime-log parser against recorded fixtures; patch validator; hook protocol and fail-closed behaviour; limit handling and cleanup on every exit path via the fake runtime; event schema; architecture test for the adapter rule; KVM and runtime-version preflight logic.
- **L2 (KVM):** the `SandboxRuntime` contract and denial contract test (DNS denial incl. an exfiltration-style name and a query sent to an external resolver; TCP/TLS denial by name and by IP; allowed TLS connection; event asserted for each); proof that non-DNS UDP is blocked, using a UDP echo target, since the runtime does not log it; placeholder visible in guest, substitution only for bound host and header, secret violation recorded; no secret residue after destroy on normal exit, timeout, OOM and CLI crash (revised after implementation: OOM is an accepted, untested limit, see INV-23); read-only workspace; malicious-agent scenario (forbidden host, write to lower dir, `/proc/1/environ`, planted git hook, `.git/config` change, symlink to `/etc`); image signature verification (signed, unsigned, wrong identity); binary smoke tests for exit codes and `--json`.
- **L3:** Claude Code in `microbox-claude` solves a fixture task; assert a non-empty, valid patch and the expected outcome from the task data; denials recorded match the profile.
- **Fixtures** contain obvious dummies only (`dummy-secret-0000`). Recorded runtime-log fixtures come from the M0 spike and L2 runs.
- **Prior art:** none in this repository yet; the fake runtime and the contract test are established in M1/M3 and reused by every later test.

## Out of Scope

- WSL2 support (M5) and cloud runs beyond CI (M6).
- Codex or any agent other than Claude Code; subscription logins without a long-lived header token.
- The broker VM and MCP tools.
- Own egress proxy, per-destination traffic volume, logging of non-DNS UDP and ICMP denials.
- OpenTelemetry export, time-to-first-token, token and cost metrics.
- Docker-in-CI and self-hosted runners.
- `post-exit` and further hook events.
- `microbox policy audit` (unused-entry detection).
- Project-specific images and toolchains beyond the L3 fixture.
- Overlay-based zero-copy workspace (needs uid mapping work on virtiofs, see M0 run 2 on #4).
- Skill upstream-sync automation.

## Further Notes

- **M0 is a gate.** Ticket 1 is the KVM spike, labelled `ready-for-human`; it blocks everything else. If it fails, this spec is revised before any code is written.
- **Order of work:** M0 spike → M1 CLI skeleton with policy, events, fake runtime (L1) → M2 signed images → M3 secrets, real adapter, contract test (L2) → M4 L3, hooks, docs, deny-by-default loop. The PoC is done when L1, L2 and L3 are green on `main`, `docs/limits.md` is current, and the loop has been completed once (user story 63).
- **Factory precursor:** headless operation, `--json`, the versioned event schema, configurable parallelism and data-driven L3 tasks are kept deliberately because a later software factory will drive this CLI.
- **Credentials:** L3 uses `CLAUDE_CODE_OAUTH_TOKEN` from the `e2e` environment only.
