# borgport

Carry your projects between PCs on an encrypted USB stick, and keep an extra
backup in your pocket while you're at it. borgport uses
[BorgBackup](https://www.borgbackup.org/) underneath and adds the part borg
doesn't have: it **knows which version is on which PC**. So it can tell you
whether this folder is up to date, changed here, or behind, and it never
overwrites unsaved work.

There's no server and nothing to install on the PCs. Everything lives on the stick.

## The idea in 30 seconds

```
work PC                           stick                          home PC
~/code/webapp  ── borgport save ──▶  #1 #2 #3  ── borgport get ──▶  ~/code/webapp
```

- **Project**: a folder you carry around (`webapp`, `thesis`, …).
- **Version**: a saved state of a project, numbered `#1, #2, …`. Each version
  records which PC made it, when, and an optional note.
- **PC**: each machine gets a name on first use (stable even if the hostname
  changes).
- **This folder's version**: borgport remembers which version each PC's folder
  was last saved as or fetched from. That's how it knows:

| state | means | next |
|---|---|---|
| `up to date` | folder = latest version | nothing |
| `changed here` | you edited since the last save/get | `borgport save` |
| `newer on stick` | another PC saved a newer version | `borgport get` |
| `diverged` | both of the above | `borgport diff`, then choose |
| `not on this PC` | project exists, no folder here yet | `borgport get <project>` |

Just type **`borgport`** for this overview, on any PC.

## First stick

1. **Encrypt the stick** (once; this erases it). borgport never formats
   anything itself. `borgport setup` prints these commands if the stick isn't
   ready:
   ```bash
   lsblk                                              # find the device, e.g. /dev/sdb1
   sudo cryptsetup luksFormat --type luks2 /dev/sdb1
   sudo cryptsetup open /dev/sdb1 borgstick
   sudo mkfs.ext4 -L BORGSTICK /dev/mapper/borgstick
   sudo cryptsetup close borgstick
   ```
   Re-plug it. Your desktop asks for the LUKS passphrase and mounts it. Then
   `sudo chown "$USER:" /media/$USER/BORGSTICK`.
2. **Unpack and set up**:
   ```bash
   tar xzf borgport-0.4.0-x86_64.tgz -C /media/$USER/BORGSTICK
   /media/$USER/BORGSTICK/borgport/borgport setup
   ```
   This asks for a **master password** and a name for this PC.
   **There is no recovery: forget the master password and everything is lost.**
3. **Add projects and save**:
   ```bash
   cd ~/code/webapp
   /media/$USER/BORGSTICK/borgport/borgport project add
   borgport save -m "first"
   ```
   Optional: `source /media/$USER/BORGSTICK/borgport/activate.sh` puts
   `borgport` on PATH with tab completion. You can also always run the binary
   on the stick directly.

## Daily use

```bash
borgport                     # overview: what's changed, what's newer, what to do
borgport save -m "auth done" # inside a project folder (or: borgport save webapp / --all)
borgport get                 # bring this folder up to the latest version
borgport log                 # versions: number, age, PC, +added ~changed -removed, note
borgport diff                # this folder vs latest   (diff #3 #5, diff here #2, --content)
borgport eject               # offers to save leftovers, locks, unmounts, "safe to unplug"
```

**On a new PC:** `borgport get webapp`. borgport suggests a folder (the same
place relative to your home) and remembers it. Excluded folders don't travel,
so it reminds you: `hint: node_modules is never saved — run npm install`.

**Versions** can be named as `#12` / `12`, `latest`, or a PC name (= that PC's
latest version): `borgport get webapp laptop`.

### When both PCs changed something

`get` refuses to overwrite local changes and offers three ways out:

```
✋ this folder has local changes since #3 (work, 2d ago) that the version would overwrite:
    src/parser.rs
Choose:
  borgport get webapp --save-first   keep your changes as a version, then get
  borgport get webapp --to <dir>     get it into another folder, compare yourself
  borgport get webapp --overwrite    replace them (a safety version is saved first)
```

- `--save-first` *parks* your changes as their own version (shown as `(parked)`
  in `log`; other PCs are never offered it as "latest"), then gets.
- Whenever content that's in no version would be replaced, a **safety version**
  is saved first. `borgport undo` brings back the state before the last get.
- Files that were deleted on the other PC are deleted here too. Files that
  exist only here are **listed, never deleted silently**: you're asked (or
  pass `--delete-extra`).
- **Excluded paths are never touched** (`node_modules`, `target`, `.venv`, …).

borgport doesn't merge. For code, that's what git is for.

### git repositories

`.git` is saved along with the rest, so unpushed commits, branches and stashes
travel too. borgport understands git just enough to be safe:

- a new local commit, branch, tag or stash counts as **changed here**, so `get`
  won't overwrite it;
- `.git/index`, logs and object repacks are ignored, so no false alarms;
- `diff` shows `main: 1a2b3c4d → 5e6f7a8b`;
- `get` warns when an incoming version changes `.git/hooks` or `.git/config`.

## Commands

| | |
|---|---|
| `borgport` / `status [project] [--verify] [--json]` | overview, or one project in detail |
| `save [projects…\|--all] [-m msg] [--dry-run] [--force]` | save a version |
| `get [project] [version] [-- paths…] [--path DIR] [--to DIR] [--save-first\|--overwrite] [--delete-extra] [--resume] [--dry-run]` | bring a version here (or only some files) |
| `undo [project]` | back to before the last get |
| `log [project] [--machine PC] [-n N] [--json]` | version history |
| `diff [project] [from] [to] [-- paths…] [--content] [--all]` | compare (`here` = this folder) |
| `browse [project] [version]` | look inside a version (FUSE, or a temporary copy) |
| `project add\|list\|move\|rename\|archive\|unarchive\|delete` | manage projects |
| `project exclude list\|add\|rm`, `project keep` | what's never saved; retention |
| `machine list\|rename\|forget` | known PCs |
| `cleanup [project] [--dry-run]` · `drop <project> <version>` | free space |
| `space [--json]` · `check [--full]` · `validate [--repair]` · `doctor` | health |
| `unlock` · `lock` · `passwd` · `eject` | session & stick |
| `stick clone <dir>` · `stick promote` | second copy / disaster recovery |
| `setup [dir]` · `completion <shell>` · `man` | setup & tooling |

`backup`/`push` = `save`, and `restore`/`pull` = `get`.

## Security

- **Three layers.** LUKS (the stick) → the vault (`vault.age`, your master
  password, scrypt) → borg keyfile encryption (each project's repository).
  Repository keys exist only inside the vault. The file lists and version
  history in `meta/` are encrypted too, so a copy in a plain NAS folder leaks
  no file names.
- **Session.** After `unlock` (or the first password prompt), the decrypted
  vault lives only in the memory of a small background process. It ends after
  15 minutes idle, after 2 hours at the latest, or as soon as the stick is
  removed (`settings.idle_minutes` / `max_minutes`). `lock` ends it now.
- **Temporary data** (extracted files for `get`, `diff --content`, `browse`)
  goes to RAM when there is room, otherwise to the encrypted stick. It never
  goes to the host's disk. Every temp folder and key file is wiped on exit, on
  Ctrl-C, and at the next start after a crash. `doctor` warns about
  unencrypted swap.
- **Destructive actions** (`cleanup`, `drop`, `project delete`) list exactly
  what goes and need the master password plus typing the project name.
- **Owner-only.** The stick belongs to your user id. If another PC uses a
  different uid, borgport explains what to do (`sudo -u '#<uid>' -E …`).
  It never changes ownership itself.

## Space

`borgport space` shows usage per project. Versions share unchanged data, so a
version is cheap. `borgport cleanup` thins out old versions, **per PC**:

- everything from the last 7 days is kept;
- then one version per day for 30 days;
- then one per week for 26 weeks;
- then one per month for 24 months.

It never deletes a PC's newest version, any PC's current version, or the
newest safety versions. It always shows a preview first (`--dry-run` stops
there). Per project: `borgport project keep webapp --monthly-months 60`.

## When the stick is lost or broken

One stick is a single point of failure, and the overview reminds you after 30
days without a copy.

- **Make a copy:** `borgport stick clone /media/$USER/STICK2` (a second stick)
  or `borgport stick clone /mnt/nas/borgport-copy` (a folder). Run the same
  command again to update it. The copy is **read-only**, so nobody accidentally
  saves to two sticks.
- **Stick lost:** take the copy, run its borgport, then `borgport stick
  promote` (it checks the copy, then makes it the primary). Never save with
  the old stick again. If it turns up, clone the new primary over it.
- **Stick stolen:** without the LUKS passphrase *and* the master password the
  data is unreadable.
- **No copy at all:** every PC's project folders are still complete. Set up a
  new stick and save from each PC again.
- **Emergency without borgport:** the vault is a standard
  [age](https://age-encryption.org) file (`age -d vault.age` with the master
  password, `bin/age` is bundled). The repositories are plain borg 1.4 repos.

## Configuration

`config.toml` on the stick is commented. Every key is checked, so a typo is an
error, never silently ignored. `borgport validate` re-checks everything.
Projects, PCs and excludes are managed with commands, not by editing files.

### Environment

| variable | effect |
|---|---|
| `BORGPORT_MASTER` | master password for scripts/cron (no prompt; also satisfies the destructive-action password) |
| `BORGPORT_NEW_MASTER` | new password for `passwd` in scripts |
| `BORGPORT_ROOT` | use this stick folder instead of auto-detection |

### Exit status

`0` ok · `1` error · `2` finished with warnings (e.g. unreadable files skipped)
· `3` declined / nothing changed on purpose (e.g. `get` refused because of
local changes) · `4` locked and no password available · `130` interrupted

### Scripting example

```bash
BORGPORT_MASTER="$(pass show borgport)" borgport save --all -m nightly
```

## Building

Requires Rust (with the musl target for a static binary) and, for the tests,
`borg` 1.4.

```bash
make            # fmt-check, clippy -D warnings, tests (real borg), cargo-audit, cargo-deny
make release    # static musl binary
make man        # regenerate man/borgport.1
make package    # borgport-<version>-x86_64.tgz with borg, age, delta, difft bundled
```

[`docs/cache-behaviour.md`](docs/cache-behaviour.md) explains why borg's
cache lives on the stick (no re-sync when switching PCs).
