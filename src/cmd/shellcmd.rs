//! `borgport shell install|uninstall`: auto-activation in new shells.
//!
//! Host side, everything lives in ~/.config/borgport/: a copy of
//! activate.sh (it runs in "auto" mode there) and `sticks`, the set ids of
//! sticks registered on this PC. The rc files get one marked line.

use anyhow::{Context, Result};
use std::path::PathBuf;

use crate::fsutil;
use crate::stick::Stick;

pub const SCRIPT: &str = include_str!("../../assets/activate.sh");
const BEGIN: &str = "# >>> borgport (`borgport shell uninstall` removes this) >>>";
const END: &str = "# <<< borgport <<<";

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME is not set")
}

fn config_dir() -> Result<PathBuf> {
    Ok(home()?.join(".config/borgport"))
}

/// rc files to touch: the ones that exist, plus the one of the login shell.
fn rc_files() -> Result<Vec<PathBuf>> {
    let h = home()?;
    let shell = std::env::var("SHELL").unwrap_or_default();
    let mut v = Vec::new();
    for (name, rc) in [("zsh", ".zshrc"), ("bash", ".bashrc")] {
        let p = h.join(rc);
        if p.exists() || shell.ends_with(name) {
            v.push(p);
        }
    }
    Ok(v)
}

fn strip_block(text: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for line in text.lines() {
        if line.trim() == BEGIN {
            inside = true;
            continue;
        }
        if inside {
            if line.trim() == END {
                inside = false;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub fn install() -> Result<()> {
    let st = Stick::open()?;
    let dir = config_dir()?;
    std::fs::create_dir_all(&dir)?;
    fsutil::atomic_write(&dir.join("activate.sh"), SCRIPT.as_bytes(), 0o644)?;
    let known = dir.join("sticks");
    let mut ids: Vec<String> = std::fs::read_to_string(&known)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .filter(|l| !l.is_empty())
        .collect();
    if !ids.contains(&st.info.set_id) {
        ids.push(st.info.set_id.clone());
    }
    fsutil::atomic_write(&known, format!("{}\n", ids.join("\n")).as_bytes(), 0o644)?;
    let line =
        "[ -f \"$HOME/.config/borgport/activate.sh\" ] && . \"$HOME/.config/borgport/activate.sh\"";
    let files = rc_files()?;
    if files.is_empty() {
        println!(
            "no ~/.zshrc or ~/.bashrc found — add this line to your shell's rc file:\n  {line}"
        );
    }
    for rc in &files {
        let old = std::fs::read_to_string(rc).unwrap_or_default();
        // At the very end, so it runs after oh-my-zsh / powerlevel10k setup.
        let mut new = strip_block(&old);
        if !new.is_empty() && !new.ends_with("\n\n") {
            new.push('\n');
        }
        new.push_str(&format!("{BEGIN}\n{line}\n{END}\n"));
        if new != old {
            std::fs::write(rc, new).with_context(|| format!("writing {}", rc.display()))?;
            println!("added borgport to {}", rc.display());
        } else {
            println!("{} already set up", rc.display());
        }
    }
    println!(
        "done — new shells show `bp` whenever this stick is plugged in (and drop it when it's removed).\n\
         this shell: source {}",
        dir.join("activate.sh").display()
    );
    println!(
        "other sticks: run `borgport shell install` from each once. Undo: borgport shell uninstall"
    );
    Ok(())
}

pub fn uninstall() -> Result<()> {
    for rc in rc_files()? {
        let Ok(old) = std::fs::read_to_string(&rc) else {
            continue;
        };
        let new = strip_block(&old);
        if new != old {
            std::fs::write(&rc, new.trim_end().to_string() + "\n")?;
            println!("removed borgport from {}", rc.display());
        }
    }
    let dir = config_dir()?;
    for f in ["activate.sh", "sticks"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
    println!("done — open a new shell (or run `borgport_deactivate` in this one)");
    Ok(())
}

/// Keep the installed copy in step with the stick's version (called on
/// every start; silent, best effort).
pub fn refresh_installed() {
    let Ok(dir) = config_dir() else { return };
    let p = dir.join("activate.sh");
    if std::fs::read_to_string(&p).is_ok_and(|cur| cur != SCRIPT) {
        let _ = fsutil::atomic_write(&p, SCRIPT.as_bytes(), 0o644);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_replaced_not_duplicated() {
        let rc = format!("a\n{BEGIN}\nold\n{END}\nb\n");
        assert_eq!(strip_block(&rc), "a\nb\n");
    }
}
