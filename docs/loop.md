# The deny-by-default loop

Egress starts closed. A box reaches only what its profiles and the project policy allow (INV-10), so the first run of an agent on a new repository usually fails on something it was denied. The loop turns those denials into deliberate decisions:

1. **Run** the agent on a real task: `.github/workflows/loop.yml` (manual dispatch on `main`, environment `e2e`). Inputs: target repository (public), ref, prompt, profiles, `max_turns`. It runs `microbox run --base HEAD` in a checkout of the target repository, so the project policy comes from that commit (INV-11).
2. **Review** the denials: the job summary shows `microbox events` (denials grouped by destination with counts, allowed destinations) and the run summary; the artefact `loop-run` holds the event file, the run summary and the patch. The patch is never applied or executed in that job.
3. **Decide** per destination:
   - **Allow narrowly** by a pull request in the target repository that adds the exact hostname to its `.microbox.toml` with a `reason` (INV-12). It takes effect for runs on a commit that contains it, never from the agent's working tree.
   - **Reject** and write down why, so the next denial of the same name is not reopened: as a comment in the target repository's `.microbox.toml`, next to the allowed entries.
4. **Run again** until the task succeeds without unexplained denials. Review the patch in a pull request of the target repository like any other change; that is the review boundary, not the box.

Hostnames only, never wildcards, IPs or `all` (INV-10); a denial that names only an IP has no hostname to allow ([limits](limits.md)).
