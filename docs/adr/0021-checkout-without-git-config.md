# ADR-0021: The host checks out without the repository's git config

- Status: accepted
- Date: 2027-01-02
- Changes: how [ADR-0009](0009-copy-in-workspace.md) makes the workspace (#152)

## Context

The workspace was a `git worktree` of the user's repository, so git checked it out with that repository's config. A config can name programs: smudge and process filters, and since git 2.54 hooks (`hook.<name>.command`), which `core.hooksPath` does not switch off. They ran on the host, with the user's rights, before the box started. A clone brings no config, but a repository that was copied or unpacked with its `.git` does.

## Decision

- The host checks the base commit out in a git directory of its own, which borrows the repository's objects through `objects/info/alternates`, so that git writes nothing into the repository. A sparse checkout's patterns are taken over, because they name no program. No config of the repository, the user or the system is read for it, as `microbox branch` does already.
- No git filter runs. There is no switch to run them. A file that the commit's `.gitattributes` send through a filter reaches the box as git stores it, and the run says so (`filters_not_run`).
- Missing objects of a partial clone are not fetched.

## Consequences

A repository with Git LFS runs, but its large files are pointers in the box. Line-end settings of the user's git no longer apply, the commit's `.gitattributes` do. Nothing is registered in the user's repository, so runs no longer take turns with `git worktree`.
