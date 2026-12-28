# ADR-0011: Accept the runtime channel `/.msb` as the one host share

- Status: accepted (owner decision, Philipp)
- Date: 2026-12-02

## Context

INV-30 says the box has no host mount ([ADR-0009](0009-copy-in-workspace.md): the workspace is copied in). M0 and the L2 contract test showed one share that microsandbox 0.8.4 always adds:

- The runtime mounts a read-write virtiofs share (tag `msb_runtime`) at `/.msb`, backed on the host by `<microsandbox home>/sandboxes/<box>/guest-state` (with microbox: inside the box's own runtime home `<microsandbox home>/mb/<id>`). It is the runtime's own control channel: the runtime writes the TLS CA (`tls/ca.pem`, needed for ADR-0010) and scripts into it and reads the guest agent's heartbeat from it.
- It is hard-wired in the runtime. Neither the SDK nor the runtime configuration of 0.8.4 can remove it or make it read-only.
- Observed properties, pinned by the L2 contract test (`runtime_channel_contract` in `crates/microbox-microsandbox/tests/contract.rs`):
  - it is the only virtiofs mount in the guest;
  - the unprivileged agent user cannot create, change, remove, rename, link or chmod anything in it;
  - guest root can write, but only into that per-box directory, capped by the runtime's quota (16 MiB; a 32 MiB write fails);
  - no device node and no set-id file written by guest root appears as such on the host;
  - `..`, `cd ..` and symlinks planted in it do not reach anything next to or above the directory, and destroying the box does not follow such links;
  - it holds no secret value (only placeholders reach the guest, INV-20).

## Decision

- `/.msb` is accepted as a permanent, narrowly characterised exception to INV-30: the only host filesystem the guest can reach, a per-box directory owned by the runtime, never a workspace or user path.
- Every property above stays pinned by the contract test. A change in any of them fails L2 and reopens this decision.
- Nothing of microbox's own goes through it: no workspace, no output, no secret. The patch still leaves the box only through the runtime's exec channel (INV-31).
- The image login state scan skips `/.msb` (runtime state, not image content).

## Consequences

- INV-30 reads "no host mount except the runtime channel `/.msb` (this ADR)"; `docs/limits.md` lists it as an accepted limit.
- Guest root can store up to the quota on the host while the box runs; the directory is removed with the box home on destroy (INV-23) and by the cleanup of leftovers (INV-42).
- **Revisit on every runtime upgrade** (the pinned version moves only through a reviewed PR, INV-03): if the runtime offers a read-only or no control channel, use it and drop the exception.

## Reviews

- **0.8.7 (2026-12-28):** unchanged. The runtime still always mounts the read-write share `msb_runtime` with the 16 MiB quota (`microsandbox-runtime`, `runner/vm.rs`), and neither the SDK nor its configuration can remove it or make it read-only. The contract test still holds for every property above.
