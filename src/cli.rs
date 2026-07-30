//! Command-line surface (clap definitions).
//!
//! Commands marked `[phase N]` are stubbed in phase 1; those marked
//! `DESTRUCTIVE` will sit behind a fresh master-password gate (phase 4).

use clap::{Parser, Subcommand};
use clap_complete::Shell;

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
    /// Unlock the vault for this session (master password). [phase 2]
    Unlock,
    /// Lock the session, wiping cached keys. [phase 2]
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
    /// Archive (deactivate) a project; data is kept, drops from --all. [phase 3]
    ArchiveProject {
        /// Project name.
        project: String,
    },
    /// Delete a project's repo and config entry. [DESTRUCTIVE, phase 4]
    DeleteProject {
        /// Project name.
        project: String,
    },

    // --- Backup / restore ----------------------------------------------
    /// Back up a project from the current host.
    Backup {
        /// Project name (omit together with --all to back up every project here).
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
    },
    /// Restore/transfer a project version to the current host (diff preview first).
    Restore {
        /// Project name.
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
    },
    /// List versions (archives) of a project.
    ListVersions {
        /// Project name.
        project: String,
    },
    /// Diff two versions of a project.
    Diff {
        /// Project name.
        project: String,
        /// First version (index or archive name).
        from: String,
        /// Second version (index or archive name).
        to: String,
    },
    /// Mount a project version as a filesystem (FUSE).
    Mount {
        /// Project name.
        project: String,
        /// Version to mount (default: latest).
        version: Option<String>,
    },
    /// Unmount a mounted project.
    Umount {
        /// Project name.
        project: String,
    },

    // --- Maintenance ---------------------------------------------------
    /// Show repository info/stats for a project.
    Info {
        /// Project name.
        project: String,
    },
    /// Verify repository integrity for a project.
    Check {
        /// Project name.
        project: String,
    },
    /// Apply retention, pruning old versions (per host). [DESTRUCTIVE, phase 4]
    Prune {
        /// Project name (omit with --all to prune every project here).
        project: Option<String>,
        /// Prune all projects.
        #[arg(long)]
        all: bool,
    },
    /// Delete a specific version. [DESTRUCTIVE, phase 4]
    DeleteVersion {
        /// Project name.
        project: String,
        /// Version to delete (index or archive name).
        version: String,
    },
    /// Compact a repository to reclaim freed space. [DESTRUCTIVE, phase 4]
    Compact {
        /// Project name.
        project: String,
    },

    // --- Meta / tooling ------------------------------------------------
    /// Export config + vault as a plain tarball (bootstrap-safe copy). [phase 5]
    ExportMeta {
        /// Destination directory or file for the tarball.
        dest: String,
    },
    /// Snapshot config + binaries into the internal _meta repo. [phase 5]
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
