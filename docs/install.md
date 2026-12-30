# Install microbox

`install.sh` installs `microbox` for one user, with the two programs it starts: the microsandbox runtime (`msb` with its library `libkrunfw`) and `cosign`. It uses no `sudo`. Why it is built this way: [ADR-0018](adr/0018-installation-with-private-copies.md).

## Install

```sh
curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh
```

The address is the one of the newest release. The script of a release installs that release, so for another version replace `latest/download` by `download/<tag>`. A release has the script since it is attached to it; older ones have none.

You need:

- Linux on x86_64 with glibc 2.39 or newer, for example Ubuntu 24.04, also in WSL2. On another system the script says why it stops, and changes nothing. The [live demo](https://amp-live-demo.philippkoulen.workers.dev) runs in a browser.
- `curl`, `tar`, `gzip`, `find`, `flock`, `sha256sum` and `wc`. Ubuntu has them; its small container images lack `curl`.
- A home directory whose path has at most 36 bytes, as in `/home/maximilian.mustermann` (27): the runtime makes sockets below it, and Linux allows only short paths for these.
- About 270 MB to download and 330 MB on disk, much of it `cosign`.

Then type:

```text
microbox setup
```

It looks at what a box needs on this machine, brings what is missing after you say yes to each step, and shows you a box stopping an attack ([what it does](configuration.md#microbox-setup)). `microbox setup --check` only looks.

The installation itself does not need KVM or `git`, but a run does. To keep an API key in the desktop's credential store, install `secret-tool` too (`sudo apt install libsecret-tools`); without it a run can [ask for the key](configuration.md#providers).

### KVM

Without KVM `microbox` starts no box, and there is no weaker mode ([ADR-0007](adr/0007-no-kvm-no-box.md)). The script says so before it downloads anything, and goes on. `microbox setup` says what helps on your machine:

- **`/dev/kvm` is missing:** turn on virtualization in the computer's firmware (BIOS or UEFI). In a virtual machine, its host must allow nested virtualization. In WSL2, which needs Windows 11 for it, it is on unless the file `.wslconfig` in your Windows user directory turns it off: put `nestedVirtualization=true` below `[wsl2]`, then `wsl --shutdown`.
- **`/dev/kvm` is there but not open to you:** add yourself to its group with `sudo usermod -aG kvm "$USER"`, and log in again. `microbox setup` does that for you. To undo it: `sudo gpasswd --delete "$USER" kvm`.
- **Nothing helps:** the lite mode of the [Agent Microbox Platform](https://github.com/pmkDev/agent-microbox-platform) runs agents in containers. They share the kernel of the machine and isolate less than a box.

## What it puts where

| Path | What |
|---|---|
| `~/.local/share/microbox/<version>/microbox` | The program. |
| `~/.local/share/microbox/<version>/microbox-private/` | `msb`, `libkrunfw.so.<version>` and `cosign`, only for this `microbox`. |
| `~/.local/share/microbox/<version>/SHA256SUMS` | The checksums of these files. By them a second run sees that nothing is to do. |
| `~/.local/share/microbox/.lock` | Held while an installation runs, so that two do not mix. |
| `~/.local/bin/microbox` | A link to the program. It changes last and in one step. |

The script changes no shell profile. When `~/.local/bin` is not on your `PATH`, it says so and prints the line to type. When a `microbox` that is not from this script is already at `~/.local/bin/microbox`, it stops and leaves it alone.

- **A second run** of the same version checks the files by their checksums and changes nothing. A damaged installation is replaced.
- **An interrupted run** leaves the version from before working. Run the script again; it removes what the interrupted one left.
- **A newer version** is put beside the older one, then the link changes. The older one stays, because a run may still use it. Delete its directory when you no longer need it. To get one: [Update](#update).

A `microbox` that finds the directory `microbox-private` beside it takes the runtime and `cosign` from there and from nowhere else, whatever is on your `PATH`. Everything else it starts, such as `git`, `secret-tool` and `keepassxc-cli`, it takes from your `PATH`. It keeps its boxes and images in `~/.microbox`, away from another microsandbox's `~/.microsandbox`. Details: [Configuration](configuration.md#the-runtime-and-cosign).

## What is checked, and what you trust

1. **Each download** must have the SHA-256 that is written in the script. A file with another one is not used, and nothing is started before all of them are checked.
2. **The signature of `microbox`** must be the one that this repository's release workflow made on the tag of this version. The `cosign` that was just checked by its SHA-256 checks it. Sigstore's keys are in the script, so this needs no network: apart from the downloads the script talks to nobody.

The checks hold when a mirror, a proxy or a stored copy changes a file. You trust what comes before them: the script itself, thus GitHub, this repository and your TLS connection to `github.com`. Someone who can change the script can also change the checksums in it. To check first, use the program and the `cosign` commands in the notes of the [release](https://github.com/pmkDev/agent-microbox/releases) instead, or read the script before you run it:

```text
curl -fsSLO https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh
less install.sh
sh install.sh
```

A download that breaks off while `sh` reads the script does nothing: everything is in functions, and only the last line starts them.

The keys in the script are the ones Sigstore had when the version was made. When Sigstore replaces them, newer signatures need a newer script, and each version brings its own.

## Update

```text
microbox update
```

It asks GitHub for the newest release and installs it if it is newer than yours, never an older one. It is the installation from above, with the same checks and one more: your `microbox` runs the `install.sh` of the new release only after its own `cosign` found the signature of this repository's release workflow on exactly that tag ([ADR-0020](adr/0020-an-update-is-the-signed-install-script.md)). So, unlike the first time, you do not have to trust the script as it comes.

The new version is put beside yours, and the link changes last. An update that fails or is interrupted leaves the one you have. Runs and boxes that are going on are not touched. The old version stays on disk until you delete its directory; `microbox update` names it.

### The offer

On a terminal, the commands that start a box or fetch something (`microbox run`, `claude`, `demo` and `fetch`) look for a newer release themselves before they start, and ask whether to install it:

- **At most once in 24 hours, for at most one second.** When you are offline, nothing is shown, and it counts as asked.
- **Yes** installs it. The command you typed then goes on with the version it was started with.
- **No**, or Enter, is remembered: this version is not offered again, the next one is. What you type is not shown, because a command can ask for a key next.
- **Nobody is asked** when stdin, stdout or stderr is not a terminal, in the background of the terminal (`microbox run ... &`, `timeout 600 microbox run ...`), with `--json`, with the variable `CI`, or for a run with `--store`, which takes nothing from the network. The other commands never ask, `stop --all` least of all.
- `MICROBOX_NO_UPDATE_CHECK=1` turns it off. `microbox update` still works.

### What it sends

The question for the newest release is one request to GitHub. This is all of it:

```text
GET /pmkDev/agent-microbox/releases/latest
Host: github.com
User-Agent: microbox
Accept: */*
```

There is no version, no name, no token and nothing about your machine or your runs in it. As with every request, GitHub sees the internet address it comes from, and how `curl` sets up the encrypted connection. The answer is the address of the newest release; `microbox` takes three numbers from it and nothing else. This project gets none of it.

Only after a yes, or with `microbox update`, the downloads follow: `install.sh`, its signature, and the files that every [installation](#what-is-checked-and-what-you-trust) downloads, all from GitHub. Their addresses name the new version, not the one you have, and they have the same `User-Agent`.

### When an update is refused

The version you have goes on working. The message says which of these it is:

- **A download failed,** also when nothing came for 30 seconds, four times in a row. Try again later. `microbox` gives `curl` no proxy variables: if you reach the internet only through a proxy, use the command under [Install](#install).
- **The release has no `install.sh.sigstore.json`,** or its signature is not valid. A release of this project has a valid one. Do not install it with the command above, which does not check the script; look at the [releases](https://github.com/pmkDev/agent-microbox/releases) and [report it](https://github.com/pmkDev/agent-microbox/security/advisories/new). There is one harmless reason: your version is old and Sigstore has replaced its keys since. A current `cosign` with network then finds the signature valid, and you can install by hand:

  ```text
  release=https://github.com/pmkDev/agent-microbox/releases/download/vX.Y.Z
  curl -fsSLO $release/install.sh
  curl -fsSLO $release/install.sh.sigstore.json
  cosign verify-blob --bundle install.sh.sigstore.json \
    --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com \
    install.sh && sh install.sh
  ```

### Without install.sh

Only a `microbox` from `install.sh`, the one that `~/.local/bin/microbox` leads to, updates itself or looks for a newer release. The others never ask GitHub, and `microbox update` says what to do:

- **The CLI image, or an image with a copy from it:** raise the tag and the digest where you copy `microbox` from it.
- **The program as a download:** download and check the new one, as the notes of the [release](https://github.com/pmkDev/agent-microbox/releases) say.
- **Built from source:** build the new version.

## Remove microbox

`microbox setup` said how to undo each of its steps; [the list](configuration.md#microbox-setup) says it again.

If you stored an API key with `microbox key store`, remove it while `microbox` is still there: `~/.local/bin/microbox key remove ANTHROPIC_API_KEY`. It is in your desktop's credential store, where the commands below do not reach.

Then end what runs, and delete the program and the files it wrote:

```sh
~/.local/bin/microbox stop --all
rm -f ~/.local/bin/microbox
rm -rf ~/.local/share/microbox ~/.microbox
rm -rf "${XDG_STATE_HOME:-$HOME/.local/state}/microbox"
rm -rf "${TMPDIR:-/tmp}/microbox-worktrees"
```

`microbox` starts `cosign`, which keeps Sigstore's public keys in `~/.sigstore`. If you do not use `cosign` yourself, delete them too:

```sh
rm -rf ~/.sigstore
```

If `stop --all` names boxes of another `microbox` on this machine, such as one from `cargo build`, run it with that one too. Both use the state directory, so delete that only when you remove both.

What stays:

- A key in the credential store that you did not remove first. `secret-tool clear service microbox name ANTHROPIC_API_KEY` removes it without `microbox`.
- What is yours: the events of your runs (`.microbox-runs` where you started them, or `--events-dir`), an image store you made with `microbox fetch --store`, and the branches of `microbox branch`.
- An empty file, `microbox-worktrees.lock`, in the git directory of each repository you used `microbox run` or `microbox claude` in. You can delete it when no run is going on.
- `~/.local/bin` and its neighbours, which other programs use too.

## How it is tested

`crates/microbox-cli/tests/install_script.rs` runs the script against stand-ins, on every pull request: each check, a kill at every step, a script that arrived only in part.

`crates/microbox-cli/tests/update.rs` updates an installation of the real program with it: each check, a kill at every step, the question on a terminal and when there is none. `crates/microbox/tests/update.rs` has the question to GitHub, its answers and the signature of the script.

`install/test/run.sh` runs it with the real downloads in a fresh Ubuntu 24.04 container, uses `microbox` there up to the start of a box, which needs KVM, updates it to an invented next release, writes down what the question to GitHub sends, and removes it as described above, on every pull request ([`install.yml`](../.github/workflows/install.yml)) and once more with the signed files before a release is published. Then the pinned `cosign` also checks the signature of `install.sh`, as every installed `microbox` will.

The script has no option and no variable for another address, not even for tests: whoever could set it could bring other programs. In the tests the network lies instead. The container is in a network without a way out, where the name `github.com` leads to a server of the test, and it trusts a certificate authority that the test makes and throws away. Whoever can do that to your machine is already root on it.
