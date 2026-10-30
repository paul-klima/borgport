//! Command-line surface.

use clap::{Args, Parser, Subcommand};
use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};
use clap_complete::Shell;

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
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Version: #12, latest (default), or a PC name.
        version: Option<String>,
        /// Only these files/folders (relative to the project folder).
        #[arg(last = true)]
        paths: Vec<String>,
        /// Put the version into another folder instead (side by side, nothing remembered).
        #[arg(long, value_name = "DIR", conflicts_with = "path")]
        to: Option<String>,
        /// Set (and remember) this PC's folder for the project.
        #[arg(long, value_name = "DIR")]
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

    /// Go back to the state before the last `get` (or `undo`).
    Undo {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
    },

    /// List versions: number, age, PC, changes, note — and which one is here.
    Log {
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

    /// Compare: this folder vs latest (default), or two versions (`here` = this folder).
    Diff {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// From (default: here).
        from: Option<String>,
        /// To (default: latest).
        to: Option<String>,
        /// Only these files/folders.
        #[arg(last = true)]
        paths: Vec<String>,
        /// Show file contents side by side (delta / git / meld).
        #[arg(short, long)]
        content: bool,
        /// Also list git-internal files and unchanged-content metadata changes.
        #[arg(long)]
        all: bool,
    },

    /// Look inside a version (FUSE mount, or a temporary read-only copy).
    Browse {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        version: Option<String>,
    },

    /// Manage projects.
    #[command(subcommand)]
    Project(ProjectCmd),

    /// Manage the PCs known to this stick.
    #[command(subcommand)]
    Machine(MachineCmd),

    /// Free space: delete old versions per the retention policy, then compact.
    Cleanup {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Only show what would be deleted.
        #[arg(long)]
        dry_run: bool,
    },

    /// Delete one version (e.g. one that contains a secret by mistake).
    Drop {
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

    /// Print a shell completion script.
    Completion { shell: Shell },
    /// Print the man page (roff).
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
        name: Option<String>,
        path: Option<String>,
    },
    /// List projects with their folder on this PC.
    List,
    /// The project folder moved on this PC.
    Move {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        new_path: String,
    },
    /// Rename a project.
    Rename {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        new_name: String,
    },
    /// Hide a project from the overview and `save --all` (data is kept).
    Archive {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Bring an archived project back.
    Unarchive {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Delete a project and ALL its versions from the stick (folders on PCs stay).
    Delete {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Show or change what is never saved.
    Exclude {
        #[command(subcommand)]
        cmd: ExcludeCmd,
    },
    /// Set this project's retention (unset fields keep the global default).
    Keep {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        #[arg(long)]
        all_days: Option<u32>,
        #[arg(long)]
        daily_days: Option<u32>,
        #[arg(long)]
        weekly_weeks: Option<u32>,
        #[arg(long)]
        monthly_months: Option<u32>,
        /// Go back to the global default.
        #[arg(long)]
        reset: bool,
    },
}

#[derive(Subcommand)]
pub enum ExcludeCmd {
    /// Show the effective exclude patterns.
    List {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
    },
    /// Never save paths matching PATTERN (glob, e.g. `**/dist` or `secrets.env`).
    Add {
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        pattern: String,
    },
    /// Remove a pattern (for a default pattern: opt this project out of it).
    Rm {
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
pub enum StickCmd {
    /// Create or update a read-only copy in DIR (second stick or NAS folder).
    Clone { dir: String },
    /// Make this copy the primary stick (after the original was lost).
    Promote,
}
