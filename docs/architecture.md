# Architecture

> Status: describes the proof of concept (PoC) as implemented on `main`. Settings, exit codes, event fields and limits are in [configuration.md](configuration.md) and [limits.md](limits.md); this page does not repeat them. Items marked "after the PoC" are not implemented.

## Goal

Run any coding agent on real tasks with full permissions while guaranteeing, from the host, that it can only reach reviewed destinations, never sees real secrets, cannot touch the host, and hands back nothing but a validated patch.

## Components

```
┌──────────────────────────── host (trusted) ────────────────────────────┐
│                                                                        │
│  microbox CLI          run, claude, demo, fetch, stop, events, branch, │
│   │                    key, update, setup                              │
│   ├─ policy loader     profiles + .microbox.toml from the base commit  │
│   ├─ approval          the user's yes to that file, for microbox claude│
│   ├─ secret providers  env, keepassxc, keyring, prompt → memory only   │
│   ├─ image verifier    pinned digest + cosign identity                 │
│   ├─ toolchains        pinned, signed bundles, fetched and checked     │
│   ├─ agent bundle      the maker's program, compared with a pinned sum │
│   ├─ image store       signed images and bundles for runs offline      │
│   ├─ packages          the caller's folder, own files only, copied in  │
│   ├─ workspace         clean worktree of the base commit, copied in    │
│   ├─ login-state scan  workspace, packages (host), image (in the box)  │
│   ├─ hooks             pre-start, on-violation (external commands)     │
│   ├─ lifecycle         state dir, slots, limits, leftover cleanup      │
│   ├─ event pipeline    runtime.log → JSONL events → redactor → file    │
│   ├─ patch validator   rejects .git/, .github/workflows/, symlinks, …  │
│   ├─ branch            a run's patch as a commit, no foreign programs  │
│   ├─ update            the newest release's install.sh, once verified  │
│   ├─ setup             looks at the machine; changes it after a yes    │
│   └─ SandboxRuntime ── microsandbox adapter (only place using the SDK) │
│                              │                                         │
│  microsandbox runtime ◄──────┘  egress policy, TLS interception,       │
│                                 placeholder substitution, runtime.log  │
│        │                                                               │
│  ┌─────┴──────────────── box (microVM, untrusted) ──────────────────┐  │
│  │ agent image (e.g. microbox-claude), agent with full permissions  │  │
│  │ /workspace   copy of the workspace on the VM disk (no host mount)│  │
│  │ /opt/microbox/toolchains   copies of the bundles, root's         │  │
│  │ /opt/microbox/agents       copy of the agent bundle, root's      │  │
│  │ /opt/microbox/packages     copy of prepared packages, the agent's│  │
│  │ env: placeholders only                                           │  │
│  │ with a host service: process recorder (root), the agent's parent │  │
│  └──────────────────────────────────────────────────────────────────┘  │
└────────────────────────────────────────────────────────────────────────┘
        egress: only allowed hostnames (e.g. api.anthropic.com)
```

The one host share the box has is the runtime's own control channel `/.msb` (TLS CA, heartbeat); it is not a workspace or user path. See [ADR-0011](adr/0011-runtime-channel-msb.md) and [limits.md](limits.md).

Besides allowed hostnames, a profile may open one host service: one TCP port on the host's loopback, reached as `host.microsandbox.internal:<port>` and verified against its own CA, for example a forwarder container in the same Kubernetes pod. A project policy cannot open it and no secret is bound to it. See [ADR-0012](adr/0012-host-service-entry.md) and [configuration.md](configuration.md#host-service).

A box with a host service also has a process recorder: it reports every program started in the box to that service. See [Process recorder](#process-recorder).

### Crates

| Crate | Role |
|---|---|
| `crates/microbox` | Library. Main seam: `run(RunRequest, &dyn SandboxRuntime) -> RunOutcome`. Everything on the host: `policy`, `secrets`, `image`, `toolchain`, `agent`, `packages`, `private_copies`, `tar`, `workspace`, `patch`, `branch`, `claude` (the short form, `claude()`, which calls `run()`), `screen` (messages, and untrusted text made safe for a terminal), `demo`, `clean_checkout`, `hooks`, `events`, `lifecycle`, `limits`, `login_state`, `owner_lock`, `preflight`, `curl`, `update`, `setup`, and the `SandboxRuntime` interface (`runtime.rs`). No runtime types. |
| `crates/microbox-microsandbox` | The microsandbox adapter, `MicrosandboxRuntime: SandboxRuntime`. Only `src/sdk.rs` uses SDK types; `plan.rs` (`BoxPlan`), `retry.rs` (when a box start is tried again), `guest.rs` (fixed commands, box names and paths) and `secret_log.rs` are plain data and L1-tested. |
| `crates/microbox-cli` | The `microbox` binary: argument parsing (standard library only), `--json` output, exit codes. A thin shell over `run()`, `claude()`, `stop_all()`, `create_branch()`, `demo()`, `setup()`, `EventsReport`, `Updater` and, for `microbox key`, `Keyring` and `Terminal`, wired to the adapter. |
| `images/base/recorder` | The process recorder, `microbox-recorder`: not part of the CLI but of `microbox-base`, built with the image. `recording.rs` turns audit records into protocol records, `service.rs` sends them (both L1-tested), `kernel.rs` holds the audit socket and rules, `agent.rs` the agent's control group, `supervisor.rs` runs the agent's command. |

### `SandboxRuntime`

Synchronous, `Sync` (the host watches limits while `exec` runs on another thread and destroys the box from there). `BoxSpec` carries the verified image (`BootImage`), the effective policy, the secret bindings and the limits; it has no field for host mounts.

| Method | Purpose |
|---|---|
| `version()` | Version of the installed runtime, compared with the pinned one in preflight. |
| `start(&BoxSpec)` | Boots the box, returns a `BoxId`. |
| `login_state(&BoxId)` | Agent login state in the image, found as root right after start. |
| `copy_in(&BoxId, CopyIn, &mut dyn Read)` | Streams a tar archive into the box: a toolchain bundle, an agent bundle, prepared packages or the workspace. The only way host files reach a box. |
| `exec(&BoxId, &AgentCommand, &Activity)` | Runs the task, reports signs of life through `Activity`, returns when the agent exits or the box is destroyed. |
| `collect_patch(&BoxId, limit_bytes)` | Untrusted patch bytes, at most `limit_bytes + 1` read. |
| `runtime_log(&BoxId)` | Host-side runtime log lines (read before destroy). |
| `secret_violations(&BoxId)` | Placeholders the runtime blocked (default: none). |
| `leftovers()` | Boxes the runtime holds state for that no live process owns. |
| `destroy(&BoxId)` | Destroys the box and its host-side state; idempotent. |

## Run lifecycle

`microbox run` calls `run()`. Each step names the status it ends the run with if it fails; numbers are the exit codes of [configuration.md](configuration.md#exit-codes). The run writes events throughout (see "Events").

1. **Event file**: `<events_dir>/<run_id>.jsonl` is created first, never overwritten. A run that cannot record events starts no box (`internal_error`, 1). The run id is `YYYYMMDDTHHMMSSZ-<16 hex>`.
2. **Dev-image gate**: `--dev-image` with the `CI` variable set is refused before anything else (`image_rejected`, 9). Any other `--dev-image` run tags every event with `dev_image: true`.
3. **Resolve policy**: the selected profiles (`offline`, `llm-anthropic`, `llm-anthropic-key` and `amp-forwarder`, compiled into the binary from `profiles/`) are merged with the project policy. With `--base <rev>` the project policy is read from that commit object with git plumbing (`rev-parse`, `ls-tree`, `cat-file`), never from a working tree or the index; without `--base` no project policy applies. Validation is default-deny, hostname rules only, a `reason` on every entry, no token-shaped strings (`policy_rejected`, 4; no `run_started` is written then). The run records `run_started` with the effective policy, then looks up each toolchain it names in the pinned bundles: a version that is not there ends the run and lists the available ones (`toolchain_rejected`, 11).
4. **Preflight**: `/dev/kvm` must exist and open read-write, and `SandboxRuntime::version()` must equal the pinned version `0.8.7` exactly. `SandboxRuntime::check_host()` adds what else the runtime needs: a home directory whose path is short enough for its sockets. Otherwise the run ends (`preflight_failed`, 3). No flag, variable or option skips it (INV-01, INV-03, [ADR-0007](adr/0007-no-kvm-no-box.md)).
5. **Load secrets**: each secret reference of the effective policy goes through its provider (`env`, `keepassxc`, `keyring` or `prompt`, or the host's `--secret-source` override), after preflight so no password is asked on an unfit host; the question on the terminal comes last. Each value gets a fresh per-run placeholder. A failure ends the run as `policy_rejected` (4). From here, every event, hook input, error message and the returned outcome pass the redactor, which knows every loaded value (INV-22).
6. **Clean up leftovers, verify the image**: boxes recorded in the state directory whose run no longer holds them, and boxes the runtime reports through `SandboxRuntime::leftovers()`, are destroyed before this run starts its own box. A leftover that cannot be destroyed ends the run (`internal_error`, 1). What a killed run fetched is removed too. Details in "Host state and cleanup". Then the image name (default `microbox-claude`) is looked up in the digests pinned in `images/image-digests.json` (compiled in), and `cosign verify` checks the signature identity (`SIGNATURE_IDENTITY`: `images.yml` on `main`, GitHub OIDC issuer) for exactly that digest. With `--store` ([ADR-0015](adr/0015-image-store.md)) cosign checks the copy in the image store, with the Sigstore keys compiled into the binary and without network; then the host compares the manifest, the config and every layer with the pinned digest while it writes them into an archive without a name in the state directory, and the box boots from that archive. The verdict is an `image_verified`, `image_unverified` (`--dev-image`) or `image_rejected` event (`image_rejected`, 9).
7. **Copy the packages, fetch the toolchains and the agent bundle**: the folder of [prepared packages](configuration.md#prepared-packages), if the caller names one, is copied into a tar archive in the state directory (INV-05). Every directory and file is opened relative to the directory it was found in and never through a link, and its kind, links and size are checked on the open file, so an entry swapped meanwhile is refused or copied as it was. After a file was read, its name must still lead to it, with a link count of 1 and an unchanged change time; so a hard link that was there only for a moment is refused too ([what remains](limits.md#security-limits)). The archive has no name from the start: nothing can replace it later and a killed run leaves none behind. A refusal is a `packages_rejected` event (12). The content is scanned for agent login state (INV-24) as it is written into the archive, so what was scanned is what reaches the box; paths are judged with the folder's own resolved path in front; a finding ends the run once the copy is complete (`login_state_found`, 10). Then each toolchain bundle of this run is checked like the image ([ADR-0013](adr/0013-toolchain-bundles.md)): `cosign verify` with the same identity, `cosign save` into `<state_dir>/toolchains/<run_id>`, and the host's own comparison of manifest and layer with the pinned digest; with `--store`, a copy from the image store replaces the download. The directory is removed at once; the run keeps the checked archive as an open file. The verdict is a `toolchain_verified` or `toolchain_rejected` event (11). Last comes the agent bundle, if the caller chose one ([ADR-0017](adr/0017-agent-bundles.md)): `curl` downloads the maker's archive into `<state_dir>/agents/<run_id>` when the host does not have it, the run copies it into a file without a name, compares the bytes it copied with the checksum in the recipe, and only then the download gets its name in `<state_dir>/agents`. A later run copies and compares the kept archive in the same way. The verdict is an `agent_bundle_verified` or `agent_bundle_rejected` event (13).
8. **Wait for a slot**: at most `parallel_boxes` (default 2) boxes run on a host; further runs wait for a free `slots/<n>.lock`. Worktrees of dead runs are removed.
9. **Workspace**: the base revision is resolved to a commit id and a detached worktree is added at `<tmp>/microbox-worktrees-<uid>/<run_id>` (git CLI, hooks and fsmonitor disabled, `GIT_DIR`-style variables ignored; the revision is `--base`, default `HEAD` of the current repository). Only tracked files of the commit exist there: never untracked or uncommitted files of the developer's checkout (INV-30). The worktree is guarded by `<run_id>.lock` for as long as it exists. Runs on one repository take turns with `git worktree` (see "Host state and cleanup"); the files are checked out outside that turn. A `workspace_created` event records repository and commit.
10. **Login-state scan of the workspace**: the worktree is scanned on the host for agent login state (INV-24), its paths judged as if below the repository's own directory, and for a linked worktree as if below that worktree too. A finding ends the run before any box exists (`login_state_found`, 10).
11. **Hook `pre-start`**: each hook gets the `run_started` record on stdin. Exit 2 blocks; any other failure or a timeout blocks too (fail closed, INV-13). Hooks come only from profiles and the base-commit project policy. `hook_blocked`, 8; no box was started.
12. **Start box**: the setup limit starts (default 10 min; it covers steps 12 to 14, never the agent's wall clock). `start(&BoxSpec)` with the verified image, egress policy (TLS interception on for allowed hostnames), secret bindings and limits; no host mounts. The run records the box in the state directory (`boxes/<run_id>.box`, locked) and guards it so that every later exit path destroys it. A start that returns after the setup limit ran out is destroyed at once (`limit_reached`, 5).
13. **Login-state scan of the image**: `login_state()` scans the booted box as root. A finding ends the run before anything is copied in and before the agent runs; the box is destroyed (`login_state_found`, 10).
14. **Copy-in**: each verified toolchain bundle is streamed into its own directory below `/opt/microbox/toolchains` (`toolchain_copied` event with size and duration), then the agent bundle below `/opt/microbox/agents`, with its command and its settings (`agent_bundle_copied`; the host compares every piece of its copy again before it hands it on, and one that was changed since step 7 ends the run as `agent_bundle_rejected`, 13), then the archive of the prepared packages into `/opt/microbox/packages` (`packages_copied`). Then the workspace is streamed in as a tar archive (ADR-0009). Steps 13 and 14 run under the setup limit: when it runs out, the run reads the runtime log, destroys the box (which makes the step return) and records `limit_reached` with `limit: "setup"` (5, no patch).
15. **Run the agent**: `exec` runs the task with the placeholder environment. The host supervises it: when the wall-clock or idle limit runs out, the run reads the runtime log, destroys the box and records `limit_reached` (5, no patch); `microbox stop --all` ends the run as `internal_error` (1). A non-zero agent exit ends it as `agent_failed` (7).
16. **Collect patch**: only after the agent exited 0, never after a limit. The adapter produces `git diff --binary` inside the box against the copy-in baseline and returns at most `patch_bytes + 1` bytes of untrusted data.
17. **Record egress events**: the runtime log (and the secret violations) are turned into `denial`, `egress_allowed` and `secret_violation` events (INV-50). A log that cannot be read ends the run as `internal_error` (1).
18. **Destroy**: the box and its host-side state are destroyed on every exit path after start, a panic included; a box that cannot be destroyed ends the run as `internal_error` (1) and stays recorded for the next startup.
19. **Hooks `on-violation`**: each hook is notified of each `denial` and `secret_violation` record, after the box is gone so it never delays teardown. These hooks cannot block or fail the run; every invocation is a `hook_result` event.
20. **Remove the workspace**: the worktree is removed and unregistered, then the slot is released. A worktree that cannot be removed ends the run as `internal_error` (INV-42).
21. **Validate and write the patch**: `validate_patch` checks the bytes against the effective `patch_bytes` limit and the patch rules ([configuration.md](configuration.md#patch-rules)): `patch_rejected` event and exit 6 on a violation, nothing kept. A valid non-empty patch is written to `<events_dir>/<run_id>.patch`; an empty diff is a successful empty result.
22. **Summary**: `run_finished` carries status, exit code, error, duration and denial counts. `--json` prints the same facts as one line on stdout.

Committing, pushing and opening a PR happen **outside** the box, on a trusted path that applies the patch in a separate clean checkout (INV-33). `microbox branch` commits it to a new branch; pushing is up to the user. The library also provides `apply_in_clean_checkout` (new worktree of the base commit, `git apply --index`, hooks disabled), which the L3 tests use because they need the files. It checks files out with the repository's config, filters included.

## The short form

[`microbox claude`](configuration.md#microbox-claude) calls `claude()`. It makes the choices, calls the same `run()` as `microbox run`, and shows the result:

```
claude
  HEAD ─► commit id    once; everything below uses this commit
  ClaudeKey            which key is there? it decides the profile
  PolicyReview         .microbox.toml of the commit: a yes to these bytes? else show and ask (ADR-0019)
  run()                with the approved policy, the agent bundle and an idle limit above the wall clock
    WatchedRuntime     the real runtime; what the run asks of it says how far it is
    WatchedFetcher     the real download; the size of its file is the progress
  review               changed files, the diff if wanted, create_branch() after a yes
```

- **`run()` does not know about it.** The progress comes from wrapping its two partners, so there is no second way to run a box.
- **Everything shown is the host's:** its clock, the stage of the run and the refusals in the runtime's log, read every few seconds while the agent works. The agent's output is counted as activity and dropped, as in every run.
- **Untrusted text** (names of files and hosts, the diff, the policy file, errors that quote them) goes through `screen`, as in every command. So does what `install.sh` says during an update. It shows control characters and characters that turn or hide text as codes. Only the first line of a message starts with `microbox: `. Every further one stands behind the mark `  | `. So a file name with a line break cannot pass for a message of `microbox`. On a terminal that also goes for a line that is too long for it. In a pipe or a file nothing is broken: where a pager or a terminal breaks such a line later, no mark stands there.
- **The task** is the last argument of the agent's command line, from `argv` to `argv`. No shell reads it, neither on the host nor in the box.

## A patch on a branch

[`microbox branch`](configuration.md#microbox-branch) calls `create_branch()`. The run may be long ago, so nothing is taken for granted: the repository, its config and the patch file are all untrusted.

```
create_branch
  Record::read         the run's events: succeeded? which repository, base commit, patch limit?
  validate_patch       the patch rules again (INV-32)
  CleanCheckout        a git directory of its own, <tmp>/microbox-worktrees-<uid>/<id>
    config             written by git init, without template, user or system config; plus the
                       repository's core.sharedRepository, if it is one of the known values
    objects ─► link    to the repository's objects
    refs    ─► link    to the repository's references (refs and packed-refs, or reftable)
    read-tree, apply --cached
    diff-index         no symlink or submodule added or changed? (INV-32)
    write-tree, commit-tree
    update-ref         refs/heads/microbox/<run-id>, only if it does not exist
```

- **Why its own git directory:** git starts programs that a repository's config names, and there are more with each version. Since git 2.54, for example, the config itself can hold hooks (`hook.<name>.command`), which `core.hooksPath` does not switch off. So no list of dangerous keys decides here: git does not see the repository's config at all. A `.gitattributes` in the patch can name a filter or driver, but nothing says which program that is. An object that is missing in a partial clone is an error and starts no download.
- **Why no files:** the patch is applied to an index. No file is converted by a filter, no path from the patch reaches the file system, and names that differ only in case cannot collide.
- **In the repository itself** git runs with its config for four questions only: where the git directory is, how references are stored, who shares the repository, and who the user is (`rev-parse`, `git config`, `git var`). None of them starts a program.
- **The reference** is written by git, with its own lock and against the zero id, so an existing branch is never moved, also not when two commands race. The `reference-transaction` hook is not seen.
- **In a shared repository** (`core.sharedRepository`) new objects, references and their directories get the modes that plain git gives them, so the others can go on working. A value that it does not know is an error (1).
- `core.protectHFS` and `core.protectNTFS` are on, so a name that macOS or Windows reads as `.git` does not get on the branch.
- **Why the result is checked too:** a patch need not state the mode of a file that the base commit has. Git's patch for a moved symlink does not say that it is one.
- An attempt that fails once the patch is applied leaves objects that nothing refers to; `git gc` removes them.

## The demo

[`microbox demo`](configuration.md#microbox-demo) calls `demo()`, and so does [`microbox setup`](#the-setup). It is `run()` with a request of its own, and a judgement of what the run left:

```
demo()
  <state_dir>/demo/<id>     locked; an invented git repository with its .microbox.toml
  run()                     microbox-base, the script src/demo/attack.sh as the task,
  │                         a made-up key from a HostEnv that the demo builds itself
  ├─ events (host)      ──► the only thing that can count an attempt as stopped
  └─ patch (from box)   ──► can only fail the demo: the key in it, "got through",
                            no placeholder or decoy (the script did not look).
                            "unreachable" changes the advice, never whether it succeeds
  remove <state_dir>/demo/<id>
```

The environment of the user's shell plays no part: the demo's `SecretProviders` hold the made-up key and nothing else. An attempt without a record counts as not stopped, so a runtime that stops to log its refusals fails the demo instead of passing it.

The runtime can answer a request that it cut with an HTTP 403 of its own, in the website's place. The script knows that answer by its code (`secret_policy_denied` for a secret, `network_policy_denied` for the network policy) and does not take it for the website's; any other answer, an error page too, counts as "got through". The L1 tests run the real script with stand-ins for `curl` and `getent`, so what it writes and what `demo()` reads cannot drift apart.

## The setup

[`microbox setup`](configuration.md#microbox-setup) calls `setup()`. It keeps no state: every start looks at the machine and goes on from there.

```
setup()
  check_machine()    ──► SetupReport: every finding, and the steps that bring what is missing
  │                      changes nothing; also `--check`
  for each step          what it changes, how to undo it, its commands; a yes; run them;
  │                      check_machine() again
  API key            ──► Keyring, or how a run gets the token of a subscription
  check_machine()    ──► not ready: what is missing, and the end
  demo(), claude()       after a yes to each, and with a task that the user types
```

- **The checks of a run are the ones that count.** KVM, the runtime's version and its host check are the functions that `run()` calls in preflight, so setup cannot find a machine ready that a run refuses, for these.
- **The machine is behind the interface `Machine`:** reading a file of the system, the output of a program that changes nothing, free space, and running a step's command. The L1 tests put a machine there that does not exist, and count what was changed. `ThisMachine` is the real one.
- **Only the commands of a step change the machine.** They are fixed in `setup/check.rs`; the user's name is the only part that comes from the machine, as one argument and without a shell. What they print stands behind the mark of `screen`, like the words of `install.sh` in an update.
- **The credential store is asked with `secret-tool search`**, which does not unlock it. The value that an unlocked store prints there is dropped.

## Host state and cleanup

A killed CLI must leave nothing behind past the next run (INV-23, INV-42). Per-run host state is owned through lock files that are created and locked **before** the state they guard (`OwnerLock`); the kernel drops the lock when the process dies, so state whose lock nobody holds is a leftover.

| State | Where | Cleaned by |
|---|---|---|
| Box record: the box's id, and in the next line its runtime home | `<state_dir>/boxes/<run_id>.box`, locked by its run | Next run (step 6), `stop --all`, both only for boxes of their own runtime |
| Parallel slot | `<state_dir>/slots/<n>.lock` | Released with the lock |
| Worktree | `<tmp>/microbox-worktrees-<uid>/<run_id>` and `<run_id>.lock` | The run, or the next run (step 8) |
| Repository and results of `microbox demo` | `<state_dir>/demo/<id>` and `<id>.lock` | The demo, or the next one |
| Clean checkout of `microbox branch` | `<tmp>/microbox-worktrees-<uid>/<id>` and `<id>.lock` | The command itself, or the next run (step 8) |
| Fetched bundles | `<state_dir>/toolchains/<run_id>` and `<run_id>.lock` | The run right after the check, or the next run (step 6) |
| Download of an agent bundle | `<state_dir>/agents/<run_id>` and `<run_id>.lock` | The run right after the check, or the next run (step 6) |
| Checked agent bundles | `<state_dir>/agents/<name>-<version>.tgz` | Nobody: they are kept for the next runs, which compare them again |
| Approval of a project policy | `<state_dir>/approvals/<hash of the git directory>`, the SHA-256 of the file | Nobody: it is replaced by the next yes |
| Downloads of `microbox fetch` | `<store>/.partial/<id>` and `<id>.lock` | The `fetch` itself, or the next one into this store |
| Box runtime home | `~/.microsandbox/mb/<id>` and `<id>.lock` (`MSB_HOME`, if set, instead of `~/.microsandbox`); `~/.microbox/<id>` for an [installation with its own copies](configuration.md#the-runtime-and-cosign) | `destroy`, or the next run through `leftovers()` (step 6) |
| When `microbox` looked for a newer release, and which one the user did not want | `<state_dir>/update/memory.json`, only for the user; `lock` beside it | Nobody: it is overwritten. Downloads of an update lie there without a name, so a kill leaves none |
| Turn for a signature check | `~/.sigstore/microbox.lock` | Released with the lock; the empty file stays |
| Turn for `git worktree` | `<git common dir>/microbox-worktrees.lock` | Released with the lock; the empty file stays in the repository's git directory |

Git does not order `git worktree` commands in one repository: two of them at the same moment can make one fail. So every run, in whatever process, holds that last lock while it adds or removes worktrees. It holds it for milliseconds, never while files are checked out or deleted or while a box runs. A run that waits longer than 10 s for its turn takes the holder for hung. It goes on without the lock then, as it does when the lock cannot be used at all ([limits](limits.md#platform-limits)). With the lock held it also removes an entry `.git/worktrees/<run_id>` that a killed run left half written, because git would refuse every later `worktree add` on it.

A run unregisters only worktrees it made, and never runs `git worktree prune`: that would also unregister every worktree git cannot see, such as one in the closed worktrees directory of another user. An entry whose directory vanished with the temporary directory, after a reboot for example, stays until git's own maintenance or your `git worktree prune` removes it. So does the entry of a run that was killed in one repository and cleaned up by a run in another.

cosign keeps Sigstore's keys in `~/.sigstore` and fails when another cosign writes there at the same moment. So signature checks that ask Sigstore, of all runs of one user, take turns too. A check that waits longer than 30 s, or cannot use the lock, goes on without it ([limits](limits.md#platform-limits)). A check of an image store does not touch that folder and does not wait. cosign's verdict is the only one either way: nothing is tried again.

`<state_dir>` is `$XDG_STATE_HOME/microbox`, else `~/.local/state/microbox`, or `--state-dir`. Every run on a host and `stop --all` must use the same one. `stop --all` renames each record to `<run_id>.stopping`, destroys the box and removes the record; the owning run sees the missing record and ends as `internal_error`. A box that cannot be destroyed stays tracked. So does a box that another `microbox` keeps in another [runtime home](configuration.md#the-runtime-and-cosign): its record names that home, is not touched, and is reported as failed. Up to 0.4.0 a record was only the id. Such a box counts as one's own if it is in the own runtime home, and otherwise as somebody else's.

Known gap: an adapter whose `exec` does not return after `destroy` blocks the run (the real adapter returns).

## Events

One JSONL file per run, produced on the host only; nothing the guest writes becomes an event (INV-50). Every record has `schema_version`, `run_id`, `ts` and `type` (INV-51). Types, fields and examples: [configuration.md](configuration.md#events). `microbox events <run-id | file>` reads a file back, filters by `--type` and groups denials by destination (`EventsReport`).

```
runtime.log ──► RuntimeLogParser ──► denial, egress_allowed ──┐
adapter: secret violations ───────► secret_violation ─────────┤
run(): run_started, image_*, toolchain_*, agent_bundle_*,     ├─► EventLog ──► redactor ──► <run_id>.jsonl
       packages_*, workspace_created, hook_result,            │
       login_state_found,                                     │
       limit_reached, patch_rejected, run_finished ───────────┘
```

- `RuntimeLogParser` (`events/runtime_log.rs`) accepts a runtime-log line only when its whole structure matches a known format of microsandbox 0.8.7, so a guest cannot forge an event by planting text in a name or address. The adapter finds the secret violations in the same log (`WARN … secrets::handler: secret violation`, only for the box's own secrets and placeholders).
- Records are appended and flushed one by one. Once secrets are loaded, each record passes the redactor before it is written, and the returned `RunOutcome` and its `--json` summary pass it too.
- The runtime logs at `debug`, because denials appear only at that level ([ADR-0003](adr/0003-egress-events-from-runtime-log.md)). The contract test pins the formats, so a runtime update that changes them fails CI. Before its log goes to the file, the runtime shares stderr with `microbox`, and says there that it raises its limit of open files. So the adapter raises that limit while it starts the runtime, which inherits it: the runtime then says nothing, and its errors still reach the terminal. Afterwards the limit is what it was.

## microsandbox adapter

`MicrosandboxRuntime` implements `SandboxRuntime` with the microsandbox Rust SDK, pinned `=0.8.7`, features `local` and `net` only (no cloud backend, no keyring, no runtime download at build time). `tests/architecture.rs` fails if SDK types appear outside `src/sdk.rs` or another crate depends on the SDK (ADR-0002). The SDK is async; the adapter owns a small tokio runtime and blocks on it, so `exec` and `destroy` can run on different threads.

- **Operations**: every operation goes through the SDK; the adapter starts no process itself (the SDK starts the runtime process `msb`). `version` reads the version embedded in the installed `msb` binary without running it.
- **Start**: `BoxPlan` (plain data) translates the `BoxSpec`: egress default deny plus one exact domain allow rule per allowed hostname (DNS for other names is denied, INV-14), for a host service one TCP allow rule for the runtime's host group on its port only, with interception on that port and its CA trusted for the upstream `host.microsandbox.internal` only (ADR-0012; the CA file is checked for a PEM certificate and no private key before the box is created), TLS interception whenever a hostname is allowed, a host service is open or a secret is bound (INV-15), each secret with placeholder, value, bound hosts and header fields, vCPUs, memory, root disk, egress bandwidth, and a runtime-side lifetime of setup + wall clock + 60 s as a backstop (the runtime counts from boot, the host's wall clock from the agent's start). The box is `ephemeral` and its runtime logs at `debug`. Box ids are sandbox names `microbox-<8 hex>` (16 up to 0.4.0, whose leftovers are still removed), short because the paths of the runtime's sockets contain them; any other id is refused, so a state-directory record cannot point the adapter elsewhere.
- **An image download that breaks off** is tried again by `start`, at most twice, after pauses of 2 s and 8 s; no attempt begins after the `setup` limit. Only a connection that cannot be made or breaks counts, [except during the registry's login](limits.md#platform-limits). A wrong digest and a refusal by the registry end the run at once. The runtime itself repeats a request up to five times, with pauses of 8 to 16 s in all, when the connection cannot be made, times out or is cut before the answer, or the registry answers 408, 429 or a server error (5xx except 501 and 505). An error answer that stays then ends the run without a new box, and so does a certificate that does not verify, which the runtime takes for a connection that cannot be made. A connection that really cannot be made goes through these repeats in each of the three attempts. In every case the signature check has passed before `start` and is never repeated. When several layers of an image fail in one attempt, the runtime reports only the first of them in the image's order, so a broken connection can hide such an error for that attempt; the layer is checked again in the next. Each attempt is a new box with a new runtime home, and the failed one's is destroyed first (INV-23); if that fails, there is no further attempt. The part of a layer that did arrive stays in the shared image cache, which never holds a secret: the runtime resumes there and checks the digest of the whole layer. If every attempt fails, the error gives their number. `retry.rs` holds the rule, `sdk.rs` tells the errors apart, for which the adapter names the SDK's own `microsandbox-image`, `oci-client` and `reqwest` crates.
- **Which runtime**: `MicrosandboxRuntime::new()` takes the host's, by the SDK's own rules. `with_private_copy(msb, home)` takes exactly the given `msb` with the library beside it, keeps everything below `home`, reads its settings there and nowhere else, and refuses to start when a variable or `managed.json` names another program ([ADR-0018](adr/0018-installation-with-private-copies.md)). An adapter keeps the first program it found: preflight reads the version of that one, and a box is destroyed also when the program disappeared during the run (INV-23).
- **Per-box runtime home**: each box has its own directory, `<id>`, in `<microsandbox home>/mb` or, with private copies, in `~/.microbox` (catalog database, secret files, sandbox directory, logs, TLS CA; the image cache and runtime binaries are shared; an image from the image store is unpacked into an image cache inside this home instead), because the runtime persists secret values, since 0.8.7 in files below the home (`check_secret_store` refuses to start a box with a secret if another store is configured). `destroy` force-stops and removes the sandbox through the SDK, then removes the whole home (INV-23). While a box's process is ending, for example after a kill, the runtime cannot tell whether the box still runs and refuses, its own wait for the process runs out, or the runtime's endpoint resets the connection; `destroy` then tries again for up to 10 s (`retry.rs`). A box whose home no longer exists counts as destroyed. `runtime_log` reads `<box home>/sandboxes/<name>/logs/runtime.log`.
- **Guest side**, all commands fixed scripts that interpolate no run input:
  - `copy_in` of a toolchain unpacks the gzip tar archive into `/opt/microbox/toolchains/<name>/<version>`, gives it to root, removes set-id bits and write access for others, fails on special files, and writes `/etc/profile.d/microbox-toolchains.sh`, which puts every `bin` there on `PATH`.
  - `copy_in` of an agent bundle unpacks the archive the same way into `/opt/microbox/agents/<name>/<version>`, fails when the program is not in it, and writes the agent's command to `/usr/local/bin` (a script that sets the environment of the recipe and starts the program) and its settings, both root's.
  - `copy_in` of prepared packages unpacks the tar archive into `/opt/microbox/packages`, owned by `agent`.
  - `copy_in` of the workspace streams the tar archive into a root-only `/var/lib/microbox/base.tar` (the baseline) and unpacks it into `/workspace`, owned by `agent`.
  - `exec` runs `/usr/local/bin/microbox-entrypoint /bin/sh -c <task>` in `/workspace` with the placeholder environment; in a box with toolchains a fixed wrapper reads the profile script first. With a host service the entrypoint gets `--record-processes <port>` first ([Process recorder](#process-recorder)). Output only counts as activity for the idle limit and is not kept.
  - `collect_patch` runs as root: it rebuilds the baseline in a git directory outside the workspace (`GIT_CONFIG_NOSYSTEM`, hooks off), stages the workspace and prints `git diff --cached --binary --no-ext-diff --no-textconv` against it. The agent's own `.git` plays no part.
  - `login_state` runs one `find` over the root filesystem (`/proc`, `/sys`, `/dev` and `/.msb` excluded) for the rules of `login_state.rs`.
- **Contract test** (`tests/contract.rs`, L2): drives the adapter against the real runtime with a plain alpine image pinned by digest. It asserts each denial event, the allowed intercepted HTTPS request, blocked non-DNS UDP, the secret violation, placeholder-only guest environment (also `/proc/1/environ` and every process, read as root), substitution only for the bound host and header (against a test-owned HTTPS echo endpoint on the host, reached through the test-only `MicrosandboxRuntime::with_host_upstream`), the image login-state scan against planted files, the properties of `/.msb`, a toolchain copy that adds no mount and belongs to root whatever its archive says, an unchanged host worktree and no secret residue after destroy. A second box, built on the production path from a profile with a host service, proves that the box reaches that port only (another loopback port stays denied), that a leaf from another CA fails, that a placeholder sent there is blocked, not substituted (ADR-0012), and that of the refused connections to an address only TLS becomes a denial event ([limits](limits.md#events-and-logging-limits)). The two boxes run one after the other.
- **Published toolchain bundles** (module `toolchain_bundle` of `tests/contract.rs`, L2): `run()` with the pins of `images/toolchain-digests.json`, the published images and the real cosign, which the module downloads itself (pinned by SHA-256) and runs without registry logins. A box with a pinned bundle of each toolchain (Node, Python, Rust) builds and tests a project offline, and a further box does so with the second version of a toolchain that has two; a wrong pin, a package the registry does not show and another signature identity are refused.
- **Agent bundle** (module `agent_bundle` of `tests/contract.rs`, L2): `run()` downloads Claude Code from its maker and starts it in the published `microbox-base` without egress, against a stand-in for the model inside the box. It works without a permission question, does not try to update itself, and as the agent nothing of the bundle can be changed. A changed archive on the host is refused, and so is the run's own copy when a hook changes it before the box starts.
- **Prepared packages** (module `packages` of `tests/contract.rs`, L2): `run()` with the published `microbox-claude` copies a folder in; `npm ci --offline` installs from it in a box without egress, the agent owns its copy, and the folder on the host does not change.

## Process recorder

Runs exactly in boxes whose profile opens a host service ([ADR-0014](adr/0014-process-recorder.md), INV-60, INV-61). The protocol the service implements: [process-recorder.md](process-recorder.md).

```
adapter ─► microbox-entrypoint --record-processes <port> /bin/sh -c <task>     root
             └─ exec microbox-recorder --port <port> -- setpriv … /bin/sh -c <task>
                  1. register with the host service, get the run's key
                  2. forbid user and pid namespaces, create the agent's control
                     group
                  3. become the kernel's audit daemon, set the rules, lock them
                  4. see a first message come through the queue
                  5. start setpriv … /bin/sh -c <task> in that group            agent
                       kernel ─► audit records ─► start, exit, lost ─► host service (live)
                  6. the task ended: end the group until the kernel says it is
                     empty, read the rest, send `end`, exit with the task's code
```

- Anything that fails in steps 1 to 4 keeps the agent from starting; a failure later ends it. Either way the exit code is 125 and the run ends as `agent_failed`.
- The kernel reports successful `execve`/`execveat`, every attempt to `fork`/`vfork`/`clone`/`clone3`, threads included, because each can use up a pid, and `exit_group`. The recorder takes the parent of a program only from the forks, also through subshells; a start that comes before its fork waits for it.
- Ten times a second it looks who is alive and queues a message of its own (a barrier). When that comes back, everything before it was read: known processes that were not alive have ended, and numbers of kernel reports that are still missing a second later are losses.
- **L2 tests**, against a stand-in receiver: the module `process_recorder` of `tests/contract.rs` (needs docker as well) puts the recorder as the image build makes it and this commit's entrypoint into the published base image. `run_l2` and `binary_l2` each show one complete run with the pinned images as they are: `run()` with `microbox-base`, the CLI with `microbox-claude`. They use the built-in `amp-forwarder` profile, so they need port 8443 and `sudo` without a password, to put the receiver's CA where the profile expects it.

## Trust model

See [ADR-0001](adr/0001-the-box-is-the-boundary.md) and [SECURITY_INVARIANTS.md](../SECURITY_INVARIANTS.md).

| Component | Trust |
|---|---|
| Agent, model output, everything in the box | none |
| Content the agent reads (code, issues, web, registries) | none |
| Agent images, toolchain bundles | only when signed and pinned |
| Agent bundles | only when their bytes have the checksum compiled into the CLI; not signed by us |
| Prepared packages | none; scanned for login state, the caller answers for the rest |
| Profiles and project policy | only as reviewed on `main` / the base commit |
| CLI and runtime on the host | trusted computing base |
| A newer release of `microbox` | its `install.sh` only with the signature of `release.yml` on that tag, everything else as that script says (INV-07) |
| Model provider | an egress destination; its credential is a placeholder |
| Local developer machine | same policies as CI, no relaxed mode |

## Images

An agent program is in its own image or comes as an agent bundle in `microbox-base` (INV-06, [ADR-0017](adr/0017-agent-bundles.md)).

`microbox-base` → `microbox-claude` (PoC); `microbox-codex` and project images come after the PoC. Built, signed (keyless cosign, SBOM and provenance) and published by `.github/workflows/images.yml` to `ghcr.io/pmkdev/`. The CLI boots only digests listed in `images/image-digests.json` (compiled in) whose signature identity checks out (step 6). See [ADR-0008](adr/0008-signed-layered-images.md).

Toolchain bundles (`images/toolchains/`: Node with TypeScript, Python, Rust) are built, scanned, signed and published by the same workflow. A run can use those pinned in `images/toolchain-digests.json`, today one version of Node and Python and two of Rust. See [ADR-0013](adr/0013-toolchain-bundles.md) and [images/README.md](../images/README.md#toolchain-bundles).

Box start contract: images start as root; `/usr/local/bin/microbox-entrypoint` adds the runtime CA (`/.msb/tls/ca.pem`, present only with TLS interception) to the system trust store and drops to the unprivileged user `agent` before running the command. `microbox-recorder` is part of `microbox-base` and runs only when the entrypoint is told to record. The adapter runs every command it starts for the agent through this entrypoint. Details, checks and the signature identity: [images/README.md](../images/README.md).

### Distribution

For a person, `install.sh` of each release installs `microbox` below the home directory, with its own copies of the runtime and `cosign` ([install.md](install.md), [ADR-0018](adr/0018-installation-with-private-copies.md)). On Windows 11 `install.ps1` first brings WSL2, Ubuntu 24.04 and nested virtualization, after a yes to each step, and then starts `install.sh` and `microbox setup` in Ubuntu ([install.md](install.md#windows)). `microbox update` runs the one of the newest release, after the installed `cosign` checked its signature, `install.sh.sigstore.json`, without network ([ADR-0020](adr/0020-an-update-is-the-signed-install-script.md)):

```
update                              question before a box or a fetch
  Installation    from install.sh, and ~/.local/bin/microbox leads to it? else stop
  Memory          at most once in 24 h ......... only here; noted before the question
  curl            .../releases/latest ─► the address it leads to ─► X.Y.Z or nothing
  compare         newer than this one? ......... and not declined, then ask the user
  curl            install.sh and install.sh.sigstore.json of vX.Y.Z
  cosign          signed by release.yml@refs/tags/vX.Y.Z?   and does it install X.Y.Z?
  sh install.sh   all checks of an installation; the link changes last. Its words stand behind `  | `
```

The CLI itself ships as the CLI image `ghcr.io/pmkdev/microbox-cli`: `FROM scratch` with `/usr/local/bin/microbox` (linux x86_64, needs glibc >= 2.39 and `libgcc_s` in the consumer's image) and the licences of the third-party crates in it, a carrier for consumers that copy the binary into their own image, pinned by digest. `.github/workflows/release.yml` publishes it for a tag `vX.Y.Z` on a commit of `main` that matches the workspace version: the binary is compiled in a read-only job; a separate job packages those exact bytes, pushes, attaches SBOM (from `Cargo.lock`) and provenance attestations and signs keyless with cosign (GitHub OIDC, no secret). The GitHub release has the same bytes as a download, `microbox`, with `microbox.sha256`, the signature bundle `microbox.sigstore.json` and `install.sh`, which holds the checksums of both and has a signature of its own, as has `install.ps1`; a read-only job installs them in a fresh Ubuntu before the release is made; the workflow compares the file with the program in the pushed image, and publishes the release only when it offers exactly the files that were made. Its notes start with what is new, what breaks and how to update (`release-notes/<tag>.md`) and record the image's digest. Manual dispatch is a dry run. Consumers verify the image as the CLI verifies agent images, and the download with `cosign verify-blob`, both with the identity of the release workflow on the tag:

```sh
cosign verify ghcr.io/pmkdev/microbox-cli@sha256:<digest> \
  --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
cosign verify-blob --bundle microbox.sigstore.json \
  --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  microbox
```

The image contains only the CLI and those licences. Where it runs, the consumer provides KVM, the microsandbox runtime `msb` 0.8.7 (INV-03), `cosign` (3.1.6 or newer for `--store`), `git` and, to download an [agent bundle](configuration.md#agent-bundles), `curl`. The agent image digests (`images/image-digests.json` at the tag) are compiled into the binary, so a release also fixes which agent images it boots. Details: [images/README.md](../images/README.md#cli-image).

## Tests

| Layer | Needs | Runs |
|---|---|---|
| L1 unit | nothing | every push and pull request (`.github/workflows/ci.yml`: format, clippy, `cargo test --locked`, each for the workspace and for `images/base/recorder`). Includes the architecture test and the L1 tests of the CLI binary (`tests/cli.rs`) |
| L2 integration | KVM, microsandbox 0.8.7, cosign; docker for `contract`; docker and `skopeo` to build the toolchain bundles that `run-l2` tests; `sudo` without a password and a free port 8443 for `run-l2` and `binary-l2` | `main` and every PR (`.github/workflows/l2.yml`), GitHub-hosted `ubuntu-latest`; fails without KVM. A pull request into `main` that changes only text and images (listed in [AGENTS.md](../AGENTS.md)) skips the box runs; a required check of each name still reports, and fails unless its box run passed or was skipped for that one reason. Three box runs, the jobs named `<check>-boxes`: `contract` (`cargo test -p microbox-microsandbox --features l2 --test contract`, with the process recorder's tests), `run-l2` (`--test run_l2`: `run()` with the adapter and the pinned, signed images, verified with the real `CosignVerifier`, including a killed CLI whose box home and worktree the next run removes, boxes with the toolchain bundles built from the checkout, each on its own and all together, that build and test projects offline, and a run recorded by the process recorder) and `binary-l2` (`cargo test -p microbox-cli --features l2`: the real binary, a malicious agent that tries to break out, the demo, one run per exit code a KVM host can produce, two whose image download breaks off (once and every time), runs from an [image store](configuration.md#image-store) in a network namespace without network, also with a changed and an unsigned image, a recorded run, a run of an installation with its own copies beside another microsandbox, and one in which the agent reads Claude Code's managed settings and cannot change them) |
| L3 end-to-end | KVM + model credential | `main` and manual dispatch, behind a protected environment (`.github/workflows/l3.yml`, environment `e2e`). Claude Code, once from `microbox-claude` with `microbox run` and once with `microbox claude`, as an agent bundle in `microbox-base`, solves the tasks stored as data in `tests/l3/tasks/` on fixture repositories in `tests/l3/fixtures/`; the patch is applied in a clean checkout and the task's checks run there, in a separate job on a fresh runner that never had the token (agent code must never share a runner with it). `cargo test -p microbox-cli --features l3 --test l3`, then `--test l3_checks`; the L1 test `l3_tasks` proves every task against a known-good patch |

Not a test: `.github/workflows/deny.yml` runs cargo-deny on every pull request, on every push to `main` and daily, for the workspace and for `images/base/recorder`. It fails for a crate with a known vulnerability or unsound code, a yanked one, one under a licence that `deny.toml` does not allow, and one that does not come from crates.io. An exception stands in `deny.toml` with its reason. A new advisory can turn a pull request red that has nothing to do with it. Its second job, `notices`, writes the licences that a release ships with the binary, so that a crate or an update that breaks this shows up before the release.

The installation needs no KVM but Docker: `.github/workflows/install.yml` runs `install/test/run.sh` on every pull request and on every push to `main` ([how](install.md#how-it-is-tested)).

Not tests either: zizmor and CodeQL look for security holes on every pull request, on `main` and once a week (`.github/workflows/code-scanning.yml`).

Not a test either: the deny-by-default loop on a real task of another repository runs through `.github/workflows/loop.yml` (manual dispatch on `main`, environment `e2e`); see [loop.md](loop.md), which also records [the first loop](loop.md#the-first-loop).

## Milestones

M0 KVM spike → M1 CLI skeleton (L1) → M2 signed images → M3 secrets and integration (L2, contract test) → M4 end-to-end, hooks, docs: the PoC. The code of M0 to M4 is on `main`. After the PoC: M5 WSL2 → M6 cloud runs via GitHub Actions. Other future items are listed in [limits.md](limits.md#not-in-the-poc).
