# ADR-0005: Read-only workspace with overlay, patch-only output

- Status: superseded by [ADR-0009](0009-copy-in-workspace.md) (workspace part); the patch rules below still apply
- Date: 2026-12-01

## Context

A read-write mount of the host checkout lets a hijacked agent plant git hooks, `.git/config` entries (`core.fsmonitor`, filters) or symlinks that execute or resolve on the host later. Copying the repository in is safe but slow for large repositories (estimated: noticeable from ~10k–100k files, a bottleneck beyond ~100k files or ~5 GB).

## Decision

- The host creates a clean worktree of the base commit and mounts it read-only and `noexec`.
- The guest works on an overlayfs whose upper layer lives on the VM disk.
- Only a patch against the base commit leaves the box. Patches touching `.git/` or `.github/workflows/`, adding symlinks or exceeding the size limit are rejected.
- The patch is applied in a separate clean checkout with hooks disabled.
- If the guest kernel lacks overlayfs, copy-in via tar stream is the fallback (performance only, same security).

## Consequences

Start time is independent of repository size, and the host never processes files written by the box. Malicious but valid patches are caught only by human review (documented limit).
