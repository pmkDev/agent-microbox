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
│  │ /work/repo   copy of the workspace on the VM disk (no host mount)│  │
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
- `run()` order after preflight: destroy leftovers, wait for a parallel slot, workspace, start, copy-in, exec under the wall-clock and idle limits, collect patch (only after the agent exited 0, never after a limit), runtime log, destroy, remove workspace, validate patch against the effective `patch_bytes` limit. A rejected patch yields a `patch_rejected` event and exit 6; a valid non-empty patch is written to `<events_dir>/<run_id>.patch`; an empty diff is a successful empty result. The guest side (unpacking into `/work/repo`, recording a baseline commit, producing the diff) belongs to the microsandbox adapter (ticket 11).
- Event file: created before preflight; a run that cannot record events starts no box.
- Policy (ticket 03, module `policy`): step 2 runs right after the event file is created and before preflight. Profiles `offline` and `llm-anthropic` are TOML files in `profiles/`, compiled into the binary; the project policy is read with git plumbing (`rev-parse`, `ls-tree`, `cat-file`) from the base commit object only. A rejected policy ends the run with `policy_rejected` (exit 4) and starts no box.
- Egress events: `RuntimeLogParser` (in `events/runtime_log.rs`) turns the runtime-log lines of microsandbox 0.8.4 into `denial` and `egress_allowed` events after the agent ran; a runtime log that cannot be read makes the run an `internal_error`. `microbox events` reads an event file back (`events/report.rs`).
- `crates/microbox-cli` (binary `microbox`): argument parsing, `--json` summary, exit codes. It has no runtime adapter yet, so every run stops at preflight (exit 3) until the microsandbox adapter lands (ticket 11).

Image verification (ticket 10, #13), module `image`:

- Step 3 runs after preflight and before leftovers are cleaned up: `ImageRequest` resolves a pinned name to its `<repository>@sha256:<digest>` from `images/image-digests.json` (compiled in) and asks an `ImageVerifier` to check the signature identity (`SIGNATURE_IDENTITY`: `images.yml` on `main`, GitHub OIDC issuer). The production `CosignVerifier` runs `cosign verify` without a shell, with fixed arguments and a timeout, and fails closed; L1 tests use fakes and a stand-in `cosign` replaying `tests/fixtures/cosign/`. `BoxSpec.image` (`BootImage::Verified` or `BootImage::Dev`) tells the runtime exactly which digest to boot. A refused image is `image_rejected` (exit 9) and starts no box.
- `--dev-image` boots unverified, tags every event with `dev_image: true`, and is refused before anything else when `CI` is set.

Limits and lifecycle (ticket 06), module `lifecycle`:

- `Limits` (spec defaults) travels in `BoxSpec`. `exec` runs on a scoped thread and reports activity through `Activity`; the host watches wall clock and idle time and, when either runs out, reads the runtime log, destroys the box and records `limit_reached` (exit 5).
- A host-side state directory tracks every started box (`boxes/<run_id>.box`, exclusively file-locked by its live run) and parallel slots (`slots/<n>.lock`). The kernel drops the locks when a process dies, so an unlocked record is a leftover: the next run destroys it before starting its own box (step 1). `stop --all` destroys every recorded box.
- `RunningBox` is a drop guard: every exit path after start, a panic included, destroys the box and removes its record; a box that cannot be destroyed stays recorded for the next startup.
- Known gaps: a CLI killed between `start` and writing the record leaves an untracked box (closed once the adapter can list boxes); an adapter whose `exec` does not return after `destroy` blocks the run.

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
| L2 integration | KVM | every PR, GitHub-hosted `ubuntu-latest`; fails without KVM |
| L3 end-to-end | KVM + model credential | `main` and manual dispatch, behind a protected environment |

## Milestones

M0 KVM spike → M1 CLI skeleton (L1) → M2 signed images → M3 secrets and integration (L2, contract test) → M4 end-to-end, hooks, docs (PoC done) → M5 WSL2 → M6 cloud runs via GitHub Actions.
