//! Command-line surface.

use clap::{Args, Parser, Subcommand, ValueHint};
use clap_complete::engine::{ArgValueCandidates, ArgValueCompleter, CompletionCandidate};
use clap_complete::Shell;
use std::ffi::OsStr;

/// Project names for shell completion (best effort, no vault needed).
fn project_candidates() -> Vec<CompletionCandidate> {
    let Ok(root) = crate::stick::locate() else {
        return Vec::new();
    };
    crate::config::Projects::load(&root)
        .map(|p| {
            p.projects
                .into_keys()
                .map(CompletionCandidate::new)
                .collect()
        })
        .unwrap_or_default()
}

/// Machine labels for shell completion.
fn machine_candidates() -> Vec<CompletionCandidate> {
    let Ok(root) = crate::stick::locate() else {
        return Vec::new();
    };
    crate::config::Machines::load(&root)
        .map(|m| {
            m.machines
                .into_values()
                .map(|m| CompletionCandidate::new(m.label))
                .collect()
        })
        .unwrap_or_default()
}

/// While completing: is there a `--` before the word being completed? (The
/// completion engine keeps filling the earlier positionals after `--`, so
/// the project/version completers hand over to path completion then.)
fn after_dashes() -> bool {
    let index: usize = std::env::var("_CLAP_COMPLETE_INDEX")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    // argv: borgport -- <bin> <words…>
    let words: Vec<String> = std::env::args().skip_while(|a| a != "--").skip(1).collect();
    words.iter().take(index).skip(1).any(|w| w == "--")
}

/// Files and folders matching `current` (relative to the current folder).
fn path_candidates(current: &OsStr) -> Vec<CompletionCandidate> {
    let cur = current.to_string_lossy();
    let (dir_part, prefix) = match cur.rfind('/') {
        Some(i) => (&cur[..=i], &cur[i + 1..]),
        None => ("", &cur[..]),
    };
    let dir = if dir_part.is_empty() {
        std::path::PathBuf::from(".")
    } else {
        crate::fsutil::expand_tilde(dir_part)
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) {
                return None;
            }
            let slash = if e.path().is_dir() { "/" } else { "" };
            Some(format!("{dir_part}{name}{slash}"))
        })
        .collect();
    v.sort();
    v.into_iter().map(CompletionCandidate::new).collect()
}

fn starting_with(c: Vec<CompletionCandidate>, current: &OsStr) -> Vec<CompletionCandidate> {
    let cur = current.to_string_lossy();
    c.into_iter()
        .filter(|x| x.get_value().to_string_lossy().starts_with(cur.as_ref()))
        .collect()
}

/// A project — or a path, after `--`.
fn project_or_path(current: &OsStr) -> Vec<CompletionCandidate> {
    if after_dashes() {
        return path_candidates(current);
    }
    starting_with(project_candidates(), current)
}

/// A version (`latest`, `here`, a PC name; numbers are in the encrypted
/// log) — or a path, after `--`.
fn version_or_path(current: &OsStr) -> Vec<CompletionCandidate> {
    if after_dashes() {
        return path_candidates(current);
    }
    let mut c = vec![
        CompletionCandidate::new("latest").help(Some("the newest version".into())),
        CompletionCandidate::new("here").help(Some("this folder (diff)".into())),
    ];
    c.extend(machine_candidates());
    starting_with(c, current)
}

const AFTER_HELP: &str = "\
Everyday use:
  borgport                 overview: every project's state on this PC + what to do next
  borgport save -m \"msg\"   save the project you're in as a new version
  borgport get             bring this PC's copy up to the latest version
  borgport log             versions, which PC made them, which one is here
  borgport diff            what differs between this folder and the latest version
  borgport eject           save leftovers, lock and safely remove the stick

Versions: #12 (number), 12, latest, or a PC name (= that PC's latest).
Run `borgport <command> --help` for details.";

/// borgport — carry your projects between PCs on an encrypted stick.
#[derive(Parser)]
#[command(name = "borgport", version, about, after_help = AFTER_HELP)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Args, Clone)]
pub struct JsonFlag {
    /// Machine-readable output.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum Command {
    /// Overview of every project on this PC (same as running without a command).
    Status {
        /// Show details for one project.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Re-read every file instead of trusting size/mtime (slower).
        #[arg(long)]
        verify: bool,
        #[command(flatten)]
        json: JsonFlag,
    },

    /// Save a project as a new version (the project you're in, if not named).
    #[command(visible_alias = "push", alias = "backup")]
    Save {
        /// Projects (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        projects: Vec<String>,
        /// Save every active project that has a folder on this PC.
        #[arg(long, conflicts_with = "projects")]
        all: bool,
        /// A short note, like a commit message.
        #[arg(short, long)]
        message: Option<String>,
        /// Save even if the folder shrank a lot or nothing changed.
        #[arg(long)]
        force: bool,
        /// Show what would be saved, change nothing.
        #[arg(long)]
        dry_run: bool,
        /// List every file as borg stores it.
        #[arg(short, long)]
        verbose: bool,
    },

    /// Bring a version onto this PC (default: the latest, into the project folder).
    #[command(visible_alias = "pull", alias = "restore")]
    Get {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCompleter::new(project_or_path))]
        project: Option<String>,
        /// Version: #12, latest (default), or a PC name.
        #[arg(add = ArgValueCompleter::new(version_or_path))]
        version: Option<String>,
        /// Only these files/folders (relative to the current folder).
        #[arg(last = true, value_hint = ValueHint::AnyPath)]
        paths: Vec<String>,
        /// Put the version into another folder instead (side by side, nothing remembered).
        #[arg(long, value_name = "DIR", conflicts_with = "path", value_hint = ValueHint::DirPath)]
        to: Option<String>,
        /// Set (and remember) this PC's folder for the project.
        #[arg(long, value_name = "DIR", value_hint = ValueHint::DirPath)]
        path: Option<String>,
        /// Save your local changes as a version first, then get.
        #[arg(long, conflicts_with = "overwrite")]
        save_first: bool,
        /// Replace local changes (a safety version is saved first; `undo` brings them back).
        #[arg(long)]
        overwrite: bool,
        /// Delete local files that aren't in any version, without asking.
        #[arg(long)]
        delete_extra: bool,
        /// Finish an interrupted get.
        #[arg(long)]
        resume: bool,
        /// Show what would happen, change nothing.
        #[arg(long)]
        dry_run: bool,
    },

    /// Take back the last `get` on this PC (run it again to redo the get).
    #[command(long_about = "\
Take back the last `get` on this PC: the folder goes back exactly to how it
was before that get — including local changes the get replaced (they were
kept in a safety version).

`undo` is a toggle: running it a second time redoes the get. Only the most
recent get can be undone, and only on the PC where it ran.

Not what you want?
  throw away local edits since the last save/get:  borgport get --overwrite
    (a safety version keeps them, so that can be undone too)
  go back to an older version:                     borgport get <#N>
  see what changed first:                          borgport diff")]
    Undo {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
    },

    /// List versions: number, age, PC, changes, note — and which one is here.
    Log {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Only versions from this PC.
        #[arg(long, add = ArgValueCandidates::new(machine_candidates))]
        machine: Option<String>,
        /// Show at most N versions (default 20, 0 = all).
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
        #[command(flatten)]
        json: JsonFlag,
    },

    /// What changed: in this folder since the latest version (default), or between two versions.
    #[command(long_about = "\
Show what changed — like `git diff`:

  borgport diff            latest version → this folder   (+ = new here, - = deleted here)
  borgport diff #3         #3 → this folder
  borgport diff #3 #5      #3 → #5
  borgport diff here #5    this folder → #5               (what `get #5` would do)

Versions: #N, N, latest, a PC name, or `here` (this folder).")]
    Diff {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCompleter::new(project_or_path))]
        project: Option<String>,
        /// Old side (default: latest).
        #[arg(add = ArgValueCompleter::new(version_or_path))]
        from: Option<String>,
        /// New side (default: here = this folder).
        #[arg(add = ArgValueCompleter::new(version_or_path))]
        to: Option<String>,
        /// Only these files/folders.
        #[arg(last = true, value_hint = ValueHint::AnyPath)]
        paths: Vec<String>,
        /// Show file contents side by side (delta / git / meld).
        #[arg(short, long)]
        content: bool,
        /// Also list git-internal files and unchanged-content metadata changes.
        #[arg(long)]
        all: bool,
    },

    /// Look inside a version, or all of them (`--all`), with your own tools.
    #[command(long_about = "\
Look inside a version with your own tools (file manager, editor, meld, …).

With FUSE (borg built with llfuse/pyfuse3, see `borgport doctor`) the version
is mounted read-only; otherwise it is copied to RAM (or the stick) and the
copy is deleted afterwards. Nothing ever lands on this PC's disk.

  borgport browse          the latest version
  borgport browse #3       version #3
  borgport browse --all    every version side by side (#1-pc, #2-pc, …)")]
    Browse {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Version: #12, latest (default), or a PC name.
        #[arg(add = ArgValueCompleter::new(version_or_path))]
        version: Option<String>,
        /// Every version, each in its own folder.
        #[arg(long, conflicts_with = "version")]
        all: bool,
    },

    /// Manage projects.
    #[command(subcommand)]
    Project(ProjectCmd),

    /// Manage the PCs known to this stick.
    #[command(subcommand)]
    Machine(MachineCmd),

    /// Free space: delete old versions per the retention policy, then compact.
    Cleanup {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Only show what would be deleted.
        #[arg(long)]
        dry_run: bool,
    },

    /// Delete one version (e.g. one that contains a secret by mistake).
    Drop {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        version: String,
    },

    /// Space used per project and free space on the stick.
    Space {
        #[command(flatten)]
        json: JsonFlag,
    },

    /// Verify the repositories (`--full` reads all data — slow).
    Check {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        #[arg(long)]
        full: bool,
    },

    /// Check all configuration and meta data for consistency.
    Validate {
        /// Rebuild missing meta data from the repositories.
        #[arg(long)]
        repair: bool,
    },

    /// Check this PC: tools, temp space, swap, permissions, clock.
    Doctor,

    /// Create a new stick in DIR (a mounted, LUKS-encrypted stick; default: next to this binary).
    Setup {
        /// Where to create the stick (default: next to this binary).
        #[arg(value_hint = ValueHint::DirPath)]
        dir: Option<String>,
        /// Allow a medium that is not LUKS-encrypted.
        #[arg(long)]
        unencrypted_ok: bool,
    },

    /// Unlock for this session (15 min idle / 2 h max by default).
    Unlock,
    /// Lock now (forget the cached keys).
    Lock,
    /// Change the master password.
    Passwd,
    /// Offer to save changed projects, lock, then unmount and close the stick.
    Eject,

    /// Second copy of the stick (another stick or a folder on a PC/NAS).
    #[command(subcommand)]
    Stick(StickCmd),

    /// Make `bp` appear by itself in new shells when your stick is plugged in.
    #[command(subcommand)]
    Shell(ShellCmd),

    /// Print a shell completion script.
    Completion { shell: Shell },
    /// Show the manual (prints roff when not on a terminal).
    Man,

    #[command(hide = true, name = "__agent")]
    Agent {
        root: std::path::PathBuf,
        set_id: String,
        idle: u64,
        max: u64,
    },
}

#[derive(Subcommand)]
pub enum ProjectCmd {
    /// Add a project (default: the current folder, named after it).
    Add {
        /// Project name (default: the folder's name).
        name: Option<String>,
        /// The project folder on this PC (default: the current folder).
        #[arg(value_hint = ValueHint::DirPath)]
        path: Option<String>,
    },
    /// List projects with their folder on this PC.
    List,
    /// The project folder moved on this PC.
    Move {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        /// Where the folder is now.
        #[arg(value_hint = ValueHint::DirPath)]
        new_path: String,
    },
    /// Rename a project.
    Rename {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        new_name: String,
    },
    /// Hide a project from the overview and `save --all` (data is kept).
    Archive {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Bring an archived project back.
    Unarchive {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Delete a project and ALL its versions from the stick (folders on PCs stay).
    Delete {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Show or change what is never saved for a project.
    #[command(long_about = "\
Show or change what is never saved for one project.

The defaults for all projects are `[defaults] exclude` in config.toml on the
stick (`borgport project exclude list` shows its path). Per project you can
add patterns, or opt out of a default with `rm`.")]
    Exclude {
        #[command(subcommand)]
        cmd: ExcludeCmd,
    },
    /// Show (no options) or change how long `cleanup` keeps old versions.
    #[command(long_about = "\
Show or change how long `borgport cleanup` keeps old versions of a project.

Without options it shows the current rules and where they come from. The
default for all projects is `[defaults.keep]` in config.toml on the stick.
Rules apply per PC; each PC's newest version, every PC's current version and
the newest safety versions are always kept.")]
    Keep {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Keep every version of the last N days.
        #[arg(long, value_name = "N")]
        all_days: Option<u32>,
        /// Then one per day for N days.
        #[arg(long, value_name = "N")]
        daily_days: Option<u32>,
        /// Then one per week for N weeks.
        #[arg(long, value_name = "N")]
        weekly_weeks: Option<u32>,
        /// Then one per month for N months.
        #[arg(long, value_name = "N")]
        monthly_months: Option<u32>,
        /// Safety versions expire after N days …
        #[arg(long, value_name = "N")]
        safety_days: Option<u32>,
        /// … but the newest N are always kept.
        #[arg(long, value_name = "N")]
        safety_min: Option<u32>,
        /// Go back to the global default.
        #[arg(long)]
        reset: bool,
    },
}

#[derive(Subcommand)]
pub enum ExcludeCmd {
    /// Show the patterns in effect (project + defaults).
    List {
        /// Project (default: the project of the current folder).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
    },
    /// Never save paths matching PATTERN in this project (glob, e.g. `**/dist` or `secrets.env`).
    Add {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        pattern: String,
    },
    /// Remove a pattern (for a default pattern: opt this project out of it).
    Rm {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        pattern: String,
    },
}

#[derive(Subcommand)]
pub enum MachineCmd {
    /// List known PCs.
    List,
    /// Rename a PC (default: this one).
    Rename {
        #[arg(add = ArgValueCandidates::new(machine_candidates))]
        old: String,
        new: String,
    },
    /// Forget a PC that you no longer use (its versions stay).
    Forget {
        #[arg(add = ArgValueCandidates::new(machine_candidates))]
        label: String,
    },
}

#[derive(Subcommand)]
pub enum ShellCmd {
    /// Set up this PC: bp, completion and the prompt appear whenever one of
    /// your sticks is plugged in (adds one line to ~/.zshrc / ~/.bashrc).
    #[command(long_about = "\
Set up this PC once: afterwards every new shell picks up the stick by itself —
`bp` on PATH, tab completion and the prompt indicator appear when the stick is
plugged in and go away when it is removed or ejected.

What it does: copies activate.sh to ~/.config/borgport/, registers this stick
there, and adds one marked line to ~/.zshrc and/or ~/.bashrc. Only registered
sticks that belong to you are recognised; nothing from the stick runs on its
own (its binary runs when you type `bp` or press TAB).

Undo: borgport shell uninstall")]
    Install,
    /// Remove what `shell install` added on this PC.
    Uninstall,
}

#[derive(Subcommand)]
pub enum StickCmd {
    /// Create or update a read-only copy in DIR (second stick or NAS folder).
    Clone {
        /// Target: a mounted second stick or a folder (e.g. on a NAS).
        #[arg(value_hint = ValueHint::DirPath)]
        dir: String,
    },
    /// Make this copy the primary stick (after the original was lost).
    Promote,
}
