# ADR-0007: No KVM, no box

- Status: accepted
- Date: 2026-12-01

## Context

The original plan considered a fallback mode with weaker isolation where KVM is unavailable. A fallback that can be enabled will eventually be enabled.

## Decision

- Without `/dev/kvm` the CLI aborts. There is no `--insecure` mode.
- Tests are layered: L1 unit tests run anywhere; L2 integration and L3 end-to-end need KVM and **fail** (never skip) without it.
- CI runs on GitHub-hosted `ubuntu-latest` runners with `/dev/kvm`; no container layer in the PoC.

## Consequences

Some environments (plain container platforms, hosts without nested virtualization) cannot run boxes at all. That is intended.
