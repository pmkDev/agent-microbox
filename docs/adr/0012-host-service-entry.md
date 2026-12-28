# ADR-0012: One typed host-service entry for a loopback service (refines INV-10)

- Status: accepted (owner decision, Philipp, 2026-12-19)
- Date: 2026-12-19

## Context

INV-10 allows hostname rules only. A consumer that runs microbox in a Kubernetes pod needs the box to reach exactly one service: a forwarder container in the same pod, listening on the pod's loopback. A box cannot reach it by a hostname:

- microsandbox 0.8.4 refuses names whose last label is `local` (`*.svc.cluster.local`) and drops DNS answers with private addresses (rebind protection), so an in-cluster name gets NXDOMAIN. Turning either protection off would weaken every allowed name.
- An IP or CIDR rule would reach the pod network, which INV-10 forbids for good reasons.

The runtime has a narrower mechanism: the box reaches the host's loopback as `host.microsandbox.internal:<port>`. It takes three runtime settings: a TCP allow rule for the runtime's host group (its per-box gateway addresses) on one port, TLS interception on that port, and a CA certificate trusted for the upstream `host.microsandbox.internal` only. Until now only the L2 contract test used it, behind the `l2` feature (`MicrosandboxRuntime::with_host_upstream`).

Facts from microsandbox 0.8.4 that shape the entry:

- A host-group rule is also honoured for DNS queries, subject to its protocol and port. A TCP rule on port 53 (DNS over TCP) or 853 (DNS over TLS) would let every name resolve (INV-14).
- The host alias resolves inside the runtime; it needs no domain rule.
- Secret substitution towards the host alias works like towards any other host (the contract test relies on it), so a binding to the host alias would send a real value there.

## Decision

- A **profile** may contain one `[host_service]` table: `port` (1 to 65535, not 53, 443 or 853), `upstream_ca` (`file:<absolute path>` of a PEM CA certificate on the host) and a non-empty `reason`. Nothing else: no host, no address, no range, no second port. Unknown keys are errors.
- **A project policy cannot set it** (INV-12): opening a path to the host is a decision for a reviewed profile in this repository, not for a consuming repository. A project policy may still select a profile that has one. Two selected profiles that both open a host service are rejected; a run has at most one.
- The box reaches it as `host.microsandbox.internal:<port>`. The adapter turns it into exactly the three runtime settings above, on the production path, without the `l2` feature. TLS interception is on whenever a host service is open (INV-15); the runtime verifies the service's certificate against `upstream_ca` and terminates TLS on that port.
- **No substitution on the host service.** The loader rejects `host.microsandbox.internal`, and every name in `microsandbox.internal`, as an egress hostname, an `egress.exclude` entry and a secret host. A placeholder sent there is blocked as a secret violation like at any unbound host.
- The CA is referenced, never inlined; PEM in config is rejected as token-shaped (INV-21). Before the box starts, the adapter checks that the file holds a PEM certificate and no private key.
- `MicrosandboxRuntime::with_host_upstream` stays as an `l2`-only test helper (it binds a secret to the host, which the policy never does). It uses the same code path; a box cannot have both.
- INV-10 names this entry as its one exception. The L1 policy and `BoxPlan` tests and the L2 contract test (`the_host_service_is_one_host_port_verified_against_its_own_ca_without_substitution`) prove it.

## Consequences

- INV-10 reads "hostname rules only, plus at most one typed host service from a profile (ADR-0012)". No IP, CIDR, wildcard or `all` rule becomes possible.
- A consumer ships its own profile in this repository (a reviewed PR) with a fixed port and CA path, and mounts the CA at that path on the host.
- What the service does with the requests it receives is outside the box's protection, as for any allowed destination ([limits](../limits.md)). It runs on the host's loopback, so its exposure is the consumer's responsibility.
- The runtime terminates TLS on the port, so plain TCP or HTTP to it does not reach the service as such; the host can read the traffic, as for every intercepted destination (ADR-0010).
- **Revisit on every runtime upgrade**: the contract test pins reachability on the configured port only, denial of another loopback port, verification against the scoped CA and the blocked placeholder. 0.8.7 (2026-12-28): unchanged, the contract test passes.
