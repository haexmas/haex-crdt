# Implementation Plan: Release workflow

**Branch**: `001-release-workflow` | **Date**: 2026-12-07 | **Spec**: [spec.md](spec.md)

**Input**: Feature specification from `specs/001-release-workflow/spec.md`

## Summary

Turn the Conventional Commits on `main` into releases: release-plz runs as a
GitHub Actions workflow in git-only mode (no registry), keeps one release
PR with the next version and its `CHANGELOG.md` entry up to date, and
creates the tag `vX.Y.Z` and a GitHub release when the maintainer merges
that PR, and only then. The first release is `0.5.0`: this feature sets the
manifest to `0.5.0` once, and release-plz writes the changelog since
`v0.1.0` into the first proposal (research R2). The README stops calling
the version unreleased and documents how to release and how to pin a tag.

## Technical Context

**Language/Version**: GitHub Actions workflow YAML, TOML; the crate itself
(Rust, toolchain 1.96.0 from ci.yml) is not changed beyond its version.

**Primary Dependencies**: release-plz 0.4.3 (through `release-plz/action`
v0.5.149, pinned by SHA), `actions/create-github-app-token` (pinned by SHA),
`actions/checkout`, `dtolnay/rust-toolchain` (as in ci.yml).

**Storage**: N/A.

**Testing**: local `release-plz update` dry runs on a throwaway clone
(research R2–R4, quickstart §1); the existing `ci.yml` jobs on the feature
PR and on every release proposal; the end-to-end check of quickstart §2–§4
after merge.

**Target Platform**: GitHub Actions `ubuntu-latest`, repository
haexmas/haex-crdt.

**Project Type**: library (Rust crate consumed as a git dependency).

**Performance Goals**: proposal current within 10 minutes of a merge
(SC-002); a release-plz run takes well under that.

**Constraints**: no registry publishing (FR-006); least privilege
(FR-011); never move tags (FR-007); release only on the merged proposal
(FR-010).

**Scale/Scope**: one package, one workflow file, one config file, the
changelog, a README section, one version line.

## Reuse

**Reused as it is**
- The CI checks on every pull request: [.github/workflows/ci.yml:17-21](../../.github/workflows/ci.yml#L17-L21). The workflow's `pull_request` trigger already covers the release proposal. FR-003 (same checks) needs no new check. It needs only that the checks start on a PR the bot opens (see Research).
- How workflows are pinned in ci.yml: `RUST_VERSION` 1.96.0, `dtolnay/rust-toolchain` pinned by full SHA, `persist-credentials: false` ([.github/workflows/ci.yml:26-30](../../.github/workflows/ci.yml#L26-L30), [:52-55](../../.github/workflows/ci.yml#L52-L55)). The release workflow takes these over unchanged.
- Conventional Commits with `!` and `BREAKING CHANGE:`, already enforced by the commit-msg hook from `.code-checks`. The version is derived from these commits; no new commit validation is needed.

**Extended**
- The README status line: [README.md:5](../../README.md#L5). It changes from "`v0.4.0` (unreleased) … will work once the `v0.4.0` tag is published" to the released tag, plus a short section on how a release is cut and pinned (FR-009, FR-012). Nothing else depends on this line.
- The version in [Cargo.toml:3](../../Cargo.toml#L3) and in `Cargo.lock`: `0.4.0` → `0.5.0`. The release proposal makes this change, not a hand edit (see Research). The only "caller" is the git dependency in haex-vault, which this feature does not touch.

**New**
- **Release workflow** in `.github/workflows/release.yml`.
  - Candidate: `ci.yml`. It has the wrong trigger, and its workflow-level `permissions: contents: read` is deliberate. A job with `contents: write` / `pull-requests: write` in that file would widen permissions for the whole CI or need per-job overrides there.
  - A separate file keeps FR-011 (least privilege) contained.
- **release-plz configuration** in `release-plz.toml` at the repo root. It turns off registry publishing, reads the last release from the git tags, keeps the tag format `v{{version}}` and sets the changelog grouping. Candidates: none; there is no release configuration anywhere in the repo.
- **Changelog** in `CHANGELOG.md` at the repo root. Candidates: none (search for "changelog" outside `.spaex`/`.specify`: no hits).

> **Research corrections to the Reuse list** (the list above is kept as the
> reuse step produced it):
> - The version change to `0.5.0` is a one-time hand edit in this feature,
>   not part of the release proposal: release-plz bumps only from the last
>   tag and would otherwise propose `0.4.0` (research R2). Every later
>   version change comes from the proposal.
> - `Cargo.lock` is not tracked in this repository (`.gitignore`), so only
>   `Cargo.toml` changes.
> - `CHANGELOG.md` is created by the first release proposal, not by this
>   feature's PR.

## Constitution Check

*GATE: Must pass before Phase 0 research. Re-check after Phase 1 design.*

The governing constitution is `.spaex/constitution.md`
(`.specify/memory/constitution.md` is the unfilled Spec Kit template).

| Rule | How the plan meets it | Status |
| --- | --- | --- |
| Work lands through a PR on a topic branch, authored in a repo-local worktree | branch `001-release-workflow`, worktree `.worktrees/001-release-workflow`; the release proposal is itself a PR | pass |
| No squash merges; changelog tooling processes merge commits and does not exempt auto-generated merge subjects | release-plz does not filter by subject and the config adds no skip parser (R5); README documents rebase-merge / merge commit for the proposal | pass |
| Conventional Commits, `!` plus `BREAKING CHANGE:` | unchanged; it is the input of the version computation | pass |
| No secrets or local absolute paths committed | App credentials live in repository secrets; config files contain none | pass |
| Speckit workflow for the primary landing | specify → plan → tasks → implement, with the review gates | pass |
| graphify-first authoring | no new Rust symbols; the reuse step searched the repo for every new artifact | pass |
| Files ≤ 500 lines, tests in separate files | YAML/TOML/Markdown only; `.md` is outside the line check | pass |
| Minimal diff, root-cause fix | four files and one version line; no restructuring of ci.yml | pass |
| Self-modifying instructions are review-gated | the feature does not touch agent instructions or constitution | pass |
| Cross-repo references pinned immutably | third-party actions pinned by full commit SHA; release-plz binary pinned by version | pass |

Re-check after Phase 1: unchanged, all pass. One operator dependency remains
open and is not a violation: the GitHub App and its secrets (research R6).

## Project Structure

### Documentation (this feature)

```text
specs/001-release-workflow/
├── plan.md              # this file
├── research.md          # Phase 0
├── data-model.md        # Phase 1
├── quickstart.md        # Phase 1
├── contracts/
│   └── release.md       # Phase 1: what consumers and the maintainer can rely on
├── checklists/
│   └── requirements.md  # from /speckit-specify
└── tasks.md             # Phase 2 (/speckit-tasks)
```

### Source Code (repository root)

```text
.github/workflows/
├── ci.yml               # unchanged
└── release.yml          # new: release-plz release + release-pr jobs
release-plz.toml         # new: git_only, tag format, release gating, changelog
Cargo.toml               # version 0.4.0 → 0.5.0
README.md                # status line + "Releases" section
CHANGELOG.md             # created by the first release proposal, not by this PR
```

**Structure Decision**: repository-level CI configuration next to the
existing `ci.yml`; the release-plz config at the root, where the action
finds it without an input.

## Operator prerequisites

Before the first run after merge (quickstart prerequisites):

1. Create a GitHub App in the `haexmas` organisation: webhook off;
   repository permissions Contents: read & write, Pull requests: read &
   write; install it on haex-crdt only.
2. Store its Client ID and a private key as repository secrets
   `RELEASE_PLZ_APP_CLIENT_ID` and `RELEASE_PLZ_APP_PRIVATE_KEY`.

Without them the release workflow fails at token creation and nothing is
released; the rest of the repository is unaffected.

## Complexity Tracking

No constitution violations to justify.
