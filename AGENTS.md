---
description: Mandatory branch-and-PR workflow and operating rules for Pylon
---

# Pylon Repository Rules

## Branch & PR Workflow (Mandatory)

Every change in this repository must go through a dedicated branch and a GitHub Pull Request against `main`:

- **Never commit or push feature, fix, doc, or chore changes directly to `main`.** Create a branch (`fix/<slug>`, `feat/<slug>`, `chore/<slug>`), push it to `origin`, and open a PR (`gh pr create`) against `main`.
- **One focused branch + PR per task.** CodeRabbit and GitHub Actions CI review every PR; review and address CodeRabbit feedback before merging.
- **Do not create git worktrees unless explicitly requested.** Work on branches in the main checkout so Rust builds share one `target/` cache.
- **Releases:** Only release version bumps/tags (`./release.sh --tag` or `release-please` PRs) cut tags on `main` after CI is green.

See also `CLAUDE.md` for engineering standards (end-to-end delivery, no insecure bypass flags, no shortcuts).
