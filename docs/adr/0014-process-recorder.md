# ADR-0014: Process starts are recorded by root, through the kernel's audit subsystem

- Status: accepted (owner decision, Philipp, 2026-12-23, in AMP's [spec for repository runs](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/spec/repository-runs.md#run-log))
- Date: 2026-12-23

## Context

A consumer that runs an agent on real work wants to see every program that ran, also those a script or a tool starts on its own. What the agent prints proves nothing: it is untrusted. The runtime reports network denials only, and the host cannot look into a microVM.

Facts, measured in the pinned runtime (microsandbox 0.8.4, guest kernel 6.12.118) on a KVM runner:

- The audit subsystem works: it reports `execve` with command line and parent, forks and exit calls. Commands run in the initial user and pid namespace, which audit requires.
- eBPF tracing is not available; the kernel is built without the hooks. It also has no 32-bit system calls.
- When the program that reads the records stands still, the kernel drops reports **without counting them** in its `lost` counter (`kauditd_hold_skb` without `audit=1`): over 9,000 of 20,000 starts were missing, `lost` said 1. The kernel numbers every report, though.
- A process killed by a signal reports no exit call.
- A fork is reported with the child's pid as the parent's pid namespace sees it, everything else with the box-wide pid. The kernel lets an unprivileged agent create a pid namespace.
- cgroup v2 is mounted, with `cgroup.kill`. The security modules are `capability,selinux` (no policy loaded); there is no Yama.

## Decision

- **`microbox-recorder`**, a small static Rust program in `microbox-base`, runs as root and is the audit daemon of the box's kernel. It reads the netlink socket through `rustix`, so `unsafe` stays forbidden.
- **It runs exactly in boxes with a host service** (ADR-0012) and reports to that service; there is no switch. The adapter passes `--record-processes <port>` to the entrypoint as an argument, so an image without a recorder fails to start the agent instead of ignoring it.
- **It is the parent of the agent's command.** The entrypoint, still root, becomes the recorder, which starts `setpriv … <command>`. The order is fixed: register, prepare the box for the agent, set and lock the rules, prove that the queue delivers, then start the command. Any failure means the agent never starts (exit 125).
- **When it ends, the run ends with it.** It passes on the command's exit code only after it ended the agent's remaining processes, read everything and delivered it; if one of them cannot be ended, it reports how many and exits with 125. If it cannot deliver, it ends the agent and exits with 125. If it is killed, the command counts as failed. A run never succeeds with a recording that silently stopped.
- **The agent runs in a control group of its own**, created by root, which its processes cannot leave. The recorder ends the group with `cgroup.kill` until the kernel reports it empty. Looking for processes in `/proc` is not enough: one that forks and ends at once is always gone before it is found.
- **The agent cannot create pid namespaces** (`user.max_pid_namespaces = 0`). With one namespace in the box, the pid a fork reports is the box-wide one. Otherwise an agent could fork until that number is the pid of another process and so invent its exit or its parent. User namespaces stay possible.
- **The rules are locked** (`audit_enabled = 2`): until the box is gone nobody can change them, root included. They cover both x86_64 system call tables.
- **A key per run.** The recorder registers once, before the agent exists, and gets a key it keeps in memory. The service refuses records without it and every second registration, so the agent, which can reach the same service, can neither send records nor register in the recorder's place.
- **Losses are found by the numbers of the kernel's reports.** Once a second the recorder queues a message of its own; a number that is missing before it is a lost report. One that arrives in part is lost too. The kernel's counter is used as well, for drops that never got a number.
- The protocol is versioned and specified in [process-recorder.md](../process-recorder.md).

## Consequences

- INV-10 and INV-31 stay as they are: no new opening, no second artefact read out of the box. INV-50 too: these records go to the host service and never become microbox events, because they come from inside the box.
- New invariants INV-60 and INV-61.
- **Every host service has to implement the protocol**, and a host service profile needs an image with a recorder.
- In boxes with a host service, processes the agent leaves in the background are ended when its command ends, before the patch is collected. Otherwise they could start programs unrecorded.
- Tools that need a pid namespace (some sandboxes, `unshare --pid`) do not work for the agent in these boxes.
- About 8 to 14 % more time for builds with many program starts ([limits](../limits.md#process-recorder-limits)).
- **What it cannot do.** The records are as trustworthy as the box's kernel. An agent that takes over that kernel can stop, change or invent records, and read the key. The box's boundary does not depend on them (ADR-0001). They also show programs, not what a program does inside itself.
- **The command line can be falsified.** The kernel copies the arguments from the new program's memory when `execve` returns. A process that controls the new one can change them before that and back afterwards, with `ptrace` or through `/proc/<pid>/mem`. Which program ran (`exe`), its parent, its time and its exit code do not come from there. This is a gap in INV-61.
- **Revisit on every runtime upgrade**: the L2 test `process_recorder` fails when the guest kernel stops delivering.

## Rejected

- **Closing that gap**: Yama's `ptrace_scope` is not in the kernel. A seccomp filter against `ptrace` leaves `/proc/<pid>/mem` open and takes debuggers away. A SELinux policy for the box would do it, but is a system of its own to maintain.
- **eBPF**: not in the runtime's kernel.
- **`ptrace` or `LD_PRELOAD`**: slow, or avoidable by the agent.
- **Polling `/proc`**: misses short-lived programs.
- **Writing a file the host collects**: a second artefact out of the box (INV-31), and nothing live.
