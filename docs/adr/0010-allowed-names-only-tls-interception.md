# ADR-0010: Resolve allowed names only, intercept TLS for allowed hostnames

- Status: accepted
- Date: 2026-12-01

## Context

The M0 spike (#4) showed two runtime behaviours that the policy has to account for:

- With a blanket DNS allow (`allow@dns`), the box resolves **any** name, even with default-deny egress. A hijacked agent could exfiltrate data by looking up names under a domain it controls. Without `allow@dns`, names covered by a domain rule still resolve, every other name gets NXDOMAIN and a host-side denial line, and DNS queries sent directly to an external resolver (`1.1.1.1:53`) are answered by the runtime's gateway under the same policy.
- In strict hostname mode (the default), an allowed hostname over HTTPS is still denied unless TLS interception is enabled. With interception, the allowed request succeeds; the runtime CA is provided at `/.msb/tls/ca.pem` and allowed connections are logged too.

## Decision

- Policies never contain `allow@dns`; the loader rejects it. Names resolve only through domain allow rules.
- TLS interception is enabled for every box whose effective policy allows a hostname. Images trust the runtime CA, proven by a test.
- Allowed TLS connections are turned into events as well, as input for a later unused-entry audit.

## Consequences

DNS is no exfiltration channel beyond the allow list. The runtime terminates TLS for allowed destinations, so the trusted host can read that traffic; this is required anyway for hostname policy and secret substitution and is listed in `docs/limits.md`.
