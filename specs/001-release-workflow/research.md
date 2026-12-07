# Research: Release workflow

All findings below were checked on 2026-12-07. Behaviour marked **verified**
was run with release-plz 0.4.3 (nixpkgs) in the haex-crdt devshell, on a
throwaway clone of `main` that has the tag `v0.1.0`, or read in the
release-plz 0.4.3 source (`crates/release_plz_core/src/command/release.rs`,
tag `release-plz-v0.4.3`).

The first version of this research kept the crate off crates.io (git-only
mode). The clarification of 2026-12-07 reversed that: every release is
published to crates.io. R1, R2, R6, R7 and R9 were revised, R10–R12 added.

## R1 — Publish to crates.io; read the last release from it

- **Decision**: release-plz's default registry mode: `publish` stays on, no
  `git_only`. The last release is read from crates.io.
- **Rationale**: the operator wants others to use the crate. The crate name
  `haex-crdt` is free on crates.io; every dependency comes from crates.io
  (no `git` or `path` dependency); `cargo publish --dry-run` packages and
  verifies the crate without errors (**verified**).
- **Alternatives considered**: git-only mode (the first decision; rejected
  by the clarification); release-please as in vault-sdk (rejected: it does
  not publish, a second workflow would have to run `cargo publish` on the
  tag, while release-plz publishes, tags and releases in one step).

## R2 — How the first release becomes 0.5.0

- **Decision**: this feature raises `version` in `Cargo.toml` from `0.4.0`
  to `0.5.0` by hand, once.
- **Rationale**: **verified** in registry mode: release-plz logs "Package
  `haex-crdt` not found", then "next version is 0.5.0", keeps the
  manifest's version and writes the `## [0.5.0]` entry covering all commits
  since `v0.1.0`, with all 29 breaking commits marked. After the first
  publish it computes later versions from the version on crates.io.
  (In git-only mode the same hand edit was needed, otherwise the first
  release would have been 0.4.0; also verified.)
- **Alternatives considered**: a tag `v0.4.0` on an older commit (rejected:
  it invents a release that never existed; FR-007).

## R3 — Only the merged proposal releases

- **Decision**: `release_always = false`.
- **Rationale**: `release-plz release` publishes and tags only when the
  commit on `main` comes from a merged release PR (FR-010). Merging this
  feature's PR, which carries `0.5.0`, therefore publishes nothing.

## R4 — Which commits open a proposal

- **Decision**: `release_commits = "^(feat|fix|perf|refactor)"`.
- **Rationale**: **verified**: after a release, a lone `docs:` commit gives
  "no commit matches the `release_commits` regex"; a `fix:` gives 0.5.1; a
  plain `feat:` also gives 0.5.1 (re-checked after a review change had
  claimed a minor bump); a `feat!:` gives 0.6.0 (pre-1.0 rule of FR-001). Commits outside the filter
  still appear in the changelog once a matching commit opens the proposal.
  With the `include` list of R10, release-plz also ignores commits that
  touch no packaged file.

## R5 — Changelog format and merge commits

- **Decision**: keep release-plz's default changelog template and parsers
  (Keep a Changelog layout; `feat` → Added, `fix` → Fixed, everything else
  → Other; breaking changes marked `[**breaking**]`), add no parser that
  skips commits, and set `protect_breaking_commits = true`.
- **Rationale**: **verified** on the history since `v0.1.0`: all 29
  breaking commits are marked `[**breaking**]` (SC-003). The constitution
  requires changelog tooling to process merge commits and not to exempt
  auto-generated merge subjects. release-plz does not filter by subject: a
  merge commit that brings changes of its own is listed; a merge that adds
  nothing beyond its branch is represented by the branch's commits.
- **Observed, accepted**: a merge commit with a Conventional header and its
  branch commit with the same subject both appear (e.g. the tombstone fix
  of #71).

## R6 — Credentials

- **Release proposal (GitHub)**: a pull request opened with `GITHUB_TOKEN`
  starts no other workflows, and the repository setting that lets
  `GITHUB_TOKEN` open PRs is off. **Decision** (operator confirmed): a
  GitHub App owned by `haexmas`, installed on haex-crdt only, repository
  permissions Contents: read & write and Pull requests: read & write; its
  Client ID and private key are the repository secrets
  `RELEASE_PLZ_APP_CLIENT_ID` and `RELEASE_PLZ_APP_PRIVATE_KEY`.
  `actions/create-github-app-token` v3 mints a one-hour installation token
  per job, narrowed with `permission-*` inputs; v3 deprecates the `app-id`
  input in favour of `client-id`.
- **Publishing (crates.io)**: trusted publishing (OIDC, no secret) can only
  be configured for a crate that exists: the crates.io API creates a GitHub
  configuration for a named crate, and there is no pending-publisher
  mechanism. **Decision** (operator chose option A): the first publish uses
  a crates.io API token with the scope `publish-new`, limited to the crate
  `haex-crdt` and with a short expiry, as the repository secret
  `CARGO_REGISTRY_TOKEN`, read only by the `release` job. Afterwards: R12.
- **Alternatives considered**: a permanent API token (rejected: a
  long-lived secret); publishing 0.5.0 by hand (rejected: bypasses the
  proposal, and release-plz then sees the version as already published and
  skips the tag, **verified** in the source: `is_already_published` →
  `return Ok(false)` before `create_git_tag_and_release`).

## R7 — Workflow shape

- **Decision**: `.github/workflows/release.yml`, triggered on `push` to
  `main`, with the two documented jobs:
  - `release-plz-release`: `command: release`; job permissions
    `contents: write`, `pull-requests: read`; App token narrowed to the
    same; env `CARGO_REGISTRY_TOKEN` from the secret.
  - `release-plz-pr`: `command: release-pr`; job permissions
    `contents: write`, `pull-requests: write`; App token narrowed to the
    same; `concurrency` group `release-plz-${{ github.ref }}` with
    `cancel-in-progress: false`. No registry credential: reading crates.io
    needs none.
  - Both check out with `fetch-depth: 0` and `persist-credentials: false`
    (release-plz pushes with the token it receives as `--git-token`, as in
    its documented setup), install the toolchain pinned to ci.yml's
    `RUST_VERSION`, and pin the release-plz binary to `0.4.3` through the
    action's `version` input.
  - Workflow-level `permissions: {}`; actions pinned by full commit SHA:
    `actions/checkout` v4 = `11d5960a326750d5838078e36cf38b85af677262`,
    `release-plz/action` v0.5.149 =
    `9e6a522cd311cdbedafbbb111a9aa82d2f97f90b`,
    `actions/create-github-app-token` v3.4.0 =
    `f418cff399f7aef4c2f0ad47e25ca7a6abbdd6fc`.
- **`semver_check = false`** for now: there is no published baseline before
  0.5.0. It is turned on with R12, when it can be verified against 0.5.0.

## R8 — Tag format

- **Decision**: `git_tag_name = "v{{ version }}"`, set explicitly (FR-008).
- **Verified**: release-plz recognises the existing `v0.1.0`.

## R9 — Order of publish, tag and release; existing versions

- **Verified** in the source: `release_package` runs `cargo publish` first;
  if it fails, the function bails before `create_git_tag_and_release`, so
  no tag or GitHub release exists for an unpublished version (spec edge
  case, SC-005). A version already on crates.io is not published again.
  release-plz checks whether the tag exists before releasing and never
  moves or deletes tags; nothing in the workflow force-pushes.

## R10 — Package contents and metadata

- **Decision**: in `Cargo.toml`,
  `include = ["/src/", "/tests/", "/README.md", "/CHANGELOG.md", "/LICENSE-APACHE", "/LICENSE-MIT"]`,
  `keywords = ["crdt", "sqlite", "sqlcipher", "sync", "hlc"]`,
  `categories = ["database", "data-structures"]`, and
  `[package.metadata.docs.rs] features = ["raw-connection"]` so docs.rs
  documents the whole API.
- **Rationale**: without `include`, the package holds 263 files, among them
  `.spaex`, `.specify`, `.claude`, `.agents`, `specs` and the nix flake.
  With it, **verified**: 140 files (src, tests, README, CHANGELOG, licences,
  plus the files cargo adds), 231 KiB compressed, `cargo publish --dry-run`
  without warnings (FR-006). `include` changes only what `cargo package`
  ships and what release-plz counts as a package change; consumers of the
  git tag still build from the repository.

## R11 — README links on crates.io

- **Finding**: crates.io renders the README and resolves relative links
  against the repository URL. Links into `src/` work; three links to
  `../haex-vault/docs/plans/2026-09-04-haex-crdt-extraction-plan.md` would
  point into haex-crdt and break.
- **Decision**: replace them with the absolute URL in the public
  haex-space/haex-vault repository
  (`https://github.com/haex-space/haex-vault/blob/main/docs/plans/2026-09-04-haex-crdt-extraction-plan.md`,
  checked to exist on `main`) (FR-012).

## R12 — After the first publish: trusted publishing

- **Finding** (**verified** in the source): release-plz 0.4.3 uses crates.io
  trusted publishing by itself when no registry token is set, the job runs
  on GitHub Actions and can request an OIDC token. A secret that is set but
  empty makes it fail instead (`verify_ci_cargo_registry_token`), so the
  `CARGO_REGISTRY_TOKEN` line must leave the workflow, not only the secret.
- **Decision**: a follow-up change after 0.5.0 is on crates.io: the operator
  adds a trusted publisher for `haex-crdt` (owner `haexmas`, repository
  `haex-crdt`, workflow `release.yml`); the workflow drops the
  `CARGO_REGISTRY_TOKEN` env and gives the `release` job `id-token: write`;
  `semver_check` is turned on and checked against 0.5.0; then the operator
  deletes the secret and revokes the token (FR-011).
- **Done 2026-12-07**: 0.5.0 was published by the release job; the operator
  added the trusted publisher. **Verified** for `semver_check`:
  `cargo semver-checks --baseline-version 0.5.0` (nixpkgs 0.51.0) passes on
  `main` (202 checks); the action installs cargo-semver-checks 0.52, which
  needs Rust 1.93+ at runtime (ci.yml pins 1.96.0). In the release-plz 0.4.3
  source (`semver_check.rs`): exit code 100 is reported as "API breaking
  changes" in the proposal and raises the version like a breaking commit;
  any other failure of the tool fails the run visibly.
