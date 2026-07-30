# borgport

Portable, self-contained backup & host-to-host transfer manager for a
LUKS-encrypted USB stick. A thin [BorgBackup](https://www.borgbackup.org/)
wrapper — no server, everything runs from the stick.

- **One repo per project**, shared across hosts. Back up on host X, restore on
  host Y — that's the transfer story.
- **Per-host paths**: config records where each project lives on each host.
- **Encrypted keys in a master-password vault** (age), so a repo copied off the
  (already LUKS-encrypted) stick is still useless without the master password.
- **Portable binaries** (`borgport`, `borg`, `age`, `delta`, `difft`) live in
  `bin/` on the stick; nothing is installed on the host.
- **CLI with shell completion** for bash/zsh/fish.

## Layout on the stick

```
<stick>/BACKUP/
├── bin/            borgport, borg, age, delta, difft
├── config/         config.toml (settings/hosts/defaults), projects.toml
├── data/
│   ├── repos/      one borg repo per project, plus _meta
│   └── vault.age   age-encrypted borg keys (master password)
├── state/          borg base/security/cache, logs, mounts
├── activate.sh     `source` it per host
└── .borgport-root  marker + expected filesystem UUID
```

## Quick start

```bash
# 1. Unpack the release onto the (unlocked) stick, then initialise it:
./bin/borgport init /media/you/STICK/BACKUP     # sets the master password

# 2. On each host, activate (PATH, borg env, completion):
source /media/you/STICK/BACKUP/activate.sh

# 3. Unlock the vault for this session (cached ~15 min):
borgport unlock

# 4. Create a project and back it up:
borgport new-project notes --host $(hostname)=/home/you/notes
borgport backup notes -m "before the big refactor"
borgport list-versions notes

# 5. Transfer to another host: move the stick, activate, unlock, then:
borgport restore notes --target /home/you/notes     # shows a diff, asks first
```

## Commands

| Area | Commands |
|------|----------|
| Setup/session | `init` · `unlock` · `lock` · `status` |
| Projects | `new-project` · `edit-project` · `list-projects` · `archive-project` · `delete-project` |
| Backup/restore | `backup` · `restore` · `list-versions` · `diff` · `mount` · `umount` |
| Maintenance | `info` · `check` · `prune` · `delete-version` · `compact` |
| Meta/tooling | `export-meta` · `snapshot-meta` · `doctor` · `completion` · `man` |

Full reference: `man man/borgport.1` (or `borgport man | man -l -`).

### Backup & restore

- `backup [project] [--path P] [--all] [-m msg]` — archives are named
  `{hostname}-{utc}`. `--all` backs up every active project mapped to the
  current host.
- `restore <project> [version] [--target P] [--tool T] [--force] [--mirror]` —
  `version` is `latest` (default), a 1-based index, or an archive name. Shows a
  **diff preview** first (see below), then asks before writing. `--mirror` also
  deletes files absent from the version; the default merges.

### Diff preview (`diff_tool = auto|meld|delta|git|builtin`)

`auto` picks the best available: **meld** (desktop) → **delta** (renders
`git diff --no-index`) → **git** → a dependency-free **builtin** tree/content
diff. So a restore preview works on a full desktop and on a bare console alike.

## Security model

Three layers: **LUKS** (the stick) → **age vault** (the borg keys, one master
password) → **borg keyfile** encryption (each repo). Repos use keyfile mode, so
the key lives only in `vault.age` and is materialized to tmpfs (`BORG_KEY_FILE`)
only for the duration of an operation.

Destructive operations (`prune`, `delete-version`, `delete-project`, `compact`)
always require re-entering the master password **and** typing the project name
(or `all`) — the session cache is ignored for these.

## Retention

Global default in `config.toml` (`[defaults].keep`), overridable per project.
`keep = { last = 30 }` keeps the newest 30 versions; the tiered form
`{ daily = 7, weekly = 4, monthly = 6 }` mirrors borg. `prune` runs **per host**
(`--glob-archives {hostname}-*`) so each host keeps its own history. Pruning is
never automatic.

## Cache

`cache = "stick" | "host" | "tmpfs"` (global, per-project overridable). Because
the stick is only ever attached to one host at a time, a shared cache on the
stick avoids borg's multi-client resync penalty — see
[`docs/cache-behaviour.md`](docs/cache-behaviour.md) for the measured evidence.

## Meta backup (protect the keys)

The single stick is a single point of failure, and losing `vault.age` loses
every repo. Mitigate it:

- `snapshot-meta` — versioned snapshot of `config/`, `activate.sh`, `vault.age`
  and `bin/` into an unencrypted `_meta` repo.
- `export-meta <dest>` — a plain `tar.gz` of config + vault for an off-stick
  copy that needs no borg to restore.

## Building & packaging

Requires the Rust toolchain, the musl target, and (for tests) `borg`/`age`.

```bash
make            # full local gate: fmt-check, clippy, tests, cargo-audit, cargo-deny
make release    # static musl binary
make man        # regenerate man/borgport.1
make package    # build the portable release tarball (bundles the tool binaries)
```

`make package` downloads pinned, portable builds of `borg`, `age`, `delta` and
`difft` into `bin/`; set `BUNDLE_TOOLS=0` to skip that and supply them yourself.

## License

Unpublished application (`publish = false`); all dependencies are permissively
licensed (enforced by `cargo deny`).
