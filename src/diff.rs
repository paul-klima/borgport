//! Content diff viewers for `diff --content` (two small temp trees).
//!
//! `auto` = meld on a desktop, else delta (side-by-side, over `git diff
//! --no-index`), else plain git, else a dependency-free listing.

use anyhow::{Context, Result};
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::config::DiffTool;
use crate::util::which;

fn resolve(t: DiffTool) -> DiffTool {
    match t {
        DiffTool::Auto => {
            if which("meld") && std::env::var_os("DISPLAY").is_some() {
                DiffTool::Meld
            } else if which("delta") && which("git") {
                DiffTool::Delta
            } else if which("git") {
                DiffTool::Git
            } else {
                DiffTool::Builtin
            }
        }
        other => other,
    }
}

pub fn view(tool: DiffTool, from: &Path, to: &Path) -> Result<()> {
    let tty = std::io::stdout().is_terminal();
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let color = if tty && !no_color {
        "--color=always"
    } else {
        "--color=never"
    };
    // Piped or NO_COLOR: plain text, whatever viewer is configured.
    let tool = match resolve(tool) {
        DiffTool::Meld | DiffTool::Delta if !tty || no_color => {
            if crate::util::which("git") {
                DiffTool::Git
            } else {
                DiffTool::Builtin
            }
        }
        t => t,
    };
    match tool {
        DiffTool::Meld => {
            Command::new("meld")
                .arg(from)
                .arg(to)
                .status()
                .context("running meld")?;
        }
        DiffTool::Delta => {
            let git = git_diff(from, to, "--color=never")?;
            let mut child = Command::new("delta")
                .arg("--side-by-side")
                .stdin(Stdio::piped())
                .spawn()
                .context("running delta")?;
            if let Some(mut s) = child.stdin.take() {
                let _ = s.write_all(&git);
            }
            child.wait()?;
        }
        DiffTool::Git => {
            std::io::stdout().write_all(&git_diff(from, to, color)?)?;
        }
        DiffTool::Builtin | DiffTool::Auto => builtin(from, to)?,
    }
    Ok(())
}

/// `git diff --no-index` run in the common parent so the temp-dir prefixes
/// can be stripped: paths read like the project's own (`a/src/x.rs`).
fn git_diff(from: &Path, to: &Path, color: &str) -> Result<Vec<u8>> {
    let parent = from.parent().context("temp dir has no parent")?;
    let (fa, fb) = (
        from.file_name()
            .context("bad temp dir")?
            .to_string_lossy()
            .into_owned(),
        to.file_name()
            .context("bad temp dir")?
            .to_string_lossy()
            .into_owned(),
    );
    let out = Command::new("git")
        .args(["--no-pager", "diff", "--no-index", color])
        .arg(&fa)
        .arg(&fb)
        .current_dir(parent)
        .output()
        .context("running git diff")?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .replace(&format!("a/{fa}/"), "a/")
        .replace(&format!("b/{fb}/"), "b/")
        .replace(&format!("a/{fb}/"), "a/")
        .replace(&format!("b/{fa}/"), "b/")
        .into_bytes())
}

fn builtin(from: &Path, to: &Path) -> Result<()> {
    let mut files = Vec::new();
    collect(from, from, &mut files);
    collect(to, to, &mut files);
    files.sort();
    files.dedup();
    for rel in files {
        let (a, b) = (
            std::fs::read(from.join(&rel)).ok(),
            std::fs::read(to.join(&rel)).ok(),
        );
        let text = |x: &Option<Vec<u8>>| {
            x.as_ref()
                .map(|v| std::str::from_utf8(v).is_ok())
                .unwrap_or(true)
        };
        println!("=== {}", rel.display());
        if !text(&a) || !text(&b) {
            println!("  (binary)");
            continue;
        }
        let la: Vec<String> = a
            .map(|v| {
                String::from_utf8_lossy(&v)
                    .lines()
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let lb: Vec<String> = b
            .map(|v| {
                String::from_utf8_lossy(&v)
                    .lines()
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        for l in la.iter().filter(|l| !lb.contains(l)).take(50) {
            println!("- {l}");
        }
        for l in lb.iter().filter(|l| !la.contains(l)).take(50) {
            println!("+ {l}");
        }
    }
    Ok(())
}

fn collect(base: &Path, dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(base, &p, out);
        } else if let Ok(r) = p.strip_prefix(base) {
            out.push(r.to_path_buf());
        }
    }
}
