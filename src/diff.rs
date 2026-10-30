//! Restore-preview diffs between the extracted staging tree (`new`) and the
//! current target directory (`old`), using the best available viewer.
//!
//! Tiers (for `diff_tool = "auto"`): meld (desktop) → delta (renders
//! `git diff --no-index`) → git (plain) → builtin (dependency-free tree diff).

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Auto,
    Meld,
    Delta,
    Git,
    Builtin,
}

impl Tool {
    pub fn parse(s: &str) -> Tool {
        match s.trim().to_ascii_lowercase().as_str() {
            "meld" => Tool::Meld,
            "delta" => Tool::Delta,
            "git" => Tool::Git,
            "builtin" => Tool::Builtin,
            _ => Tool::Auto,
        }
    }
}

/// Show a preview of what restoring `new` over `old` would change.
pub fn preview(tool: Tool, old: &Path, new: &Path) -> Result<()> {
    match resolve(tool) {
        Tool::Meld => run_status(Command::new("meld").arg(old).arg(new)),
        Tool::Delta => delta(old, new),
        Tool::Git => run_status(
            Command::new("git")
                .args(["--no-pager", "diff", "--no-index", "--color=always"])
                .arg(old)
                .arg(new),
        ),
        Tool::Builtin => builtin(old, new),
        Tool::Auto => unreachable!("resolve() never returns Auto"),
    }
}

fn resolve(tool: Tool) -> Tool {
    match tool {
        Tool::Auto => {
            if which("meld") && std::env::var_os("DISPLAY").is_some() {
                Tool::Meld
            } else if which("delta") && which("git") {
                Tool::Delta
            } else if which("git") {
                Tool::Git
            } else {
                Tool::Builtin
            }
        }
        other => other,
    }
}

fn which(bin: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}

/// `git diff --no-index` is exit-1 on differences; that is not an error here.
fn run_status(cmd: &mut Command) -> Result<()> {
    cmd.status().context("running diff viewer")?;
    Ok(())
}

fn delta(old: &Path, new: &Path) -> Result<()> {
    let git = Command::new("git")
        .args(["--no-pager", "diff", "--no-index"])
        .arg(old)
        .arg(new)
        .output()
        .context("running git diff")?;
    let mut child = Command::new("delta")
        .arg("--side-by-side")
        .stdin(Stdio::piped())
        .spawn()
        .context("spawning delta")?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&git.stdout).ok();
    }
    child.wait().context("waiting for delta")?;
    Ok(())
}

/// Whether restoring `new` over `old` would change anything — a differing set
/// of files or any differing content. Lets `restore` skip the diff preview (and
/// the copy) entirely when the target already matches the restored version, so
/// no diff tool is launched for a no-op restore.
pub fn changed(old: &Path, new: &Path) -> Result<bool> {
    let mut old_files = BTreeMap::new();
    collect(old, old, &mut old_files)?;
    let mut new_files = BTreeMap::new();
    collect(new, new, &mut new_files)?;

    if old_files.len() != new_files.len() {
        return Ok(true);
    }
    for (rel, &nlen) in &new_files {
        match old_files.get(rel) {
            None => return Ok(true),
            Some(&olen) if differs(&old.join(rel), &new.join(rel), olen, nlen) => return Ok(true),
            Some(_) => {}
        }
    }
    // Equal counts and every file matches by content ⇒ nothing would change.
    Ok(false)
}

// --- built-in tree diff (no external tools) ----------------------------

fn builtin(old: &Path, new: &Path) -> Result<()> {
    let mut old_files = BTreeMap::new();
    collect(old, old, &mut old_files)?;
    let mut new_files = BTreeMap::new();
    collect(new, new, &mut new_files)?;

    let (mut added, mut removed, mut changed) = (0u32, 0u32, 0u32);
    for (rel, &nlen) in &new_files {
        match old_files.get(rel) {
            None => {
                println!("+ {}", rel.display());
                added += 1;
            }
            Some(&olen) => {
                if differs(&old.join(rel), &new.join(rel), olen, nlen) {
                    println!("~ {}", rel.display());
                    changed += 1;
                }
            }
        }
    }
    for rel in old_files.keys() {
        if !new_files.contains_key(rel) {
            println!("- {}", rel.display());
            removed += 1;
        }
    }
    println!("{added} added, {changed} changed, {removed} removed (would remain unless --mirror)");
    Ok(())
}

fn collect(base: &Path, dir: &Path, out: &mut BTreeMap<std::path::PathBuf, u64>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect(base, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(base) {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.insert(rel.to_path_buf(), len);
        }
    }
    Ok(())
}

fn differs(a: &Path, b: &Path, alen: u64, blen: u64) -> bool {
    if alen != blen {
        return true;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(x), Ok(y)) => x != y,
        _ => true,
    }
}
