# Pylon

CI enforces formatting, lints, tests, and the agent-doc checks in
`tools/check-agent-docs.mjs`. These rules are the ones CI cannot check.

- Work on a branch (`fix/…`, `feat/…`, `chore/…`) and open a PR against `main`. Do not push to `main`. Release commits and tags come only from `./release.sh --tag` or release-please.
- Do not create git worktrees unless asked. Each one builds its own `target/` (5–11 GB).
- A feature is done when its security-critical part works. Do not ship storage or endpoints with the verification left for later, and do not add an env var that turns a check off.
- Use a real parser (XML, JWT, ASN.1) where one exists. Do not scan strings with regexes instead.
- State that must survive a restart goes in SQLite and Postgres, with the same behavior in both. Do not ship an in-memory-only store for it.
- Before you say a change works, run it: check Cloud features in a browser and smoke-test binary changes. If you were asked for a review by a reviewer agent, run that agent.
