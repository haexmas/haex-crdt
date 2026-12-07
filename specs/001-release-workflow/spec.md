# Feature Specification: Release workflow

**Feature Branch**: `001-release-workflow`

**Created**: 2026-12-07

**Status**: Draft

**Input**: User description: "Release workflow for haex-crdt: automated versioning, CHANGELOG.md and tagged GitHub releases derived from the Conventional Commits on main (release-plz, no crates.io publish), so consumers such as haex-vault can pin a tag instead of a commit SHA." Revised in clarification: every release is also published to crates.io, so that others can use the crate.

## Context

haex-crdt has one release, `v0.1.0`, tagged by hand on 2026-09-06. Since then
`main` has gained 183 commits, 29 of them breaking (`!`). The manifest has
said `0.4.0` since 2026-09-08 and the README calls it unreleased and promises
a `v0.4.0` tag that does not exist. There is no changelog. The one consumer,
haex-vault, therefore pins a commit SHA and keeps a hand-written comment of
the pull requests it picked up; when it updates, nothing tells it which of
the changes since its pin break its code. The crate is not on crates.io, so
nobody outside these repositories can depend on it in the usual way.

Every commit on `main` already follows Conventional Commits, breaking
changes carry `!` and a `BREAKING CHANGE:` footer, and squash merges are
forbidden so that this information survives to `main`. The constitution
names changelog and version-bump tooling as the reason for both rules.

## User Scenarios & Testing *(mandatory)*

### User Story 1 - Cut a release by approving it (Priority: P1)

The maintainer merges feature and fix pull requests into `main` as today.
Without further action a pending release proposal appears and stays current:
it states the next version and the changelog entry for every change since
the last release. When the maintainer decides to release, they review and
merge that proposal like any other pull request, and the release is cut:
the manifest carries the new version, the changelog has the new entry, the
version is published on crates.io, a `vX.Y.Z` tag points at the release
commit, and a GitHub release with the same notes exists.

**Why this priority**: It is the whole feature. Without it there is no tag to
pin and no record of what changed.

**Independent Test**: In a fork or test repository, merge a `fix:` commit to
`main`, observe the proposal, merge it, and check tag, release and
changelog.

**Acceptance Scenarios**:

1. **Given** `main` has a `fix:` commit since the last release, **When** it
   lands, **Then** a release proposal exists that raises the patch version
   and lists the fix under its type.
2. **Given** a release proposal exists, **When** a further `feat:` commit
   lands on `main`, **Then** the same proposal is updated to the new version
   and entry; no second proposal appears.
3. **Given** `main` has a commit marked breaking (`!` or `BREAKING CHANGE:`),
   **When** the proposal is computed while the version is below 1.0, **Then**
   it raises the minor version and the entry marks the change as breaking.
4. **Given** the maintainer merges the proposal, **When** the merge lands on
   `main`, **Then** version `X.Y.Z` is on crates.io, exactly one tag
   `vX.Y.Z` and one GitHub release for that version exist, and the release
   notes equal the changelog entry.
5. **Given** the release proposal is open, **When** the maintainer does not
   merge it, **Then** nothing is published, tagged or released.

---

### User Story 2 - Consumer depends on a release (Priority: P1)

A consumer such as haex-vault, or any other Rust project, declares the
dependency by version from crates.io (`haex-crdt = "X.Y"`), or by git tag
(`tag = "vX.Y.Z"`), instead of a commit SHA. When it upgrades, it reads the
changelog entries between its old and new version and sees every breaking
change with its description, without reading commit history.

**Why this priority**: It is why the feature exists; the haex-vault update
waits for it.

**Independent Test**: Resolve the dependency by the released version from
crates.io, and by its tag, in a scratch project and build it; read the
changelog between two releases.

**Acceptance Scenarios**:

1. **Given** a release `X.Y.Z` exists, **When** a consumer depends on
   `haex-crdt = "X.Y.Z"` from crates.io, **Then** the build resolves
   version `X.Y.Z`, and the published package holds the crate's source,
   tests, README, changelog and licence files and nothing else.
2. **Given** a release `vX.Y.Z` exists, **When** a consumer depends on the
   repository at that tag, **Then** the build resolves to the release commit
   and the crate reports version `X.Y.Z`.
3. **Given** two releases exist, **When** a consumer reads the changelog
   between them, **Then** every breaking change in that range is listed with
   its description.

---

### User Story 3 - The first release catches up on the history (Priority: P2)

The first release made by the workflow covers everything since `v0.1.0`: its
changelog entry lists the 183 commits by type, with the 29 breaking changes
marked, and the README no longer calls the version unreleased or points at a
tag that does not exist.

**Why this priority**: Without it the first tag still leaves the consumer
blind to the changes since its SHA pin; it is a one-time step, not a
recurring flow.

**Independent Test**: Inspect the first proposal's changelog entry and the
README on the release commit.

**Acceptance Scenarios**:

1. **Given** the workflow runs for the first time, **When** the proposal is
   computed, **Then** its entry covers the commits since `v0.1.0`, and its
   version is `0.5.0`: haex-vault already calls its SHA pin "0.4.0", and the
   breaking changes since that pin must show as a breaking bump.
2. **Given** the first release is cut, **When** a reader opens the README,
   **Then** the dependency example names an existing tag.

### Edge Cases

- A commit on `main` does not follow Conventional Commits (e.g. an old or
  imported one): it does not break the proposal; it appears under a generic
  heading or is left out, and the run reports it.
- Only commits that do not affect the crate land (`docs:`, `ci:`, `chore:`):
  no proposal is opened for them alone. The workflow's own changes and
  documentation updates are not released by themselves.
- The release proposal's checks fail (format, lint, tests, docs): it cannot
  be merged, exactly like any other pull request.
- Two merges land on `main` in quick succession: the proposal ends in the
  state of the later one; no duplicate tag or release.
- A tag for the computed version already exists: the run fails loudly
  instead of moving or overwriting the tag.
- The workflow lacks permission to push or to open the proposal: the run
  fails visibly; nothing is half-released (no tag without release or release
  without tag).
- Publishing to crates.io fails (missing or expired credentials, a rejected
  package): the run fails visibly, and no tag or GitHub release is created
  for that version.
- The version is already on crates.io: it is not published again, and the
  run does not move or recreate anything.
- A merge commit with a custom Conventional-Commits subject lands (allowed
  by the constitution): it is read like any other commit.

## Requirements *(mandatory)*

### Functional Requirements

- **FR-001**: The workflow MUST derive the next version from the
  Conventional Commits on `main` since the last release tag, following
  semantic versioning with the pre-1.0 rule: a breaking change raises the
  minor version, a feature or fix raises the patch version.
- **FR-002**: The workflow MUST keep exactly one open release proposal (a
  pull request against `main`) up to date while unreleased changes exist.
- **FR-003**: The release proposal MUST change only the version in the crate
  manifest and lock file and the changelog, and MUST pass the same checks as
  every pull request.
- **FR-004**: The workflow MUST maintain `CHANGELOG.md` in the repository,
  with one entry per release, grouped by change type, breaking changes
  marked, newest first.
- **FR-005**: Merging the release proposal MUST publish the version to
  crates.io and then create the tag `vX.Y.Z` and a GitHub release whose notes
  are that version's changelog entry; nothing else may publish versions or
  create release tags.
- **FR-006**: The workflow MUST publish every release to crates.io. The
  published package MUST contain only the crate's source, its tests, the
  README, the changelog and the licence files, and MUST carry the metadata
  crates.io shows (description, licence, repository, keywords, categories).
- **FR-007**: The workflow MUST NOT move, delete or overwrite an existing tag
  or release, and MUST NOT publish a version that is already on crates.io.
- **FR-008**: Release tags MUST keep the existing `v` prefix format of
  `v0.1.0`.
- **FR-009**: The first release MUST be `0.5.0`, MUST cover the history
  since `v0.1.0`, and MUST update the README so that its status line and dependency example name
  the released tag.
- **FR-010**: A release MUST happen only through the maintainer merging the
  proposal; the workflow itself MUST NOT release on a plain push to `main`.
- **FR-011**: The workflow MUST run with the least repository permissions
  that let it open the proposal, publish, push the tag and create the
  release, and MUST NOT need secrets beyond what the repository already
  grants its workflows, except where a required check on the proposal cannot
  start otherwise or crates.io cannot be reached otherwise (see
  Assumptions). A crates.io credential MUST be limited to publishing this
  crate and MUST be replaced by a credential-free mechanism once crates.io
  allows it for the crate.
- **FR-012**: The release process MUST be documented in the repository:
  how a release is cut, how a consumer depends on it (crates.io and tag), and
  how the version is chosen. Links in the README MUST also work on
  crates.io.

### Key Entities

- **Release**: a version `X.Y.Z`, its package on crates.io, its tag
  `vX.Y.Z` on the release commit, its changelog entry and its GitHub
  release; immutable once created (a published version can be yanked, not
  deleted).
- **Release proposal**: the one open pull request that would produce the
  next release; recomputed as `main` moves.
- **Changelog entry**: the human-readable list of changes of one release,
  grouped by type, with breaking changes marked; the same text appears in
  the GitHub release.

## Success Criteria *(mandatory)*

### Measurable Outcomes

- **SC-001**: Cutting a release takes the maintainer one review and one
  merge, and no manual edit of version, changelog or tag.
- **SC-002**: Within 10 minutes of a merge to `main` that brings releasable
  changes, the release proposal reflects them.
- **SC-003**: 100% of the breaking changes merged since `v0.1.0` appear,
  marked as breaking, in the changelog of the first release.
- **SC-004**: haex-vault can replace its SHA pin with a crates.io version
  or a tag pin, and its update to the first release can be planned from the
  changelog alone.
- **SC-005**: No release tag exists without a matching crates.io version,
  GitHub release and changelog entry, and vice versa.
- **SC-006**: A Rust project outside the haexmas repositories can add
  `haex-crdt = "0.5"` and build against it without access to any of them.

## Clarifications

### Session 2026-12-07

- Q: Which version does the first release get, `0.4.0` (the manifest's
  never-tagged number) or `0.5.0`? → A: `0.5.0`. haex-vault already calls
  its SHA pin "0.4.0"; the breaking changes since then must show as a
  breaking bump.
- Q: Should releases be published to crates.io? → A: Yes, so that others can
  use the crate. The first publish uses a crates.io token limited to
  publishing this crate; once the crate exists, publishing switches to
  crates.io trusted publishing and the token is removed.

## Assumptions

- The tool is release-plz, as the operator chose, run as a GitHub Actions
  workflow; it publishes to crates.io.
- The last release is read from crates.io; before the first publish there is
  none, and the first release keeps the manifest's version.
- crates.io trusted publishing can be set up only for a crate that exists, so
  the first publish needs a token. The operator creates it, limited to this
  crate, and removes it after switching to trusted publishing.
- A version published to crates.io cannot be deleted, only yanked; from
  `0.5.0` on, third parties may depend on the public API.
- Pull requests that the workflow opens with the repository's default token
  do not start other workflows on GitHub. If the existing required checks
  therefore never run on the release proposal, a dedicated token or GitHub
  App is needed; the plan settles which, and the operator provides it.
- `main` stays protected; the release proposal goes through the same review
  and checks as any pull request, and it is merged with rebase-merge or a
  merge commit, never squashed.
- The crate stays below 1.0 for this feature; reaching 1.0 is a separate
  decision.
- The commit history since `v0.1.0` follows Conventional Commits well enough
  to group; commits that do not are tolerated, not rewritten.
- Signing tags or release artifacts is out of scope; the release is the tag
  and the notes, there are no binary artifacts.
- The haex-vault update to the first release is a separate change in that
  repository.
