---
name: delivery
description: "Take an issue to a merged pull request under the checks."
version: 1.0.0
author: LINA, Hermes Agent
license: MIT
platforms: [linux, macos, windows]
metadata:
  hermes:
    tags: [delivery, issues, pull-requests, merge, ci, review]
    category: software-development
    related_skills: [github]
---

# Delivery Skill

The command path from an issue to a merged pull request in a lina-system repository. The
rules themselves are in [docs/delivery.md](../../../docs/delivery.md); this skill does not
restate them.

## When to Use

- Before you start an issue, open a pull request or merge one in a lina-system repository.

## Procedure

1. Check the issue can start: `gh issue view <n> --json body,labels,milestone`
2. Branch from the latest `dev`: `git switch -c <type>/<n>-<slug> origin/dev`
3. Open one pull request for the issue, into `dev`:
   `gh pr create --base dev --title "<type>(<scope>): <what>" --body-file <file>`.
   A change users see adds its changelog line as a new file `changelog.d/<n>.md` (a heading
   `### Added`, `### Changed`, `### Fixed` or `### Removed`, an empty line, one bullet ending
   `(lina#<n>)`), never as a line in `CHANGELOG.md`.
4. Wait for the required checks on the head: `gh pr checks <pr> --required --watch`
5. On a P0/P1 finding, fix it on the branch; the new head gets its own review.
6. Merge only as step 7 of the rules says.
