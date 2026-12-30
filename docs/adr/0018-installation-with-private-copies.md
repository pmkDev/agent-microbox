# ADR-0018: An installation brings its own runtime and cosign

- Status: accepted with the merge of ticket #143.
- Date: 2026-12-30

## Context

`microbox` starts two programs that decide what runs in a box: the microsandbox runtime, which must be exactly the pinned version (INV-03), and `cosign`, which must be new enough for an image store. Until now a person installed both by hand. That is most of the work before the first run, and it goes wrong as soon as the machine has another microsandbox: both share `~/.microsandbox`, and one of them gets the wrong version.

The spec asks for one command that brings everything along, leaves another microsandbox alone, and does not loosen INV-03 ([easy-start](../spec/easy-start.md)).

## Decision

- **`install.sh`, attached to every release, puts one version below `~/.local/share/microbox/<version>/`** and links `~/.local/bin/microbox` to it, last and in one step. It needs no `sudo`. What it does in detail: [install.md](../install.md).
- **The runtime and `cosign` lie beside the program, in `microbox-private/`.** `microbox` looks beside its own file, after following links, and nowhere else. If the directory is there, these are the programs it starts. If it is not, everything is as before: the CLI image and a program that was built or downloaded alone use the host's.
- **There is no switch.** No option and no variable names the directory, because it could be used to bring another program. Variables of microsandbox that would replace the runtime (`MSB_PATH` and its neighbours) are not followed but end the run with an error that names them.
- **Whoever can change these files could already change `microbox` itself.** `microbox` holds that to be true only after looking: the directory and its files must belong to root or to the owner of the program, be regular files, and not be writable by group or others. If something is wrong, it starts nothing. It does not fall back to the host's programs, because then a deleted file would be a way to choose another one.
- **The boxes of an installation live in `~/.microbox`**, with their image cache and settings, not in `~/.microsandbox`. Not below `~/.local/share/microbox`, where one would look for it: the runtime puts sockets 61 bytes further down, and the path of a socket has at most 107 bytes. For the same reason each box is directly in `~/.microbox`, and its name has 8 digits instead of 16. So a home directory can have a path of up to 36 bytes. The script refuses a longer one before it changes anything, and `microbox` before a run.
- **Every download is checked twice where possible.** The script holds the SHA-256 of all four files. Then the `cosign` that passed this check verifies the signature of `microbox` for the release workflow on the tag, with Sigstore's keys that are in the script too. So the check asks nobody, works behind a proxy that only lets GitHub through, and cannot be skipped because a server is down. If it fails, nothing is installed.
- **Missing KVM is a notice, not a refusal.** The spec has the script check for KVM first. It does, but goes on: KVM can often be turned on later, and `setup` is the place that helps with it. A wrong system or a home directory that is too long is refused.
- **The script has no way to be pointed to another server**, also not for tests. The tests change what `github.com` means in a container ([install.md](../install.md#how-it-is-tested)).

## Consequences

- A release has one more file, and its workflow one more job, which installs the signed files before they are published.
- An installation downloads about 270 MB and takes about 330 MB, much of it `cosign`. Two versions beside each other take twice that. The older one stays, because a run may still use it.
- The runtime's version and checksum are pinned in one more place. A test compares the version with INV-03's, and CI compares the checksums with the makers' lists.
- Images that another microsandbox already has are downloaded again.
- The checksums and the signature do not protect against someone who can change the script itself.

## Considered

- **A short link to `~/.microbox` in a directory for running programs**, such as `$XDG_RUNTIME_DIR`: any home directory would do. But then whoever can change that link decides where boxes and their secret values are. It can come later if the limit bothers someone.
- **Installing microsandbox with its own installer:** it changes `~/.microsandbox` and shell profiles, which belong to the user's other microsandbox.
- **An environment variable or a configuration file with the paths:** simple, but then the environment of a run decides which program checks signatures (INV-02).
- **Compiling the programs into `microbox`:** one file of 300 MB for every consumer, also for those that bring their own runtime, and a binary that unpacks programs before it can check anything.
- **A package (`.deb`):** needs `sudo` and a repository with its own keys, and reaches fewer systems.
- **Verifying the signatures of `cosign` and of the runtime too:** `cosign` cannot vouch for itself, and the runtime's makers publish no signature with this file. Their checksums are compared when a pin is raised, in a reviewed pull request.
