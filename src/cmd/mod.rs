//! Command implementations and the logic they share: evaluating a project's
//! state on this machine, resolving version specs, and saving a version.

pub mod get;
pub mod inspect;
pub mod maint;
pub mod project;
pub mod session;
pub mod setup;
pub mod shellcmd;
pub mod stickcmd;

use anyhow::{bail, Context, Result};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::borg::{Borg, Outcome};
use crate::config::Machines;
use crate::fsutil::StickLock;
use crate::meta::{self, Meta, Version, VersionKind, Versions, Workspace};
use crate::output::{self, Exit};
use crate::plan;
use crate::scan::{self, Excludes, Index, RelPath};
use crate::stick::Ctx;
use crate::util;
use crate::vault::Vault;

// --- project state on this machine -------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    UpToDate,
    ChangedHere,
    NewerOnStick,
    Diverged,
    NotHere,
    FolderMissing,
    Incomplete,
    Unknown,
    NeverSaved,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            State::UpToDate => "up to date",
            State::ChangedHere => "changed here",
            State::NewerOnStick => "newer on stick",
            State::Diverged => "diverged",
            State::NotHere => "not on this PC",
            State::FolderMissing => "folder missing",
            State::Incomplete => "get interrupted",
            State::Unknown => "unknown",
            State::NeverSaved => "never saved",
        }
    }
    /// The label, coloured by urgency.
    pub fn styled(self, text: &str) -> String {
        use crate::style;
        match self {
            State::UpToDate => style::green(text),
            State::ChangedHere | State::NewerOnStick | State::NeverSaved => style::yellow(text),
            State::Diverged | State::FolderMissing | State::Incomplete | State::Unknown => {
                style::red(text)
            }
            State::NotHere => style::dim(text),
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            State::UpToDate => "up_to_date",
            State::ChangedHere => "changed_here",
            State::NewerOnStick => "newer_on_stick",
            State::Diverged => "diverged",
            State::NotHere => "not_here",
            State::FolderMissing => "folder_missing",
            State::Incomplete => "incomplete",
            State::Unknown => "unknown",
            State::NeverSaved => "never_saved",
        }
    }
    pub fn hint(self, p: &str) -> String {
        match self {
            State::UpToDate => String::new(),
            State::ChangedHere | State::NeverSaved => format!("borgport save {p}"),
            State::NewerOnStick => format!("borgport get {p}"),
            State::Diverged => format!("borgport diff {p}  (then get --save-first / --overwrite)"),
            State::NotHere => format!("borgport get {p}"),
            State::FolderMissing => format!("borgport project move {p} <new folder>"),
            State::Incomplete => format!("borgport get {p} --resume"),
            State::Unknown => format!("borgport diff {p}  (then save or get --overwrite)"),
        }
    }
}

pub struct View {
    pub name: String,
    pub path: Option<PathBuf>,
    pub state: State,
    pub base: Option<Version>,
    pub latest: Option<Version>,
    pub changes: Vec<RelPath>,
    pub ref_change: bool,
    pub disk: Option<Index>,
    pub warnings: Vec<String>,
    pub versions: Versions,
}

/// Work out where `name` stands on this machine.
pub fn evaluate(ctx: &Ctx, meta: &Meta, name: &str, verify: bool) -> Result<View> {
    let versions = meta.versions()?;
    let latest = versions.latest().cloned();
    let path = ctx.path_here(name);
    let mut v = View {
        name: name.into(),
        path: path.clone(),
        state: State::NotHere,
        base: None,
        latest,
        changes: Vec::new(),
        ref_change: false,
        disk: None,
        warnings: Vec::new(),
        versions,
    };
    if let Some(j) = meta.journal(&ctx.machine)? {
        v.state = State::Incomplete;
        v.base = j.base_before.and_then(|b| v.versions.get(b).cloned());
        return Ok(v);
    }
    let Some(path) = path else { return Ok(v) };
    if !path.is_dir() {
        v.state = State::FolderMissing;
        return Ok(v);
    }
    let ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    let cache = meta.workspace_index(&ctx.machine)?;
    let ex = excludes_for(ctx, name)?;
    let s = scan::scan(&path, &ex, cache.as_ref(), verify)?;
    v.warnings = s.warnings;
    let disk = s.index;
    v.base = ws.base.and_then(|b| v.versions.get(b).cloned());
    match &v.base {
        None => {
            v.state = if disk.entries.is_empty() {
                State::NotHere
            } else if v.versions.list.is_empty() {
                State::NeverSaved
            } else {
                State::Unknown
            };
        }
        Some(b) => {
            let bidx = meta.index(b.seq)?.without_excluded(&ex);
            let (changes, refs) = plan::local_changes(&bidx, &disk);
            let local = !changes.is_empty() || refs;
            // newer: latest isn't already part of this folder's line.
            // forked: latest doesn't build on this folder's version either
            // (saved from an older one, or this folder sits on a safety /
            // parked version) — getting it would undo saved work.
            let newer = v
                .latest
                .as_ref()
                .is_some_and(|l| !v.versions.descends_from(b.seq, l.seq));
            let forked = newer
                && v.latest
                    .as_ref()
                    .is_some_and(|l| !v.versions.descends_from(l.seq, b.seq));
            v.state = match (local || forked, newer) {
                (true, true) => State::Diverged,
                (true, false) => State::ChangedHere,
                (false, true) => State::NewerOnStick,
                (false, false) => State::UpToDate,
            };
            v.changes = changes;
            v.ref_change = refs;
        }
    }
    v.disk = Some(disk);
    Ok(v)
}

pub fn excludes_for(ctx: &Ctx, name: &str) -> Result<Excludes> {
    Excludes::new(&ctx.projects.get(name)?.excludes(&ctx.cfg))
}

pub fn open_borg(ctx: &Ctx, vault: &Vault, name: &str) -> Result<Borg> {
    Borg::open(
        &ctx.stick.root,
        &ctx.stick.repo(name),
        vault.secret(name)?,
        &ctx.cfg,
    )
}

// --- version specs -----------------------------------------------------

/// `#12` / `12` / `latest` / a machine label (= that machine's latest).
pub fn resolve<'a>(
    vs: &'a Versions,
    machines: &Machines,
    spec: Option<&str>,
) -> Result<&'a Version> {
    let spec = spec.unwrap_or("latest").trim();
    if vs.list.is_empty() {
        bail!("no versions yet — run `borgport save` first");
    }
    if spec == "latest" {
        return vs
            .latest()
            .context("only safety versions exist — name one with #N");
    }
    if let Ok(n) = spec.trim_start_matches('#').parse::<u32>() {
        return vs
            .get(n)
            .with_context(|| format!("no version #{n} (see `borgport log`)"));
    }
    if let Some(id) = machines.by_label(spec) {
        return vs
            .latest_from(id)
            .with_context(|| {
                if vs.list.iter().any(|v| v.machine == id) {
                    format!("PC `{spec}` has only safety/parked versions of this project — name one by number (see `borgport log --machine {spec}`)")
                } else {
                    format!("PC `{spec}` has no versions of this project")
                }
            });
    }
    bail!("unknown version `{spec}` — use #N, latest, or a PC name (see `borgport log`)")
}

/// "#14 (work, 2h ago)"
pub fn describe(v: &Version, machines: &Machines) -> String {
    let kind = match v.kind.tag() {
        "" => String::new(),
        t => format!(", {t}"),
    };
    format!(
        "#{} ({}, {}{kind})",
        v.seq,
        machines.label(&v.machine),
        output::age(v.time)
    )
}

// --- saving ------------------------------------------------------------

pub struct SaveOpts<'a> {
    pub message: Option<&'a str>,
    pub force: bool,
    pub dry_run: bool,
    pub verbose: bool,
    pub kind: VersionKind,
    /// Folder to save (default: the project's folder on this machine).
    pub source: Option<&'a Path>,
}

pub enum Saved {
    New {
        version: Version,
        warning: Option<String>,
    },
    Unchanged(u32),
    DryRun,
}

pub fn log_path(ctx: &Ctx, op: &str, name: &str) -> PathBuf {
    let dir = ctx.stick.root.join("state/logs");
    prune_logs(&dir, 200);
    dir.join(format!(
        "{op}-{name}-{}-{}.log",
        util::now(),
        std::process::id()
    ))
}

fn prune_logs(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort();
    for (_, p) in files.iter().take(files.len() - keep) {
        let _ = std::fs::remove_file(p);
    }
}

/// Save one project as a new version. The caller holds the stick lock.
pub fn save_one(
    ctx: &Ctx,
    vault: &Vault,
    _lock: &StickLock,
    name: &str,
    o: &SaveOpts,
) -> Result<Saved> {
    let pcfg = ctx.projects.get(name)?;
    let path = match o.source {
        Some(p) => p.to_path_buf(),
        None => ctx.path_here(name).with_context(|| {
            format!(
                "`{name}` has no folder on this PC — set it: borgport project move {name} <folder>"
            )
        })?,
    };
    if !path.is_dir() {
        bail!(
            "the folder of `{name}` is missing: {}\n  moved it? → borgport project move {name} <new folder>",
            path.display()
        );
    }
    let meta = ctx.meta(name, vault)?;
    let mut versions = meta.versions()?;
    let ws = meta.workspace(&ctx.machine)?.unwrap_or_default();
    let cache = meta.workspace_index(&ctx.machine)?;
    let ex = Excludes::new(&pcfg.excludes(&ctx.cfg))?;
    let s = scan::scan(&path, &ex, cache.as_ref(), false)?;
    let disk = s.index;
    let base = ws.base.and_then(|b| versions.get(b).cloned());
    let bidx = match &base {
        Some(b) => meta.index(b.seq)?.without_excluded(&ex),
        None => Index::default(),
    };
    let (changes, ref_change) = plan::local_changes(&bidx, &disk);

    if o.kind == VersionKind::Save && !o.force {
        if disk.files() == 0 {
            bail!(
                "{} contains no files — nothing to save (use --force to save an empty folder)",
                path.display()
            );
        }
        let before = bidx.files();
        if before >= 20 && disk.files() * 2 < before {
            bail!(
                "{} has {} files, but version #{} had {before} — more than half are gone.\n  \
                 Wrong folder, or files moved? If this is intended: borgport save {name} --force",
                path.display(),
                disk.files(),
                ws.base.unwrap_or(0)
            );
        }
        // Only a regular version counts: a folder that sits on a safety or
        // parked version (e.g. after undo) must be savable as such.
        if let Some(b) = base.as_ref().filter(|b| b.kind == VersionKind::Save) {
            if changes.is_empty() && !ref_change {
                return Ok(Saved::Unchanged(b.seq));
            }
        }
    }
    let (added, changed, removed) = plan::counts(&bidx, &disk);
    if o.dry_run {
        println!(
            "would save `{name}` from {}: {added} added, {changed} changed, {removed} removed ({} in {} file(s))",
            path.display(),
            output::bytes(disk.bytes()),
            disk.files()
        );
        for p in changes.iter().take(30) {
            println!("  {}", scan::show(p));
        }
        if changes.len() > 30 {
            println!("  … and {} more", changes.len() - 30);
        }
        return Ok(Saved::DryRun);
    }

    // Space: the new data is roughly the changed files.
    let changed_bytes: u64 = changes
        .iter()
        .filter_map(|p| disk.entries.get(p))
        .map(|e| e.size)
        .sum();
    if let Some(free) = crate::fsutil::free_bytes(&ctx.stick.root) {
        let need = changed_bytes / 10 * 11 + (64 << 20);
        if free < need {
            bail!(
                "the stick is nearly full: about {} needed, {} free — free space with `borgport cleanup`",
                output::bytes(need),
                output::bytes(free)
            );
        }
    }

    let seq = versions.next_seq();
    let label = ctx.label();
    // A random suffix keeps names unique even if an interrupted run left an
    // unrecorded archive with the same number behind.
    let archive = format!("v{seq}-{label}-{}", util::random_hex(2)?);
    let mut version = Version {
        seq,
        archive: archive.clone(),
        machine: ctx.machine.clone(),
        kind: o.kind,
        parent: ws.base,
        message: o.message.map(str::to_string),
        time: util::now(),
        files: disk.files() as u64,
        bytes: disk.bytes(),
        added,
        changed,
        removed,
        tool: env!("CARGO_PKG_VERSION").into(),
    };
    let borg = open_borg(ctx, vault, name)?;
    // An empty version list with archives in the repository means the meta
    // data was lost: numbering from #1 again would mix up every PC's state.
    if versions.list.is_empty() && !borg.archives_with_comments()?.is_empty() {
        bail!(
            "the version list of `{name}` is missing, but its repository has versions — \
             run `borgport validate --repair` first"
        );
    }
    let latest_before = versions.latest().cloned();
    if o.kind == VersionKind::Save && meta.journal(&ctx.machine)?.is_some() {
        bail!(
            "a get of `{name}` was interrupted here — the folder is half updated. Finish it first:\n  \
             borgport get {name} --resume   (or: borgport undo {name})"
        );
    }
    let pat_dir = crate::tmp::TmpDir::secret()?;
    let patterns = pat_dir.path().join("patterns");
    crate::fsutil::atomic_write(
        &patterns,
        Excludes::borg_patterns(&pcfg.excludes(&ctx.cfg)).as_bytes(),
        0o600,
    )?;
    let log = log_path(ctx, "save", name);
    let what = match o.kind {
        VersionKind::Safety => "safety version",
        VersionKind::Parked => "parked version",
        VersionKind::Save => "version",
    };
    eprintln!("saving `{name}` as {what} #{seq} …");
    let outcome = borg.create(
        &path,
        &archive,
        &patterns,
        &meta::borg_comment(&version),
        &ctx.cfg.settings.compression,
        o.verbose,
        &log,
    )?;

    // Make the index describe exactly what borg stored (skipped unreadable
    // files drop out; a size mismatch means the file changed mid-backup).
    let items = borg.items(&archive)?;
    let stored: std::collections::HashMap<&str, u64> =
        items.iter().map(|i| (i.path.as_str(), i.size)).collect();
    let mut index = disk.clone();
    index
        .entries
        .retain(|p, _| stored.contains_key(borg_name(p).as_str()));
    for (p, e) in index.entries.iter_mut() {
        if e.kind == scan::Kind::File && stored.get(borg_name(p).as_str()) != Some(&e.size) {
            e.hash = None;
        }
    }
    // Files that changed while borg read them: the stored content may not
    // match the scan, so forget their hash (and tell the user).
    let mut moving = Vec::new();
    for (p, e) in index.entries.iter_mut() {
        if e.kind != scan::Kind::File {
            continue;
        }
        let now = std::fs::symlink_metadata(path.join(std::ffi::OsStr::from_bytes(p)));
        let same = now.is_ok_and(|m| {
            m.len() == e.size && m.mtime() * 1_000_000_000 + m.mtime_nsec() == e.mtime
        });
        if !same {
            // Unknown content: keep borg's size, mark the time unknown, so
            // the stored state doesn't look like a local change elsewhere.
            e.hash = None;
            e.mtime = 0;
            if let Some(sz) = stored.get(borg_name(p).as_str()) {
                e.size = *sz;
            }
            moving.push(scan::show(p));
        }
    }
    version.files = index.files() as u64;
    version.bytes = index.bytes();

    meta.save_index(seq, &index)?;
    versions.list.push(version.clone());
    meta.save_versions(&versions)?;
    if o.kind != VersionKind::Safety && o.source.is_none() {
        meta.save_workspace(
            &ctx.machine,
            &Workspace {
                base: Some(seq),
                updated: util::now(),
                undo: None,
            },
        )?;
        meta.save_workspace_index(&ctx.machine, &index)?;
    }
    if o.kind == VersionKind::Save {
        if let Some(l) = latest_before.filter(|l| {
            Some(l.seq) != ws.base && !ws.base.is_some_and(|b| versions.descends_from(b, l.seq))
        }) {
            println!(
                "note: {} was the latest and is not part of #{seq} (this folder was based on {}).\n      \
                 The stick now has two lines; other PCs will be asked before switching. Combine them by hand if needed.",
                describe(&l, &ctx.machines),
                ws.base.map(|b| format!("#{b}")).unwrap_or_else(|| "nothing".into())
            );
        }
    }
    let mut warnings = s.warnings;
    if !moving.is_empty() {
        let n = moving.len();
        moving.truncate(5);
        warnings.push(format!(
            "{n} file(s) changed while saving ({}…) — save again when they are quiet",
            moving.join(", ")
        ));
    }
    let warning = match outcome {
        Outcome::Ok if warnings.is_empty() => None,
        Outcome::Ok => Some(warnings.join("\n")),
        Outcome::Warning(w) => Some(if w.is_empty() { warnings.join("\n") } else { w }),
    };
    Ok(Saved::New { version, warning })
}

/// `borgport save`.
pub fn save(
    names: Vec<String>,
    all: bool,
    message: Option<String>,
    force: bool,
    dry_run: bool,
    verbose: bool,
) -> Result<()> {
    let ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let targets: Vec<String> = if all {
        let v: Vec<String> = ctx
            .projects
            .projects
            .iter()
            .filter(|(_, p)| {
                p.status == crate::config::Status::Active && p.paths.contains_key(&ctx.machine)
            })
            .map(|(n, _)| n.clone())
            .collect();
        if v.is_empty() {
            bail!("no active projects have a folder on this PC (see `borgport project list`)");
        }
        let archived: Vec<&String> = ctx
            .projects
            .projects
            .iter()
            .filter(|(_, p)| {
                p.status == crate::config::Status::Archived && p.paths.contains_key(&ctx.machine)
            })
            .map(|(n, _)| n)
            .collect();
        if !archived.is_empty() {
            println!(
                "(not saving archived: {} — `borgport save <name>` saves one anyway)",
                archived
                    .iter()
                    .map(|n| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        v
    } else if names.is_empty() {
        vec![ctx.resolve_project(None)?]
    } else {
        for n in &names {
            ctx.projects.get(n)?;
        }
        names
    };
    let vault = ctx.vault()?;
    let lock = ctx.stick.lock()?;
    let (mut failed, mut warned) = (0, 0);
    for name in &targets {
        let opts = SaveOpts {
            message: message.as_deref(),
            force,
            dry_run,
            verbose,
            kind: VersionKind::Save,
            source: None,
        };
        match save_one(&ctx, &vault, &lock, name, &opts) {
            Ok(Saved::New { version, warning }) => {
                println!(
                    "saved `{name}` as #{}: +{} ~{} -{} ({} in {} file(s))",
                    version.seq,
                    version.added,
                    version.changed,
                    version.removed,
                    output::bytes(version.bytes),
                    version.files
                );
                if let Some(w) = warning {
                    warned += 1;
                    eprintln!("  warning:\n    {}", w.replace('\n', "\n    "));
                }
            }
            Ok(Saved::Unchanged(seq)) => {
                println!("`{name}`: nothing changed since #{seq} — skipped")
            }
            Ok(Saved::DryRun) => {}
            Err(e) => {
                if e.downcast_ref::<Exit>().is_some_and(|x| x.code == 130) {
                    return Err(e);
                }
                failed += 1;
                eprintln!("`{name}`: {e:#}");
            }
        }
    }
    if failed > 0 {
        bail!(
            "{failed} of {} project(s) could not be saved",
            targets.len()
        );
    }
    if warned > 0 {
        bail!(Exit::warnings(format!(
            "{warned} project(s) saved with warnings"
        )));
    }
    Ok(())
}

/// A path as `borg list` prints it: bytes that aren't UTF-8 become `?`
/// (borg's surrogate escapes, removed on output).
fn borg_name(p: &[u8]) -> String {
    let mut out = String::new();
    for chunk in p.utf8_chunks() {
        out.push_str(chunk.valid());
        for _ in chunk.invalid() {
            out.push('?');
        }
    }
    out
}

/// `-- paths` as typed: relative to the current folder when that is inside
/// the project (like every other tool), or absolute inside the project.
/// Returns them relative to the project folder.
pub fn project_paths(root: &Path, paths: &[String]) -> Result<Vec<String>> {
    let cwd = std::env::current_dir().ok();
    paths
        .iter()
        .map(|p| {
            let path = Path::new(p);
            let abs = if path.is_absolute() {
                crate::fsutil::to_absolute(p)?
            } else {
                match cwd.as_ref().filter(|c| c.starts_with(root)) {
                    Some(c) => crate::fsutil::to_absolute(&c.join(path).to_string_lossy())?,
                    None => root.join(path),
                }
            };
            let rel = abs.strip_prefix(root).map_err(|_| {
                anyhow::anyhow!("{p} is outside the project folder {}", root.display())
            })?;
            Ok(rel.to_string_lossy().into_owned())
        })
        .collect()
}
