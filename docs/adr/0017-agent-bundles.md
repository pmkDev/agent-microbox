# ADR-0017: An agent can come from its maker, as an agent bundle

- Status: accepted with the merge of ticket #138. That the agent comes from its maker, and the wording of INV-06, are the owner's decision (spec [Easy start](../spec/easy-start.md)).
- Date: 2026-12-30

## Context

[ADR-0008](0008-signed-layered-images.md) gives every agent an image of its own. That image is large, a new version of the agent needs two pull requests and a publish in between, and this project passes on a program that belongs to somebody else. Easy start wants one small image and an agent that a release of `microbox` brings.

Nobody signs Claude Code's npm package in a way that `cosign` checks against an identity we could pin. So what holds for images (INV-02) and toolchains (INV-04) cannot hold here.

## Decision

- **One recipe per agent, compiled into the CLI:** name, version, address, SHA-256, size, the program's place in the archive, root's settings, the profile and the command line. There is one, Claude Code, from Anthropic's npm package for Linux x86_64. Code outside the module of the recipes can neither make nor change one; the compiler refuses it. Tests make their own with the feature `test-recipes`, which only dev-dependencies may turn on.
- **The checksum decides, not a signature.** It is reviewed in a pull request like the digest of an image. INV-06 is the rule.
- **The host downloads the archive once and does not trust the file it keeps.** Every run copies it into a file without a name and compares the bytes it copied. Another program on the host can change the kept file at any moment; that no longer matters to the run.
- **The run's copy is compared again while it goes in.** It has no name, but a process of the same user, such as a `pre-start` hook, can still open it below `/proc/<pid>/fd` and write to it. So the first comparison also takes the SHA-256 of every 256 KiB of the archive. Each of these pieces is read into memory, compared there and handed to the runtime from there. The first one that differs ends the run before the agent starts, and nothing of it reaches the box. So the box unpacks only bytes that had the checksum.
- **The line is the runtime.** The rule holds up to the moment `microbox` hands the bytes over. It does not make the host safe from the user who runs `microbox`: a process of that user can replace `microbox`, the runtime or the disk of a running box, and where the system allows it change their memory ([limits](../limits.md#security-limits)).
- **A changed file ends the run.** It is not downloaded again in silence: the change has a reason that somebody should look at. The error names the file.
- **`curl` downloads,** as a program with fixed arguments, over HTTPS and without following a redirect. The library gets no HTTP client, as in [ADR-0013](0013-toolchain-bundles.md).
- **In the box it is like a toolchain bundle:** copied, not mounted (INV-30), in a directory the host chooses, root's, without set-id bits or special files. Its command and its settings are written by the host's fixed script, not taken from the archive.
- **Exit code 13 `agent_bundle_rejected`** covers a failed download, wrong bytes and a copy that was changed after the check. Only in the last case was a box started; it is destroyed, and the agent did not run.
- **`microbox run` gets no option for it.** The library takes the bundle in the run request; the short form of the spec will use it.

## What changes in ADR-0008

- An agent no longer needs an image. It is in a signed image, or in an agent bundle in `microbox-base`.
- **The maker's bytes are pinned by us but not signed by us.** We do not build, scan, publish or attest them. What we vouch for is that every run gets the bytes that were reviewed.
- Adding an agent as a bundle means one recipe and one profile. The CLI does change, and the agent arrives with the next release.
- Unchanged: exact versions, no self-update, updates as pull requests that pass the tests, and signed images. `microbox-claude` stays pinned until the Platform has moved.

## Consequences

- One pull request raises an agent. Version, checksum and size rise together: Renovate proposes the version, and a person runs [`images/claude-code-bundle.sh`](../../images/claude-code-bundle.sh). Without it the pull request stays red, because the bytes do not have the old checksum.
- A run depends on the maker's server the first time it uses a version, and only then.
- A maker that removes a version breaks new installations of the releases that pin it, not the hosts that kept it.
- INV-06 is about the agent program that `microbox` brings. `--dev-image` stays INV-02's own exception, and what a repository or a folder of prepared packages holds is still the caller's ([limits](../limits.md#security-limits)).

## Considered

- **Publishing the archive ourselves, signed:** one more copy of somebody else's program to pass on, and the signature would say only that we pinned it. The checksum says that already.
- **npm in the box or on the host:** many more programs in the path, for one file.
- **An HTTP client in the library:** more code in the trusted computing base than one call of `curl`.
- **Writing the archive to the box's disk and comparing it there before it is unpacked:** the box would need room for it, and the comparison would run in a program of the image. The host can do it without either.
- **Trusting the kept file after the first check:** rejected. Whoever can write to the state directory could then bring any program into every box.
