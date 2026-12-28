# The deny-by-default loop

Egress starts closed. A box reaches only what its profiles and the project policy allow (INV-10), so the first run of an agent on a new repository usually fails on something it was denied. The loop turns those denials into deliberate decisions:

1. **Run** the agent on a real task: `.github/workflows/loop.yml` (manual dispatch on `main`, environment `e2e`). Inputs: target repository (public), ref, prompt, profiles, `max_turns`. It runs `microbox run --base HEAD` in a checkout of the target repository, so the project policy comes from that commit (INV-11).
2. **Review** the denials: the job summary shows `microbox events` (denials grouped by destination with counts, allowed destinations) and the run summary; the artefact `loop-run` holds the event file, the run summary and the patch. The patch is never applied or executed in that job.
3. **Decide** per destination:
   - **Allow narrowly** by a pull request in the target repository that adds the exact hostname to its `.microbox.toml` with a `reason` (INV-12). It takes effect for runs on a commit that contains it, never from the agent's working tree.
   - **Reject** and write down why, so the next denial of the same name is not reopened: as a comment in the target repository's `.microbox.toml`, next to the allowed entries.
4. **Run again** until the task succeeds without unexplained denials. Review the patch in a pull request of the target repository like any other change; that is the review boundary, not the box.

Hostnames only, never wildcards, IPs or `all` (INV-10); a denial that names only an IP has no hostname to allow ([limits](limits.md)).

## The first loop

Two real tasks: one hostname allowed, two rejected. The workflow's logs expire, so what they showed is recorded here.

### Allowed: `registry.npmjs.org`

The task was a ticket of [job-radar](https://github.com/pmkDev/job-radar): a plugin for Greenhouse job boards, by Claude Code, with the profile `llm-anthropic` and nothing else allowed.

| | [First run](https://github.com/pmkDev/agent-microbox/actions/runs/47397213250) | [Second run](https://github.com/pmkDev/agent-microbox/actions/runs/47402008463) |
|---|---|---|
| Date | 2026-12-04 | 2026-12-04, 27 minutes later |
| Base commit of job-radar | `ee4a29b` | `57f7e5c` |
| Denials | 421, all DNS, all `registry.npmjs.org` | none |
| Allowed destinations | `api.anthropic.com` | `api.anthropic.com`, `registry.npmjs.org` |
| Exit code | 0, with a patch | 0, with a patch |

- **Review:** `npm ci` could not download anything, so the agent could run neither the type check nor the tests nor the build. The run still ended with 0: an exit code does not show that something was missing, the denials do.
- **Decision:** allow that one hostname. The pull request `job-radar#26` added it to [`.microbox.toml`](https://github.com/pmkDev/job-radar/blob/57f7e5c1a7fed385260f9a28c0d2bd94a471e63c/.microbox.toml) with the `reason` "npm ci from package-lock.json (tarballs are integrity-checked); public repository, no secrets in the box". The registry still receives what a box sends it ([limits](limits.md#security-limits)).
- **The patch** was not merged: job-radar got its Greenhouse plugin two days later through another ticket.

### Rejected: `pypi.org` and `github.com`

job-radar's runs asked for nothing that had to be refused. The rejections come from a ticket of [agent-microbox-platform](https://github.com/pmkDev/agent-microbox-platform) (AMP), which Claude Code solved on 2026-12-26 in a box that AMP started, with the profile `amp-forwarder`. Its [events](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/evidence/own-repository/events.jsonl) hold two denials, both DNS; [AMP's report](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/own-repository.md#what-the-proof-run-showed) says what the agent was doing at the time.

| Denied | While | Decision and reason |
|---|---|---|
| `pypi.org` | the agent ran pyright | Rejected. The packages that the lockfiles name are already in the box, checked against their hashes. With the index open, an agent could install anything else, and the index would receive what a box sends it. |
| `github.com` | the agent ran a test that needs a download | Rejected. Anyone can publish on GitHub and read there what others send, so the hostname is far wider than one download. AMP leaves the tests that need such a download [out of a box's checks](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/own-repository.md#what-the-checks-leave-out); its CI runs them. |

The task did not need either: the patch passed all seven checks and was merged after a review and two more commits. A box of AMP is offline on purpose ([AMP's ADR-0020](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/adr/0020-package-fetch.md)), and AMP refuses a repository that opens a hostname itself ([ADR-0018](https://github.com/pmkDev/agent-microbox-platform/blob/main/docs/adr/0018-repository-config.md#amendment-2026-12-25-a-repository-has-no-hooks-and-opens-no-hosts)). That repository has no `.microbox.toml` to hold the comment of step 3, so the rejections are written down here.
