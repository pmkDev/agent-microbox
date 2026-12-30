# Security invariants

These rules are **hard standards**. `/code-review` treats a breach as a violation, not a judgement call. Each rule names the test that proves it; a rule without a passing test is not yet delivered.

The trust model behind them: [docs/adr/0001-the-box-is-the-boundary.md](docs/adr/0001-the-box-is-the-boundary.md).

Test layers: **L1** unit (no KVM), **L2** integration (real VM, KVM required), **L3** end-to-end (real agent).

## Boot and runtime

| ID | Invariant | Proven by |
|---|---|---|
| INV-01 | Without `/dev/kvm` the CLI aborts with a clear error. There is no flag, environment variable or config option that starts a box without hardware virtualization. | L1: startup check; L2 job fails (never skips) when KVM is missing |
| INV-02 | The CLI only boots images whose digest is pinned and whose cosign signature identity is this repository's release workflow on `main`. `--dev-image` is the only exception, prints a warning, is tagged in every event, and is refused when `CI` is set. An image from a local image store passes the same checks on every run, offline, and boots from the run's own checked copy ([ADR-0015](docs/adr/0015-image-store.md)). | L1: verification logic, every changed part of a stored image (`image_store`); L2: unsigned and wrongly signed images are refused; on a host without network a stored image boots, and one with a changed layer, without its signature or with the signature of another image is refused (`binary_l2`) |
| INV-03 | The runtime version on the host must equal the pinned microsandbox version; otherwise the CLI aborts. | L1 |
| INV-04 | A toolchain enters a box only from a bundle whose digest is pinned and whose cosign signature identity is the one of INV-02, both checked on the host before the box starts ([ADR-0013](docs/adr/0013-toolchain-bundles.md)). A bundle from an image store passes the same checks offline ([ADR-0015](docs/adr/0015-image-store.md)). A run or project policy names a toolchain and an exact version, never a source; there is no development exception. A company's own bundles need its own build of the CLI ([ADR-0016](docs/adr/0016-own-toolchains-by-own-build.md)). In the box the bundle belongs to root and the agent cannot change it. | L1: `toolchains` (signature, digest, missing version, project policy), `image_store` (a changed or missing stored bundle), `own_toolchains` (no option and no environment variable brings another bundle); L2: a stored bundle works on a host without network (`binary_l2`); the pinned, published bundles (Node, Python, Rust) pass the real cosign and build and test a project offline in one box, a wrong pin, a package the registry does not show without a login and another signature identity are refused (`contract`, module `toolchain_bundle`); a bundle that only lacks the signature is refused by the real cosign; the agent tries to change the bundle and fails; the contract test normalises a hostile archive |
| INV-05 | Prepared packages enter a box only from a folder the caller of the run names, never a policy, and only as a copy of the folder's own regular files and directories, outside the workspace. A symbolic or hard link, a special file or more than `packages_bytes` ends the run before a box starts, also when the folder changes during the copy. Two hard-link risks remain ([docs/limits.md](docs/limits.md#security-limits)). Where change times come from another clock or are not exact, as on network and FUSE file systems, a hard link that exists only for a moment during the copy can bring in the file outside the folder it leads to. And on any file system, a hard link to a file outside whose other name is gone counts as the folder's own file. The run judges and hands over one copy, which nothing on the host can replace. Login state in it ends the run (INV-24); whatever else the packages hold is the caller's responsibility ([docs/configuration.md](docs/configuration.md#prepared-packages)). | L1: `packages` (links, special files, limit, entries swapped, resized and hard-linked for a moment during the copy, a change after it, profile and project policy); L2: a project installs offline, the agent owns its copy and the host folder is unchanged (`contract`, module `packages`); the refusal through the real binary (`binary_l2`) |
| INV-06 | An agent program enters a box only as part of a signed image (INV-02) or from an agent bundle whose address and checksum are compiled into the CLI. No policy, option or environment variable names another ([ADR-0017](docs/adr/0017-agent-bundles.md)). The host compares the bytes it copies in with the checksum on every run. In the box the bundle belongs to root and the agent cannot change it. | L1: `agent_bundle` (a changed archive, one that changes after the check, a change to the run's own copy through `/proc`, a link in its place, a wrong download, project policy), `own_toolchains` (no option and no environment variable; no build of the CLI has a way to make a recipe, which only its own module can, as the compiler checks in the examples of `AgentRecipe`), `guest` (what is written into the box, and as whom); L2 (`contract`, module `agent_bundle`): the maker's bundle starts in `microbox-base`, the agent cannot change it, a changed archive starts no box, a copy that a hook changes starts no agent, and `agent_contract`: a hostile archive still ends up as root's |

## Policy

| ID | Invariant | Proven by |
|---|---|---|
| INV-10 | Egress is default-deny. Only hostname rules are allowed; wildcards, IP and CIDR rules and `all` are rejected at load time. The one exception is a profile's typed host service ([ADR-0012](docs/adr/0012-host-service-entry.md)): one TCP port on the host's loopback, reached as `host.microsandbox.internal:<port>`, verified against its own CA, with a `reason`, never set by a project policy, never a secret host; the host alias is never a hostname rule. | L1: policy loader (`host_service_policy`), `BoxPlan` (`plan`); L2: blocked HTTPS, HTTP and raw TCP probes; non-DNS UDP proven blocked with a UDP echo target; the contract test (`the_host_service_is_one_host_port_verified_against_its_own_ca_without_substitution`) proves the configured port is reachable, another loopback port is denied, a leaf from another CA fails and a placeholder is not substituted there |
| INV-14 | Only allowed names resolve. A blanket DNS allow (`allow@dns`) is rejected at load time; any other name gets NXDOMAIN and a denial event, also when queried at an external resolver. | L1: policy loader; L2: exfiltration-style name and a query to `1.1.1.1:53` both fail and are logged |
| INV-15 | Whenever a hostname is allowed or a host service is open, TLS interception is enabled and the image trusts the runtime CA. | L1: effective policy; L2: allowed HTTPS succeeds, not-allowed HTTPS fails |
| INV-11 | The project policy is read from the reviewed base commit (`origin/main` or the run's base commit), **never** from the working tree the agent can see. | L1: loader ignores working-tree changes and, wherever the run starts, a file that is not at the root of the commit (`base_commit_policy`); L2: agent edits `.microbox.toml`, next run unaffected |
| INV-12 | A project policy can only select profiles, narrow them, or add entries that carry a non-empty `reason`. | L1 |
| INV-13 | Hooks are loaded only from profiles or the base-commit project policy. A hook failure or timeout blocks the start (fail closed). | L1 |
| INV-16 | `microbox claude` applies a project policy only after the user said yes on a terminal to exactly this content of the file, in this repository. The yes is kept in the state directory, never in the repository. Without a terminal, with `--json` or in CI, a missing yes ends the command before any program of the policy starts. `microbox run` applies the policy of the commit that its caller names, without a question. ([ADR-0019](docs/adr/0019-a-yes-before-a-project-policy-applies.md)) | L1: `claude_approval` (first use, change, return to an older file, another clone, deceiving text, one read of the commit), the CLI's `claude` (the binary without a terminal, with `--json` and with `CI`) |

## Secrets

| ID | Invariant | Proven by |
|---|---|---|
| INV-20 | The guest only ever sees placeholders. Real values are substituted on the host, only in the configured header(s), only for the bound host(s). | L2: guest reads its environment and `/proc/1/environ`, finds placeholders only (`contract`); with values from the credential store and the terminal, the agent finds none of them in its environment or in any process environment that it can read (`binary_l2`) |
| INV-21 | Config files hold secret references, never values. Token-shaped strings in config are rejected at load time. | L1 |
| INV-22 | No secret value appears in any log, event, error message or metric. Every event passes the redactor. | L1: redactor; every source without the value in an output, an argument or the environment of a child (`secret_run`, `child_env`, `keyring`, `prompt`, `key`); L2: run with a known dummy secret, grep all outputs |
| INV-23 | No secret value survives a run on disk. Every sandbox is destroyed after the run, including after a limit, a failed agent or OOM. After a CLI crash the box's runtime home (and the value in it) stays until the next run's startup cleanup destroys it (INV-42); the OOM path is not tested at L2. Both are accepted limits ([docs/limits.md](docs/limits.md)). | L2: grep the microsandbox data directory after a normal run, a wall-clock limit, a failed agent, a rejected patch and a killed CLI followed by the next run |
| INV-24 | No interactive login state (e.g. agent OAuth credential files) enters the workspace copy or the copy of the prepared packages, and an image holding it never receives the workspace or runs the agent. Both copies are scanned on the host before any box starts; the image is scanned inside the booted box, as root, before copy-in (accepted limit: the box boots before the image scan, [docs/limits.md](docs/limits.md)). Signed images are also scanned at build time. | L1: scan rules and order (`login_state`, `packages`), a file swapped while the packages are copied; L2: image, workspace and packages scan |

## Workspace and output

| ID | Invariant | Proven by |
|---|---|---|
| INV-30 | The workspace is a clean worktree of the base commit, copied into the box. The box has no host mount, with one accepted exception: the runtime's own control channel `/.msb`, characterised in [ADR-0011](docs/adr/0011-runtime-channel-msb.md). | L1: runtime request carries no mounts; L2: guest sees no virtiofs/host mount but `/.msb`, host worktree unchanged after the run; the contract test (`runtime_channel_contract`) pins every property of `/.msb` that ADR-0011 relies on |
| INV-31 | The only artefact leaving the box is a patch against the base commit. | L2 |
| INV-32 | Patches touching `.git/` or `.github/workflows/`, creating symlinks, or exceeding the size limit are rejected. | L1: patch validator; before a patch gets on a branch, the validator again and then the files it leads to, compared with the base commit (`branch`); L2: agent plants a git hook, edits `.git/config`, creates a symlink to `/etc`; none reaches the host. **Not delivered for `microbox run`:** it accepts a patch that moves, copies or changes a symlink of the base commit without stating its mode ([docs/limits.md](docs/limits.md#security-limits)) |
| INV-33 | A patch is applied only in a separate clean checkout with hooks disabled, never in the directory the box saw. `microbox branch` applies it in a git directory of its own that does not have the repository's config, so no program that the config or the patch names is started ([docs/architecture.md](docs/architecture.md#a-patch-on-a-branch)). | L1: `workspace`; `branch` (checkout, index and current branch unchanged); `branch_programs` (hooks, filters, drivers, signing, transports and others: plain git starts each, `microbox branch` none); L2: the patch of a real box on a branch (`binary_l2`) |

## Limits and lifecycle

| ID | Invariant | Proven by |
|---|---|---|
| INV-40 | Every phase of a run that has a box has a host-side limit: a setup limit (box start, image scan, copy-in), then a wall-clock and an idle limit for the agent. Hitting any of them destroys the box and yields no patch. The runtime's own lifetime limit covers all of them, so the host always ends a run first. | L1: setup, wall-clock and idle limits with a fake runtime, runtime lifetime in the box plan; L2: wall-clock and setup limit, aborted copy-in (contract test) |
| INV-41 | `microbox stop --all` destroys every running box immediately. | L2 |
| INV-42 | On start, the CLI cleans up leftovers of earlier runs (VMs, worktrees, secret residue). | L2 |

## Events

| ID | Invariant | Proven by |
|---|---|---|
| INV-50 | Every denial the runtime reports (DNS, TCP/TLS, secret violation) becomes a structured event on the host. What it blocks without a report is named in [docs/limits.md](docs/limits.md#events-and-logging-limits). Events are produced on the host only; nothing the guest writes is trusted as an event. | L2: contract test provokes each denial type |
| INV-51 | The event schema carries a version field. A breaking change bumps the version. | L1 |

## Process recorder

Only in boxes whose profile opens a host service ([ADR-0014](docs/adr/0014-process-recorder.md)).

| ID | Invariant | Proven by |
|---|---|---|
| INV-60 | The agent's command starts only after the process recorder registered with the host service and records. A run whose recording fails or stops early never succeeds, and a missing record is reported, never hidden. | L1: arguments of the agent command (`guest`), records, losses (`recording`), refusals (`host_service`); L2 (`contract`, module `process_recorder`): exact starts of a nested script, a refused registration, records refused midway, a killed recorder, provoked losses, process chains that try to outlive the recording; L2 (`run_l2`, `binary_l2`): a complete run through `run()` and one through the CLI, with the pinned images |
| INV-61 | The agent cannot stop the recorder, change its rules, read its key or send records itself. It cannot make it report a start or an end that did not happen, or a wrong program file (`exe`) or parent for one that did, or an exit code other than the one the program ended itself with. The arguments (`argv`), what a program does once it runs, and a kill at the very moment it ends are the agent's own ([docs/limits.md](docs/limits.md#process-recorder-limits)). | L1 (`recording`, `procfs`): parents only from reported forks, a process whose main thread has ended or is replaced by another one; L2 (`contract`, module `process_recorder`): each attempt as the agent, with user, mount and pid namespaces, a bind mount over another program, `CLONE_PARENT`; the lock on the rules, as root |

## Not covered (documented limits)

See [docs/limits.md](docs/limits.md): malicious but valid patches (caught only by human PR review), non-DNS UDP, ICMP, and under a policy without a hostname rule most TCP (blocked but not logged by the runtime), and anything an allowed destination does with the requests it legitimately receives.
