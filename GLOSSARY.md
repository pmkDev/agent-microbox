# Glossary

| Term | Meaning | Avoid |
|---|---|---|
| **Box** | One microVM running one agent for one task. Created per run, destroyed after it. | container, sandbox (when meaning ours) |
| **Runtime** | The microVM layer underneath (today: microsandbox). Reached only through the `SandboxRuntime` interface. | |
| **Private copies** | The runtime and `cosign` that an installation brings along in `microbox-private` beside the program, for this `microbox` only ([ADR-0018](docs/adr/0018-installation-with-private-copies.md)). | bundled tools, vendored |
| **Update** | A newer release of `microbox` installed beside the one that runs, by that release's signed `install.sh` ([ADR-0020](docs/adr/0020-an-update-is-the-signed-install-script.md)). | upgrade, self-update |
| **Agent** | A coding agent running inside the box (Claude Code first). Untrusted. | |
| **Agent image** | Signed OCI image with exactly one agent, built on the base image (`microbox-base` → `microbox-claude`). | |
| **Profile** | Reusable, reviewed policy building block in this repo (`profiles/*.toml`), e.g. `offline`, `llm-anthropic`. | |
| **Project policy** | `.microbox.toml` in a consuming repo. Selects and narrows profiles, adds entries with a `reason`. Read from the base commit only. | config (ambiguous) |
| **Approval** | The user's yes to the exact content of a repository's project policy, kept on the user's machine. `microbox claude` asks for it ([ADR-0019](docs/adr/0019-a-yes-before-a-project-policy-applies.md)). | trust, consent |
| **Effective policy** | Profiles merged with the project policy for one run. | |
| **Allow entry** | One opened hostname (or limit increase) with its `reason`. | whitelist |
| **Host service** | The one service on the host's loopback a profile may open: a port, the CA its certificate is verified against, and a `reason`. The box reaches it as `host.microsandbox.internal:<port>` ([ADR-0012](docs/adr/0012-host-service-entry.md)). | host rule, sidecar rule |
| **Process recorder** | The root program in the agent image that reports every process start of a box to the box's host service ([ADR-0014](docs/adr/0014-process-recorder.md)). | audit log, tracer |
| **Process start** | One program started in the box, with its command line, parent, time and exit code. | command (as a noun), exec |
| **Denial** | A request the runtime refused and logged (DNS, TCP/TLS, secret violation). | block (as a noun) |
| **Event** | One structured JSONL record produced on the host (denial, lifecycle, hook result, summary). | log line |
| **Placeholder** | What the guest sees instead of a secret value. The report of `microbox demo` calls it the stand-in. | fake secret |
| **Secret reference** | Where the host fetches a real value from (`env`, `keepassxc`, `keyring`, `prompt`). Never the value itself. | |
| **Credential store** | The desktop's own store for passwords (Secret Service, such as GNOME Keyring), which the source `keyring` reads. | keychain, wallet |
| **Secret violation** | A placeholder sent to a destination it is not bound to. | |
| **Base commit** | The reviewed commit a run starts from. Workspace and project policy come from it. | |
| **Workspace** | Clean checkout of the base commit, copied into the box. | working dir |
| **Toolchain bundle** | One signed package holding one language's tools in one exact version (`python@3.13.18`), copied into the box beside the workspace ([ADR-0013](docs/adr/0013-toolchain-bundles.md)). | toolchain image, mount |
| **Agent bundle** | One agent program in one exact version, downloaded from its maker, checked against a checksum compiled into `microbox`, and copied into the box. Unlike a toolchain bundle, this project does not publish or sign it ([ADR-0017](docs/adr/0017-agent-bundles.md)). | agent image, plugin |
| **Recipe** | What `microbox` knows about one agent, compiled in: where its bundle comes from and its checksum, root's settings, its profile and its command line. | config, manifest |
| **Prepared packages** | A folder of packages the caller of a run has already downloaded and checked, copied into the box for an offline installation (INV-05). | package cache, mount |
| **Image store** | A local directory with signed agent images and toolchain bundles, filled by `microbox fetch`, from which a run starts without network. Nothing in it is trusted; every run checks what it takes ([ADR-0015](docs/adr/0015-image-store.md)). | image cache, mirror |
| **Copy-in** | Streaming a toolchain bundle, an agent bundle, prepared packages or the workspace into the box as a tar archive at start. | mount |
| **Patch** | The only artefact leaving the box: a diff against the base commit, validated before use. | output, result |
| **Demo** | `microbox demo`: a run of a hostile script that ships with `microbox`, on an invented repository with a made-up key, and the report of what stopped it. | example run |
| **Setup** | `microbox setup`: a look at everything that `microbox` needs on the machine, and the steps that bring what is missing. | wizard, doctor, installer |
| **Finding** | One thing that the setup looked at, and how it is: ok, missing, needs a new login, a notice, or unknown. | check result, issue |
| **Step** | One change of the setup to the machine, with its commands and the way to undo it. It needs the user's yes. | fix, action |
| **Hook** | External host command run on a lifecycle event (`pre-start`, `on-violation`). | plugin |
| **Contract test** | L2 test that provokes each denial type and checks the resulting event, so runtime log format changes fail CI. | |
| **L1 / L2 / L3** | Test layers: unit (no KVM), integration (real VM), end-to-end (real agent). | |
| **Short form** | `microbox claude "<task>"`: a `microbox run` whose choices (base commit, profile, agent, image) are made. | wrapper, quick mode |
| **Factory** | Future: trigger + profile + agent + task + evals, running many boxes. Out of scope for the PoC. | |
