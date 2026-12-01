# ADR-0003: Egress decided by the runtime, events parsed from its log

- Status: accepted
- Date: 2026-12-01

## Context

microsandbox enforces egress but offers no structured event API. Denials (DNS, TLS, UDP, ICMP) appear only as debug-level tracing lines in the host-side `runtime.log`; secret violations as warnings. Raw TCP denials without TLS/SNI produce no dedicated line. The deny-by-default workflow needs every blocked attempt as data.

## Decision

- The runtime is the single enforcement point. The CLI translates our policy into runtime rules; there is no second rule set.
- The CLI runs the runtime with debug tracing and turns `runtime.log` lines into versioned JSONL events on the host.
- Only hostname rules are allowed, so allowed traffic always passes DNS/TLS where denials are logged.
- A contract test provokes every denial type and asserts the resulting event, so format changes fail CI.
- Guest-side logs are never a source of events.

## Consequences

Raw TCP denials remain unlogged (documented limit). Upstream structured policy events would replace the parser. Growth path: own Rust egress proxy when per-destination volume or runtime independence is needed.
