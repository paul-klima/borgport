//! borgport — carry your projects between PCs on an encrypted stick
//! (a BorgBackup wrapper that knows which version is on which machine).

mod agent;
mod borg;
mod cli;
mod cmd;
mod config;
mod diff;
mod fsutil;
mod git;
mod lineedit;
mod manpage;
mod meta;
mod output;
mod plan;
mod retention;
mod scan;
mod signals;
mod stick;
mod style;
mod tmp;
mod util;
mod vault;

use clap::{CommandFactory, Parser};
use cli::{Cli, Command, ShellCmd, StickCmd};
use std::process::ExitCode;

fn main() -> ExitCode {
    // Dynamic shell completion (`COMPLETE=bash borgport`, wired by activate.sh).
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    signals::install();
    let cli = Cli::parse();
    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(x) = e.downcast_ref::<output::Exit>() {
                if x.code == 3 || x.code == 2 {
                    eprintln!("{}", style::err_yellow(&x.msg));
                } else {
                    eprintln!("{} {}", style::err_red("error:"), x.msg);
                }
                return ExitCode::from(x.code);
            }
            eprintln!("{} {e:#}", style::err_red("error:"));
            ExitCode::from(1)
        }
    }
}

fn run(command: Option<Command>) -> anyhow::Result<()> {
    let Some(command) = command else {
        return cmd::inspect::status(None, false, false);
    };
    match command {
        Command::Status {
            project,
            verify,
            json,
        } => cmd::inspect::status(project, verify, json.json),
        Command::Save {
            projects,
            all,
            message,
            force,
            dry_run,
            verbose,
        } => cmd::save(projects, all, message, force, dry_run, verbose),
        Command::Get {
            project,
            version,
            paths,
            to,
            path,
            save_first,
            overwrite,
            delete_extra,
            resume,
            dry_run,
        } => cmd::get::get(
            project,
            cmd::get::GetOpts {
                version,
                paths,
                to,
                path,
                save_first,
                overwrite,
                delete_extra,
                resume,
                dry_run,
                exact: false,
                undoing: false,
            },
        ),
        Command::Undo { project } => cmd::get::undo(project),
        Command::Log {
            project,
            machine,
            limit,
            json,
        } => cmd::inspect::log(project, machine, limit, json.json),
        Command::Diff {
            project,
            from,
            to,
            paths,
            content,
            all,
        } => cmd::inspect::diff(project, from, to, paths, content, all),
        Command::Browse {
            project,
            version,
            all,
        } => cmd::inspect::browse(project, version, all),
        Command::Project(c) => cmd::project::project(c),
        Command::Machine(c) => cmd::project::machine(c),
        Command::Cleanup { project, dry_run } => cmd::maint::cleanup(project, dry_run),
        Command::Drop { project, version } => cmd::maint::drop(project, version),
        Command::Space { json } => cmd::maint::space(json.json),
        Command::Check { project, full } => cmd::maint::check(project, full),
        Command::Validate { repair } => cmd::maint::validate(repair),
        Command::Doctor => cmd::maint::doctor(),
        Command::Setup {
            dir,
            unencrypted_ok,
        } => cmd::setup::setup(dir, unencrypted_ok),
        Command::Unlock => cmd::session::unlock(),
        Command::Lock => cmd::session::lock(),
        Command::Passwd => cmd::session::passwd(),
        Command::Eject => cmd::stickcmd::eject(),
        Command::Stick(StickCmd::Clone { dir }) => cmd::stickcmd::clone(dir),
        Command::Stick(StickCmd::Promote) => cmd::stickcmd::promote(),
        Command::Shell(ShellCmd::Install) => cmd::shellcmd::install(),
        Command::Shell(ShellCmd::Uninstall) => cmd::shellcmd::uninstall(),
        Command::Completion { shell } => {
            let mut c = Cli::command();
            clap_complete::generate(shell, &mut c, "borgport", &mut std::io::stdout());
            Ok(())
        }
        Command::Man => manpage::man(),
        Command::Agent {
            root,
            set_id,
            idle,
            max,
        } => agent::serve(root, set_id, idle, max),
    }
}
