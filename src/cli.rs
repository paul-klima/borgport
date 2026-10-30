//! Command-line surface (clap definitions).
//!
//! Commands marked `[DESTRUCTIVE]` sit behind a fresh master-password gate plus
//! a typed confirmation token.

use clap::{Parser, Subcommand};
use clap_complete::engine::{ArgValueCandidates, CompletionCandidate};
use clap_complete::Shell;

/// Dynamic completion: existing project names, read from
/// `$BORGPORT_ROOT/config/projects.toml`. Best-effort — returns nothing when
/// the stick isn't activated or the file can't be read.
fn project_candidates() -> Vec<CompletionCandidate> {
    let Some(root) = std::env::var_os("BORGPORT_ROOT") else {
        return Vec::new();
    };
    let path = std::path::Path::new(&root).join("config/projects.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(projects) = toml::from_str::<crate::config::Projects>(&text) else {
        return Vec::new();
    };
    projects
        .projects
        .into_keys()
        .map(CompletionCandidate::new)
        .collect()
}

/// borgport — portable, self-contained backup & host-to-host transfer.
#[derive(Parser)]
#[command(
    name = "borgport",
    version,
    about = "Portable USB-stick backup manager wrapping BorgBackup"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    // --- Setup / session -----------------------------------------------
    /// Initialise a fresh stick: structure, config, vault, marker.
    Init {
        /// Stick path to initialise (default: $BORGPORT_ROOT).
        path: Option<String>,
    },
    /// Unlock the vault for this session (master password).
    Unlock,
    /// Change the vault master password (re-encrypts the vault).
    ChangePassword,
    /// Lock the session, wiping cached keys.
    Lock,
    /// Show stick, session and project status.
    Status,

    // --- Projects ------------------------------------------------------
    /// Create a new project: repo + key + config entry.
    NewProject {
        /// Project name (used as repo directory and config key).
        name: String,
        /// Set this project's path on the current host (shorthand).
        #[arg(long, value_name = "DIR")]
        path: Option<String>,
        /// Host mapping HOST=PATH (repeatable). Omit PATH to mark it pending.
        /// If neither --path nor --host is given, the current host is added
        /// with an empty (pending) path.
        #[arg(long = "host", value_name = "HOST=PATH")]
        host: Vec<String>,
    },
    /// Edit a project's host→path whitelist.
    EditProject {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        /// Set this project's path on the current host (shorthand).
        #[arg(long, value_name = "DIR")]
        path: Option<String>,
        /// Add/replace a host mapping, e.g. --add-host laptop=/home/me/dev/a.
        #[arg(long = "add-host", value_name = "HOST=PATH")]
        add_host: Vec<String>,
        /// Remove a host from the whitelist (repeatable).
        #[arg(long = "remove-host", value_name = "HOST")]
        remove_host: Vec<String>,
    },
    /// List all projects and their availability on the current host.
    ListProjects,
    /// Archive (deactivate) a project; data is kept, drops from --all.
    ArchiveProject {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Delete a project's repo and config entry. [DESTRUCTIVE]
    DeleteProject {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },

    // --- Backup / restore ----------------------------------------------
    /// Back up a project from the current host.
    Backup {
        /// Project name (omit together with --all to back up every project here).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// One-off source path override (bypasses the whitelist).
        #[arg(long)]
        path: Option<String>,
        /// Back up all active projects assigned to the current host.
        #[arg(long)]
        all: bool,
        /// Attach a comment to this version (like a commit message).
        #[arg(short = 'm', long)]
        message: Option<String>,
        /// List every file as it is backed up (default shows a progress line).
        #[arg(short = 'v', long)]
        verbose: bool,
        /// Suppress borg's progress output entirely.
        #[arg(long, conflicts_with = "verbose")]
        silent: bool,
    },
    /// Restore/transfer a project version to the current host (diff preview first).
    Restore {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        /// Version: `latest` (default), an index, or the full archive name.
        version: Option<String>,
        /// Restore target path override (defaults to the host's whitelisted path).
        #[arg(long)]
        target: Option<String>,
        /// Diff tool for the preview.
        #[arg(long, value_name = "auto|meld|delta|git|builtin")]
        tool: Option<String>,
        /// Skip the diff preview and confirmation.
        #[arg(long)]
        force: bool,
        /// Mirror: also delete files in the target that are absent from the
        /// restored version (default merges, keeping extra files).
        #[arg(long)]
        mirror: bool,
        /// List every file as it is extracted (default shows a progress line).
        #[arg(short = 'v', long)]
        verbose: bool,
        /// Suppress borg's progress output entirely.
        #[arg(long, conflicts_with = "verbose")]
        silent: bool,
    },
    /// List versions (archives) of a project.
    ListVersions {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Diff two versions of a project.
    Diff {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        /// First version (index or archive name).
        from: String,
        /// Second version (index or archive name).
        to: String,
    },
    /// Mount a project version as a filesystem (FUSE).
    Mount {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        /// Version to mount (default: latest).
        version: Option<String>,
    },
    /// Unmount a mounted project.
    Umount {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },

    // --- Maintenance ---------------------------------------------------
    /// Show repository info/stats for a project.
    Info {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Verify repository integrity for a project.
    Check {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },
    /// Apply retention, pruning old versions (per host). [DESTRUCTIVE]
    Prune {
        /// Project name (omit with --all to prune every project here).
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: Option<String>,
        /// Prune all projects.
        #[arg(long)]
        all: bool,
    },
    /// Delete a specific version. [DESTRUCTIVE]
    DeleteVersion {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
        /// Version to delete (index or archive name).
        version: String,
    },
    /// Compact a repository to reclaim freed space. [DESTRUCTIVE]
    Compact {
        /// Project name.
        #[arg(add = ArgValueCandidates::new(project_candidates))]
        project: String,
    },

    // --- Meta / tooling ------------------------------------------------
    /// Export config + vault as a plain tarball (bootstrap-safe copy).
    ExportMeta {
        /// Destination directory or file for the tarball.
        dest: String,
    },
    /// Snapshot config + binaries into the internal _meta repo.
    SnapshotMeta,
    /// Show tool versions and environment diagnostics.
    Doctor,
    /// Generate a shell completion script (source it from activate.sh).
    Completion {
        /// Target shell.
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Generate the man page (roff) to stdout.
    Man,
}
