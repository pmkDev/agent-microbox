# ADR-0009: Copy-in workspace, no host mount

- Status: accepted
- Date: 2026-12-01
- Supersedes: the workspace part of [ADR-0005](0005-read-only-workspace-patch-only-output.md)

## Context

ADR-0005 planned a read-only, `noexec` virtiofs mount of a clean worktree with overlayfs on top inside the guest, so that start time would not depend on repository size. The M0 spike (#4) showed: the read-only mount itself works, but writes through overlayfs over that virtiofs mount fail with `Permission denied` for an upper layer on tmpfs, on an owned directory and on an owned ext4 disk. Copy-in via a tar stream into the box was measured at 0.7 s for 2k files, 12.9 s for 50k files / 393 MB and 40.1 s for 150k files / 1.8 GB.

## Decision

- The host creates a clean worktree of the base commit and streams it into the box as a tar archive. The box gets **no host mount**.
- The patch is produced inside the box against the base commit and treated as untrusted data on the host; the patch rules of ADR-0005 (reject `.git/`, `.github/workflows/`, symlinks, oversize; apply only in a separate clean checkout with hooks disabled) stay unchanged.
- The box disk limit covers the workspace copy and the agent's writes.
- A zero-copy overlay workspace is a later optimization, not part of the PoC.

## Consequences

The box loses its only host filesystem path, which removes virtiofs from the attack surface and the uid-mapping question from the PoC. Each run pays the copy time (seconds for typical repositories, about 40 s for very large ones) and the disk space of one copy.
