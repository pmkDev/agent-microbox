# Limits

What agent-microbox does **not** protect against, and what the PoC deliberately leaves out. Knowing the edges is part of the security model.

## Security limits

- **Malicious but valid patches.** The patch validator rejects dangerous paths and symlinks, but a patch that is valid code with harmful intent is caught only by human PR review. Branch protection with a required human approval is the last line.
- **Raw TCP denials are not logged.** The runtime logs DNS, TLS, UDP and ICMP denials, but not plain TCP connections without TLS/SNI. Mitigation: policies allow hostnames only, so all allowed traffic passes DNS/TLS. ([ADR-0003](adr/0003-egress-events-from-runtime-log.md))
- **Allowed destinations receive what they are sent.** A substituted secret reaches its bound host; that host can misuse or reflect it. Keep secret bindings to exactly one host and the narrowest header list.
- **Event format depends on the runtime's debug output.** Upgrades are gated by the contract test; an unnoticed format change is possible only between tests.
- **The guest can read the whole workspace.** Anything committed to the repository is visible to the agent.
- **The host is trusted.** A compromised host, runtime or CLI defeats the model.

## Platform limits

- **KVM is required.** No KVM, no box: plain container platforms and hosts without nested virtualization cannot run boxes. There is no weaker fallback.
- **microsandbox cloud is not supported.** TLS inspection, the outbound proxy and host sockets are local-only there, and secret values would be sent to the provider.
- **WSL2** is planned after the PoC (M5) and depends on nested virtualization on the developer machine.

## Credential limits

- **Header-only, long-lived credentials.** API keys and Claude Code `setup-token` tokens work. Interactive OAuth logins that refresh inside the guest do not, by design. Agents with subscription logins and no long-lived token (e.g. Codex with ChatGPT login) need host-side refresh later.

## Not in the PoC

Codex image, broker VM, Docker-in-CI, OpenTelemetry export, time-to-first-token and cost metrics, per-destination traffic volume, own egress proxy.

## Exit path from microsandbox

If the runtime has to be replaced: implement another `SandboxRuntime` adapter (libkrun directly, Firecracker or Cloud Hypervisor) and move enforcement and event generation into an own egress proxy. The rest of the CLI is unaffected. ([ADR-0002](adr/0002-microsandbox-behind-an-adapter.md))
