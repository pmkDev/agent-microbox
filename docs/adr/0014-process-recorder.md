# ADR-0014: Process starts are recorded by root, through the kernel's audit subsystem

- Status: accepted (owner decision, Philipp, 2026-12-23, in AMP's [spec for repository runs](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/spec/repository-runs.md#run-log))
- Date: 2026-12-23

## Context

A consumer that runs an agent on real work wants to see every program that ran, also those a script or a tool starts on its own. What the agent prints proves nothing: it is untrusted. The runtime reports network denials only, and the host cannot look into a microVM.

Facts, measured in the pinned runtime (microsandbox 0.8.4, guest kernel 6.12.118) on a KVM runner:

- The audit subsystem works: it reports `execve` with command line and parent, forks and exit calls. Commands run in the initial user and pid namespace, which audit requires.
- eBPF tracing is not available; the kernel is built without the hooks. It also has no 32-bit system calls.
- When the program that reads the records stands still, the kernel drops events **without counting them** in its `lost` counter (`kauditd_hold_skb` without `audit=1`): over 9,000 of 20,000 starts were missing, `lost` said 1. The kernel numbers every event, though.
- A process killed by a signal reports no exit call.

## Decision

- **`microbox-recorder`**, a small static Rust program in `microbox-base`, runs as root and is the audit daemon of the box's kernel. It reads the netlink socket through `rustix`, so `unsafe` stays forbidden.
- **It runs exactly in boxes with a host service** (ADR-0012) and reports to that service; there is no switch. The adapter passes `--record-processes <port>` to the entrypoint as an argument, so an image without a recorder fails to start the agent instead of ignoring it.
- **It is the parent of the agent's command.** The entrypoint, still root, becomes the recorder, which starts `setpriv … <command>`. The order is fixed: register, set and lock the rules, prove that the queue delivers, then start the command. Any failure means the agent never starts (exit 125).
- **When it ends, the run ends with it.** It passes on the command's exit code only after it ended the agent's remaining processes, read everything and delivered it. If it cannot deliver, it ends the agent and exits with 125. If it is killed, the command counts as failed. A run never succeeds with a recording that silently stopped.
- **The rules are locked** (`audit_enabled = 2`): until the box is gone nobody can change them, root included. They cover both x86_64 system call tables.
- **A key per run.** The recorder registers once, before the agent exists, and gets a key it keeps in memory. The service refuses records without it and every second registration, so the agent, which can reach the same service, can neither send records nor register in the recorder's place.
- **Losses are found by the event numbers.** Once a second the recorder queues a message of its own; a number that is missing before it is a lost event. The kernel's counter is used as well, for drops that never got a number.
- The protocol is versioned and specified in [process-recorder.md](../process-recorder.md).

## Consequences

- INV-10 and INV-31 stay as they are: no new opening, no second artefact read out of the box. INV-50 too: these records go to the host service and never become microbox events, because they come from inside the box.
- New invariants INV-60 and INV-61.
- **Every host service has to implement the protocol**, and a host service profile needs an image with a recorder.
- In boxes with a host service, processes the agent leaves in the background are ended when its command ends, before the patch is collected. Otherwise they could start programs unrecorded.
- About 10 % more time for program starts ([limits](../limits.md#process-recorder-limits)).
- **What it cannot do.** The records are as trustworthy as the box's kernel. An agent that takes over that kernel can stop, change or invent records, and read the key. The box's boundary does not depend on them (ADR-0001). They also show programs, not what a program does inside itself.
- **Revisit on every runtime upgrade**: the L2 test `process_recorder` fails when the guest kernel stops delivering.

## Rejected

- **eBPF**: not in the runtime's kernel.
- **`ptrace` or `LD_PRELOAD`**: slow, or avoidable by the agent.
- **Polling `/proc`**: misses short-lived programs.
- **Writing a file the host collects**: a second artefact out of the box (INV-31), and nothing live.
