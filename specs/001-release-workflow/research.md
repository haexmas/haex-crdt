# Research: Release workflow

All findings below were checked on 2026-12-07. Behaviour marked **verified**
was run with release-plz 0.4.3 (nixpkgs) in the haex-crdt devshell, on a
throwaway clone of `main` at `034a211` that has the tag `v0.1.0`.

## R1 — Versions from git tags, no registry

- **Decision**: `git_only = true` in `release-plz.toml`.
- **Rationale**: haex-crdt is not on crates.io, and FR-006 forbids
  publishing it. In git-only mode release-plz reads the last release from
  the tags matching `git_tag_name` and skips `cargo publish`; setting
  `publish = true` together with it is an error. The docs say that packages
  with `publish = false` are still tagged in this mode.
- **Verified**: "Latest release of package haex-crdt: tag `v0.1.0`".
- **Alternatives considered**: the default registry mode with
  `publish = false` (rejected: release-plz still asks the registry for the
  latest release, and there is none); cargo-release (rejected: the operator
  chose release-plz, and cargo-release has no release PR).

## R2 — How the first release becomes 0.5.0

- **Decision**: this feature raises `version` in `Cargo.toml` from `0.4.0`
  to `0.5.0` by hand, once. release-plz then writes the changelog entry for
  0.5.0, covering all commits since `v0.1.0`, into its first release
  proposal.
- **Rationale**: **verified**. When the manifest's version is above the last
  tag, release-plz logs "local version (0.5.0) > registry version (0.1.0).
  Only changelog will be updated." It keeps the version and writes the
  `## [0.5.0]` entry. Left at `0.4.0`, the first release would be 0.4.0
  (verified the same way), against the clarification in the spec.
- **Consequence for the Reuse list**: the version change to `0.5.0` is the
  one hand edit of the version this feature makes. Every later version
  change comes from the release proposal (FR-003).
- **Alternatives considered**: a tag `v0.4.0` on an older commit so that
  release-plz bumps from 0.4.0 to 0.5.0 by itself (rejected: it invents a
  release that never existed, and FR-007 forbids tags outside the workflow).

## R3 — Only the merged proposal releases

- **Decision**: `release_always = false`.
- **Rationale**: with it, `release-plz release` releases only when the
  commit on `main` comes from a merged release PR (FR-010). Merging this
  feature's own PR, which carries `0.5.0` without a tag, therefore releases
  nothing; the release waits for the proposal.

## R4 — Which commits open a proposal

- **Decision**: `release_commits = "^(feat|fix|perf|refactor)"`.
- **Rationale**: the package has no `include` list, so every tracked file is
  part of it, and without this filter a `docs:` or `chore(spaex):` commit
  alone would open a proposal (spec edge case). **Verified**: after a
  release, a lone `docs:` commit gives "no commit matches the
  `release_commits` regex"; a `fix:` gives 0.5.1; a `feat!:` gives 0.6.0
  (pre-1.0 rule of FR-001). Commits outside the filter still appear in the
  changelog once a matching commit opens the proposal.
- **Alternatives considered**: an `include` list in `Cargo.toml` (rejected:
  it changes what a git dependency checks out for consumers and is a
  separate decision).

## R5 — Changelog format and merge commits

- **Decision**: keep release-plz's default changelog template and parsers
  (Keep a Changelog layout; `feat` → Added, `fix` → Fixed, everything else
  → Other; breaking changes marked `[**breaking**]`), add no parser that
  skips commits, and leave `protect_breaking_commits` at a value that never
  drops a breaking commit (`true`).
- **Rationale**: **verified** on the history since `v0.1.0`: 184 commits,
  29 of them breaking, all 29 marked `[**breaking**]` in the entry
  (SC-003). The constitution requires changelog tooling to process merge
  commits and not to exempt auto-generated merge subjects. release-plz does
  not filter by subject: it attributes a commit to the package by the
  changes it brings. A merge commit that brings changes of its own (a merge
  commit with a Conventional-Commits header, as `541e465 fix!: …`, or a
  conflict resolution) is listed; a merge that adds nothing beyond its
  branch is represented by the branch's commits. No configuration in this
  feature exempts any commit by its subject.
- **Observed, accepted**: a merge commit with a Conventional header and its
  branch commit with the same subject both appear (e.g. the tombstone fix
  of #71). That is the history as it is; the changelog is not edited by
  hand.

## R6 — Token for the release proposal

- **Finding**: a pull request opened with the workflow's `GITHUB_TOKEN`
  starts no other workflows, so `ci.yml` would not run on the release
  proposal (FR-003). In addition, the repository setting "Allow GitHub
  Actions to create and approve pull requests" is off
  (`can_approve_pull_request_reviews: false`), so `GITHUB_TOKEN` cannot open
  the proposal at all. `main` has no required status checks, so nothing
  would stop a merge without checks.
- **Decision (recommended, operator to confirm)**: a GitHub App owned by
  the `haexmas` organisation, installed on haex-crdt only, with repository
  permissions Contents: read & write and Pull requests: read & write; its
  Client ID and private key stored as the repository secrets
  `RELEASE_PLZ_APP_CLIENT_ID` and `RELEASE_PLZ_APP_PRIVATE_KEY`. The workflow mints
  a short-lived installation token with `actions/create-github-app-token`.
- **Rationale**: proposals opened with an App token start `ci.yml`
  normally; the token expires after an hour and is scoped to one
  repository; it is not tied to a person's account (FR-011).
- **Alternatives considered**:
  - Fine-grained personal access token as a secret: simplest to set up, but
    tied to a person, with an expiry to renew, and the person appears as
    author of every proposal.
  - `GITHUB_TOKEN` plus turning on the repository setting, and closing and
    reopening each proposal by hand to start CI: no secret, but every
    release needs a manual step, and forgetting it merges an unchecked PR.

## R7 — Workflow shape

- **Decision**: a new `.github/workflows/release.yml`, triggered on `push`
  to `main`, with two jobs as release-plz documents them:
  - `release-plz-release` runs `command: release`; permissions
    `contents: write`, `pull-requests: read`.
  - `release-plz-pr` runs `command: release-pr`; permissions
    `contents: write`, `pull-requests: write`; `concurrency` group
    `release-plz-${{ github.ref }}` with `cancel-in-progress: false`, so two
    quick merges end in the state of the later one (spec edge case).
  - Both check out with `fetch-depth: 0` (the tags and the history are
    needed) and `persist-credentials: false`, install the toolchain pinned
    to ci.yml's `RUST_VERSION`, and pin the release-plz binary through the
    action's `version` input to the verified `0.4.3`.
  - Workflow-level `permissions: {}`; each job asks only for its own.
  - Third-party actions (`release-plz/action`,
    `actions/create-github-app-token`) are pinned by full commit SHA, as
    ci.yml pins `dtolnay/rust-toolchain`; `release-plz/action` v0.5.149 is
    `9e6a522cd311cdbedafbbb111a9aa82d2f97f90b`.
- **Rationale**: a separate file keeps ci.yml's workflow-wide
  `contents: read` intact (FR-011); the job split is the documented setup.
- `semver_check = false`: cargo-semver-checks compares against a registry
  baseline, which does not exist here, and breaking changes are already
  declared in the commits.

## R8 — Tag format

- **Decision**: `git_tag_name = "v{{ version }}"`, which is release-plz's
  default for a single package; set explicitly so that it does not change if
  a second package appears (FR-008).
- **Verified**: release-plz recognises the existing `v0.1.0` as the latest
  release.

## R9 — Existing tag for the computed version

- **Finding**: release-plz does not move tags; it releases a version only if
  its tag does not exist yet. A conflicting tag makes `git push` of the tag
  fail, and the job fails visibly (FR-007, spec edge case). Nothing in the
  workflow deletes or force-pushes tags; branch protection already forbids
  force pushes on `main`.
