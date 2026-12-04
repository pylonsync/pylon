# Releasing Pylon

A release is a `vX.Y.Z` tag on `main`. Two things create one:

- Merging the "chore: release X.Y.Z" PR that release-please keeps open. It
  collects `feat:` and `fix:` commits since the last release.
- `./release.sh <patch|minor|major|X.Y.Z> --tag`, which bumps every version
  file, commits, tags, and pushes. It refuses a dirty tree and a HEAD whose
  `ci.yml` run is not green (see the header of `release.sh`).

The tag starts `.github/workflows/release.yml`. Its jobs are the list of what
ships: npm packages, the `pylon-replication` and `pylon-shard-guest` crates,
prebuilt binaries for the targets in its `prebuild` and `binaries`
matrices, the mirror repos, and the Docker image. `release.yml` waits for
`ci.yml` on the tagged commit before it publishes.

## Commit prefixes

release-please reads Conventional Commits: `feat:` bumps minor, `fix:` bumps
patch, and `chore:`, `docs:`, `ci:`, `test:`, `refactor:` do not release. The
text after the colon goes into the changelog, so write it for users.

## When something fails

- Publish jobs skip versions that already exist. Fix the cause and re-run
  `release.yml` for the same tag.
- A version cannot be published twice. Release the next patch.
- If the release PR bumped only part of the workspace, run
  `./release.sh X.Y.Z` on the release commit and commit what it changes
  before tagging.
