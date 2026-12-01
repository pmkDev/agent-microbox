# Skills

Editable copies of skills from [mattpocock/skills](https://github.com/mattpocock/skills) at commit `fe3b143` (2026-11-30), licensed under MIT, see [LICENSE-mattpocock-skills](LICENSE-mattpocock-skills).

| Skill | Role in this repo |
|---|---|
| `setup-matt-pocock-skills` | One-time setup (already done: GitHub tracker, single-context domain docs, no triage skill) |
| `to-spec` | Conversation → `docs/spec/<slug>.md` plus a short spec issue |
| `to-tickets` | Spec → tracer-bullet tickets as GitHub issues with native blocking edges |
| `implement-spec` | Whole spec on one integration branch, tickets as a task graph, parallel implementer subagents |
| `implement` | One ticket, sequentially |
| `tdd` | Red-green loop at agreed seams, called by `implement` / `implement-spec` |
| `code-review` | Two-axis review (Standards, Spec), called at the end of implementation |
| `codebase-design` | Deep-module vocabulary, called by `tdd` when an interface's shape is in question |

## Local changes

- `to-spec`: writes the spec to `docs/spec/` as the source of truth; the issue only summarizes and links. Reason: agents inside the box read the checkout, not the issue tracker.

`code-review` picks up [SECURITY_INVARIANTS.md](../../SECURITY_INVARIANTS.md) through [CODING_STANDARDS.md](../../CODING_STANDARDS.md); no change to the skill itself was needed.
