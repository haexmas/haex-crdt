---

description: "Task list for the release workflow"
---

# Tasks: Release workflow

**Input**: Design documents from `specs/001-release-workflow/`

**Prerequisites**: [plan.md](plan.md), [spec.md](spec.md), [research.md](research.md), [data-model.md](data-model.md), [contracts/release.md](contracts/release.md), [quickstart.md](quickstart.md)

**Tests**: the spec asks for no automated tests. Verification is the local
`release-plz update` dry run (quickstart §1), a workflow lint, the existing
`ci.yml` on the feature PR, and the post-merge checks of quickstart §2–§5.

**Organization**: tasks are grouped by user story. The Reuse section of the
plan has no "Extended" code artifact with callers; the two "Extended" entries
(README status line, `Cargo.toml` version) have no dependants and are made in
the story that needs them.

## Format: `[ID] [P?] [Story] Description`

- **[P]**: can run in parallel (different files, no dependency on an open task)
- **[Story]**: US1, US2, US3 as in spec.md

---

## Phase 1: Setup

**Purpose**: look up the pins the workflow needs, before any file is written.

- [X] T001 Resolve the full commit SHA of the latest release of `actions/create-github-app-token` with `gh api repos/actions/create-github-app-token/releases/latest` and `gh api repos/actions/create-github-app-token/git/ref/tags/<tag>` (dereference an annotated tag to its commit); confirm `release-plz/action` tag `v0.5.149` still resolves to `9e6a522cd311cdbedafbbb111a9aa82d2f97f90b` and that the action accepts the inputs `command`, `version` and the env `GITHUB_TOKEN`. Record both SHAs with their tag in the commit message of T003, not in a file.

---

## Phase 2: Foundational (blocking)

**Purpose**: the release-plz configuration; every story reads it.

- [X] T002 Create `release-plz.toml` at the repository root with a `[workspace]` table containing exactly: `git_only = true` (R1), `release_always = false` (R3), `release_commits = "^(feat|fix|perf|refactor)"` (R4), `semver_check = false` (R7), `git_tag_name = "v{{ version }}"` (R8), `git_release_enable = true`; leave `publish` unset (R1: `publish = true` together with `git_only` is an error); and `[changelog]` with `protect_breaking_commits = true` and no `commit_parsers` that skip commits (R5). Add a short comment per key naming the research item. No secrets, no absolute paths.

**Checkpoint**: `release-plz.toml` exists; the dry run in T005 reads it.

---

## Phase 3: User Story 1 — Cut a release by approving it (Priority: P1) 🎯 MVP

**Goal**: on every push to `main`, release-plz keeps one release proposal
current, and the merged proposal, and only it, creates tag and GitHub release.

**Independent test**: quickstart §2, §3 and §5 after merge; before merge the
dry run of T005 and the lint of T004.

- [X] T003 [US1] Create `.github/workflows/release.yml` per research R7: `name: Release`; `on: push: branches: [main]`; workflow-level `permissions: {}`; `env: RUST_VERSION: 1.96.0` (same value as `.github/workflows/ci.yml`). Two jobs on `ubuntu-latest`, each guarded by `if: github.repository == 'haexmas/haex-crdt'`:
  - `release-plz-release`: `permissions: contents: write, pull-requests: read`.
  - `release-plz-pr`: `permissions: contents: write, pull-requests: write`; `concurrency: group: release-plz-${{ github.ref }}, cancel-in-progress: false`.
  - Steps in both: `actions/create-github-app-token@<SHA from T001> # <tag>` with `client-id: ${{ secrets.RELEASE_PLZ_APP_CLIENT_ID }}` (v3 deprecates `app-id`) and `private-key: ${{ secrets.RELEASE_PLZ_APP_PRIVATE_KEY }}` (id `app-token`); `actions/checkout@v4` with `fetch-depth: 0`, `persist-credentials: false` (release-plz pushes with the token it gets as `--git-token`, as in its documented setup); `dtolnay/rust-toolchain@d1031067263f94b142dd6c0ce24c5eb9d02d52a0` with `toolchain: ${{ env.RUST_VERSION }}` (as in ci.yml); `release-plz/action@9e6a522cd311cdbedafbbb111a9aa82d2f97f90b # v0.5.149` with `command: release` resp. `command: release-pr` and `version: 0.4.3`, env `GITHUB_TOKEN: ${{ steps.app-token.outputs.token }}`.
  - No `CARGO_REGISTRY_TOKEN` (FR-006). No step deletes or force-pushes tags (FR-007).
- [X] T004 [US1] Lint `.github/workflows/release.yml` with `nix run nixpkgs#actionlint -- .github/workflows/release.yml` (from nixpkgs, not a downloaded binary) and fix every finding; check that `persist-credentials: false` does not keep release-plz from pushing (the action configures git from `GITHUB_TOKEN`; if it does not, drop `persist-credentials: false` only in the jobs that push and note why in a comment).
- [X] T005 [US1] Dry-run on a throwaway clone of the feature branch in the scratchpad (with tag `v0.1.0`), inside `nix develop`, with nixpkgs release-plz 0.4.3 on `PATH`: `release-plz update`. Expect the log lines and results of quickstart §1 (latest release `v0.1.0`; "Only changelog will be updated"; `## [0.5.0]`; 29 lines `[**breaking**]`). Requires T002 and T006. Do not commit the generated `CHANGELOG.md`.

**Checkpoint**: workflow and config are in place and lint-clean; the dry run
produces the expected first proposal.

---

## Phase 4: User Story 3 — The first release catches up on the history (Priority: P2)

Ordered before US2 because T005 (US1) needs the version from T006.

**Goal**: the first proposal is `0.5.0` and covers everything since `v0.1.0`.

**Independent test**: T005's changelog; quickstart §2 shows the proposal at
`v0.5.0` changing `CHANGELOG.md` only.

- [X] T006 [P] [US3] In `Cargo.toml` line 3 change `version = "0.4.0"` to `version = "0.5.0"` (research R2; one-time hand edit). `Cargo.lock` is untracked; do not add it.
- [X] T007 [US3] In `README.md` line 5 replace the status text "`v0.4.0` (unreleased)" with "`v0.5.0`" and the sentence "The Git dependency below will work once the `v0.4.0` tag is published: `haex-crdt = { git = "https://github.com/haexmas/haex-crdt", tag = "v0.4.0" }`." with a sentence that names the tag pin `haex-crdt = { git = "https://github.com/haexmas/haex-crdt", tag = "v0.5.0" }` and points to the "Releases" section and `CHANGELOG.md` (FR-009). Change nothing else on that line.

**Checkpoint**: the manifest says `0.5.0`; the README names an existing tag
once the first proposal is merged.

---

## Phase 5: User Story 2 — Consumer pins and upgrades by tag (Priority: P1)

**Goal**: the repository documents how to pin a release, how to read the
changes between two tags, how a release is cut and how the version is chosen
(FR-012), matching [contracts/release.md](contracts/release.md).

**Independent test**: quickstart §4 after the first release; before it, the
section reads correctly against the contract.

- [X] T008 [US2] Add a `## Releases` section to `README.md`, after the status/ownership paragraphs and before `## Scope`, with three short parts taken from [contracts/release.md](contracts/release.md): *Pinning* (the `tag = "vX.Y.Z"` dependency line; tags are never moved; not on crates.io); *Versions* (semver with the pre-1.0 rule: `!`/`BREAKING CHANGE:` raises the minor, `feat`/`fix` the patch; `CHANGELOG.md` marks breaking changes `[**breaking**]`; read the entries between two tags to upgrade); *Cutting a release* (release-plz keeps a `chore: release vX.Y.Z` PR current; review, wait for CI, merge with rebase-merge or a merge commit, never squash; do not edit the version or create `v*` tags by hand; only `feat`, `fix`, `perf` and `refactor` commits open a proposal; the workflow needs the GitHub App secrets `RELEASE_PLZ_APP_CLIENT_ID` and `RELEASE_PLZ_APP_PRIVATE_KEY`). Depends on T007 (same file).

**Checkpoint**: all files of the plan's Source Code tree exist except
`CHANGELOG.md`, which the first proposal creates.

---

## Phase 6: Polish & cross-cutting

- [X] T009 Run the repository's checks on the branch: `python3 .code-checks/check.py` (or the hook the repo configures), `cargo fmt --check` and `cargo build` inside `nix develop` (the version change must not break the build); confirm no secrets or absolute paths in the diff (`git diff main --stat`, `grep -n '/home/' release-plz.toml .github/workflows/release.yml`).
- [X] T010 Mark tasks done in `specs/001-release-workflow/tasks.md`; commit in Conventional-Commits form, one commit per concern: `ci: add the release-plz release workflow` (T002–T003, body lists the pinned SHAs and their tags), `chore: set the version to 0.5.0 for the first release` (T006), `docs(readme): document releases and pin v0.5.0` (T007–T008). No attribution lines.
- [X] T011 Push `001-release-workflow` (on 403: `gh auth switch -u haexmas`) and open a PR against `main` whose body lists the operator prerequisites of plan.md (GitHub App, two secrets) and quickstart §2–§5 as the post-merge checks; wait for `CI` to pass.

---

## Dependencies & execution order

- **Setup (T001)** → T003 (needs the SHA).
- **Foundational (T002)** → T003, T005.
- **US3 T006** → T005 (the dry run must see `0.5.0`).
- **US3 T007** → **US2 T008** (same file, README).
- **US1 T003** → T004.
- **Polish** after all story tasks; T011 after T010.

User stories:

- US1 (P1) depends on Foundational only; it is the MVP: with T002–T005 the
  workflow works, but without T006 the first release would be `0.4.0`.
- US3 (P2) is a one-line version change plus the README status line; it is
  needed before merge so that the first release is `0.5.0`.
- US2 (P1) is documentation only; it depends on nothing but the README edit
  of US3.

## Parallel opportunities

```text
T001 (lookup)    | T002 (release-plz.toml) | T006 (Cargo.toml)
then: T003 → T004   and   T007 → T008
then: T005 (needs T002, T006)
```

## Implementation strategy

1. T001, T002, T006 in parallel.
2. T003, T004: workflow written and lint-clean.
3. T005: dry run proves the first proposal (MVP proven locally).
4. T007, T008: README.
5. T009–T011: checks, commits, PR. The release itself happens after merge
   and after the operator has set up the GitHub App (plan, Operator
   prerequisites); quickstart §2–§5 verify it.

---

## Phase 7: Revision — publish to crates.io (clarification of 2026-12-07)

**Purpose**: the clarification reversed FR-006: every release is published
to crates.io. These tasks change what T002, T003, T006–T008 produced; the
research items are R1, R6, R7, R9–R12.

**Independent test**: quickstart §1 (dry runs, package list) before merge;
§2–§4 after merge.

- [X] T012 [US1] In `release-plz.toml` remove `git_only = true` and its comment, so release-plz publishes and reads the last release from crates.io (R1); keep `release_always = false`, `release_commits`, `semver_check = false` (comment: no published baseline before 0.5.0, turned on with R12), `git_tag_name`, `git_release_enable` and `[changelog] protect_breaking_commits = true` unchanged; update the header comment.
- [X] T013 [US1] In `.github/workflows/release.yml` add `CARGO_REGISTRY_TOKEN: ${{ secrets.CARGO_REGISTRY_TOKEN }}` to the env of the release-plz step of `release-plz-release` only (not `release-plz-pr`: reading crates.io needs no credential) (R6, R7); update the header comment: the release job publishes to crates.io before it tags, the token is for the first publish and is replaced by trusted publishing (R12). Re-run `nix run nixpkgs#actionlint -- .github/workflows/release.yml`.
- [X] T014 [P] [US2] In `Cargo.toml` `[package]`, after `license`, add verbatim: `keywords = ["crdt", "sqlite", "sqlcipher", "sync", "hlc"]`, `categories = ["database", "data-structures"]`, `include = ["/src/", "/tests/", "/README.md", "/CHANGELOG.md", "/LICENSE-APACHE", "/LICENSE-MIT"]`; and a table `[package.metadata.docs.rs]` with `features = ["raw-connection"]` (R10).
- [X] T015 [US2] In `README.md` replace the three links `../haex-vault/docs/plans/2026-09-04-haex-crdt-extraction-plan.md` with `https://github.com/haex-space/haex-vault/blob/main/docs/plans/2026-09-04-haex-crdt-extraction-plan.md` (R11). On the status line, name the crates.io dependency `haex-crdt = "0.5"` first and the tag pin as alternative. In `## Releases`: *Pinning* → *Depending on a release* with the crates.io line first and the tag line second, "published versions are never replaced, only yanked" instead of "not published to crates.io"; *Cutting a release*: the crates.io version follows with tag and release, do not run `cargo publish` by hand, the first publish uses the secret `CARGO_REGISTRY_TOKEN` until trusted publishing replaces it (FR-012).
- [X] T016 [US1] Dry runs on a throwaway clone of the branch in the scratchpad, inside `nix develop` (LIBCLANG_PATH from nixpkgs `llvmPackages.libclang.lib` if the host libclang does not load): `release-plz update` (nixpkgs release-plz 0.4.3), `cargo package --list`, `cargo publish --dry-run`. Expect quickstart §1. Do not commit the generated `CHANGELOG.md`.
- [X] T017 Run `python3 .code-checks/check.py`, `cargo fmt --all -- --check`, `cargo build`, `actionlint`; confirm no secrets or absolute local paths in the diff.
- [X] T018 Commit in Conventional-Commits form (`ci: publish releases to crates.io`, `build: package only the crate files for crates.io`, `docs(readme): crates.io dependency and links that work on crates.io`), mark T012–T018 done, push to `001-release-workflow-crates-io` and open a PR against `main` (PR #75 with the git-only stage was merged before this revision; its release run stopped at the missing App secrets and released nothing), with the operator prerequisites incl. the crates.io token and the follow-up R12; wait for `CI` to pass.

**Follow-up after 0.5.0 is on crates.io** (separate change, research R12,
quickstart §6): trusted publisher on crates.io; remove `CARGO_REGISTRY_TOKEN`
from the workflow, `id-token: write` on the release job,
`semver_check = true`; delete the secret.

---

## Phase 8: Follow-up — trusted publishing (research R12)

**Prerequisite**: 0.5.0 is on crates.io; the trusted publisher for
`haex-crdt` (owner `haexmas`, repository `haex-crdt`, workflow
`release.yml`) is configured (done 2026-12-07).

- [X] T019 [US1] In `.github/workflows/release.yml` remove `CARGO_REGISTRY_TOKEN` from the release step's env, add `id-token: write` to the `release-plz-release` job's permissions, and update the header comment (R12).
- [X] T020 [US1] In `release-plz.toml` set `semver_check = true` after checking `cargo semver-checks --baseline-version 0.5.0` locally (R12).
- [X] T021 [US2] In `README.md` replace the `CARGO_REGISTRY_TOKEN` sentence with trusted publishing and the semver check (FR-012).
- [X] T022 Run `actionlint` and `.code-checks/check.py`, commit, push `001-release-workflow-trusted-publishing`, open a PR, wait for `CI`. After merge the operator revokes the crates.io token and deletes the secret `CARGO_REGISTRY_TOKEN` (quickstart §6).
