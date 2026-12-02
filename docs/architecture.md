# Architecture

> Status: target design for the PoC. Sections are updated as milestones land; see "Implemented so far".

## Goal

Run any coding agent on real tasks with full permissions while guaranteeing, from the host, that it can only reach reviewed destinations, never sees real secrets, cannot touch the host, and hands back nothing but a validated patch.

## Components

```
┌──────────────────────────── host (trusted) ────────────────────────────┐
│                                                                        │
│  microbox CLI (Rust)                                                   │
│   ├─ policy loader     profiles + .microbox.toml from the base commit  │
│   ├─ secret providers  env | keepassxc   → values held in memory only  │
│   ├─ image verifier    digest + cosign identity                        │
│   ├─ workspace         clean worktree of the base commit, copied in    │
│   ├─ hooks             pre-start, on-violation (external commands)     │
│   ├─ event pipeline    runtime.log → JSONL events → redactor → file    │
│   ├─ patch validator   rejects .git/, .github/workflows/, symlinks     │
│   └─ SandboxRuntime ── microsandbox adapter (only place using the SDK) │
│                              │                                         │
│  microsandbox runtime ◄──────┘  egress policy, TLS inspection,         │
│                                 placeholder substitution, runtime.log  │
│        │                                                               │
│  ┌─────┴──────────────── box (microVM, untrusted) ──────────────────┐  │
│  │ agent image (e.g. microbox-claude), agent with full permissions  │  │
│  │ /workspace   copy of the workspace on the VM disk (no host mount)│  │
│  │ env: placeholders only                                           │  │
│  └──────────────────────────────────────────────────────────────────┘  │
└────────────────────────────────────────────────────────────────────────┘
        egress: only allowed hostnames (e.g. api.anthropic.com)
```

## Run lifecycle

1. **Preflight**: check `/dev/kvm`, runtime version, clean up leftovers of earlier runs.
2. **Resolve policy**: load profiles, read `.microbox.toml` from the base commit, merge, validate (default-deny, hostname rules only, `reason` on every entry).
3. **Verify image**: pinned digest, cosign signature identity.
4. **Prepare workspace**: clean worktree of the base commit.
5. **Load secrets**: resolve references through providers (after preflight, so no password is asked on an unfit host); register values with the redactor, which filters every event, error and summary from then on. The runtime receives bindings (placeholder, value, hosts, headers); the guest sees placeholders only.
6. **Hook `pre-start`**: gets the `run_started` record on stdin; exit 2 blocks, any other failure or a timeout blocks too (fail closed, INV-13). Hooks come only from profiles and the base-commit project policy.
7. **Start box**: runtime gets policy (TLS interception on for allowed hostnames), placeholders, limits; no host mounts. The workspace is streamed in as a tar archive.
8. **Run**: the agent works on the task. The CLI turns runtime denials into events; `on-violation` hooks are notified of each denial once the box is destroyed; they cannot block or fail the run. Every hook invocation is a `hook_result` event.
9. **Stop**: on completion, wall-clock limit, idle limit or kill.
10. **Collect patch**: diff against the base commit, validated.
11. **Destroy**: box, worktree and any secret residue are removed, on every exit path.
12. **Summary**: final event with timings, exit code and denial counts.

Committing, pushing and opening a PR happen **outside** the box, on a trusted path that applies the patch in a separate clean checkout.

## Implemented so far

Walking skeleton (ticket 02):

- `crates/microbox` (library): `run(RunRequest, &dyn SandboxRuntime) -> RunOutcome` drives steps 1 (KVM and runtime-version preflight, no cleanup yet), 7 (start), 8 (exec of the task), 11 (destroy, also after a failed exec) and 12 (events). Profile `offline` (no egress) is built in and the default.
- `SandboxRuntime` (in `runtime.rs`, `Sync`): `version`, `start(&BoxSpec)`, `copy_in(&BoxId, &mut dyn Read)` (tar stream of the workspace), `exec(&BoxId, &AgentCommand, &Activity)`, `collect_patch(&BoxId, limit_bytes) -> UntrustedPatch` (reads at most `limit_bytes + 1`), `runtime_log(&BoxId)` (host-side log lines, read after exec and before destroy), `destroy(&BoxId)`. `BoxSpec` carries the effective policy and the limits, and has no field for host mounts.
- Workspace and patch (ticket #8, modules `workspace`, `patch`): `Workspace::create` resolves the base revision (the same `BaseCommit` the project policy is read from; `HEAD` of the current repository without `--base`) to a commit id and adds a detached worktree at `<worktrees_dir>/<run_id>` (git CLI, hooks and fsmonitor disabled, `GIT_DIR`-style variables ignored). `archive()` streams it as a ustar/pax tar without `.git`, owner `0:0`, mtime 0. The worktree is removed after every run (also when the box fails to start; drop is the fallback). `validate_patch` is a strict parser for `git diff --binary` output that rejects anything it does not fully account for, so `git apply` never sees an unchecked section. `apply_in_clean_checkout` is the trusted apply path (INV-33).
- Login state and crash leftovers (ticket #15, modules `login_state`, `owner_lock`): the workspace copy is scanned on the host before any box starts, the image by `SandboxRuntime::login_state` right after start, before copy-in (INV-24, exit 10 `login_state_found`). Per-run host state is owned through lock files created and locked before the state (`OwnerLock`): `<worktrees_dir>/<run_id>.lock` for a worktree, `<microsandbox home>/mb/<id>.lock` for a box runtime home. `cleanup_leftovers` destroys recorded boxes nobody holds and the boxes `SandboxRuntime::leftovers` reports; the run then removes abandoned worktrees, so a killed CLI leaves nothing behind past the next run (INV-23, INV-42).
- `run()` order after preflight: destroy leftovers, wait for a parallel slot, workspace, start, copy-in, exec under the wall-clock and idle limits, collect patch (only after the agent exited 0, never after a limit), runtime log, destroy, remove workspace, validate patch against the effective `patch_bytes` limit. A rejected patch yields a `patch_rejected` event and exit 6; a valid non-empty patch is written to `<events_dir>/<run_id>.patch`; an empty diff is a successful empty result. The guest side (unpacking into `/workspace`, keeping the baseline, producing the diff) belongs to the microsandbox adapter (see below).
- Event file: created before preflight; a run that cannot record events starts no box.
- Policy (ticket 03, module `policy`): step 2 runs right after the event file is created and before preflight. Profiles `offline` and `llm-anthropic` are TOML files in `profiles/`, compiled into the binary; the project policy is read with git plumbing (`rev-parse`, `ls-tree`, `cat-file`) from the base commit object only. A rejected policy ends the run with `policy_rejected` (exit 4) and starts no box.
- Egress events: `RuntimeLogParser` (in `events/runtime_log.rs`) turns the runtime-log lines of microsandbox 0.8.4 into `denial` and `egress_allowed` events after the agent ran; a runtime log that cannot be read makes the run an `internal_error`. `microbox events` reads an event file back (`events/report.rs`).
- `crates/microbox-cli` (binary `microbox`): argument parsing, `--json` summary, exit codes. It runs `run()` and `stop --all` with the microsandbox adapter.

Image verification (ticket 10, #13), module `image`:

- Step 3 runs after preflight and before leftovers are cleaned up: `ImageRequest` resolves a pinned name to its `<repository>@sha256:<digest>` from `images/image-digests.json` (compiled in) and asks an `ImageVerifier` to check the signature identity (`SIGNATURE_IDENTITY`: `images.yml` on `main`, GitHub OIDC issuer). The production `CosignVerifier` runs `cosign verify` without a shell, with fixed arguments and a timeout, and fails closed; L1 tests use fakes and a stand-in `cosign` replaying `tests/fixtures/cosign/`. `BoxSpec.image` (`BootImage::Verified` or `BootImage::Dev`) tells the runtime exactly which digest to boot. A refused image is `image_rejected` (exit 9) and starts no box.
- `--dev-image` boots unverified, tags every event with `dev_image: true`, and is refused before anything else when `CI` is set.

Limits and lifecycle (ticket 06), module `lifecycle`:

- `Limits` (spec defaults) travels in `BoxSpec`. `exec` runs on a scoped thread and reports activity through `Activity`; the host watches wall clock and idle time and, when either runs out, reads the runtime log, destroys the box and records `limit_reached` (exit 5).
- A host-side state directory tracks every started box (`boxes/<run_id>.box`, exclusively file-locked by its live run) and parallel slots (`slots/<n>.lock`). The kernel drops the locks when a process dies, so an unlocked record is a leftover: the next run destroys it before starting its own box (step 1). `stop --all` destroys every recorded box.
- `RunningBox` is a drop guard: every exit path after start, a panic included, destroys the box and removes its record; a box that cannot be destroyed stays recorded for the next startup.
- Known gaps: a CLI killed between `start` and writing the record leaves an untracked box (closed once the adapter can list boxes); an adapter whose `exec` does not return after `destroy` blocks the run.

microsandbox adapter (ticket 11), crate `crates/microbox-microsandbox`:

- `MicrosandboxRuntime` implements `SandboxRuntime` with the microsandbox Rust SDK, pinned `=0.8.4`, features `local` and `net` only (no cloud backend, no keyring, no runtime download at build time). Only `src/sdk.rs` uses SDK types; `tests/architecture.rs` fails if they appear anywhere else or another crate depends on the SDK (ADR-0002). The SDK is async; the adapter owns a small tokio runtime and blocks on it, so `exec` and `destroy` can run on different threads.
- Every operation goes through the SDK; the adapter starts no process itself. `version` reads the version embedded in the installed `msb` binary without running it. `start` translates the `BoxSpec` into a `BoxPlan` (plain data, L1-tested): egress default deny plus one exact domain allow rule per allowed hostname (DNS for other names is denied, INV-14), TLS interception whenever a hostname is allowed or a secret is bound (INV-15), each secret with its placeholder, value, bound hosts and header fields, vCPUs, memory, root disk, egress bandwidth, and a runtime-side lifetime of wall clock + 60 s as a backstop. The box is `ephemeral` (its runtime state goes away with it) and its runtime logs at `debug`, so denials reach `runtime.log`. Box ids are sandbox names `microbox-<16 hex>`; any other id is refused, so a state-directory record cannot point the adapter elsewhere.
- Guest side: `copy_in` streams the tar archive into a root-only `/var/lib/microbox/base.tar` (the baseline) and unpacks it into `/workspace`, owned by `agent`. `exec` runs `/usr/local/bin/microbox-entrypoint /bin/sh -c <task>` in `/workspace` with the placeholder environment; output only counts as activity and is not kept; it returns when the box is destroyed. `collect_patch` runs as root: it rebuilds the baseline in a git directory outside the workspace (`GIT_CONFIG_NOSYSTEM`, hooks off), stages the workspace and prints `git diff --cached --binary --no-ext-diff --no-textconv` against it, reading at most `limit + 1` bytes. The agent's own `.git` plays no part.
- Each box has its own runtime home `<microsandbox home>/mb/<id>` (own catalog database, sandbox directory, logs and TLS CA; shared image cache, the installed runtime binaries), because the runtime persists secret values in its catalog; `destroy` removes the whole home (INV-23). `runtime_log` reads `<box home>/sandboxes/<name>/logs/runtime.log`; `secret_violations` parses its `WARN … secrets::handler: secret violation` lines for the box's own secret name and placeholder. `destroy` force-stops and removes the sandbox through the SDK, then removes the box home; a box whose home no longer exists counts as destroyed.
- `tests/contract.rs` (L2, feature `l2`, workflow `l2.yml`) drives the adapter against the real runtime with a plain alpine image pinned by digest and asserts each denial event, the allowed intercepted HTTPS request, blocked non-DNS UDP, the secret violation, placeholder-only guest environment (also `/proc/1/environ` and every process, read as root), substitution only for the bound host and header (against a test-owned HTTPS echo endpoint on the host, reached through the test-only `MicrosandboxRuntime::with_host_upstream`), the image login state scan against planted files, no host mount, an unchanged host worktree and no secret residue after destroy. `tests/run_l2.rs` (job `run-l2`) runs `run()` with the adapter and the pinned, signed images, verified with the real `CosignVerifier`, including a killed CLI whose box home and worktree the next run removes.

## Trust model

See [ADR-0001](adr/0001-the-box-is-the-boundary.md) and [SECURITY_INVARIANTS.md](../SECURITY_INVARIANTS.md).

| Component | Trust |
|---|---|
| Agent, model output, everything in the box | none |
| Content the agent reads (code, issues, web, registries) | none |
| Agent images | only when signed and pinned |
| Profiles and project policy | only as reviewed on `main` / the base commit |
| CLI and runtime on the host | trusted computing base |
| Model provider | an egress destination; its credential is a placeholder |
| Local developer machine | same policies as CI, no relaxed mode |

## Images

`microbox-base` → `microbox-claude` (PoC) → `microbox-codex` (later) → project images (later). Built, signed and published by CI to `ghcr.io/pmkdev/`. See [ADR-0008](adr/0008-signed-layered-images.md).

Box start contract: images start as root; `/usr/local/bin/microbox-entrypoint` adds the runtime CA (`/.msb/tls/ca.pem`, present only with TLS interception) to the system trust store and drops to the unprivileged user `agent` before running the command. The CLI runs every command in the box through this entrypoint. Details, checks and the signature identity: [images/README.md](../images/README.md).

## Tests

| Layer | Needs | Runs |
|---|---|---|
| L1 unit | nothing | every push, anywhere |
| L2 integration | KVM, microsandbox 0.8.4 | every PR and `main` (`.github/workflows/l2.yml`), GitHub-hosted `ubuntu-latest`; fails without KVM. `cargo test -p microbox-microsandbox --features l2` |
| L3 end-to-end | KVM + model credential | `main` and manual dispatch, behind a protected environment (`.github/workflows/l3.yml`, environment `e2e`). Claude Code in `microbox-claude` solves the tasks stored as data in `tests/l3/tasks/` on fixture repositories in `tests/l3/fixtures/`; the patch is applied in a clean checkout and the task's checks run there, in a separate job on a fresh runner that never had the token (agent code must never share a runner with it). `cargo test -p microbox-cli --features l3 --test l3`, then `--test l3_checks`; the L1 test `l3_tasks` proves every task against a known-good patch |

## Milestones

M0 KVM spike → M1 CLI skeleton (L1) → M2 signed images → M3 secrets and integration (L2, contract test) → M4 end-to-end, hooks, docs (PoC done) → M5 WSL2 → M6 cloud runs via GitHub Actions.
