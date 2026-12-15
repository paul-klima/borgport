# Contributing

## Branching: git-flow

This repository uses [git-flow](https://github.com/petervanderdoes/gitflow-avh)
(`git flow init -d` picks up the defaults below).

| Branch | Purpose |
|---|---|
| `main` | Released states only. Every commit on `main` is a release or hotfix merge and carries a `vX.Y.Z` tag. |
| `develop` | Integration branch. Must always pass CI. |
| `feature/<topic>` | New work. Branch from `develop`, merge back into `develop`. |
| `release/<X.Y.Z>` | Release preparation (version bump, CHANGELOG). Branch from `develop`, finish into `main` + `develop`. |
| `hotfix/<X.Y.Z>` | Urgent fix of a release. Branch from `main`, finish into `main` + `develop`. |

Version tags are prefixed with `v` (`v1.2.3`).

Pull requests from forks go against `develop`.

## Release procedure

```sh
git flow release start X.Y.Z
# bump `version` in Cargo.toml (+ Cargo.lock: `cargo check`),
# move the [Unreleased] notes in CHANGELOG.md under `## [X.Y.Z] - YYYY-MM-DD`
git commit -am "chore(release): X.Y.Z"
git flow release finish -m "vX.Y.Z" X.Y.Z
git push origin main develop --follow-tags
```

Pushing the `vX.Y.Z` tag starts the **Release** workflow: it checks that the
tag matches the version in `Cargo.toml`, builds the release binaries, and
publishes a GitHub release whose notes are the CHANGELOG section of that
version.

## Checks

CI runs on every push to `main`, `develop`, `feature/**`, `release/**`,
`hotfix/**` and on every pull request. Run the same gate locally before
pushing:

```sh
make ci
```

## Commits

[Conventional Commits](https://www.conventionalcommits.org/): `feat`, `fix`,
`perf`, `refactor`, `test`, `docs`, `build`, `ci`, `chore`; the scope is
optional (`feat(pager): …`). Messages, code, comments and docs are in English.
