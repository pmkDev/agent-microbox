# runtime.log fixture, microsandbox 0.8.7

`contract.log` holds real host-side `runtime.log` lines of the L2 contract test on a GitHub-hosted `ubuntu-latest` runner ([job](https://github.com/pmkDev/agent-microbox/actions/runs/52397973673/job/162079417686)), runtime log level `debug`, in the order they were logged: every `microsandbox_network` line of the main contract box, and as the first line one of the host service's box. Lines are verbatim.

What changed since [0.8.4](../microsandbox-0.8.4/README.md): the two lines of a denied DNS query mostly carry the same timestamp (another box of the same job had a pair 1 µs apart), and the ICMP notice says "echo backend" instead of "echo sockets". The formats the parsers read are the same, so the tests read both directories; the lines of the strict hostname policy exist only in the older one.

When the pinned runtime changes, add a new directory instead of editing this one.
