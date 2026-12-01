# runtime.log fixtures, microsandbox 0.8.4

Real host-side `runtime.log` lines captured by the M0 spike (#4) on GitHub-hosted `ubuntu-latest` (Ubuntu 26.04, kernel 7.0 azure), runtime log level `debug`. Lines are verbatim. `dns-denied.log` keeps the runtime's duplicate lines (each denied query is logged twice), so the parser must deduplicate; the other files list each distinct line once.

| File | Content |
|---|---|
| `dns-denied.log` | denied DNS lookups (explicit deny rule, not-allowed name, exfiltration-style name) |
| `tcp-denied.log` | denied TCP/TLS connections by domain policy (`source="sni"` / `"cache"`, incl. raw TCP and the metadata endpoint) and by strict hostname policy |
| `tls-intercept-allowed.log` | an allowed HTTPS connection with TLS interception |
| `icmp-relay-disabled.log` | startup notice that the ICMP relay is unavailable on the runner (no per-packet lines exist) |

Used by the runtime-log parser tests (ticket 04) and the contract test (ticket 11). When the pinned runtime changes, add a new directory instead of editing these.
