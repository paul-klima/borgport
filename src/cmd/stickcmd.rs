//! `stick clone`, `stick promote`, `eject`.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{evaluate, save_one, SaveOpts, Saved, State};
use crate::config::{Role, StickInfo};
use crate::fsutil;
use crate::meta::VersionKind;
use crate::stick::{self, Ctx};
use crate::util;

/// Paths never copied to a replica.
const SKIP: &[&str] = &["state/tmp", "state/lock", "state/borg-cache"];

pub fn clone(dir: String) -> Result<()> {
    let ctx = Ctx::open()?;
    if ctx.stick.info.role == Role::Replica {
        bail!("this is a replica — clone from the primary stick");
    }
    let target = fsutil::to_absolute(&dir)?;
    let dest: PathBuf = if stick::is_root(&target) {
        target.clone()
    } else {
        target.join(stick::DIR_NAME)
    };
    if dest.starts_with(&ctx.stick.root) || ctx.stick.root.starts_with(&dest) {
        bail!("the copy can't be inside the stick itself");
    }
    if stick::is_root(&dest) {
        let other = StickInfo::load(&dest).context("reading the existing copy")?;
        if other.set_id != ctx.stick.info.set_id {
            bail!(
                "{} holds a different borgport stick — refusing to overwrite it",
                dest.display()
            );
        }
        if other.generation > ctx.stick.info.generation {
            bail!("{} was promoted after this stick was replaced — this stick is outdated; clone in the other direction", dest.display());
        }
        if other.role == Role::Primary && other.generation == ctx.stick.info.generation {
            bail!("{} is this same primary stick", dest.display());
        }
        // Versions only the target has (e.g. saved on an old stick after a
        // promote) would be lost by the copy: list them and ask.
        let vault = ctx.vault()?;
        let mut only_there = Vec::new();
        for n in ctx.projects.projects.keys() {
            let here: std::collections::HashSet<String> = ctx
                .meta(n, &vault)?
                .versions()?
                .list
                .into_iter()
                .map(|v| v.archive)
                .collect();
            let there = crate::meta::Meta::open(
                &dest,
                n,
                &ctx.stick.info.meta_recipient,
                &vault.meta_identity,
            )
            .and_then(|m| m.versions());
            if let Ok(there) = there {
                for v in there
                    .list
                    .into_iter()
                    .filter(|v| !here.contains(&v.archive))
                {
                    only_there.push(format!(
                        "{n} #{} ({}, {})",
                        v.seq,
                        ctx.machines.label(&v.machine),
                        crate::output::age(v.time)
                    ));
                }
            }
        }
        if !only_there.is_empty() {
            println!(
                "{} has versions that this stick doesn't — the copy would delete them:",
                dest.display()
            );
            for v in &only_there {
                println!("  {v}");
            }
            println!("(to keep them, copy them out first — with the borgport on {}: borgport get <project> #N --to <dir>)", dest.display());
            if !util::stdin_is_tty() || !util::confirm("Overwrite them anyway?")? {
                bail!(crate::output::Exit::declined("nothing copied"));
            }
        }
    } else if dest.exists() && std::fs::read_dir(&dest)?.next().is_some() {
        bail!("{} exists and is not empty", dest.display());
    }
    let _lock = ctx.stick.lock()?;
    std::fs::create_dir_all(&dest)?;
    eprintln!(
        "copying {} → {} …",
        ctx.stick.root.display(),
        dest.display()
    );
    if util::which("rsync") {
        let mut cmd = Command::new("rsync");
        cmd.args(["-a", "--delete"]);
        for s in SKIP {
            cmd.arg(format!("--exclude=/{s}"));
        }
        if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
            cmd.arg("--info=progress2");
        }
        cmd.arg(format!("{}/", ctx.stick.root.display()))
            .arg(format!("{}/", dest.display()));
        let st = cmd.status().context("running rsync")?;
        if !st.success() {
            bail!("rsync failed — the copy is incomplete; run `stick clone` again");
        }
    } else {
        mirror(&ctx.stick.root, &dest, Path::new(""))?;
    }
    let mut info = ctx.stick.info.clone();
    info.role = Role::Replica;
    info.cloned_from = Some(ctx.stick.root.display().to_string());
    info.last_clone = Some(util::now());
    info.fs_uuid = None;
    info.save(&dest)?;
    let mut me = ctx.stick.info.clone();
    me.last_clone = Some(util::now());
    me.save(&ctx.stick.root)?;
    println!(
        "copy ready at {} (read-only replica; update it with the same command)",
        dest.display()
    );
    println!("if this stick is ever lost: run the borgport on the copy → `borgport stick promote`");
    Ok(())
}

/// Copy `src` into `dst` (no rsync available): new/changed files are copied,
/// extra files removed.
fn mirror(src: &Path, dst: &Path, rel: &Path) -> Result<()> {
    if SKIP.iter().any(|s| rel == Path::new(s)) {
        return Ok(());
    }
    let (s, d) = (src.join(rel), dst.join(rel));
    std::fs::create_dir_all(&d)?;
    let mut seen = std::collections::HashSet::new();
    for e in std::fs::read_dir(&s)? {
        let e = e?;
        let name = e.file_name();
        seen.insert(name.clone());
        let r = rel.join(&name);
        let md = e.metadata()?;
        if md.is_dir() {
            mirror(src, dst, &r)?;
        } else if md.is_file() {
            let to = dst.join(&r);
            let same = to
                .metadata()
                .is_ok_and(|m| m.len() == md.len() && m.modified().ok() == md.modified().ok());
            if !same {
                std::fs::copy(e.path(), &to)?;
                if let Ok(t) = md.modified() {
                    let _ = std::fs::File::open(&to).and_then(|f| f.set_modified(t));
                }
            }
        }
    }
    for e in std::fs::read_dir(&d)? {
        let e = e?;
        if !seen.contains(&e.file_name())
            && !SKIP.iter().any(|s| rel.join(e.file_name()) == Path::new(s))
        {
            fsutil::remove_entry(&e.path())?;
        }
    }
    Ok(())
}

pub fn promote() -> Result<()> {
    let ctx = Ctx::open()?;
    if ctx.stick.info.role == Role::Primary {
        bail!("this stick is already the primary");
    }
    println!(
        "This makes {} the primary stick. The old stick must then never be used for saving again\n\
         (two writable copies would corrupt the encryption) — wipe it, or later re-clone onto it.",
        ctx.stick.root.display()
    );
    if !util::confirm("Promote this copy?")? {
        bail!(crate::output::Exit::declined("nothing changed"));
    }
    let vault = ctx.vault()?;
    for n in ctx.projects.projects.keys() {
        eprintln!("checking `{n}` …");
        super::open_borg(&ctx, &vault, n)?
            .check(false)
            .with_context(|| format!("`{n}` failed the check — not promoting"))?;
    }
    let mut info = ctx.stick.info.clone();
    info.role = Role::Primary;
    info.generation += 1;
    info.save(&ctx.stick.root)?;
    // From now on this PC refuses to save to the old stick.
    stick::remember_generation(&info);
    println!(
        "promoted — this is now the primary stick (generation {})",
        info.generation
    );
    Ok(())
}

pub fn eject() -> Result<()> {
    let ctx = Ctx::open()?;
    let mut left_unsaved = 0;
    let root = ctx.stick.root.clone();
    // 1. Offer to save what changed here.
    // Only when unlocked: the version info is encrypted, and asking for the
    // password just to eject would be odd.
    if ctx.stick.info.role == Role::Primary {
        let vault = ctx.vault_if_unlocked();
        if vault.is_none() {
            println!("(locked — not checking for unsaved changes; run `borgport` before eject to see them)");
        }
        if let Some(vault) = vault {
            let mut todo = Vec::new();
            for n in ctx.projects.projects.keys() {
                if ctx.path_here(n).is_none() {
                    continue;
                }
                let meta = ctx.meta(n, &vault)?;
                if let Ok(v) = evaluate(&ctx, &meta, n, false) {
                    if matches!(
                        v.state,
                        State::ChangedHere | State::Diverged | State::NeverSaved
                    ) {
                        todo.push((n.clone(), v.changes.len()));
                    }
                }
            }
            if !todo.is_empty() {
                let lock = ctx.stick.lock()?;
                for (n, c) in todo {
                    let ask = format!("`{n}` has unsaved changes ({c}) — save now?");
                    if util::stdin_is_tty() && util::confirm_default_yes(&ask)? {
                        let r = save_one(
                            &ctx,
                            &vault,
                            &lock,
                            &n,
                            &SaveOpts {
                                message: Some("saved at eject"),
                                force: false,
                                dry_run: false,
                                verbose: false,
                                kind: VersionKind::Save,
                                source: None,
                            },
                        )?;
                        if let Saved::New { version, .. } = r {
                            println!("  saved `{n}` as #{}", version.seq);
                        }
                    } else {
                        println!("  `{n}`: left unsaved");
                        left_unsaved += 1;
                    }
                }
            }
        }
    }
    // 2. Lock and flush.
    crate::agent::stop(&ctx.stick.info.set_id);
    rustix::fs::sync();
    drop(ctx);
    let mount = findmnt(&root, "TARGET").context("can't tell where the stick is mounted")?;
    let source = findmnt(&root, "SOURCE").unwrap_or_default();
    if std::env::var_os("BORGPORT_TEST_NO_UNMOUNT").is_some() {
        println!("locked and flushed (unmount skipped)");
        return eject_result(left_unsaved);
    }
    if mount == "/" {
        println!(
            "locked and flushed ({} is not on a removable medium — nothing to unmount)",
            root.display()
        );
        return eject_result(left_unsaved);
    }
    if let Ok(cwd) = std::env::current_dir() {
        if cwd.starts_with(&mount) {
            bail!("locked and flushed — but your shell is inside the stick ({}). `cd ~`, then run eject again.", cwd.display());
        }
    }
    let parent = lsblk_parent(&source);
    let crypt_parent = if is_crypt(&source) {
        parent.clone()
    } else {
        None
    };
    let disk = crypt_parent
        .as_deref()
        .or(parent.as_deref())
        .and_then(lsblk_parent)
        .or(parent.clone());
    let mut steps = vec![format!("udisksctl unmount -b {source}")];
    if let Some(p) = &crypt_parent {
        steps.push(format!("udisksctl lock -b /dev/{p}"));
    }
    if let Some(d) = &disk {
        steps.push(format!("udisksctl power-off -b /dev/{d}"));
    }
    if !util::which("udisksctl") || source.is_empty() {
        println!("locked and flushed. To remove the stick safely, run:");
        for s in steps {
            println!("  {s}");
        }
        return eject_result(left_unsaved);
    }
    println!("locked and flushed — unmounting {mount} …");
    // Replace this process (whose binary lives on the stick) by a host shell,
    // otherwise the stick would be busy.
    let busy = if util::which("fuser") {
        format!(
            "echo 'still in use by:'; fuser -vm '{}' 2>&1 | tail -n +2;",
            mount.replace('\'', "")
        )
    } else if util::which("lsof") {
        format!("echo 'still in use by:'; lsof +f -- '{}' 2>/dev/null | awk 'NR>1{{print \"  \" $1 \" (pid \" $2 \")\"}}' | sort -u;", mount.replace('\'', ""))
    } else {
        String::new()
    };
    let script = eject_script(&steps, &busy);
    use std::os::unix::process::CommandExt;
    let err = Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir("/")
        .exec();
    bail!("could not run /bin/sh: {err}")
}

/// Exit 2 when projects were left with unsaved changes (for scripts).
fn eject_result(left_unsaved: usize) -> Result<()> {
    if left_unsaved > 0 {
        bail!(crate::output::Exit::warnings(format!(
            "{left_unsaved} project(s) left with unsaved changes"
        )));
    }
    Ok(())
}

fn findmnt(path: &Path, col: &str) -> Option<String> {
    let o = Command::new("findmnt")
        .args(["-no", col, "--target"])
        .arg(path)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn lsblk_parent(dev: &str) -> Option<String> {
    let dev = if dev.starts_with("/dev/") {
        dev.to_string()
    } else {
        format!("/dev/{dev}")
    };
    let o = Command::new("lsblk")
        .args(["-no", "PKNAME", &dev])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    (!s.is_empty()).then_some(s)
}

fn is_crypt(dev: &str) -> bool {
    Command::new("lsblk")
        .args(["-no", "TYPE", dev])
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                == "crypt"
        })
        .unwrap_or(false)
}

/// Shell script run after borgport has exec'd away (its binary lives on the
/// stick): unmount (retrying — udisks says "target is busy" for a moment
/// after other processes exit), then lock and power off.
fn eject_script(steps: &[String], busy: &str) -> String {
    let unmount = &steps[0];
    let rest: String = steps[1..].iter().map(|s| format!("{s} && ")).collect();
    format!(
        "i=0; until out=$({unmount} 2>&1); do i=$((i+1)); \
         if [ $i -ge 4 ]; then echo \"$out\" >&2; {busy} \
         echo 'could not unmount — close the programs above (shells/editors inside the stick, file managers) and run eject again'; exit 1; fi; \
         sleep 1; done; echo \"$out\"; {rest}echo 'safe to unplug the stick'"
    )
}

#[cfg(test)]
mod tests {
    use super::eject_script;
    use std::process::Command;

    fn run(steps: &[&str]) -> (bool, String) {
        let steps: Vec<String> = steps.iter().map(|s| s.to_string()).collect();
        let o = Command::new("/bin/sh")
            .arg("-c")
            .arg(eject_script(&steps, "echo BUSY-LIST;"))
            .output()
            .unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr),
        )
    }

    #[test]
    fn eject_retries_a_busy_unmount() {
        let t = tempfile::tempdir().unwrap();
        let n = t.path().join("n");
        // fails twice ("busy"), then succeeds
        let flaky = format!(
            "sh -c 'c=$(cat {0} 2>/dev/null || echo 0); echo $((c+1)) > {0}; [ $c -ge 2 ] || {{ echo busy; exit 1; }}; echo Unmounted'",
            n.display()
        );
        let (ok, out) = run(&[&flaky, "echo locked"]);
        assert!(ok, "{out}");
        assert!(
            out.contains("Unmounted") && out.contains("locked") && out.contains("safe to unplug"),
            "{out}"
        );
        let (ok, out) = run(&["sh -c 'echo target is busy; exit 1'", "echo never"]);
        assert!(!ok);
        assert!(
            out.contains("target is busy") && out.contains("BUSY-LIST") && !out.contains("never"),
            "{out}"
        );
    }
}
