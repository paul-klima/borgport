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
  `bin/` on the stick; nothing is installed on the host. The host's `rsync` is
  used for the fast restore path when present (see below), and `borgport doctor`
  reports whether it and FUSE are available.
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

## Installation

Nothing is installed on any host — borgport runs entirely from the stick.

### 1. Build the release bundle (once, on a machine with Rust)

```bash
make package        # → borgport-<version>-x86_64.tgz
```

The tarball bundles the static `borgport` binary plus portable `borg`, `age`,
`delta` and `difft`, `activate.sh`, config templates, this README and the man
page. Use `BUNDLE_TOOLS=0 make package` to skip the helper tools and rely on
system-installed ones instead.

Toolchain on a bare machine:

```bash
rustup target add x86_64-unknown-linux-musl && sudo apt install musl-tools
```

### 2. Unpack onto the (LUKS-unlocked) stick

The tarball's top-level directory is `borgport/`, but the stick-root name is
arbitrary — `activate.sh` locates itself. To install into a differently named
root (e.g. `BACKUP/`), strip the leading component:

```bash
mkdir -p /media/you/STICK/BACKUP
tar xzf borgport-<version>-x86_64.tgz -C /media/you/STICK/BACKUP --strip-components=1
# → /media/you/STICK/BACKUP/   (this directory is the stick root)
```

Or keep the default name: `tar xzf borgport-<version>-x86_64.tgz -C /media/you/STICK/`.

### 3. Initialise the stick (once)

```bash
/media/you/STICK/borgport/bin/borgport init /media/you/STICK/borgport
```

Prompts for the master password (twice) and creates `data/`, an empty
`vault.age`, the `.borgport-root` marker (with the filesystem UUID), and the
skeleton config.

### 4. Activate on each host

```bash
source /media/you/STICK/borgport/activate.sh
```

Puts `bin/` on `PATH`, sets the `BORG_*` environment, locates the stick root,
and loads shell completion (bash/zsh). To make it automatic, add to your
`~/.bashrc` / `~/.zshrc` (the mount path differs per host):

```bash
[ -f /media/you/STICK/borgport/activate.sh ] && . /media/you/STICK/borgport/activate.sh
```

> **Protect the keys.** Losing `vault.age` loses every repo, and one stick is a
> single point of failure. Run `borgport export-meta <off-stick-dir>` regularly,
> and store the master password separately (there is no recovery).

## Quick start

```bash
# 1. Unlock the vault for this session (cached ~15 min):
borgport unlock

# 2. Create a project and back it up:
borgport new-project notes --path /home/you/notes   # path on THIS host
borgport backup notes -m "before the big refactor"
borgport list-versions notes

# 3. Transfer to another host: move the stick, activate, unlock, then:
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

### Projects

- `new-project <name> [--path DIR] [--host H=P ...]` — `--path` sets this
  project's directory on the **current** host; `--host laptop=/p` maps other
  hosts (repeatable). With neither, the path is left pending.
- `edit-project <name> [--path DIR] [--add-host H=P] [--remove-host H]` — set
  or change host paths later (`--path` = current host).

### Backup & restore

- `backup [project] [--path P] [--all] [-m msg]` — archives are named
  `{hostname}-{utc}`. `--all` backs up every active project mapped to the
  current host.
- `restore <project> [version] [--target P] [--tool T] [--force] [--mirror]` —
  `version` is `latest` (default), a 1-based index, or an archive name. Shows a
  **diff preview** first (see below), then asks before writing. `--mirror` also
  deletes files absent from the version; the default merges.

#### How a restore reads the archive

When **FUSE and rsync** are both available, the version is mounted and rsync
applies it: nothing is extracted, and only files that actually differ are
transferred. Since a restore usually changes a fraction of the tree, this is
normally the fastest option by a wide margin — prefer it.

Without FUSE or rsync, borgport extracts instead. With `--force` (or on a first
restore) it extracts straight into the target — one write pass. Otherwise it has
to materialize the version into `state/restore/<project>` on the stick first,
because the diff preview needs a tree to compare against; that path writes
everything twice, so `--force` is markedly cheaper on a slow stick.

All three paths restore file modes and mtimes from the archive, replace
read-only files correctly (`.git` object stores are full of 0444 files), and
never dereference symlinks. Ownership is not restored — that would need root.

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
