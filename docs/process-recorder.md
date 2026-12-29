# Process recorder: protocol for host services

The process recorder (`microbox-recorder`, part of `microbox-base`) reports every program started in a box to the box's [host service](configuration.md#host-service) while it happens. This page is the contract for whoever implements the receiving side. Why it is built this way: [ADR-0014](adr/0014-process-recorder.md).

It runs in every box whose profile opens a host service, and in no other. So **every host service has to implement this protocol**: a run whose recorder cannot register does not start.

A working receiver of about 100 lines, used by the tests: [`images/base/recorder/tests/support/receiver.rs`](../images/base/recorder/tests/support/receiver.rs).

## Transport

HTTP/1.1 over TLS on the host service's port, as every request to it (the runtime terminates TLS and verifies the service's certificate, [ADR-0012](adr/0012-host-service-entry.md)). `Host` is `host.microsandbox.internal`. Bodies are JSON in UTF-8 with `Content-Length`. The recorder keeps one connection open, but may open a new one at any time.

An answer needs `Content-Length` if it has a body (no chunked encoding) and may be at most 64 KiB. The recorder looks at the status and, for the registration, at the key.

| Status | What the recorder does |
|---|---|
| 2xx | Goes on. |
| 5xx, no answer, connection lost | Repeats the same request every 200 ms, for up to 30 s. Then it gives up. |
| Any other | Gives up at once. |

Giving up ends the run: the recorder ends the agent's processes and exits with 125, so the run fails (`agent_failed`) and yields no patch.

## Registration

Once, before the agent starts and before any other request of the box:

```http
POST /process-recorder/v1/register
{"protocol": 1}

201 Created
{"key": "<16 to 512 visible ASCII characters, no space>"}
```

- The key is new for every run and unguessable. Only the recorder, a root process, ever holds it, in memory.
- The receiver accepts **one** registration per box and answers every further one with 409. The first one always comes from the recorder, because nothing of the agent runs yet.
- Unknown fields in the request are to be ignored, an unknown `protocol` refused.
- If the answer to the registration gets lost, the repeated request gets 409 and the run does not start.

## Records

```http
POST /process-recorder/v1/records
Authorization: Bearer <key>
{"records": [<record>, …]}

204 No Content
```

- A request without the right key is answered with 401 and changes nothing. The agent can reach the service too, so this check is what keeps invented records out. Compare the key in constant time.
- Records wait at most about 100 ms before they are sent, up to 512 in one request. The next request is sent after the last one was answered, so a slow receiver slows the box down.
- `seq` numbers the records of a run from 1 without a gap, in order. A repeated request can hold records the receiver already has: ignore a `seq` that is there already.

A request can be large, because a command line can have 128 KiB: accept 16 MiB. The recorder stays below that.

### Record types

Every record has `type`, `seq` and `time_ms` (milliseconds since the Unix epoch, by the box's clock, about 4 ms coarse). New types and fields may be added within protocol 1; ignore what is unknown.

**`start`**: a program was started (a successful `execve` or `execveat`).

```json
{"type": "start", "seq": 7, "time_ms": 1798061076183, "pid": 512, "ppid": 498, "uid": 1000,
 "parent": 4, "replaced": false, "exe": "/usr/bin/ls",
 "argv": ["/bin/ls", "/nonexistent"], "argv_truncated": false}
```

| Field | Meaning |
|---|---|
| `parent` | `seq` of the start that caused this one: the program that ran in the process it was forked from. `0`: the recorder itself, so this is the root of the agent's tree. `null`: the kernel's report of the fork is missing; show it under the run, marked. Processes that were forked but started no program (a subshell) are skipped. |
| `replaced` | `true` when the program took over its parent's process with `exec`. The parent then has no `exit` of its own; its process ends with this program. |
| `pid`, `ppid`, `uid` | As the kernel saw them. `ppid` can name another process than the one that started this: use `parent`. Pids are reused; identify a start by its `seq`. |
| `exe` | The program file. For a script it is the interpreter. For a program started through the dynamic loader, the loader. The agent cannot make the kernel report another file, unlike `argv`; what the program did with it is another question ([limits](limits.md#process-recorder-limits)). |
| `argv` | The command line. The agent can falsify it ([limits](limits.md#process-recorder-limits)). Invalid UTF-8 is replaced by U+FFFD. For a script the kernel puts the interpreter in front. The start of a microbox secret placeholder, `microbox-placeholder-`, is written as `microbox_placeholder_`, because the runtime blocks placeholders sent to the host service. |
| `argv_truncated` | `true` when the command line was cut at 128 KiB. |

The start with `parent` 0 is `setpriv` with `uid` 0, the entrypoint's step from root to the agent user; the agent's command replaces it.

**`exit`**: the process of a start ended.

```json
{"type": "exit", "seq": 9, "time_ms": 1798061076187, "start": 7, "outcome": {"code": 2}}
```

`start` is the `seq` of its start. The record is sent once the process is gone, normally within 0.3 s; `time_ms` is when it said that it ends. `outcome` is `{"code": <0 to 255>}`, `{"signal": <n>}` after a signal that dumps core (such as a segmentation fault, but not `SIGQUIT`), or `"unknown"`: the process is gone without an exit call the kernel reported, in practice killed by another signal such as `SIGKILL` or `SIGTERM`. A program also ends as `"unknown"` when the kernel started it in a process that another thread was just ending: its `execve` succeeded, so it has a `start` with `replaced`, but none of its code ran. When the kernel reports different ends for one process, because two threads called `exit_group` with different codes, crashed with different signals, or one crashed while the other called it, the outcome is `"unknown"` too. If the kernel reported no end, `time_ms` is when it was noticed, normally within 0.3 s.

**`lost`**: at least `count` reports of the kernel (starts, forks or exits) are missing, or so many processes came and went at once that two could have been confused.

```json
{"type": "lost", "seq": 10, "time_ms": 1798061077000, "count": 3}
```

**`end`**: the last record. The agent's command has ended, its remaining processes were ended, and everything the kernel reported was sent.

```json
{"type": "end", "seq": 11, "time_ms": 1798061078000, "starts": 5, "lost": 3, "left_running": 0}
```

`starts` and `lost` are the run's totals. `left_running` is the number of agent processes that could not be ended; normally 0. If it is not, the run fails.

## Handling the records

Command lines are written by an untrusted agent: escape them wherever they are shown. They can hold anything from the workspace, personal data and secrets committed there included, so treat them like source code. AMP keeps them on the machine.

## When a recording is complete

Exactly when `end` arrived, every `seq` up to it is there, and its `lost` and `left_running` are 0. Anything else has to be shown as incomplete:

- **No `end`**: the box was destroyed while the agent ran (a limit, `stop --all`), or the recorder ended early.
- **`lost` greater than 0**: the box started programs faster than the recorder could follow for a longer time.

The records say what the box's kernel saw. What they cannot show: [limits.md](limits.md#process-recorder-limits).
