//! Maintenance: cleanup, drop, space, check, validate, doctor.

use anyhow::{bail, Result};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

use super::{describe, open_borg, resolve};
use crate::meta::{Meta, Version, Versions};
use crate::output::{self, Exit};
use crate::stick::{self, confirm_destructive, Ctx};
use crate::util;
use crate::vault::Vault;

/// Versions that must survive: every machine's base and undo targets.
fn protected(meta: &Meta) -> Result<BTreeSet<u32>> {
    let mut p = BTreeSet::new();
    for m in meta.workspace_machines() {
        if let Some(ws) = meta.workspace(&m)? {
            p.extend(ws.base);
            if let Some(u) = ws.undo {
                p.extend(u.base_before);
                p.extend(u.safety);
            }
        }
        if let Some(j) = meta.journal(&m)? {
            p.insert(j.target);
            p.extend(j.base_before);
            p.extend(j.safety);
        }
    }
    Ok(p)
}

fn remove_versions(meta: &Meta, vs: &mut Versions, seqs: &[u32]) -> Result<()> {
    vs.list.retain(|v| !seqs.contains(&v.seq));
    meta.save_versions(vs)?;
    for s in seqs {
        meta.remove_index(*s);
    }
    Ok(())
}

pub fn cleanup(project: Option<String>, dry_run: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let names: Vec<String> = match &project {
        Some(p) => {
            ctx.projects.get(p)?;
            vec![p.clone()]
        }
        None => ctx.projects.projects.keys().cloned().collect(),
    };
    let vault = ctx.vault()?;
    let now = util::now();
    let mut plan: Vec<(String, Vec<Version>)> = Vec::new();
    for n in &names {
        let meta = ctx.meta(n, &vault)?;
        let vs = meta.versions()?;
        let keep = ctx.projects.get(n)?.keep(&ctx.cfg);
        let del = crate::retention::to_delete(&vs.list, keep, &protected(&meta)?, now);
        if !del.is_empty() {
            plan.push((
                n.clone(),
                vs.list
                    .iter()
                    .filter(|v| del.contains(&v.seq))
                    .cloned()
                    .collect(),
            ));
        }
    }
    if plan.is_empty() {
        println!("nothing to clean up — every version is within the retention policy");
        return Ok(());
    }
    let total: usize = plan.iter().map(|(_, v)| v.len()).sum();
    println!("cleanup would delete {total} version(s):");
    for (n, vs) in &plan {
        println!("  {n}:");
        for v in vs.iter().take(15) {
            println!("    {}", describe(v, &ctx.machines));
        }
        if vs.len() > 15 {
            println!("    … and {} more", vs.len() - 15);
        }
    }
    println!("(kept anyway: each PC's newest version, every PC's current version, recent safety versions)");
    if dry_run {
        println!("(dry run — nothing deleted)");
        return Ok(());
    }
    let token = project.clone().unwrap_or_else(|| "cleanup".into());
    let (vault, _) = confirm_destructive(&ctx, "Deleted versions cannot be brought back.", &token)?;
    let _lock = ctx.stick.lock()?;
    // Another command may have run while we waited for the confirmation:
    // re-check under the lock that nothing listed became protected.
    for (n, del) in &plan {
        let meta = ctx.meta(n, &vault)?;
        let prot = protected(&meta)?;
        if let Some(v) = del.iter().find(|v| prot.contains(&v.seq)) {
            bail!(
                "`{n}` #{} is in use now (a PC's folder is based on it) — nothing deleted; run cleanup again",
                v.seq
            );
        }
    }
    let before = crate::fsutil::free_bytes(&ctx.stick.root).unwrap_or(0);
    for (n, del) in &plan {
        let meta = ctx.meta(n, &vault)?;
        let mut vs = meta.versions()?;
        let borg = open_borg(&ctx, &vault, n)?;
        let names: Vec<String> = del.iter().map(|v| v.archive.clone()).collect();
        borg.delete(&names)?;
        remove_versions(
            &meta,
            &mut vs,
            &del.iter().map(|v| v.seq).collect::<Vec<_>>(),
        )?;
        eprintln!("compacting `{n}` …");
        borg.compact()?;
    }
    let after = crate::fsutil::free_bytes(&ctx.stick.root).unwrap_or(0);
    println!(
        "deleted {total} version(s), freed {}",
        output::bytes(after.saturating_sub(before))
    );
    Ok(())
}

pub fn drop(project: String, version: String) -> Result<()> {
    let ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    ctx.projects.get(&project)?;
    let vault = ctx.vault()?;
    let meta = ctx.meta(&project, &vault)?;
    let vs = meta.versions()?;
    let v = resolve(&vs, &ctx.machines, Some(&version))?.clone();
    if protected(&meta)?.contains(&v.seq) {
        bail!(
            "#{} is what a PC's folder is currently based on (or needed for undo) — get another version there first",
            v.seq
        );
    }
    let only_copy = match v.kind {
        crate::meta::VersionKind::Parked => {
            "\n  It holds local changes that were set aside by `get --save-first` — maybe their only copy."
        }
        crate::meta::VersionKind::Safety => {
            "\n  It holds a folder's state from before a get — maybe the only copy of that work."
        }
        _ => "",
    };
    let (vault, _) = confirm_destructive(
        &ctx,
        &format!(
            "Delete {} of `{project}` for good?{only_copy}",
            describe(&v, &ctx.machines)
        ),
        &project,
    )?;
    let _lock = ctx.stick.lock()?;
    if protected(&meta)?.contains(&v.seq) {
        bail!(
            "#{} came into use meanwhile (a PC's folder is based on it) — nothing deleted",
            v.seq
        );
    }
    let borg = open_borg(&ctx, &vault, &project)?;
    borg.delete(std::slice::from_ref(&v.archive))?;
    let mut vs = meta.versions()?;
    remove_versions(&meta, &mut vs, &[v.seq])?;
    borg.compact()?;
    println!("deleted #{} of `{project}`", v.seq);
    Ok(())
}

pub fn space(json_out: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    let vault = ctx.vault()?;
    let root = &ctx.stick.root;
    let (free, total) = (
        crate::fsutil::free_bytes(root).unwrap_or(0),
        crate::fsutil::total_bytes(root).unwrap_or(0),
    );
    let mut rows = Vec::new();
    for n in ctx.projects.projects.keys() {
        let on_disk = crate::fsutil::dir_size(&ctx.stick.repo(n));
        let vs = ctx.meta(n, &vault)?.versions()?;
        let latest = vs.latest().map(|l| l.bytes).unwrap_or(0);
        rows.push((n.clone(), on_disk, vs.list.len(), latest));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    if json_out {
        output::json(&json!({
            "free": free, "total": total,
            "projects": rows.iter().map(|(n, d, c, l)| json!({"name": n, "stick_bytes": d, "versions": c, "latest_bytes": l})).collect::<Vec<_>>(),
        }));
        return Ok(());
    }
    println!(
        "stick: {} free of {}",
        output::bytes(free),
        output::bytes(total)
    );
    println!(
        "  {:<20} {:>10} {:>9} {:>12}",
        "PROJECT", "ON STICK", "VERSIONS", "LATEST SIZE"
    );
    for (n, d, c, l) in &rows {
        println!(
            "  {n:<20} {:>10} {c:>9} {:>12}",
            output::bytes(*d),
            output::bytes(*l)
        );
    }
    println!("(versions share unchanged data, so ON STICK is usually far below versions × size)");
    if total > 0 && free * 5 < total {
        println!("⚠ less than 20% free — `borgport cleanup --dry-run` shows what could go");
    }
    Ok(())
}

pub fn check(project: Option<String>, full: bool) -> Result<()> {
    let ctx = Ctx::open()?;
    let vault = ctx.vault()?;
    let names: Vec<String> = match project {
        Some(p) => vec![ctx.resolve_project(Some(p))?],
        None => ctx.projects.projects.keys().cloned().collect(),
    };
    let mut problems = 0;
    for n in &names {
        eprintln!(
            "checking `{n}`{} …",
            if full { " (reading all data)" } else { "" }
        );
        let borg = open_borg(&ctx, &vault, n)?;
        match borg.check(full) {
            Ok(_) => {}
            Err(e) => {
                problems += 1;
                println!("  `{n}`: repository problem: {e:#}");
                continue;
            }
        }
        let meta = ctx.meta(n, &vault)?;
        let vs = meta.versions()?;
        let archives: BTreeSet<String> = borg
            .archives_with_comments()?
            .into_iter()
            .map(|(a, _)| a)
            .collect();
        for v in &vs.list {
            if !archives.contains(&v.archive) {
                problems += 1;
                println!(
                    "  `{n}`: version #{} has no archive in the repository",
                    v.seq
                );
            }
            if meta.index(v.seq).is_err() {
                problems += 1;
                println!("  `{n}`: version #{} has no file index", v.seq);
            }
        }
        let known: BTreeSet<&String> = vs.list.iter().map(|v| &v.archive).collect();
        let orphans = archives.iter().filter(|a| !known.contains(a)).count();
        if orphans > 0 {
            problems += 1;
            println!("  `{n}`: {orphans} archive(s) are not in the version list (meta data lost, or an interrupted save)");
        }
        println!("  `{n}`: {} version(s) ok", vs.list.len());
    }
    if problems > 0 {
        bail!("{problems} problem(s) found — `borgport validate --repair` can rebuild missing meta data");
    }
    println!("all good");
    Ok(())
}

pub fn validate(repair: bool) -> Result<()> {
    // Loading the context already parses every config file strictly.
    let ctx = Ctx::open()?;
    println!("config files: ok");
    let vault = ctx.vault()?;
    let mut problems = 0;
    let mut note = |msg: String| {
        problems += 1;
        println!("  problem: {msg}");
    };
    for (n, p) in &ctx.projects.projects {
        if !vault.projects.contains_key(n) {
            note(format!("project `{n}` has no key in the vault"));
            continue;
        }
        if !ctx.stick.repo(n).is_dir() {
            note(format!("project `{n}` has no repository"));
            continue;
        }
        for id in p.paths.keys() {
            if !ctx.machines.machines.contains_key(id) {
                note(format!(
                    "project `{n}` has a folder for an unknown PC id {id}"
                ));
            }
        }
        if repair {
            repair_meta(&ctx, &vault, n)?;
        }
    }
    for n in ctx.projects.projects.keys() {
        if !ctx.stick.repo(n).is_dir() || !vault.projects.contains_key(n) {
            continue;
        }
        let meta = ctx.meta(n, &vault)?;
        let vs = meta.versions()?;
        for v in &vs.list {
            if meta.index(v.seq).is_err() {
                note(format!(
                    "`{n}`: the file index of #{} is missing — `--repair` rebuilds it",
                    v.seq
                ));
            }
        }
        // Every PC's position, undo record and journal must point at
        // versions that exist (a deleted one leaves that PC stuck).
        for m in meta.workspace_machines() {
            let who = ctx.machines.label(&m);
            let mut ws = meta.workspace(&m)?.unwrap_or_default();
            let mut dirty = false;
            if let Some(b) = ws.base.filter(|b| vs.get(*b).is_none()) {
                if !repair {
                    note(format!("`{n}`: PC `{who}` is based on #{b}, which no longer exists — `--repair` resets it (its next get asks before overwriting)"));
                }
                ws.base = None;
                dirty = true;
            }
            if let Some(u) = &ws.undo {
                let refs = [u.base_before, u.safety, Some(u.target), u.redo_base];
                if refs.iter().flatten().any(|s| vs.get(*s).is_none()) {
                    if !repair {
                        note(format!("`{n}`: PC `{who}`'s undo record points to a deleted version — `--repair` drops it"));
                    }
                    ws.undo = None;
                    dirty = true;
                }
            }
            if repair && dirty {
                let _lock = ctx.stick.lock()?;
                meta.save_workspace(&m, &ws)?;
                println!("  `{n}`: fixed the record of PC `{who}`");
            }
            if let Some(j) = meta.journal(&m)? {
                if vs.get(j.target).is_none() {
                    if repair {
                        let _lock = ctx.stick.lock()?;
                        meta.clear_journal(&m);
                        println!(
                            "  `{n}`: dropped PC `{who}`'s interrupted get of the deleted #{}",
                            j.target
                        );
                    } else {
                        note(format!("`{n}`: PC `{who}` has an interrupted get of the deleted #{} — `--repair` drops it", j.target));
                    }
                }
            }
        }
        let known: BTreeSet<String> = vs.list.into_iter().map(|v| v.archive).collect();
        let orphans: Vec<String> = open_borg(&ctx, &vault, n)?
            .archives_with_comments()?
            .into_iter()
            .map(|(a, _)| a)
            .filter(|a| !known.contains(a))
            .collect();
        if !orphans.is_empty() {
            note(format!(
                "`{n}`: {} archive(s) not in the version list (left by an interrupted save?): {} — `--repair` imports them",
                orphans.len(),
                orphans.join(", ")
            ));
        }
    }
    for k in vault.projects.keys() {
        if !ctx.projects.projects.contains_key(k) {
            note(format!(
                "the vault has a key for `{k}`, which is not a project"
            ));
        }
    }
    if let Ok(rd) = std::fs::read_dir(ctx.stick.root.join("repos")) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if !ctx.projects.projects.contains_key(&n) {
                note(format!("repos/{n} doesn't belong to any project"));
            }
        }
    }
    if problems > 0 {
        bail!(Exit::warnings(format!("{problems} problem(s)")));
    }
    println!("everything consistent");
    Ok(())
}

/// Rebuild the version log / indexes of `name` from the archive comments.
fn repair_meta(ctx: &Ctx, vault: &Vault, name: &str) -> Result<()> {
    let _lock = ctx.stick.lock()?;
    let meta = ctx.meta(name, vault)?;
    let mut vs = meta.versions().unwrap_or_default();
    let borg = open_borg(ctx, vault, name)?;
    let mut fixed = 0;
    for (archive, comment) in borg.archives_with_comments()? {
        if vs.list.iter().any(|v| v.archive == archive) {
            continue;
        }
        match serde_json::from_str::<Version>(&comment) {
            Ok(mut v) => {
                v.archive = archive.clone();
                if vs.get(v.seq).is_some() {
                    // Its number was reused meanwhile. Import it under a new
                    // number as parked, so it never poses as "latest".
                    v.seq = vs.next_seq();
                    v.kind = crate::meta::VersionKind::Parked;
                    v.parent = None;
                    println!(
                        "  `{name}`: imported {archive} as #{} (parked — its number was taken)",
                        v.seq
                    );
                } else {
                    println!("  `{name}`: imported {archive} as #{}", v.seq);
                }
                vs.list.push(v);
                fixed += 1;
            }
            Err(_) => println!("  `{name}`: archive {archive} has no borgport data — left alone"),
        }
    }
    vs.list.sort_by_key(|v| v.seq);
    if fixed > 0 {
        meta.save_versions(&vs)?;
    }
    for v in &vs.list {
        if meta.index(v.seq).is_err() {
            let mut idx = crate::scan::Index::default();
            for it in borg.items(&v.archive)? {
                let kind = match it.kind {
                    'd' => crate::scan::Kind::Dir,
                    'l' => crate::scan::Kind::Symlink(it.link.into_bytes()),
                    '-' => crate::scan::Kind::File,
                    _ => continue, // FIFOs etc. aren't tracked
                };
                idx.entries.insert(
                    it.path.into_bytes(),
                    crate::scan::Entry {
                        kind,
                        size: if it.kind == '-' { it.size } else { 0 },
                        mtime: 0,
                        mode: it.mode,
                        hash: None,
                        ino: 0,
                        ctime: 0,
                    },
                );
            }
            meta.save_index(v.seq, &idx)?;
            fixed += 1;
        }
    }
    if fixed > 0 {
        println!("  `{name}`: repaired {fixed} item(s) (rebuilt indexes have no content hashes — the next save/get refreshes them)");
    }
    Ok(())
}

pub fn doctor() -> Result<()> {
    use crate::style::{green, yellow};
    let ok = green("✓");
    let warn = yellow("⚠");
    // Open the stick first: that puts its bin/ on PATH, so we report the
    // same tools the commands will use.
    let ctx = stick::Ctx::open();
    println!("borgport {}", env!("CARGO_PKG_VERSION"));
    println!("hostname: {}", util::hostname());
    let from = |t: &str| match (util::which_path(t), &ctx) {
        (Some(p), Ok(c)) if p.starts_with(&c.stick.root) => " (from the stick)".to_string(),
        (Some(p), _) => format!(" ({})", p.display()),
        _ => String::new(),
    };
    let tool = |t: &str, why: &str| match util::tool_version(t) {
        Some(v) => println!("  {ok} {t}: {v}{}", from(t)),
        None => println!("  · {t}: not found — {why}"),
    };
    println!("tools:");
    match util::tool_version("borg") {
        Some(v) => {
            let ver: Vec<u32> = v
                .split_whitespace()
                .nth(1)
                .unwrap_or("")
                .split('.')
                .filter_map(|x| x.parse().ok())
                .collect();
            if ver.as_slice() < [1, 4].as_slice() {
                println!("  {warn} borg: {v}{} — borgport is tested with borg 1.4; put the bundled borg into the stick's bin/", from("borg"));
            } else {
                println!("  {ok} borg: {v}{}", from("borg"));
            }
        }
        None => println!(
            "  {} borg: not found — REQUIRED (put it into the stick's bin/)",
            crate::style::red("✗")
        ),
    }
    tool("git", "used for unpushed-commit warnings and content diffs");
    tool("delta", "nicer content diffs");
    tool(
        "udisksctl",
        "needed for `eject` to unmount and close the stick",
    );
    if crate::borg::fuse_supported() {
        println!("  {ok} FUSE: borg can mount (`browse` mounts versions)");
    } else if Path::new("/dev/fuse").exists() {
        println!("  · FUSE: this borg has no FUSE support (`browse` makes a temporary copy instead;\n      the bundled borg or a distro borg with python3-llfuse/pyfuse3 can mount)");
    } else {
        println!("  · FUSE: /dev/fuse missing (`browse` makes a temporary copy instead)");
    }
    println!("temporary space (plaintext only ever goes to RAM or the stick):");
    match crate::tmp::runtime_dir() {
        Ok(d) => println!(
            "  {ok} RAM: {} free in {}",
            output::bytes(crate::fsutil::free_bytes(&d).unwrap_or(0)),
            d.display()
        ),
        Err(e) => println!("  ⚠ RAM runtime dir unusable: {e:#}"),
    }
    if let Ok(swaps) = std::fs::read_to_string("/proc/swaps") {
        for line in swaps.lines().skip(1) {
            let dev = line.split_whitespace().next().unwrap_or("");
            let safe = dev.starts_with("/dev/dm-")
                || dev.starts_with("/dev/mapper/")
                || dev.contains("zram");
            if safe {
                println!("  {ok} swap {dev}: encrypted/compressed");
            } else {
                println!("  {warn} swap {dev} looks unencrypted — RAM contents (incl. temp files) could land on disk");
            }
        }
    }
    println!("terminal:");
    terminal_info();
    match ctx {
        Ok(ctx) => {
            println!(
                "stick: {} ({:?}, PC `{}`)",
                ctx.stick.root.display(),
                ctx.stick.info.role,
                ctx.label()
            );
            let opts = std::process::Command::new("findmnt")
                .args(["-no", "OPTIONS,FSTYPE", "--target"])
                .arg(&ctx.stick.root)
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            if opts.contains("noexec") {
                println!("  ⚠ mounted noexec — run borgport via: bash -c 'cp {}/borgport /tmp/ && /tmp/borgport'", ctx.stick.root.display());
            }
            if let Some(vault) = ctx.vault_if_unlocked() {
                let mut newest = 0;
                for n in ctx.projects.projects.keys() {
                    if let Ok(vs) = ctx.meta(n, &vault).and_then(|m| m.versions()) {
                        newest = newest.max(vs.list.iter().map(|v| v.time).max().unwrap_or(0));
                    }
                }
                if newest > util::now() + 300 {
                    println!(
                        "  ⚠ this PC's clock is behind: a version is dated {}",
                        output::datetime(newest)
                    );
                }
            }
        }
        Err(e) => println!("stick: {e:#}"),
    }
    Ok(())
}

/// What doctor knows about the terminal (colours, progress, prompt).
fn terminal_info() {
    use std::io::IsTerminal;
    let term = std::env::var("TERM").unwrap_or_default();
    let prog = std::env::var("TERM_PROGRAM").unwrap_or_default();
    let name = if std::env::var_os("KITTY_WINDOW_ID").is_some() || term == "xterm-kitty" {
        "kitty".to_string()
    } else if std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some() || term == "xterm-ghostty" {
        "ghostty".to_string()
    } else if !prog.is_empty() {
        prog
    } else if term.is_empty() {
        "unknown".into()
    } else {
        term.clone()
    };
    let colour = if std::env::var_os("NO_COLOR").is_some() {
        "off (NO_COLOR)"
    } else if term == "dumb" {
        "off (TERM=dumb)"
    } else if std::io::stdout().is_terminal() {
        "on"
    } else {
        "off (not a terminal)"
    };
    println!("  · {name} (TERM={term}) · colours {colour} · progress lines on stderr when it is a terminal");
    let shell = std::env::var("SHELL").unwrap_or_default();
    let activated = std::env::var_os("BORGPORT_ACTIVE").is_some();
    println!(
        "  · shell {} · {}",
        if shell.is_empty() { "unknown" } else { &shell },
        if activated {
            "activate.sh loaded (completion + prompt)"
        } else {
            "activate.sh not loaded — `borgport shell install` (once per PC) or `source <stick>/borgport/activate.sh`"
        }
    );
    let utf8 = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .is_some_and(|v| v.to_uppercase().contains("UTF-8") || v.to_uppercase().contains("UTF8"));
    if !utf8 {
        println!(
            "  {} locale is not UTF-8 — symbols like ✓ → · may show as garbage",
            crate::style::yellow("⚠")
        );
    }
}
