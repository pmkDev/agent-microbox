# Architecture

> Status: target design for the PoC. Nothing is implemented yet; sections are updated as milestones land.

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
5. **Load secrets**: resolve references through providers; register values with the redactor.
6. **Hook `pre-start`**: may block.
7. **Start box**: runtime gets policy (TLS interception on for allowed hostnames), placeholders, limits; no host mounts. The workspace is streamed in as a tar archive.
8. **Run**: the agent works on the task. The CLI turns runtime denials into events; `on-violation` hooks fire.
9. **Stop**: on completion, wall-clock limit, idle limit or kill.
10. **Collect patch**: diff against the base commit, validated.
11. **Destroy**: box, worktree and any secret residue are removed, on every exit path.
12. **Summary**: final event with timings, exit code and denial counts.

Committing, pushing and opening a PR happen **outside** the box, on a trusted path that applies the patch in a separate clean checkout.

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
