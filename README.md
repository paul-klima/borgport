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
2. **Download, unpack and set up**: get `borgport-<version>-x86_64.tgz` from the
   [releases page](https://github.com/paul-klima/borgport/releases/latest)
   (it bundles borg, age, delta and difftastic), then:
   ```bash
   tar xzf borgport-*-x86_64.tgz -C /media/$USER/BORGSTICK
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
   Recommended: `borgport shell install` once per PC, so `bp` appears
   whenever the stick is plugged in (see [Shell integration](#shell-integration)). You can also always run the
   binary on the stick directly.

## Daily use

```bash
borgport                     # overview: what's changed, what's newer, what to do
borgport save -m "auth done" # inside a project folder (or: borgport save webapp / --all)
borgport get                 # bring this folder up to the latest version
borgport log                 # versions: number, age, PC, +added ~changed -removed, note
borgport diff                # latest → this folder, like git diff: + new here, - deleted here
                             #   (diff #3 = #3 → here · diff #3 #5 · diff here #5 = what get #5 does)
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
  is saved first. `borgport undo` brings back the state before the last get;
  running `undo` again redoes the get (it's a toggle). `undo` only takes back a
  *get* — to throw away edits since the last save, use `get --overwrite`
  (which can itself be undone).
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
| `undo [project]` | take back the last get (again = redo) |
| `log [project] [--machine PC] [-n N] [--json]` | version history |
| `diff [project] [from] [to] [-- paths…] [--content] [--all]` | compare (`here` = this folder) |
| `browse [project] [version] [--all]` | look inside one or all versions with your own tools (FUSE, or a temporary copy) |
| `project add\|list\|move\|rename\|archive\|unarchive\|delete` | manage projects |
| `project exclude list\|add\|rm`, `project keep [project] [--…]` | what's never saved; retention (no options = show) |
| `machine list\|rename\|forget` | known PCs |
| `cleanup [project] [--dry-run]` · `drop <project> <version>` | free space |
| `space [--json]` · `check [--full]` · `validate [--repair]` · `doctor` | health |
| `unlock` · `lock` · `passwd` · `eject` | session & stick |
| `stick clone <dir>` · `stick promote` | second copy / disaster recovery |
| `setup [dir]` · `completion <shell>` · `man` | setup & tooling |

`backup`/`push` = `save`, and `restore`/`pull` = `get`. Inside a project folder
the project can be left out everywhere: `borgport get #3`, `borgport browse #3`.

## Shell integration

**Recommended, once per PC:**

```bash
/media/$USER/BORGSTICK/borgport/borgport shell install
```

From then on every new shell picks up the stick by itself: plug it in and
`bp`/`borgport` are there (with tab completion and the prompt indicator);
eject or unplug it and they're gone again. It adds one marked line to
`~/.zshrc`/`~/.bashrc` and keeps its files in `~/.config/borgport/`. Only
sticks registered with `shell install` on this PC and owned by you are
recognised, and nothing from the stick runs on its own — the stick's binary
only runs when you type `bp` or press TAB. `borgport shell uninstall` removes
it all.

**Just this shell:** `source <stick>/borgport/activate.sh`. It switches itself
off when the stick goes away.

While active:

- `borgport` and `bp` are on PATH,
- **tab completion** for both (commands, options, project and PC names, folders),
- the **prompt** shows `bp unlocked` (green) or `bp locked` (yellow). The
  check is a file test, so it costs nothing per prompt.

| your prompt | what happens |
|---|---|
| powerlevel10k | a `borgport` segment is added to the left prompt (or put `borgport` into `POWERLEVEL9K_*_PROMPT_ELEMENTS` yourself) |
| plain bash/zsh, oh-my-zsh themes | a prefix in front of your prompt, like a Python venv |
| own placement | `BORGPORT_PROMPT=manual`, then `$(borgport_prompt_info)` in `PROMPT`/`PS1` |
| starship | `BORGPORT_PROMPT=manual` + a `[custom.borgport]` module (snippet in `activate.sh`) |
| nothing | `BORGPORT_PROMPT=0` |

Texts: `BORGPORT_PROMPT_UNLOCKED`, `…_LOCKED`. Extra places to look for
sticks: `BORGPORT_SEARCH="/srv/*/borgport"`. `borgport_deactivate` switches it
off in the current shell. `borgport man` opens the full manual.

**Terminals.** borgport only uses basic ANSI colours and `\r` progress lines,
which work in every terminal (kitty, ghostty, GNOME Terminal, Konsole, xterm,
tmux, the Linux console) and don't depend on terminfo — so a missing
`xterm-kitty`/`xterm-ghostty` entry over SSH doesn't matter. Colours are off
when the output isn't a terminal, with `NO_COLOR=1` or `TERM=dumb`;
`FORCE_COLOR=1` forces them. `borgport doctor` shows what it detected.

## Security

- **Three layers.** LUKS (the stick) → the vault (`vault.age`, your master
  password, scrypt) → borg keyfile encryption (each project's repository).
  Repository keys exist only inside the vault. The file lists and version
  history in `meta/` are encrypted too, so a copy in a plain NAS folder leaks
  no file names.
- **Session.** After `unlock` (or the first password prompt), the decrypted
  vault and the master password live only in the memory of a small background
  process, so `project add`/`rename` don't ask again. Destructive commands
  (`cleanup`, `drop`, `project delete`) and `passwd` still ask on purpose. It ends after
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
there). `borgport project keep webapp` shows the rules in effect and where they
come from; per project: `borgport project keep webapp --monthly-months 60`
(`--reset` = back to the default in `config.toml`).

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
Projects, PCs and per-project excludes are managed with commands, not by
editing files. The defaults for *all* projects (excludes, retention) are in
`config.toml` (`[defaults]`); `borgport project exclude list` shows which
pattern comes from where.

### Environment

| variable | effect |
|---|---|
| `BORGPORT_MASTER` | master password for scripts/cron (no prompt; also satisfies the destructive-action password) |
| `BORGPORT_NEW_MASTER` | new password for `passwd` in scripts |
| `BORGPORT_ROOT` | use this stick folder instead of auto-detection |
| `NO_COLOR` / `FORCE_COLOR` | colours off / on even when piped |
| `BORGPORT_PROMPT` | `0` or `manual`: how `activate.sh` touches your prompt |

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

## Contributing

Branching and releases follow git-flow, see [CONTRIBUTING.md](CONTRIBUTING.md).
Changes are listed in the [CHANGELOG](CHANGELOG.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.
