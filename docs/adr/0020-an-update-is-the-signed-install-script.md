# ADR-0020: An update runs the signed install.sh of the newest release

- Status: accepted with the merge of ticket #146.
- Date: 2026-12-30

## Context

People who installed `microbox` with `install.sh` do not hear of a newer release. The [spec](../spec/easy-start.md) asks that `microbox` offers it, and that "yes" is enough.

Two things make this more than a convenience. A program that replaces itself is the best place for an attacker to stand: whoever decides what the update runs decides what checks signatures and starts boxes from then on. And a question to a server at every start tells that server something about the user.

`install.sh` already does the hard part ([ADR-0018](0018-installation-with-private-copies.md)): it checks every download and changes the link last. But nobody checks the script itself. For a first installation there is nothing on the machine that could. For an update there is: a `cosign` that was checked, and Sigstore's keys, compiled into `microbox`.

## Decision

- **The update is the `install.sh` of the new release, and nothing else.** There is one way to install, with one set of checks and tests. The new release brings the checksums of its own runtime and `cosign`; the old one cannot know them.
- **The release workflow signs `install.sh` too,** and `microbox` runs it only after its own `cosign` found, without network, the signature of `release.yml` on exactly the tag `vX.Y.Z` that was offered. A script signed for another tag, by another workflow or by nobody is not run. The script must also say `version='X.Y.Z'`: the same workflow signs the program for the same tag, and only one of the two is a script.
- **Only forward.** `microbox` compares the versions itself. It never installs one that is not newer. A pre-release is never offered.
- **The newest release comes from one request:** `https://github.com/pmkDev/agent-microbox/releases/latest` answers with the address of the newest release, and `microbox` reads the version from it without going there. The request has a fixed `User-Agent`, `microbox`, without a version. The answer is a version number of three plain numbers, or it is nothing.
- **Asked at most once in 24 hours, for at most one second.** The time is written down before the question, so a question that fails or is cut off counts. So does one that a clock which was set back leaves up to a day in the future. If it cannot be written down, nothing is asked. `microbox update` is the user's own question and has no such limit.
- **Offered only where a person sits and a second does not matter:** before a command that starts a box or fetches something (`run`, `claude`, `demo` and `fetch`), because it takes its time and uses the network anyway, with a terminal on stdin, stdout and stderr, in its foreground, without `--json`, without `CI`, and not for a run with `--store`, which promises to take nothing from the network. Never before `stop`, which may have to be quick, nor before the rest, such as `key`, `events` and `branch`, which people and scripts use for their output. A new command must decide this, or the program does not compile.
- **Never in the background of the terminal.** Job control stops a process that asks there, so a run behind `&` or `timeout` would stand still without a word. `microbox` looks before it asks GitHub and again before it asks the user.
- **The answer is not shown while it is typed, and only "yes" installs.** A command may ask for a key next; whoever types it too early must not see it on the screen. "No" and Enter are remembered for that version. The question comes before those of the command, and what is typed too much at it is dropped, so a yes to the update is never a yes to a project policy ([ADR-0019](0019-a-yes-before-a-project-policy-applies.md)).
- **What the script says stands behind the mark `  | `**, like all text that `microbox` did not write itself. So the script sees no terminal and draws no progress bar; `microbox` counts the time instead. A download that stands still does not count on for ever: `install.sh` gives up one that gets nothing for 30 seconds, after three more tries. The update ends when the script does, also if the script left a program running.
- **The command goes on with the version it was started with.** Starting the new one in its place would run a program that was not there when the user typed the command.
- **Only an installation updates itself**, and only the one that `~/.local/bin/microbox` leads to. The CLI image, a program that was downloaded or built alone, and an older version that was started by its path are told what to do instead and never ask GitHub.
- **There is no switch** for another server, another signer or an unsigned release.

## Consequences

- A release has one more file, `install.sh.sigstore.json`. Without it, an update to that release is refused.
- The first real update is the one from the first release with `microbox update` to the one after it. Until then, only tests prove it.
- When Sigstore replaces its keys, an installation from before cannot check newer releases any more. It says so and is updated by hand.
- Whoever answers in GitHub's place can hide a new release. They cannot make `microbox` run something else or go back.
- Whoever can set a tag in this repository can reach every installation whose user says yes. This was so for a new installation; now it is so for the existing ones too. The tag can be on any commit: the check that it is on `main` is in the workflow of that commit, and `microbox` compares only the workflow's path and the tag. What limits it is the repository's ruleset for tags.
- Each version stays on disk, about 330 MB, until the user deletes it.

## Considered

- **GitHub's API** (`/repos/…/releases/latest`): 60 questions an hour for each internet address, which a company shares, and a long answer to parse for one number.
- **A checksum of `install.sh` next to it:** whoever can change one can change the other.
- **Installing from the library**, without the script: a second way to install that has to stay equal to the first, and an old version would decide how a new one is laid out.
- **Only a notice that there is a new release:** less risk, but the user then runs the command from the README, which checks less than the update does.
- **Updating without asking:** a new release can break something; the user decides when.
- **Offering before every command:** then a script on a terminal waits for an answer, and `stop --all` for a server.
