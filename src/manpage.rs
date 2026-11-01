//! `borgport man`: one complete man page (every subcommand, environment,
//! exit status, files). On a terminal it is shown with `man`; otherwise the
//! roff source is printed (`borgport man > borgport.1`).

use anyhow::{Context, Result};
use clap::{Arg, ArgAction, Command};
use std::io::{IsTerminal, Write};

const EXTRA: &str = r#".SH ENVIRONMENT
.TP
\fBBORGPORT_MASTER\fR
Master password for scripts and cron (no prompt). Also satisfies the password asked by destructive commands.
.TP
\fBBORGPORT_NEW_MASTER\fR
New password for \fBpasswd\fR in scripts.
.TP
\fBBORGPORT_ROOT\fR
Use this stick folder instead of auto-detection (set by \fIactivate.sh\fR).
.TP
\fBNO_COLOR\fR, \fBFORCE_COLOR\fR
Turn colours off, or on even when the output is not a terminal.
.TP
\fBBORGPORT_PROMPT\fR
Set to 0 before sourcing \fIactivate.sh\fR to keep your shell prompt unchanged.
.SH EXIT STATUS
.TP
\fB0\fR
ok
.TP
\fB1\fR
error
.TP
\fB2\fR
finished with warnings (e.g. unreadable files were skipped)
.TP
\fB3\fR
declined, or nothing done on purpose (e.g. \fBget\fR refused because of local changes)
.TP
\fB4\fR
locked and no password available
.TP
\fB130\fR
interrupted
.SH FILES
.TP
\fI<stick>/borgport/config.toml\fR
Settings, the default excludes and the default retention (commented; every key is checked).
.TP
\fI<stick>/borgport/projects.toml\fR, \fImachines.toml\fR
Managed by \fBproject\fR and \fBmachine\fR commands.
.TP
\fI<stick>/borgport/vault.age\fR
Repository keys, encrypted with the master password (a standard age file).
.TP
\fI<stick>/borgport/activate.sh\fR
Optional: \fBsource\fR it for PATH, tab completion and the prompt indicator.
.SH SEE ALSO
\fBborg\fR(1), \fBage\fR(1)
"#;

fn esc(s: &str) -> String {
    let s = s.replace('\\', "\\e").replace('-', "\\-");
    s.lines()
        .map(|l| {
            if l.starts_with('.') || l.starts_with('\'') {
                format!("\\&{l}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Help text → roff: blank lines start paragraphs, indented lines
/// (examples) are kept as they are.
fn prose(text: &str) -> String {
    let mut out = String::new();
    let mut literal = false;
    for line in text.lines() {
        let indented = line.starts_with("  ");
        if indented && !literal {
            out.push_str(".PP\n.RS 2\n.nf\n");
            literal = true;
        } else if !indented && literal {
            out.push_str(".fi\n.RE\n");
            literal = false;
        }
        if line.trim().is_empty() {
            if !literal {
                out.push_str(".PP\n");
            }
            continue;
        }
        out.push_str(&esc(if literal { line } else { line.trim() }));
        out.push('\n');
    }
    if literal {
        out.push_str(".fi\n.RE\n");
    }
    out
}

fn arg_line(a: &Arg) -> String {
    let vals = || {
        a.get_value_names()
            .map(|v| {
                v.iter()
                    .map(|n| format!("\\fI{}\\fR", esc(n)))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_else(|| format!("\\fI{}\\fR", esc(&a.get_id().as_str().to_uppercase())))
    };
    if a.is_positional() {
        return vals();
    }
    let mut names = Vec::new();
    if let Some(s) = a.get_short() {
        names.push(format!("\\fB\\-{s}\\fR"));
    }
    if let Some(l) = a.get_long() {
        names.push(format!("\\fB\\-\\-{}\\fR", esc(l)));
    }
    let mut line = names.join(", ");
    if a.get_action().takes_values() {
        line.push(' ');
        line.push_str(&vals());
    }
    line
}

fn command_section(out: &mut String, c: &mut Command) {
    let name = c.get_bin_name().unwrap_or(c.get_name()).to_string();
    let usage = c.render_usage().to_string();
    let usage = usage.trim_start_matches("Usage:").trim();
    out.push_str(&format!(".SS \"{}\"\n", esc(&name)));
    out.push_str(&format!(".B {}\n.br\n", esc(usage)));
    if let Some(about) = c.get_long_about().or(c.get_about()) {
        out.push_str(&prose(&about.to_string()));
    }
    for a in c.get_arguments() {
        if a.is_hide_set() || matches!(a.get_action(), ArgAction::Help | ArgAction::Version) {
            continue;
        }
        out.push_str(&format!(".TP\n{}\n", arg_line(a)));
        if let Some(h) = a.get_long_help().or(a.get_help()) {
            out.push_str(&format!("{}\n", esc(&h.to_string())));
        }
    }
    let alias: Vec<&str> = c.get_visible_aliases().collect();
    if !alias.is_empty() {
        out.push_str(&format!(".IP\nalias: {}\n", esc(&alias.join(", "))));
    }
    for sub in c.get_subcommands_mut() {
        if sub.is_hide_set() || sub.get_name() == "help" {
            continue;
        }
        command_section(out, sub);
    }
}

pub fn render() -> Result<Vec<u8>> {
    let mut cmd = <crate::cli::Cli as clap::CommandFactory>::command();
    cmd.build();
    let mut buf = Vec::new();
    clap_mangen::Man::new(cmd.clone()).render(&mut buf)?;
    let mut s = String::from(".SH COMMANDS IN DETAIL\n");
    for sub in cmd.get_subcommands_mut() {
        if sub.is_hide_set() || sub.get_name() == "help" {
            continue;
        }
        command_section(&mut s, sub);
    }
    s.push_str(EXTRA);
    buf.extend_from_slice(s.as_bytes());
    Ok(buf)
}

pub fn man() -> Result<()> {
    let page = render()?;
    let stdout = std::io::stdout();
    if stdout.is_terminal() && crate::util::which("man") {
        let dir = crate::tmp::TmpDir::secret()?;
        let file = dir.path().join("borgport.1");
        std::fs::write(&file, &page)?;
        let st = std::process::Command::new("man")
            .arg("-l")
            .arg(&file)
            .status()
            .context("running man")?;
        if st.success() {
            return Ok(());
        }
    }
    stdout.lock().write_all(&page)?;
    Ok(())
}
