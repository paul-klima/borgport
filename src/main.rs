//! borgport — portable USB-stick backup manager (BorgBackup wrapper).
//!
//! Full CLI surface, config model, and stick-root discovery, dispatching to the
//! command handlers in [`commands`].

mod borg;
mod cli;
mod commands;
mod config;
mod diff;
mod root;
mod session;
mod vault;

use anyhow::Result;
use clap::{CommandFactory, Parser};
use cli::{Cli, Command};
use std::io;

fn main() -> Result<()> {
    // Dynamic shell completion: when invoked as a completion request (via the
    // `COMPLETE` env var wired up by activate.sh), this emits candidates and
    // exits; otherwise it returns and normal parsing proceeds.
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();

    let cli = Cli::parse();
    dispatch(cli.command)
}

fn dispatch(command: Command) -> Result<()> {
    match command {
        // Wired up in phase 1.
        Command::Status => commands::status(),
        Command::ListProjects => commands::list_projects(),
        Command::Doctor => commands::doctor(),
        Command::Completion { shell } => {
            let mut cmd = Cli::command();
            let name = cmd.get_name().to_string();
            clap_complete::generate(shell, &mut cmd, name, &mut io::stdout());
            Ok(())
        }
        Command::Man => clap_mangen::Man::new(Cli::command())
            .render(&mut io::stdout())
            .map_err(Into::into),

        // Phase 2 — vault & session.
        Command::Init { path } => commands::init(path),
        Command::Unlock => commands::unlock(),
        Command::ChangePassword => commands::change_password(),
        Command::Lock => commands::lock(),

        // Phase 3 — core project/backup/restore.
        Command::NewProject { name, path, host } => commands::new_project(name, path, host),
        Command::EditProject {
            project,
            path,
            add_host,
            remove_host,
        } => commands::edit_project(project, path, add_host, remove_host),
        Command::ArchiveProject { project } => commands::archive_project(project),
        Command::Backup {
            project,
            path,
            all,
            message,
            verbose,
            silent,
        } => commands::backup(project, path, all, message, verbose, silent),
        Command::Restore {
            project,
            version,
            target,
            tool,
            force,
            mirror,
            verbose,
            silent,
        } => commands::restore(
            project, version, target, tool, force, mirror, verbose, silent,
        ),
        Command::ListVersions { project } => commands::list_versions(project),
        Command::Diff { project, from, to } => commands::diff(project, from, to),
        Command::Mount { project, version } => commands::mount(project, version),
        Command::Umount { project } => commands::umount(project),
        Command::Info { project } => commands::info(project),
        Command::Check { project } => commands::check(project),

        // Phase 4 — destructive (behind fresh master-password gate).
        Command::DeleteProject { project } => commands::delete_project(project),
        Command::Prune { project, all } => commands::prune(project, all),
        Command::DeleteVersion { project, version } => commands::delete_version(project, version),
        Command::Compact { project } => commands::compact(project),

        // Phase 5 — meta backup.
        Command::ExportMeta { dest } => commands::export_meta(dest),
        Command::SnapshotMeta => commands::snapshot_meta(),
    }
}
