# Quickstart: validating the release workflow

## Prerequisites

- The GitHub App from [research R6](research.md#r6--token-for-the-release-proposal)
  is installed on haexmas/haex-crdt, and its secrets are set.
- The feature PR is merged to `main`.

## 1. Local dry run (before merging)

In a throwaway clone of the feature branch that has the tag `v0.1.0`,
inside `nix develop`, with release-plz 0.4.3 on `PATH`:

```sh
release-plz update
```

Expected:

- log line "Latest release of package haex-crdt: tag `v0.1.0`"
- log line "local version (0.5.0) > registry version (0.1.0). Only changelog will be updated."
- a new `CHANGELOG.md` with `## [0.5.0]`, whose entry marks 29 commits
  `[**breaking**]` (`grep -c '\[\*\*breaking\*\*\]' CHANGELOG.md`)
- `Cargo.toml` still at `0.5.0`

## 2. First proposal (after merging)

- The `Release` workflow run on the merge commit succeeds; its
  `release-plz-release` job releases nothing (the merge is not a release PR).
- A PR `chore: release v0.5.0` from a `release-plz-*` branch is open; it
  changes `CHANGELOG.md` only; `CI` runs on it and passes.

## 3. First release

- Merge the proposal (rebase-merge).
- Expected within minutes: tag `v0.5.0` on the merge commit, a GitHub
  release `v0.5.0` whose notes equal the changelog entry, and no new
  proposal.

```sh
git fetch --tags && git show --no-patch v0.5.0
gh release view v0.5.0
```

## 4. Consumer pin

In a scratch crate:

```toml
haex-crdt = { git = "https://github.com/haexmas/haex-crdt", tag = "v0.5.0" }
```

`cargo metadata` resolves `haex-crdt 0.5.0`.

## 5. Next release

- A `docs:` commit alone lands: no proposal opens.
- A `fix:` commit lands: a proposal `chore: release v0.5.1` opens.
