# ADR-0004: Two-level policy, read from the base commit

- Status: accepted
- Date: 2026-12-01

## Context

The agent works on a checkout of the very repository that may contain its project policy. If the CLI read policy from the working tree, the agent could grant itself access.

## Decision

- Profiles live centrally in this repo (`profiles/*.toml`); the project policy (`.microbox.toml`) lives in the consuming repo and can only select, narrow, or add entries with a `reason`.
- The CLI reads the project policy from the base commit, never from the working tree.
- TOML with schema validation; wildcards, IP/CIDR and `all` are rejected.
- Both are protected by CODEOWNERS; changes go through PR review.

## Consequences

A policy change by the agent can only arrive as part of its patch and therefore through review. Unused entries can be found from events (`microbox policy audit`, later).

This protects the policy from the agent, not the user from a repository somebody else wrote. For the short form `microbox claude`, [ADR-0019](0019-a-yes-before-a-project-policy-applies.md) adds a question.
