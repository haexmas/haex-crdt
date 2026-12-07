# Contract: haex-crdt releases

What a consumer of haex-crdt and the maintainer can rely on once this
feature is in place.

## For consumers

- A release is a git tag `vX.Y.Z` in `https://github.com/haexmas/haex-crdt`.
  Depend on it by tag:

  ```toml
  haex-crdt = { git = "https://github.com/haexmas/haex-crdt", tag = "v0.5.0" }
  ```

- The crate at that tag reports `version = "X.Y.Z"`.
- A tag is never moved, deleted or reused.
- Versions follow semantic versioning. Below 1.0, a minor bump
  (`0.5` → `0.6`) may break the API; a patch bump (`0.5.0` → `0.5.1`) does
  not.
- `CHANGELOG.md` at the tag lists every release up to it. Every breaking
  change carries `[**breaking**]`; the commit it names has a
  `BREAKING CHANGE:` footer or `!` that says what to change.
- The crate is not published to crates.io.

## For the maintainer

- Merge feature and fix PRs as today (rebase-merge or merge commit with a
  Conventional-Commits subject; never squash).
- A PR titled `chore: release vX.Y.Z` from a `release-plz-*` branch appears
  and stays current. Review its changelog, wait for its checks, merge it.
  The tag and the GitHub release follow within minutes.
- Do not edit the version in `Cargo.toml` by hand, and do not create
  `v*` tags by hand.
- Closing the proposal postpones the release; the next matching commit
  opens it again.

## Configuration surface

| File | Owner | Purpose |
| --- | --- | --- |
| `release-plz.toml` | this feature | git-only mode, tag format, release gating, changelog |
| `.github/workflows/release.yml` | this feature | runs `release-pr` and `release` on push to `main` |
| `CHANGELOG.md` | release-plz | written by the proposal; not edited by hand |
| secrets `RELEASE_PLZ_APP_CLIENT_ID`, `RELEASE_PLZ_APP_PRIVATE_KEY` | operator | GitHub App credentials (research R6) |
