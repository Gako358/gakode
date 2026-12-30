---
name: review-standards
description: Review conventions learned from pull request comments, per repository
---

Per-repository conventions the `prreview` agent learns from pull request review comments, maintained only by step 9 of its workflow.

## Repositories

Each repository gets its own `### <owner>/<repo>` section with a `Mined through: #<n>` line naming the newest merged pull request already learned from, followed by one bullet per standard: `- <standard> (seen <count>, last #<number>)`, for example `- Prefer composition over inheritance in new modules (seen 3, last #118)`. Raise the count and the pull request number each time a standard recurs, and advance `Mined through:` to the newest pull request read. This file starts with no repository sections; `prreview` adds one the first time it reviews a pull request in that repository.
