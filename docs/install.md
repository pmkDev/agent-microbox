# Install microbox

`install.sh` installs `microbox` for one user, with the two programs it starts: the microsandbox runtime (`msb` with its library `libkrunfw`) and `cosign`. It uses no `sudo`. Why it is built this way: [ADR-0018](adr/0018-installation-with-private-copies.md).

## Install

```sh
curl -fsSL https://github.com/pmkDev/agent-microbox/releases/latest/download/install.sh | sh
```

The address is the one of the newest release. The script of a release installs that release, so for another version replace `latest/download` by `download/<tag>`. The first release with the script is v0.5.0. While an older one is the newest, the command ends with `The requested URL returned error: 404` and changes nothing: [build `microbox` yourself](../README.md#1-install) until then.

You need:

- Linux on x86_64 with glibc 2.39 or newer, for example Ubuntu 24.04, also in WSL2. On Windows 11 [one command](#windows) sets that up first. On another system the script says why it stops, and changes nothing. The [live demo](https://amp-live-demo.philippkoulen.workers.dev) runs in a browser.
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

- **`/dev/kvm` is missing:** turn on virtualization in the computer's firmware (BIOS or UEFI). In a virtual machine, its host must allow nested virtualization. In WSL2, which needs Windows 11 for it, it is on unless the file `.wslconfig` in your Windows user directory turns it off: put `nestedVirtualization=true` below `[wsl2]`, then `wsl --shutdown`. [`install.ps1`](#windows) looks at it and changes it after a yes.
- **`/dev/kvm` is there but not open to you:** add yourself to its group with `sudo usermod -aG kvm "$USER"`, and log in again. `microbox setup` does that for you. To undo it: `sudo gpasswd --delete "$USER" kvm`.
- **Nothing helps:** the lite mode of the [Agent Microbox Platform](https://github.com/pmkDev/agent-microbox-platform) runs agents in containers. They share the kernel of the machine and isolate less than a box.

## Windows

For Windows 11 on an x86_64 processor. Type this in PowerShell, not as administrator:

```powershell
powershell -NoProfile -Command "irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex"
```

`install.ps1` prepares Windows, then starts the installation from above and `microbox setup` in Ubuntu. The first release with it is v0.5.0; with an older one as the newest, the command ends with an error (404) and changes nothing.

It looks at Windows' version and the processor's virtualization first. If one of them does not fit, it says what helps and changes nothing. In a virtual machine Windows does not show whether the host allows nested virtualization: the script then says so, and what to do on the host, before its first question. WSL2 works there when the host allows it, but a box may still not start: Microsoft [supports](https://learn.microsoft.com/windows-server/virtualization/hyper-v/nested-virtualization) WSL2 in a virtual machine of Hyper-V, but no virtualization other than Hyper-V, and a box uses KVM. What is missing it brings in this order, and before each step it says what changes, how to undo it and which command it runs. Nothing changes before a yes, and Enter is a no.

| Step | Only when | To undo it |
|---|---|---|
| `wsl --install --no-distribution`, or only the Windows feature Virtual Machine Platform with `dism` | WSL2 is missing. Windows asks for your permission for this one command. Older versions of VirtualBox and VMware [do not work beside this feature](https://learn.microsoft.com/windows/wsl/faq). | `wsl --uninstall`, then turn the feature off under "Turn Windows features on or off" |
| `wsl --update` | Ubuntu 24.04 is missing and WSL is older than 2.4.4. It ends everything that runs in WSL. | An older version from [WSL's releases](https://github.com/microsoft/WSL/releases) |
| `wsl --install --distribution Ubuntu-24.04 --no-launch` | Ubuntu 24.04 is missing. Your other distributions stay. If WSL1 is your default, the command also has `--version 2`. | `wsl --unregister Ubuntu-24.04`, which deletes it with all files in it |
| Your user in Ubuntu | Ubuntu still starts as root. Ubuntu asks for a name and a password. Then type `exit`, and the script goes on. | It goes with the distribution |
| `nestedVirtualization=true` in `.wslconfig` | Virtual machines do not start in WSL, or the file has `false`. On Windows 11 it is on without an entry, so most need none. | Put the copy back, or delete the file if there was none |
| `wsl --shutdown` | WSL has to read that file. **It ends everything that runs in WSL, in every distribution, with what is not saved there.** The script names what runs. | Nothing to undo |
| `install.sh`, then `microbox setup`, in Ubuntu | `microbox` is missing there; setup always runs and asks for itself | [Remove microbox](#remove-microbox) |

- **After a restart type the same command again.** The first step usually needs one. The script says so and shows the command, but never restarts Windows, and leaves nothing behind that starts by itself. It remembers nothing: every start looks again and goes on from there.
- **A second run changes nothing** when all is there. It then only starts `microbox setup`, which looks again too.
- **`.wslconfig`** is copied first, to `.wslconfig.microbox-<date>-<time>` beside it, and the script names the copy before it writes. Only this one entry changes. The other entries, comments, line endings and the encoding stay. A file in a form that the script cannot change safely stays as it is, and the script says what to write into it.
- **It does not turn on the hypervisor of Windows.** Some turn it off for other programs. The script finds that before it downloads Ubuntu, and names the command.
- **It does not convert** a distribution that uses WSL1, because your files are in it. It names the command.
- **Without a person it does nothing:** it stops when nobody can answer, for example in a script or in CI. It has no option for a yes to everything.

You trust this script as you trust [`install.sh`](#what-is-checked-and-what-you-trust): it comes from the newest release on GitHub, and nothing checks it before it runs. To check it first, download it and its signature, and give both to [cosign](https://github.com/sigstore/cosign/releases). `vX.Y.Z` is the release:

```text
$release = "https://github.com/pmkDev/agent-microbox/releases/download/vX.Y.Z"
irm "$release/install.ps1" -OutFile install.ps1
irm "$release/install.ps1.sigstore.json" -OutFile install.ps1.sigstore.json
cosign verify-blob --bundle install.ps1.sigstore.json `
  --certificate-identity https://github.com/pmkDev/agent-microbox/.github/workflows/release.yml@refs/tags/vX.Y.Z `
  --certificate-oidc-issuer https://token.actions.githubusercontent.com `
  install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File install.ps1
```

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

`install/test/windows.ps1` runs `install.ps1` against machines that do not exist, on Windows with Windows PowerShell 5.1 and PowerShell 7, on every pull request ([`install.yml`](../.github/workflows/install.yml)): each step with a yes and a no, a restart in between, a second run, and `.wslconfig` in every encoding that WSL reads. It also asks the runner's own Windows what the script asks, and looks at how the programs of Windows would be started, without starting them. The runner is a Windows Server in a virtual machine, so no step runs there for real.

### Try it on a real Windows

What no runner can show, in an order in which one person can do it. None of it has been tried yet. Each point names what must happen; note what does not.

**The command** is the documented one, typed in PowerShell and not as administrator:

```text
powershell -NoProfile -Command "irm https://github.com/pmkDev/agent-microbox/releases/latest/download/install.ps1 | iex"
```

It needs a release with `install.ps1`, `install.sh` and `microbox setup`. Before that, the same command works with `https://raw.githubusercontent.com/pmkDev/agent-microbox/<commit>/install/install.ps1` as the address. Then points 10 and 11 and the installation in point 6 have to wait, because the script takes `install.sh` from the newest release, and at a restart it shows the documented command, not yours.

**You need two machines:**

- **A virtual machine with a new Windows 11,** for what changes Windows. Hyper-V has one if your own Windows is [Pro or Enterprise](https://learn.microsoft.com/virtualization/hyper-v-on-windows/quick-start/enable-hyper-v); Microsoft has the [image](https://www.microsoft.com/software-download/windows11). Windows 11 [needs](https://learn.microsoft.com/windows/whats-new/windows-11-requirements#virtual-machine-support) generation 2, Secure Boot, the virtual TPM, two processors, 4 GB of memory and 64 GB of disk. Do not turn on nested virtualization yet. A spare computer without WSL does as well: then leave out point 1.
- **Your own computer with WSL2,** for the box. In the virtual machine it will probably not start: Microsoft supports WSL2 there, but says that virtualization other than Hyper-V [is likely to fail](https://learn.microsoft.com/windows-server/virtualization/hyper-v/nested-virtualization), and a box uses KVM. That is no fault of the script, and no point of the list needs it.

In the virtual machine:

1. **Without nested virtualization.** The script says `unknown  Virtualization`, names the virtual machine, shows `Set-VMProcessor` and says that a box may still not start, all before its first question. Press Enter: nothing changes, and no window asks for permission. Then turn the machine off, type that command on the host as administrator, and make a checkpoint, in case you want to start again.
2. **Refuse and fail.** Note the time. Answer `y`, and refuse Windows' permission: it says that nothing was changed. Start again, take the machine off the network at the question, answer `y` and allow it: the window stays open with the reason until you press Enter, then the script names an exit code. Connect the network again.
3. **Install WSL** (`wsl --install --no-distribution`). The window opens and closes by itself. The script asks for a restart and shows the command to type afterwards.
4. **Start it again without a restart:** it asks for the restart again and changes nothing.
5. **Restart.** Nothing starts by itself. The same command goes on with Ubuntu (`wsl --install --distribution Ubuntu-24.04 --no-launch`), whose download takes some minutes. Then Ubuntu opens and asks for a user; after `exit` the script goes on.
6. **Nested virtualization.** Both answers are right. Note the time after it.
   - `MISSING`: note the build of Windows and `wsl --version`, and say yes twice. The script makes `.wslconfig`, ends WSL, and says why boxes still cannot start. Then install `microbox` [by hand](#install) in Ubuntu, and type `~/.local/bin/microbox setup --check`: note what is missing besides KVM.
   - `ok`: there is no `.wslconfig` in `%UserProfile%`. Go on with `install.sh` and `microbox setup`, as in point 10. Here the demo may fail because the box does not start, and that is fine.
7. **WSL without its feature** (`dism`). Turn "Virtual Machine Platform" off under "Turn Windows features on or off" and restart. The script offers only `dism`, not the installation of WSL. After a yes it asks for a restart, and again when you start it without one. After the restart Ubuntu and its files are as before.
8. **An old WSL** (`wsl --update`). Delete Ubuntu with `wsl --unregister Ubuntu-24.04` and WSL with `wsl --uninstall`, then install `wsl.2.3.26.0.x64.msi` from [WSL's releases](https://github.com/microsoft/WSL/releases/tag/2.3.26). The script offers `wsl --update` and says what that ends. Say yes, and while it updates type `y` and Enter: the question about Ubuntu comes and still waits for you. Say no there.
9. **WSL1 as the default.** Type `Set-ItemProperty HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Lxss DefaultVersion 1 -Type DWord`. The command for Ubuntu now ends with `--version 2`, and after a yes `wsl --list --verbose` shows 2 for it. `wsl --set-default-version 2` undoes it.

On your own computer. If it has no Ubuntu 24.04, let the script install it first.

10. **A new user, up to the box.** In Ubuntu 24.04 type `sudo apt install zsh`, `sudo adduser --shell /usr/bin/zsh probe` and `sudo adduser probe sudo`. Make that user the default: in Ubuntu `sudo sed -i 's/^default=.*/default=probe/' /etc/wsl.conf`, then in PowerShell `wsl --manage Ubuntu-24.04 --set-default-user probe` and `wsl --terminate Ubuntu-24.04`. Do both: where `/etc/wsl.conf` names a user, that name wins over WSL's own setting. `wsl -d Ubuntu-24.04 --exec whoami` must say `probe` (if your distribution is only named `Ubuntu`, use that; if your WSL does not know `--manage`, type `wsl --update`). Now start the command and note the time. It says `ok` for Windows, virtualization, WSL2, Ubuntu, your user and nested virtualization, and changes none of them. `install.sh` and `microbox setup` run in the same window. The questions of setup take your answers, and so does `sudo` for its password. When setup adds you to the group `kvm`, it wants a new login: answer `y` to "Start it again now?", and `KVM` is `ok`. Setup ends with the demo, in which the box stops the attack. Note the time: with the one from the virtual machine it is what a new user needs. If your Windows is not in English, note that: the findings must be the same.
11. **Start it once more:** no question of `install.ps1`, and setup finds everything.
12. **`.wslconfig`.** This ends everything that runs in WSL, so save it first. Put `nestedVirtualization=false # test` and an entry of your own, such as `memory=8GB`, below `[wsl2]` in `%UserProfile%\.wslconfig`, type `wsl --shutdown`, then open Ubuntu and leave it open. The script offers to change the entry. Say yes, then no to `wsl --shutdown`: Ubuntu still runs. Start it again and say yes: the question names Ubuntu as running, Ubuntu ends, and "Nested virtualization" is `ok`. In the file only `false` changed; the copy has the old text. Then put your file back as it was. To remove the user, make your own the default again as in point 10, with your name in both commands, type `wsl --shutdown`, and in Ubuntu `sudo deluser --remove-home probe`.
13. **The hypervisor turned off,** if you want to; it takes two restarts, and WSL does not work in between. As administrator `bcdedit /set hypervisorlaunchtype off`, then restart. The script says that the hypervisor does not run, and asks nothing. `bcdedit /set hypervisorlaunchtype Auto` and a restart undo it.
14. **Virtualization off in the firmware,** if you want to: it says so and changes nothing. Have the recovery key of BitLocker at hand: Windows can ask for it after a change in the firmware.

Two things are not in the list, because they need another setup: a Windows user who is no administrator and types the password of one, and a company's policy that forbids WSL, nested virtualization or parts of PowerShell.
