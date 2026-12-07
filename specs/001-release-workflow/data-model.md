# Data model: Release workflow

The feature has no runtime data. Its "entities" are repository artifacts,
listed here with the rules the spec sets for them.

## Release

| Field | Source | Rule |
| --- | --- | --- |
| version `X.Y.Z` | `version` in `Cargo.toml` on the release commit | semantic versioning, pre-1.0 rule (FR-001); first release `0.5.0` (FR-009) |
| crates.io package | published by `release-plz release` before the tag | only the files of the `include` list (FR-006); never republished (FR-007) |
| tag `vX.Y.Z` | created by `release-plz release` | format of `v0.1.0` (FR-008); never moved or deleted (FR-007) |
| changelog entry | `## [X.Y.Z] - <date>` in `CHANGELOG.md` | grouped by type, breaking marked (FR-004) |
| GitHub release | created with the tag | notes equal the changelog entry (FR-005) |

A release exists only as all five together (SC-005). Publishing comes
first; if it fails, no tag or GitHub release is created (research R9).

## Release proposal

- A pull request against `main` from a branch starting with `release-plz-`.
- At most one is open (FR-002); each run of `release-plz release-pr`
  updates it in place.
- Changes `Cargo.toml` (`version`) and `CHANGELOG.md` only (FR-003);
  `Cargo.lock` is not tracked in this repository.

### States

```text
(no releasable commits) --feat/fix/perf/refactor lands--> open
open --further commits land--> open (updated)
open --maintainer merges--> released (crates.io version, tag, GitHub release)
open --maintainer closes--> (no releasable commits) until the next matching commit
```

## Changelog entry

- Keep a Changelog layout, newest first, `## [Unreleased]` on top.
- Sections: Added (`feat`), Fixed (`fix`), Other (all other types and
  non-conventional subjects).
- Each line: optional `*(scope)*`, `[**breaking**]` for a breaking commit,
  the commit subject.
