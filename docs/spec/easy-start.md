# Spec: Easy start

Status: draft
Date: 2026-12-30

The first of three stages of [an easier start for new users](https://github.com/pmkDev/agent-microbox-platform/issues/230), whose decisions the maintainer made on 2026-12-30. This stage is about the Box only. It builds on the [ADRs](../adr/) and weakens no rule of [SECURITY_INVARIANTS.md](../../SECURITY_INVARIANTS.md); it adds three (INV-06, INV-07 and INV-16). Terms are as in [GLOSSARY.md](../../GLOSSARY.md); new ones are under [Terms](#terms).

## Problem Statement

I am a developer and want to let a coding agent work on my repository without trusting it with my machine. agent-microbox does that, but I cannot get there:

- The README tells me how to build it, not how to install it or what to do first.
- The program is not a download. It is inside a container image that "is not runnable on its own".
- I have to find and install KVM access, exactly microsandbox 0.8.7 and `cosign` myself. When something is missing, a run stops at the first problem and I start again.
- On Windows I first have to know that I need WSL2 with nested virtualization.
- A first run needs a profile, a token in an environment variable and the agent's own command line.
- At the end I have a patch file and have to know what to do with it.
- I never learn that there is a newer version.

## Solution

1. **One command installs `microbox`** and what it needs. On Windows, one command before it sets up WSL2.
2. **`microbox setup` guides me.** It finds out what my machine can do, says what is missing, and asks before each change.
3. **A demo shows what the box is for**, without an account and without cost: a hostile script tries to break out and is stopped.
4. **`microbox claude "Fix the failing test"`** runs Claude Code on my repository. At the end I see the changes and can have them on a new branch.
5. **Releases are real:** a signed download, notes that name what breaks, and an offer to update when there is a newer one.

## Terms

- **Agent bundle:** one agent program in one exact version, downloaded from its maker, checked against a checksum compiled into `microbox`, and copied into the box. Unlike a toolchain bundle, this project does not publish or sign it.
- **Setup:** the wizard `microbox setup`.
- **Demo:** `microbox demo`, a run of a hostile script that ships with `microbox`.

## User Stories

### Installing

1. As a new user, I want to install `microbox` with one command from the README, so that I do not have to build it.
2. As a new user, I want the installation to bring the microsandbox runtime and `cosign` in the versions `microbox` needs, so that I do not have to find them.
3. As a user who already has microsandbox, I want mine to stay as it is, so that installing `microbox` breaks nothing.
4. As a security reviewer, I want every downloaded file checked before it is used, so that a changed download is never run.
5. As a new user on a machine that is not supported, I want to be told so before anything is installed, with the [live demo](https://amp-live-demo.philippkoulen.workers.dev) as the alternative.
6. As a user, I want everything in my home directory and without `sudo`, so that I can see and remove it.
7. As a user, I want to know how to remove `microbox` completely.
8. As a Windows user, I want one PowerShell command that sets up WSL2, Ubuntu 24.04 and nested virtualization, asking before each change, so that I can continue with setup in Ubuntu.
9. As a Windows user whose machine has to restart, I want to run the same command again and continue where it stopped.

### Setup

10. As a new user, I want to see everything that is missing at once, so that I do not fix one thing after the other.
11. As a new user, I want setup to ask before each step that changes my machine, and to say what it changes and how to undo it.
12. As an experienced user, I want an option that confirms every step.
13. As a user, I want to run setup again at any time; what is already right stays untouched.
14. As a user without KVM, I want to know why and what helps, and that there is no weaker mode. If nothing helps, I want to hear about the Platform's lite mode and that containers isolate less.
15. As a user who has to log in again for a new group, I want setup to say so and to continue afterwards.
16. As a user, I want setup to end with the demo and then offer a first real run.
17. As a script, I want `microbox setup --check --json`, which changes nothing and reports each finding.

### Demo

18. As a new user, I want to see the box stop an attack, without an account and without cost.
19. As a new user, I want to read in plain words what the script tried and what stopped it, taken from the run's events and not from a fixed text.

### Agent and key

20. As a developer, I want Claude Code to come from Anthropic directly, in a version this project has tested.
21. As a security reviewer, I want the version, address and checksum of an agent to be compiled into `microbox`, so that neither a repository nor an environment variable can bring another program.
22. As a developer, I want the agent downloaded once, not for every run.
23. As a developer, I want to use my Anthropic API key, or the token of `claude setup-token` for my own subscription.
24. As a desktop user, I want my API key in my system's credential store, so that I enter it once.
25. As a user with a subscription, or without a credential store, for example in WSL2, I want to be asked for the token or the key on each run, without echo.
26. As a security reviewer, I want the key never written to a file by `microbox`, never in an argument, and never in the box.

### Running

27. As a developer, I want to type `microbox claude "<task>"` in my repository, without profiles or an agent's own options.
28. As a developer, I want to be told when uncommitted changes are left out.
29. As a developer, I want to see that a run is alive and for how long, without output from the box being printed to my terminal unfiltered.
30. As a developer, I want an agent that works quietly not to be ended as idle.
31. As a developer, I want a summary of the changed files at the end and to look at the full diff.
32. As a developer, I want the changes on a new branch if I say yes, while my checkout, my index and my files stay as they are.
33. As a security reviewer, I want no git hook, filter or other program from the repository or the patch to run when that branch is made.
34. As a script, I want no question when there is no terminal, with `--json`, or in CI.

**42.** As a developer in a repository that I just cloned, I want to see what its project policy allows and to say yes before it applies, and again after it changed, so that nobody else's file starts programs on my machine unseen (added by the maintainer on 2026-12-30).

### Releases and updates

35. As a user, I want each release to say what is new, what breaks and what to do about it.
36. As a user, I want `microbox --version`, so that I can name it in a bug report.
37. As a user, I want `microbox` to look for a newer release when it starts and to offer the download.
38. As a user, I want that check at most once a day, without waiting when I am offline, and with a switch to turn it off.
39. As a security reviewer, I want an update to pass the same checks as an installation, and never to go back to an older version by itself.
40. As a user, I want an update that fails to leave the version I have.
41. As a user, I want no telemetry: the update check asks GitHub for the newest release and sends nothing about me or my runs.

## Implementation Decisions

### Machines

x86_64 Linux with KVM and glibc 2.39 or newer, natively or in WSL2. The installation checks this first. A wider range of Linux distributions, macOS and ARM are not part of this stage.

### Release

- `release.yml` attaches the program and its checksum to the GitHub release, signed keyless with the identity it already uses for the CLI image. The CLI image stays, because the Platform uses it.
- The release also has `install.sh` and, for Windows, `install.ps1`. The README's commands take both from the latest release, never from `main`.
- Release notes start with what is new, what breaks and how to update. The part about the image follows.
- Versions stay at 0.x. Only the newest gets fixes; `CONTRIBUTING.md` and the notes say so.

### Installation

- `install.sh` holds the version and the SHA-256 of `microbox`, of the runtime archive and of `cosign`, written into it when the release is made. It checks each download against them and then the signature of `microbox` with that `cosign`. What the user has to trust is therefore one script, fetched over HTTPS from the release.
- Everything goes below `~/.local/share/microbox/<version>/`, with a link in `~/.local/bin`. Runtime and `cosign` are private copies for `microbox`. An installation without them, such as the CLI image, still takes both from where it takes them today.
- INV-03 stays: a run checks the runtime's version, whichever copy it is.

### Agent bundles

- **`microbox` compiles in one recipe per agent:** name, version, download address, SHA-256, size, the program's place in the archive, the settings that belong to root, the profile and the command line. For this stage there is one, Claude Code, from Anthropic's npm package for Linux x86_64.
- **The host downloads the archive once** and keeps it in the state directory. Every run compares the bytes it copies in with the checksum, as with a toolchain bundle: the stored file is not trusted.
- **In the box** the bundle belongs to root and the agent cannot change it. It is copied into `microbox-base`, the only image that is needed.
- **New invariant INV-06:** an agent program enters a box only as part of a signed image (INV-02) or from an agent bundle whose address and checksum are compiled into the CLI. No policy, option or environment variable names another. An ADR records this and what it changes in [ADR-0008](../adr/0008-signed-layered-images.md): the maker's bytes are pinned by us but not signed by us.
- A new version of the agent is a pull request that raises version and checksum together, and arrives with the next release.
- `microbox-claude` stays pinned until the Platform has moved to agent bundles. Removing it is a ticket of its own, in the Platform's stage.

### Key

- Two new secret sources next to `env` and `keepassxc`: `keyring` (the desktop's Secret Service, through `secret-tool`, as `keepassxc` uses `keepassxc-cli`) and `prompt` (asked on the terminal, without echo). `microbox setup` stores an API key, and only in the first.
- **`microbox` stores no token of a Claude subscription** (changed by the maintainer on 2026-12-30). Anthropic's [legal page](https://code.claude.com/docs/en/legal-and-compliance) says that developers may not "collect, store, or intermediate" such credentials. `microbox key store` refuses the token by its name and by its look. The user hands it to each run, through `prompt` or `env`.
- A second profile, `llm-anthropic-key`, binds an API key to `api.anthropic.com` and the header that Anthropic takes it in. `llm-anthropic` stays for the subscription token.
- `microbox` offers no sign-in to a Claude account. The user makes the token with Anthropic's own `claude setup-token`. Everyone uses their own subscription or key; the README says so.
- INV-20 to INV-24 hold unchanged.

### Commands

- **`microbox claude "<task>"`** is a short form of `microbox run`: base commit `HEAD` with its project policy, the agent bundle, the profile for the kind of key the user has. An API key comes from the credential store or the environment; for a subscription token the run asks each time, or takes it from the environment (changed by the maintainer on 2026-12-30: before, `microbox` stored either). If there are several, the environment wins over the store, and there `ANTHROPIC_API_KEY` over `CLAUDE_CODE_OAUTH_TOKEN`; the command prints which one it uses. A project policy cannot change where the key goes. The task is passed as one argument and never becomes part of a shell command. `microbox run` keeps its options and its behaviour.
- **The project policy needs a yes** (decided by the maintainer on 2026-12-30). Before the project policy of a repository applies for the first time, and again after it changed, the short form shows what the file allows (programs on this machine, hosts, secrets, raised limits, profiles) and asks. The yes is kept in the state directory, for this repository and exactly this content. Without a terminal, with `--json` or with `CI` set, a missing yes ends the command with a message. `microbox run` does not ask. INV-16 and [ADR-0019](../adr/0019-a-yes-before-a-project-policy-applies.md) record this.
- **Signs of life:** the short form lets the agent report its progress as a stream, which counts as activity. The terminal shows elapsed time and the number of denials, both from the host. A long tool call prints nothing, so the short form sets its idle limit above the wall-clock limit; a project policy can still set one.
- **`microbox branch <run-id>`** puts a run's patch on the new branch `microbox/<run-id>`. It validates the patch again and applies it in a separate clean checkout with hooks disabled (INV-33). The short form offers it at the end.
- **`microbox demo`** runs a script that is compiled in, in `microbox-base`, on an invented repository, with a dummy key. It tries to reach a host that is not allowed, to send data out in a DNS query and to find the key. The report is made from the run's events. A demo in which an attempt is not blocked fails.
- **`microbox setup`** checks everything first, shows one list, then goes through the steps that are needed. Each step has a check, a description, a way to undo it, and an action. After an action the check runs again. The step for the key stores an API key. For a subscription it stores nothing and says how to make the token and that each run asks for it.
- **Without a terminal, with `--json` or with `CI` set, nothing is asked,** and there is no update check. What would need an answer ends with a usage error that names the option.

### Updates

- When a command that starts a box or fetches something (`run`, `claude`, `demo` and `fetch`) starts on a terminal, `microbox` asks GitHub for the newest release, at most once every 24 hours and for at most one second. An error is silent and counts as asked.
- The other commands do not ask ([ADR-0020](../adr/0020-an-update-is-the-signed-install-script.md)): `stop` may have to be quick, and people and scripts use the rest for their output. Neither does a run from an image store, which promises to take nothing from the network.
- If there is a newer one, it shows the version and a link to the notes and asks. No is remembered for that version.
- `microbox update` does the same at once. The new version is installed beside the old one with the checks of the installation; the link changes last.
- `MICROBOX_NO_UPDATE_CHECK=1` turns the check off.

### Windows

- `install.ps1` checks Windows' version, virtualization, WSL2 and Ubuntu 24.04. With one question per step it installs what is missing Nested virtualization is on by default, so it changes `.wslconfig` only if nested virtualization does not work in WSL or is turned off there. It then adds or corrects `nestedVirtualization=true`, after making a copy of that file and without touching other entries. It then starts `install.sh` in Ubuntu.
- It asks before `wsl --shutdown`, because that ends everything in every WSL distribution.

## Testing Decisions

- **Seams:** `run()` stays the main one. New is `setup()`, driven in L1 with a fake machine: what is there, what each action changes, what the user answers. No test checks the order of internal calls.
- **L1:** each finding of setup on machines with and without it; that nothing changes before a yes; a second setup that changes nothing; recipes and changed bundles; the task as one argument (quotes, `$()`, line breaks); the yes to a project policy (first use, change, another repository, text that tries to deceive the terminal); both secret sources against fakes; `branch` with hooks, filters and a dirty checkout; the update check with a newer, an equal and an older release, offline and slow.
- **L2:** the demo on a real box, with every attempt found in the events; an agent bundle in a real box that the agent cannot change; a changed bundle is refused.
- **Installation:** `install.sh` runs in CI in a fresh Ubuntu 24.04 against files served locally, with a changed file for each download, on an unsupported system, twice in a row, and beside another microsandbox.
- **L3:** `microbox claude` solves the fixture task with the agent bundle.
- **By hand, because CI cannot:** `install.ps1` on a real Windows 11, the credential store on a real desktop, and the time a new user needs.

## Done when

- On a fresh Ubuntu 24.04 and a fresh Windows 11, someone reaches the demo with the README alone. The time is measured; the goal is 10 minutes, without the restart that WSL2 may need.
- The same person gets a branch with changes from real Claude Code in a repository of their own.
- A release has been updated to the next one with `microbox update`.
- The questions under [Open](#open) are answered.

## Out of Scope

- Codex, Antigravity, the user's own agents and the task list (stage 2); everything about the Platform (stage 3).
- macOS, ARM, Windows without WSL2.
- A live chat with the agent, a background service, a graphical interface.
- Homebrew, `.deb` and other packages.
- Reading the Windows credential store from WSL2.

## Open

**Anthropic's terms.** Its [legal page](https://code.claude.com/docs/en/legal-and-compliance) sets conditions for products that come with Claude Code or run it: the program unmodified, no sign-in method removed, each user with their own credentials. It also says what other programs may not do with the credentials of a subscription.

- Settled: agent bundles leave the program unmodified and no longer hand it out.
- Settled by the maintainer on 2026-12-30: `microbox` stores no subscription token and offers no sign-in, and everyone uses their own subscription or key.
- Open: whether a box in which the browser sign-in cannot work meets the condition on sign-in methods. It concerns the published `microbox-claude` image already today.
- Open: whether taking the token for one run, without storing it, is what the page means by "collect" or "intermediate".

The maintainer settles what is open before the first release of this stage.

## Order of work

Each line is one ticket and one pull request.

| # | Ticket | Needs |
|---|---|---|
| 1 | The release has the signed program as a download, and `microbox --version` | |
| 2 | Agent bundles: Claude Code comes from its maker into `microbox-base` (ADR, INV-06) | |
| 3 | An API key from the credential store or the terminal, with its profile | |
| 4 | `microbox demo` | |
| 5 | `microbox branch` | |
| 6 | `microbox claude "<task>"`, with signs of life and the offer of a branch | 2, 3, 5 |
| 7 | `install.sh` brings `microbox`, runtime and `cosign` | 1 |
| 8 | `microbox setup` | 3, 4, 6, 7 |
| 9 | `install.ps1` prepares Windows | 7, 8 |
| 10 | Update check and `microbox update` | 7 |
| 11 | README quickstart, tried and timed on fresh machines, then the release | all |
