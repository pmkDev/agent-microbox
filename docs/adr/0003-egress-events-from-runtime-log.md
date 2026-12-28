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

Raw TCP denials remain unlogged (documented limit; corrected by the M0 update below: raw TCP is logged, non-DNS UDP and ICMP are not). Upstream structured policy events would replace the parser. Growth path: own Rust egress proxy when per-destination volume or runtime independence is needed.

## Update after M0 (2026-12-01)

Observed on microsandbox 0.8.4 (fixtures under `tests/fixtures/runtime-log/`):

- DNS denials: `microsandbox_network::engine::dns::forwarder: DNS query denied by network policy domain=<name>` (logged twice per query).
- TCP/TLS denials, including raw TCP to an IP: `microsandbox_network::engine::tcp::proxy: TCP egress denied by domain policy dst=<ip>:<port> source="sni"|"cache"`, and `TCP egress denied by strict hostname policy sni="<name>" dst=<ip>:<port>`. Some lines carry only the IP. The parser can map it to a name from DNS answers (`RuntimeLogParser::learn_name`), but microsandbox 0.8.4 neither logs nor exposes DNS answers, so such events name the IP ([limits](../limits.md)).
- TLS denied for a not-allowed SNI (recorded by the L2 contract test): `microsandbox_network::engine::tls::proxy: TLS egress denied by domain policy sni=<name> dst=<ip>:<port>`.
- TLS denied under a policy that has a host service but no hostname rule: `microsandbox_network::engine::tcp::deny: TLS egress denied by default policy sni=<name or ip> dst=<ip>:<port>`, on intercepted ports only. Other refused TCP connections produce no denial line under such a policy ([limits](../limits.md)). (Added 2026-12-28, #34.)
- Allowed TLS with interception: `microsandbox_network::engine::tls::proxy: TLS intercept sni=<name> dst=<ip>:<port> ...`.
- Non-DNS UDP and ICMP produce no denial line (ICMP relay is disabled on GitHub-hosted runners). The earlier assumption that raw TCP is unlogged was wrong; the gap is UDP and ICMP and, under a policy without a hostname rule, most TCP (#34).

See also [ADR-0010](0010-allowed-names-only-tls-interception.md).
