# Quickstart: validating the release workflow

## Prerequisites

- The GitHub App from [research R6](research.md#r6--credentials) is
  installed on haexmas/haex-crdt, and its secrets are set.
- The crates.io token from research R6 is stored as `CARGO_REGISTRY_TOKEN`.
- The feature PR is merged to `main`.

## 1. Local dry run (before merging)

In a throwaway clone of the feature branch that has the tag `v0.1.0`,
inside `nix develop`, with release-plz 0.4.3 on `PATH`:

```sh
release-plz update
cargo package --list
cargo publish --dry-run
```

Expected:

- log line "Package `haex-crdt` not found", then "next version is 0.5.0"
- a new `CHANGELOG.md` with `## [0.5.0]`, whose entry marks 29 commits
  `[**breaking**]` (`grep -c '\[\*\*breaking\*\*\]' CHANGELOG.md`)
- `Cargo.toml` still at `0.5.0`
- the package list holds `src/`, `tests/`, `README.md`, `CHANGELOG.md`, the
  two licence files and the files cargo adds, nothing else
- `cargo publish --dry-run` ends with "aborting upload due to dry run" and
  no warning

## 2. First proposal (after merging)

- The `Release` workflow run on the merge commit succeeds; its
  `release-plz-release` job publishes nothing (the merge is not a release
  PR).
- A PR `chore: release v0.5.0` from a `release-plz-*` branch is open; it
  changes `CHANGELOG.md` only; `CI` runs on it and passes.

## 3. First release

- Merge the proposal (rebase-merge).
- Expected within minutes: `haex-crdt 0.5.0` on crates.io, tag `v0.5.0` on
  the merge commit, a GitHub release `v0.5.0` whose notes equal the
  changelog entry, and no new proposal.

```sh
git fetch --tags && git show --no-patch v0.5.0
gh release view v0.5.0
cargo info haex-crdt@0.5.0
```

## 4. Consumer

In a scratch crate outside the haexmas repositories:

```toml
haex-crdt = "0.5"
```

`cargo build` resolves `haex-crdt 0.5.0` from crates.io. With
`{ git = "https://github.com/haexmas/haex-crdt", tag = "v0.5.0" }` instead,
`cargo metadata` resolves the same version.

## 5. Next release

- A `docs:` commit alone lands: no proposal opens.
- A `fix:` commit lands: a proposal `chore: release v0.5.1` opens.

## 6. Switch to trusted publishing (follow-up, research R12)

- On crates.io, add a trusted publisher for `haex-crdt`: owner `haexmas`,
  repository `haex-crdt`, workflow `release.yml`.
- Merge the follow-up PR (no `CARGO_REGISTRY_TOKEN` in the workflow,
  `id-token: write` on the release job, `semver_check = true`).
- Delete the secret `CARGO_REGISTRY_TOKEN` and revoke the token on
  crates.io. The next release publishes without it; its job log shows the
  trusted-publishing token being retrieved and revoked.
