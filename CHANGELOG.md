# Changelog

All notable changes to this project are documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Fixed
- The test suite no longer picks up the developer's own borgport shell
  (`BORGPORT_ROOT`, agent socket, …) or asks for a password on the terminal:
  `make ci` from an activated shell now behaves like CI.

## [0.4.4] - 2026-12-15

### Changed
- age 0.13 and toml 1.2; all other dependencies and GitHub Actions updated.
  The meta store keeps its classic X25519 keys (deprecated by age 0.13 in
  favour of post-quantum keys) so existing sticks keep working; moving new
  sticks to post-quantum keys needs a migration and is still open.

### Security
- age 0.13 pulls in curve25519-dalek 5.1, which fixes RUSTSEC-2026-0620. No
  advisory waivers are left.

## [0.4.3] - 2026-12-15

### Security
- serde_json 1.0.157: fixes RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659.
- RUSTSEC-2026-0620 (curve25519-dalek 4.1.3 via age) is waived: only the
  AVX-512 backend is affected, which 4.x enables only on nightly builds;
  borgport builds on stable and x25519 is unaffected.

## [0.4.2] - 2026-12-15

### Added
- Releases ship a CycloneDX SBOM (`*.cdx.json`) and a build provenance
  attestation for every asset (`gh attestation verify <file> --repo paul-klima/borgport`).
- `cargo audit` gates CI and runs weekly; Dependabot keeps dependencies and
  GitHub Actions up to date.
- `SECURITY.md` with private vulnerability reporting.

## [0.4.1] - 2026-12-15

### Fixed
- The folder question of a first `get` is an editable line with TAB
  completion of folders (pre-filled, names with spaces, ←/→, Ctrl-U/W).
- Paths after `--` (`get`/`diff`) complete; clap's engine kept completing the
  project/version positionals there.
- bash: completed names with spaces or special characters are quoted instead
  of being inserted verbatim and split into several words.
- Version arguments complete `latest`, `here` and PC names.

## [0.4.0] - 2026-11-02

Breaking: new stick layout and command surface (no migration from 0.3).

### Added
- Machines get a stable id and an editable label; every project folder records
  the version it is based on, so `status` shows up to date / changed here /
  newer on stick / diverged.
- `get` plans against base, disk and target indexes: fast-forwards silently,
  refuses to overwrite local changes (`--save-first`, `--to`, `--overwrite`
  with a safety version), journaled per-file atomic apply with `--resume`,
  `undo`, single-path get.
- Incremental BLAKE3 workspace scans, glob excludes shared with borg,
  git-aware change detection.
- Encrypted meta store; the session agent keeps the vault in RAM only
  (15 min idle / 2 h max / stick removal).
- `log`, `diff`, `browse`, project and machine management, per-machine tiered
  cleanup with protected versions, `drop`, `space`, `check`,
  `validate --repair`, `doctor`, `eject`, `stick clone`/`promote`, `--json`,
  exit-code contract.
- Man viewer, `bp` completion, prompt indicator, colours, git-like diff,
  `browse --all`.
- Folder path completion (`project add/move`, `get --to/--path`, `setup`,
  `stick clone`).
- Shell auto-activation per PC (`borgport shell install`), switched off when
  the stick goes; the prompt segment only shows in shells that used `bp`
  (`BORGPORT_PROMPT_WHEN=always` for all).

### Fixed
- No password prompt for `project add/rename` while unlocked; borg progress
  fits the terminal.
- No output at a new shell's first prompt (p10k instant prompt warning).
- Packaging pins difftastic 0.72.0 and honours `CARGO_TARGET_DIR`.

## [0.3.0] - 2026-08-05

### Added
- Restore: configure-on-restore, first-run diff skip, live output and logs.

## [0.2.0] - 2026-07-30

### Added
- `change-password`: re-encrypt the vault under a new master password.
- Interactive path wizard for `new-project`.
- Dynamic shell completion of project names.

### Fixed
- Fail loudly on `/dev/urandom` errors instead of returning all-zero secret
  material.
- Enforce the stick filesystem UUID check (clone/wrong-device protection).
- Restore stages on the stick and preserves symlinks and mtimes.
- `new-project` rolls back an orphan repo if the vault save fails.

## [0.1.0] - 2026-07-30

Initial version: CLI, config, stick root, vault, session, borg integration,
restore with diff preview, destructive operations behind the master password,
meta backup, packaging, README and man page.

[Unreleased]: https://github.com/paul-klima/borgport/compare/v0.4.4...HEAD
[0.4.4]: https://github.com/paul-klima/borgport/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/paul-klima/borgport/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/paul-klima/borgport/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/paul-klima/borgport/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/paul-klima/borgport/releases/tag/v0.4.0
