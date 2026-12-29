# ADR-0014: Process starts are recorded by root, through the kernel's audit subsystem

- Status: accepted (owner decision, Philipp, 2026-12-23, in AMP's [spec for repository runs](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/spec/repository-runs.md#run-log))
- Date: 2026-12-23

## Context

A consumer that runs an agent on real work wants to see every program that ran, also those a script or a tool starts on its own. What the agent prints proves nothing: it is untrusted. The runtime reports network denials only, and the host cannot look into a microVM.

Facts, measured in the pinned runtime (microsandbox 0.8.4, guest kernel 6.12.118) on a KVM runner:

- The audit subsystem works: it reports `execve` with command line and parent, forks and exit calls. Commands run in the initial user and pid namespace, which audit requires.
- eBPF tracing is not available; the kernel is built without the hooks. It also has no 32-bit system calls.
- When the program that reads the records stands still, the kernel drops reports **without counting them** in its `lost` counter (`kauditd_hold_skb` without `audit=1`): over 9,000 of 20,000 starts were missing, `lost` said 1. The kernel numbers every report, though.
- A process killed by a signal reports no exit call. The kernel gives out pids only up to 4,096 and accepts at most 32,768, so a build uses the same pid again within seconds.
- A fork is reported with the child's pid as the parent's pid namespace sees it, everything else with the box-wide pid. The kernel lets an unprivileged agent create user, pid and mount namespaces.
- `exe` is the path as the process sees it: with a mount namespace, `id` bound over `/usr/bin/ls` was reported as `/usr/bin/ls`.
- The kernel reports a fork when the call returns to the parent, so the child's start can come first. The parent it names in the child's own reports (`ppid`) is the parent's choice (`CLONE_PARENT`).
- cgroup v2 is mounted, with `cgroup.kill`. The security modules are `capability,selinux` (no policy loaded); there is no Yama.

## Decision

- **`microbox-recorder`**, a small static Rust program in `microbox-base`, runs as root and is the audit daemon of the box's kernel. It reads the netlink socket through `rustix`, so `unsafe` stays forbidden.
- **It runs exactly in boxes with a host service** (ADR-0012) and reports to that service; there is no switch. The adapter passes `--record-processes <port>` to the entrypoint as an argument, so an image without a recorder fails to start the agent instead of ignoring it.
- **It is the parent of the agent's command.** The entrypoint, still root, becomes the recorder, which starts `setpriv … <command>`. The order is fixed: register, prepare the box for the agent, set and lock the rules, prove that the queue delivers, then start the command. Any failure means the agent never starts (exit 125).
- **When it ends, the run ends with it.** It passes on the command's exit code only after it ended the agent's remaining processes, read everything and delivered it; if one of them cannot be ended, it reports how many and exits with 125. If it cannot deliver, it ends the agent and exits with 125. If it is killed, the command counts as failed. A run never succeeds with a recording that silently stopped.
- **The agent runs in a control group of its own**, created by root, which its processes cannot leave. The recorder ends the group with `cgroup.kill` until the kernel reports it empty. Looking for processes in `/proc` is not enough: one that forks and ends at once is always gone before it is found.
- **The agent cannot create user namespaces** (`user.max_user_namespaces = 0`), and since it has no capabilities, no mount, pid or other namespace either. So `exe` is the box's own path, and the pid a fork reports is the box-wide one. Pid namespaces are forbidden by their own limit as well.
- **Two processes with the same pid are told apart.** Ten times a second the recorder looks who is alive and then queues a message of its own among the kernel's reports. A known process that was not alive has ended before that point. In between, a pid cannot have come round again: there are 32,768, the agent may use 8,192 at a time, and every use of one is reported, threads and failed forks included. When more were used than that allows, the recording reports a loss.
- **An end is reported only when the process is gone.** The kernel reports every thread that calls `exit_group`. If another thread is in `execve` just then, there are three ways it can go. The process ends and the program is never started. Or only the first thread ends, and the process goes on as the new program. Or, rarely, the kernel completes the start and then ends the process before the new program runs any code; that program's outcome is `unknown` (added 2026-12-28, #106). If two call it with different codes, if both crash with different signals, or if one crashes while the other calls it (added 2026-12-28, #116), one end counts, and the kernel does not say which, so the outcome is `unknown`.
- **A parent comes only from a reported fork.** A start that arrives before its fork waits for it, and what follows waits too, normally below a millisecond, at most two seconds. After that the parent is `null`. A report so late that the child's pid could be another process's is not believed. Root's own commands, which the runtime starts from outside the recording, wait for nothing; the agent cannot be root.
- **The rules are locked** (`audit_enabled = 2`): until the box is gone nobody can change them, root included. They cover both x86_64 system call tables.
- **A key per run.** The recorder registers once, before the agent exists, and gets a key it keeps in memory. The service refuses records without it and every second registration, so the agent, which can reach the same service, can neither send records nor register in the recorder's place.
- **Losses are found by the numbers of the kernel's reports.** Behind one of the recorder's own messages nothing older can follow but what a process was held up with; a number that is still missing a second later is a lost report. One that arrives in part is lost too. The kernel's counter is used as well, for drops that never got a number.
- The protocol is versioned and specified in [process-recorder.md](../process-recorder.md).

## Consequences

- INV-10 and INV-31 stay as they are: no new opening, no second artefact read out of the box. INV-50 too: these records go to the host service and never become microbox events, because they come from inside the box.
- New invariants INV-60 and INV-61.
- **Every host service has to implement the protocol**, and a host service profile needs an image with a recorder.
- In boxes with a host service, processes the agent leaves in the background are ended when its command ends, before the patch is collected. Otherwise they could start programs unrecorded.
- Tools that build a sandbox from namespaces (Chromium, bubblewrap and others) fail for the agent in these boxes; [limits](../limits.md#process-recorder-limits) names them and what helps.
- About 10 % more time for builds with many program starts ([limits](../limits.md#process-recorder-limits)).
- **What it cannot do.** The records are as trustworthy as the box's kernel. An agent that takes over that kernel can stop, change or invent records, and read the key. The box's boundary does not depend on them (ADR-0001). They also show programs, not what a program does inside itself.
- **Revisit on every runtime upgrade**: the L2 test `process_recorder` fails when the guest kernel stops delivering. 0.8.7 (2026-12-28): the same guest kernel library (libkrunfw 5.6.1) as 0.8.4, the test passes.

## Proposed: `argv` stays falsifiable

- Status: proposed; the maintainer decides.

The kernel copies the arguments from the new program's memory when `execve` returns. A process that controls the new one can change them before that and back afterwards: from a `ptrace` stop, or by writing to `/proc/<pid>/mem` at the right moment.

This can be closed, with two measures together: a read-only `/proc` for the agent, against `/proc/<pid>/mem`, and a small seccomp filter that refuses `process_vm_writev` and the `ptrace` option that stops a program at its start (`PTRACE_O_TRACEEXEC`). Neither is enough alone: a filter cannot see which file is opened, and the read-only `/proc` leaves `ptrace`. The review of this change tried both on an ordinary kernel, not in the box.

Proposed is not to do it:

- It costs `strace` and, depending on how they start a program, debuggers, which an agent has good use for.
- It gains little. The *record* would be true, not the *program*: with `LD_PRELOAD` the agent makes a correctly recorded `/bin/echo GOOD` print anything. A reader must not take `argv` as proof either way.

If it is wanted, it is a ticket of its own.

## Rejected

- **eBPF**: not in the runtime's kernel.
- **`ptrace` or `LD_PRELOAD`**: slow, or avoidable by the agent.
- **Polling `/proc`**: misses short-lived programs.
- **Writing a file the host collects**: a second artefact out of the box (INV-31), and nothing live.
