# ADR-0019: The short form asks before a project policy applies

- Status: accepted with the merge of ticket #142. That the user is asked, once per repository and again after a change, is the owner's decision of 2026-12-30.
- Date: 2026-12-30

## Context

`microbox claude "<task>"` applies the project policy of `HEAD` without being told to. [ADR-0004](0004-policy-from-the-base-commit.md) protects that file from the agent: it is read from the base commit. It does not protect the user from the repository. A project policy can name [hooks](../configuration.md#hooks), which are programs on the user's machine, outside of the box. So in a repository that was just cloned, one harmless-looking command would start what a stranger wrote.

With `microbox run` the user names the commit whose policy applies (`--base`). Without it no project policy applies.

## Decision

- **The short form asks before a project policy applies for the first time, and again after the file changed** (INV-16). It shows what the file allows: programs that run on this machine, hosts, secrets, limits, profiles and toolchains. A repository without the file asks nothing. Without a terminal, with `--json` or with `CI` set, a missing yes ends the command with a message (exit 2).
- **The file is read once, from the commit.** What is shown, what the yes is tied to and what the run applies are the same bytes.
- **The yes is tied to the content:** the SHA-256 of the whole file. A changed comment asks again too. That is simpler than to decide which changes matter, and it cannot be wrong.
- **The yes is kept in the state directory,** one file per repository, `<state_dir>/approvals/<hash>`. The repository can never bring a yes of its own. Only the newest yes counts, so a return to an older version of the file asks again.
- **A repository is recognised by its git directory,** the one all its worktrees share. A second clone, or the same repository after it was moved, asks once more. Its address or its first commit would not do: whoever makes a repository chooses both. The price: another repository that is later put at the same path, with exactly the same file, is not asked about ([limits](../limits.md#security-limits)).
- **Text from the file cannot deceive the terminal.** Control characters and characters that turn or hide text are shown as codes. Long lines are broken, never cut, and every line from the file stands behind a mark that `microbox` does not use for its own words. A file over 64 KiB is refused, because nobody reads it.
- **`microbox run` stays as it is.** Scripts and the Platform name the commit and answer for it.

## Consequences

- A team that changes its policy often is asked often: each member, on each machine, for each version of the file.
- A script cannot say yes. There is no option for it, because an option gets copied without being read. Such a script uses `microbox run --base`.
- The question covers the policy file, not the files that its programs read. If a hook is a script in the repository, a later change to the script asks nothing ([limits](../limits.md#security-limits)). The question says so.
- The question comes before any program of the policy starts. Whether the user reads it is up to the user.

## Considered

- **No question, only a line that names the programs:** the program would have run before the line is read.
- **Ignoring the hooks of a project policy in the short form:** a run would then lack a check that the repository's owner relies on, without anybody noticing.
- **Asking only for files with hooks:** a host or a secret that a stranger adds can carry the user's code or secret away.
- **A yes for a person or an address, such as one GitHub organisation:** needs signed commits or trust in what a repository says about itself.
