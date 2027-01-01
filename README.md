# agent-microbox

Let a coding agent work on your repository without trusting it with your machine. `microbox` starts Claude Code in a small virtual machine of its own, the **box**, on a copy of your last commit. It works there with full permissions, reaches only what you allow, never sees your real key, and hands you its changes on a new branch.

**For whom:** developers who want to give an agent a whole task and not confirm each of its steps. You need x86_64 Linux with KVM and your own Claude subscription or Anthropic API key. The demo needs KVM, but no account.

> **Status:** pre-alpha, one maintainer. [Releases](https://github.com/pmkDev/agent-microbox/releases) are 0.x, and only the newest one gets fixes. The code of v0.5.0 solved its test task with [real Claude Code](https://github.com/pmkDev/agent-microbox/actions/runs/52849560627) through `microbox claude`, and CI boots real boxes for every change to the code. Nobody has followed this page on a fresh machine or on Windows yet ([progress](https://github.com/pmkDev/agent-microbox/issues/147)). What else it cannot do is in [limits](docs/limits.md).

## Get started

From nothing to the first branch with changes from Claude Code.

### 1. Install

On Linux. A new Ubuntu desktop has neither `curl` nor `git`, so get them first with `sudo apt install curl git`. Then:

```sh
curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh
```

It installs `microbox` for your user, without `sudo`, with the runtime and `cosign`, and checks each download ([what it does](docs/install.md)). It goes into `~/.local/bin`; if your shell does not find it there, the script says what to do.

On Windows 11, type this in PowerShell instead, not as administrator. It sets up WSL2 with Ubuntu 24.04, asks before each change, installs `microbox` there and starts `microbox setup` ([details](docs/install.md#windows)):

```powershell
powershell -NoProfile -Command "irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex"
```

What the machine needs:

- **x86_64 Linux with KVM and glibc 2.39 or newer**, for example Ubuntu 24.04. `ls /dev/kvm` says whether KVM is there; if not, [this helps](docs/install.md#kvm). Without KVM there is no box, and no weaker mode.
- **Or Windows 11 with Ubuntu 24.04 in WSL2.** `microbox` itself is [not tested there yet](docs/limits.md#platform-limits).
- **A home directory with a short path:** at most 36 bytes, as in `/home/maximilian.mustermann` (27).

<details>
<summary>Build it yourself instead</summary>

You need git, curl and a C compiler (`sudo apt install git curl build-essential`), Rust 1.94 or newer from [rustup.rs](https://rustup.rs) (Ubuntu's own package is too old), and a home directory path of at most 29 bytes ([why](docs/configuration.md#the-runtime-and-cosign)).

```sh
cd "$(mktemp -d)"
export PATH="$HOME/.local/bin:$HOME/.cargo/bin:$PATH"   # put this into your shell profile too

# microsandbox, which runs the box: exactly this version. The script replaces another one in ~/.microsandbox.
curl -fsSL https://raw.githubusercontent.com/superradcompany/microsandbox/v0.8.7/scripts/install.sh -o install-msb.sh
sh install-msb.sh --version 0.8.7

# cosign, with which microbox checks the signature of the box's image
curl -fsSLO https://github.com/sigstore/cosign/releases/download/v3.1.7/cosign-linux-amd64
echo "51c91de4d1a42872db0067b48518175e8cb08f6c1d53c21bdc8cb1c552f53afe  cosign-linux-amd64" | sha256sum -c &&
  install -D cosign-linux-amd64 ~/.local/bin/cosign

# microbox; the build can take more than 10 minutes
git clone https://github.com/pmkDev/agent-microbox.git
cargo install --locked --path agent-microbox/crates/microbox-cli
```

</details>

### 2. Set up, and see a box stop an attack

Go to a git repository of your own with at least one commit, and type:

```sh
microbox setup
```

It looks at everything a box needs on this machine and asks before each step that changes something, such as giving your user access to KVM ([what it does](docs/configuration.md#microbox-setup)). If you have to log in again for that, it says so; then type it once more. `microbox setup --check` only looks.

If it finds no key or token, it asks which access to Claude you have, the two that step 3 describes. Then it offers the **demo**: a hostile script in a box tries to open a forbidden website, to send data out in a DNS query and to steal a key. You see what stopped each attempt. The demo needs no account and costs nothing. The first time it downloads an image. `microbox demo` runs it again.

### 3. Your first real run

At the end `microbox setup` asks for a task for Claude Code. Or, at any time, in your repository:

```sh
microbox claude "Fix the failing test"
```

It needs **your own** Claude subscription or **your own** API key. Everyone in a team uses their own: sharing a login or its token is not allowed. What applies to subscriptions, to company plans and to API keys is on [Anthropic's page](https://code.claude.com/docs/en/legal-and-compliance).

**(a) With a Claude subscription.** Make a token with [Claude Code](https://code.claude.com/docs/en/setup) on your machine. It is shown once and valid for a year, so keep it in your password manager:

```sh
claude setup-token
```

`microbox` asks for the token in each run, does not show it and does not store it.

**(b) With an [Anthropic API key](https://platform.claude.com/).** On a desktop, `microbox setup` offers to keep it in the system's credential store, and `microbox claude` finds it there. `microbox key store ANTHROPIC_API_KEY` does the same later. Without a credential store, as in WSL2 or over SSH, `microbox claude` asks for the key in each run.

Both can also come from the environment ([which one it uses](docs/configuration.md#which-key-it-uses)). Never write a token or a key into a command: it would stay in the history of your shell. The box sees only a placeholder either way.

Claude Code gets a copy of your last commit, without uncommitted changes, and your files stay as they are. It reaches only `api.anthropic.com`. The terminal shows the time and what was refused. A run ends without a patch after 30 minutes ([limits](docs/configuration.md#default-limits)).

### 4. Your first branch

At the end you see the changed files and can look at the diff. Then `microbox` offers to put the changes on a new branch, `microbox/<run-id>`. Your checkout stays as it is, and the commit is not signed ([details](docs/configuration.md#microbox-branch)).

```sh
run=20261201T221500Z-3f9a0c1d2e4b5a69   # yours, from the output of the run
microbox branch "$run"                  # only if you said no to the branch before
git diff "HEAD...microbox/$run"         # what Claude Code changed
microbox events "$run"                  # what the box reached and what it was refused
```

Read the changes before you switch to that branch or merge it: the box does not protect you from a patch that is [valid but harmful](docs/limits.md#security-limits).

### And then

- **Toolchains and further hosts:** commit a `.microbox.toml` to the repository ([toolchains](docs/configuration.md#toolchains), [hosts](docs/configuration.md#project-policy-consuming-repo-microboxtoml)). Such a file can also start programs on your machine, so `microbox claude` shows what it allows and [asks you once](docs/configuration.md#the-project-policy-needs-your-yes).
- **`.microbox-runs/`** holds the events of each run, and its patch if something was changed. You can add it to your `.gitignore`.
- **Other commands:** `microbox run` runs any command in a box, `microbox fetch` fills an [image store](docs/configuration.md#image-store) for runs without network, and `microbox stop --all` ends every box at once.
- **A newer version:** `microbox update` installs it ([update](docs/install.md#update)). A `microbox` that you built yourself you build again.

All options are in [configuration](docs/configuration.md).

## What the box enforces

agent-microbox is a Rust CLI on top of [microsandbox](https://github.com/superradcompany/microsandbox). The **box is the only security boundary**, and the host enforces what matters:

- **Deny-by-default egress**: only reviewed hostnames are reachable; every blocked attempt becomes a structured event.
- **Secrets as placeholders**: the guest never sees real credentials; the host substitutes them only for allowed destinations.
- **Copied-in workspace, patch-only output**: the agent works on a copy of a clean checkout, with no host mount; only a validated patch leaves the box.
- **Policy as code**: profiles and per-project policies are versioned TOML, read from the commit that a run starts from, never from the agent's working tree.
- **Signed images**: the CLI boots pinned, signature-verified images only. Toolchains such as Python, Node and Rust come in as signed bundles.
- **A record of every run**: what it reached, what it was refused and how it ended, as one JSON object per line.
- **No KVM, no box**: there is no weaker fallback mode.

It is made for any vendor's agent; today it brings one, Claude Code.

**Two projects build on it:** [AMP](https://github.com/pmkDev/agent-microbox-platform) runs agents in boxes on Kubernetes, with monitoring; it has a [live demo](https://amp-live-demo.philippkoulen.workers.dev). The [factory](https://github.com/pmkDev/agent-microbox-factory) turns GitHub issues into reviewed pull requests, with AMP.

## Documentation

- **Use it:** [installation](docs/install.md) says what the release's installer does, checks and removes. [Configuration](docs/configuration.md) has every option, profile, event and exit code. [Limits](docs/limits.md) says what the box does not protect you from. [The deny-by-default loop](docs/loop.md) shows how to decide what an agent may reach.
- **Adapt it:** [own toolchains](docs/own-toolchains.md) for a company's box; [images](images/README.md) and how a release is made and checked.
- **Understand it:** [architecture](docs/architecture.md), [security invariants](SECURITY_INVARIANTS.md), [decision records](docs/adr/), [glossary](GLOSSARY.md), the [process recorder](docs/process-recorder.md) that lets AMP see what runs in a box.
- **Specs:** [proof of concept](docs/spec/poc.md) (implemented), [easy start](docs/spec/easy-start.md) (in work).
- [AMP on this repository](docs/amp.md): what `.amp.toml` checks and what it cannot.

## Build and test

```sh
cargo build
cargo test        # L1 tests, no KVM needed
```

See [AGENTS.md](AGENTS.md) for the full command list.

## Contributing

Contributions are welcome: [CONTRIBUTING.md](CONTRIBUTING.md) says how, which parts need more care, and how to report a security hole.

## How this was built

agent-microbox is a personal project, implemented with [Claude Code](https://claude.com/claude-code) as the coding agent, from a [spec](docs/spec/poc.md) split into [tickets](https://github.com/pmkDev/agent-microbox/issues?q=is%3Aissue).

**Why one pull request is so large:** most of the proof of concept reached `main` in one step, through [PR #21](https://github.com/pmkDev/agent-microbox/pull/21), with about 27,000 added lines. Its path is still there: the tickets it closes, and its commits, many of which name their ticket. New features no longer work that way: each ticket gets its own pull request against `main` ([rules](AGENTS.md#work-packages)).

## License

Apache-2.0, see [LICENSE](LICENSE).
