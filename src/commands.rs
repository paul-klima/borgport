//! Command handlers: setup/session, projects, backup/restore, maintenance,
//! destructive ops (behind a fresh master password + typed confirmation), and
//! meta backup.

use anyhow::{bail, Context, Result};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{ErrorKind, IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::borg::{self, Borg, Verbosity};
use crate::config::{GlobalConfig, Keep, ProjectConfig, Projects};
use crate::root::{self, Root, UuidCheck};
use crate::session;
use crate::vault::{ProjectSecret, Vault};

/// Default session lifetime when config has no `agent_timeout`.
const DEFAULT_TTL: u64 = 900;

/// Current hostname, used to key the per-project whitelist.
///
/// Tries several sources so that a single failure doesn't silently collapse to
/// a shared `"unknown"` key (which would merge two hosts' whitelists/archives):
/// `/proc/sys/kernel/hostname` → `/etc/hostname` → `$HOSTNAME`.
pub fn hostname() -> String {
    let from_file = |p: &str| {
        fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    from_file("/proc/sys/kernel/hostname")
        .or_else(|| from_file("/etc/hostname"))
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "unknown".to_string())
}

// --- phase 2: init / unlock / lock -------------------------------------

/// `borgport init [PATH]` — lay out a fresh stick and create the vault.
pub fn init(path: Option<String>) -> Result<()> {
    let root = resolve_init_dir(path)?;

    for dir in [
        "config",
        "data/repos",
        "state/borg-base",
        "state/borg-security",
        "state/logs",
    ] {
        let p = root.join(dir);
        fs::create_dir_all(&p).with_context(|| format!("creating {}", p.display()))?;
    }

    write_if_absent(
        &root.join("config/config.toml"),
        include_str!("../templates/config.toml"),
    )?;
    write_if_absent(
        &root.join("config/projects.toml"),
        include_str!("../templates/projects.toml"),
    )?;
    write_if_absent(
        &root.join("activate.sh"),
        include_str!("../assets/activate.sh"),
    )?;

    // Marker with a random id + the current filesystem UUID.
    let marker_path = root.join(root::MARKER);
    if !marker_path.exists() {
        let marker = root::Marker {
            id: random_id()?,
            fs_uuid: root::fs_uuid(&root),
        };
        let text = toml::to_string(&marker).context("serializing marker")?;
        fs::write(&marker_path, text)
            .with_context(|| format!("writing {}", marker_path.display()))?;
    }

    // Vault — created last, never silently overwritten.
    let vault_path = root.join("data/vault.age");
    if vault_path.exists() {
        bail!(
            "vault already exists at {} — refusing to overwrite",
            vault_path.display()
        );
    }
    let master = read_master(true)?;
    Vault::default().save(&vault_path, &master)?;

    println!("initialised borgport stick at {}", root.display());
    println!("next: source {}/activate.sh", root.display());
    Ok(())
}

/// `borgport unlock` — decrypt the vault and cache it for the session.
pub fn unlock() -> Result<()> {
    let root = root::find()?;
    let vault_path = root.path.join("data/vault.age");
    let master = read_master(false)?;
    let vault = Vault::open(&vault_path, &master)?;
    let ttl = ttl_from_config(&root.path);
    session::store(&root.marker.id, &vault.to_toml()?, ttl)?;
    println!("unlocked; session expires in {}", human_secs(ttl));
    Ok(())
}

/// `borgport change-password` — re-encrypt the vault under a new master
/// password. The secrets inside are unchanged, so any active session stays
/// valid; only the on-disk `vault.age` is rewritten.
pub fn change_password() -> Result<()> {
    let root = root::find()?;
    let vault_path = root.path.join("data/vault.age");
    let current = read_master(false)?;
    let vault = Vault::open(&vault_path, &current)?;
    let new = read_new_master()?;
    if new == current {
        bail!("new master password is identical to the current one");
    }
    vault.save(&vault_path, &new)?;
    println!("master password changed (vault re-encrypted)");
    Ok(())
}

/// `borgport lock` — wipe the cached session.
pub fn lock() -> Result<()> {
    let root = root::find()?;
    session::clear(&root.marker.id)?;
    println!("locked");
    Ok(())
}

// --- phase 3: projects, backup, versions -------------------------------

/// `borgport new-project <name> [--path DIR] [--host H=P ...]` — repo + key.
pub fn new_project(name: String, path: Option<String>, hosts: Vec<String>) -> Result<()> {
    validate_project_name(&name)?;
    let root = root::find()?;

    let mut projects = Projects::load_or_default(&root.path)?;
    if projects.projects.contains_key(&name) {
        bail!("project `{name}` already exists");
    }
    let cfg = GlobalConfig::load(&root.path)?;

    // Opening + saving the vault needs the master password directly.
    let master = read_master(false)?;
    let vault_path = root.path.join("data/vault.age");
    let mut vault = Vault::open(&vault_path, &master)?;

    // Create the borg repo (keyfile mode); the key comes back for the vault.
    let passphrase = random_hex(32)?;
    let keyfile = borg::init_repo(&root.path, &name, &passphrase, &cfg)?;
    vault.secrets.insert(
        name.clone(),
        ProjectSecret {
            borg_passphrase: passphrase,
            keyfile: Some(keyfile),
        },
    );
    // If persisting the key fails, don't leave an orphan repo behind (its key
    // would be lost and a re-run would bail on "repository already exists").
    if let Err(e) = vault.save(&vault_path, &master) {
        let _ = fs::remove_dir_all(root.path.join("data/repos").join(&name));
        return Err(e);
    }

    // Whitelist from --host flags plus the --path shorthand (current host);
    // when neither is given, prompt interactively (wizard) or fall back to a
    // pending path for the current host.
    let here = hostname();
    let mut hostmap: BTreeMap<String, String> = BTreeMap::new();
    for entry in &hosts {
        let (h, p) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
        hostmap.insert(h.trim().to_string(), p.trim().to_string());
    }
    if let Some(p) = &path {
        hostmap.insert(here.clone(), p.clone());
    }
    if hostmap.is_empty() {
        let wizard_path = prompt_optional(&format!(
            "path for `{name}` on this host `{here}` (leave empty to set later): "
        ))?;
        hostmap.insert(here.clone(), wizard_path.unwrap_or_default());
    }
    let here_pending = hostmap.get(&here).map(|p| p.is_empty()).unwrap_or(true);
    projects.projects.insert(
        name.clone(),
        ProjectConfig {
            status: "active".to_string(),
            hosts: hostmap,
            exclude: Vec::new(),
            keep: None,
        },
    );
    projects.save(&root.path)?;

    // Refresh the session so `backup` works without a separate `unlock`.
    let ttl = ttl_from_config(&root.path);
    session::store(&root.marker.id, &vault.to_toml()?, ttl)?;

    println!("created project `{name}` (repo + key stored in vault)");
    if here_pending {
        println!("no path set for host `{here}` yet — set it with:");
        println!("  borgport edit-project {name} --path <dir>");
    }
    Ok(())
}

/// `borgport backup [project] [--path P] [--all] [-m msg]`.
pub fn backup(
    project: Option<String>,
    path: Option<String>,
    all: bool,
    message: Option<String>,
    verbose: bool,
    silent: bool,
) -> Result<()> {
    let root = root::find()?;
    let vault = require_session(&root)?;
    let cfg = GlobalConfig::load(&root.path)?;
    let projects = Projects::load(&root.path)?;
    let host = hostname();
    let verbosity = verbosity_from(verbose, silent);

    let targets = backup_targets(&projects, project, all, &host)?;
    for name in targets {
        let pcfg = projects
            .projects
            .get(&name)
            .with_context(|| format!("unknown project `{name}`"))?;
        let source = match &path {
            Some(p) => p.clone(),
            None => pcfg
                .path_on(&host)
                .with_context(|| {
                    format!("`{name}` has no path on host `{host}` (whitelist it or use --path)")
                })?
                .to_string(),
        };
        let secret = vault
            .secrets
            .get(&name)
            .with_context(|| format!("no key for `{name}` in the vault"))?;
        let borg = Borg::open(&root.path, &name, secret, &cfg)?;
        let excludes = merged_excludes(&cfg, pcfg);
        let log = op_log_path(&root.path, "backup", &name);
        println!("backing up `{name}` from {source} …");
        borg.create(
            Path::new(&source),
            &excludes,
            cfg.settings.compression(),
            message.as_deref(),
            verbosity,
            Some(&log),
        )?;
        println!("backed up `{name}` from {source} (log: {})", log.display());
    }
    Ok(())
}

/// `borgport restore <project> [version] ...`.
#[allow(clippy::too_many_arguments)]
pub fn restore(
    project: String,
    version: Option<String>,
    target: Option<String>,
    tool: Option<String>,
    force: bool,
    mirror: bool,
    verbose: bool,
    silent: bool,
) -> Result<()> {
    let root = root::find()?;
    let vault = require_session(&root)?;
    let cfg = GlobalConfig::load(&root.path)?;
    let mut projects = Projects::load(&root.path)?;
    let host = hostname();
    let verbosity = verbosity_from(verbose, silent);

    let pcfg = projects
        .projects
        .get(&project)
        .with_context(|| format!("unknown project `{project}`"))?;

    // Resolve the restore destination. Precedence: explicit --target, then the
    // host's configured path, then — on an interactive terminal — a prompt that
    // Tab-completes host paths. A path entered at the prompt is remembered for
    // this host so the next restore/backup needs no --target. `persist` marks
    // that we should write the chosen path back into projects.toml.
    let configured = pcfg.path_on(&host).map(str::to_string);
    let (dest, persist) = match (target, configured) {
        (Some(t), _) => (t, false),
        (None, Some(p)) => (p, false),
        (None, None) => match prompt_path(&format!(
            "`{project}` has no path on host `{host}`.\n  restore path (Tab completes, empty to abort): "
        ))? {
            Some(p) => (p, true),
            None => bail!(
                "`{project}` has no path on host `{host}` (use --target or edit-project)"
            ),
        },
    };

    let secret = vault
        .secrets
        .get(&project)
        .with_context(|| format!("no key for `{project}` in the vault"))?;
    let borg = Borg::open(&root.path, &project, secret, &cfg)?;
    let archives = borg.list()?;
    let archive = resolve_version(&archives, version.as_deref())?;

    let dest_path = Path::new(&dest);
    let dest_exists = dest_path.exists();
    let log = op_log_path(&root.path, "restore", &project);
    // A diff preview needs something local to compare against, and `--force`
    // asks to skip it.
    let needs_preview = !force && dest_exists;
    if !force && !dest_exists {
        println!("{dest} does not exist yet — first restore, skipping diff preview");
    }

    // Decide where the archive's content is read from.
    //
    // Mounting it (FUSE) is by far the cheapest: nothing is written at all, and
    // rsync then transfers only the files that actually differ — a restore
    // typically changes a fraction of the tree, so this is not a constant-factor
    // win but an asymptotic one. Extracting, by contrast, always writes every
    // byte of the archive.
    //
    // Without FUSE or rsync we fall back to extracting: into a staging tree on
    // the stick when a diff has to be built from it, otherwise straight into the
    // destination — one write pass instead of a full write onto the stick
    // followed by a full copy back off it.
    let staging = root.path.join("state/restore").join(&project);
    let mount = try_mount(&borg, &root, &project, &archive.name);
    let source: Option<&Path> = match &mount {
        Some(m) => Some(m.path.as_path()),
        None if needs_preview => {
            // Archives store paths relative to the source, so the staging tree
            // is the content root directly. It lives on the stick, not in
            // tmpfs, so a large project cannot exhaust memory.
            //
            // A stale staging tree would corrupt the diff, so this cleanup must
            // not fail quietly — `remove_entry` also deletes through read-only
            // directories, which `remove_dir_all` cannot.
            remove_entry(&staging)?;
            println!("extracting `{project}` version `{}` …", archive.name);
            borg.extract(&archive.name, &staging, verbosity, Some(&log))?;
            Some(staging.as_path())
        }
        None => None,
    };

    match source {
        Some(src) => {
            if needs_preview {
                // Nothing would change ⇒ skip the diff tool AND the write.
                if !crate::diff::changed(dest_path, src)? {
                    let _ = remove_entry(&staging);
                    if persist {
                        save_host_path(&mut projects, &root, &project, &host, &dest)?;
                    }
                    println!(
                        "no changes — {dest} already matches `{project}` version `{}`; nothing to do",
                        archive.name
                    );
                    return Ok(());
                }
                let tool = crate::diff::Tool::parse(
                    tool.as_deref()
                        .or(cfg.settings.diff_tool.as_deref())
                        .unwrap_or("auto"),
                );
                crate::diff::preview(tool, dest_path, src)?;
                if !confirm(&format!(
                    "apply restore of `{project}` version `{}` to {dest}?",
                    archive.name
                ))? {
                    let _ = remove_entry(&staging);
                    println!("aborted; nothing changed");
                    return Ok(());
                }
            }
            fs::create_dir_all(dest_path).with_context(|| format!("creating {dest}"))?;
            println!("applying files to {dest} …");
            if mount.is_some() {
                rsync_tree(src, dest_path, mirror, verbosity, Some(&log))?;
            } else {
                copy_tree(src, dest_path, mirror)?;
            }
            let _ = remove_entry(&staging);
        }
        None => {
            fs::create_dir_all(dest_path).with_context(|| format!("creating {dest}"))?;
            if mirror && dest_exists {
                // No staged tree to compare against, so the archive's own path
                // list says what may stay.
                println!("removing files not in version `{}` …", archive.name);
                prune_absent(dest_path, &borg.list_paths(&archive.name)?)?;
            }
            println!(
                "extracting `{project}` version `{}` into {dest} …",
                archive.name
            );
            borg.extract(&archive.name, dest_path, verbosity, Some(&log))?;
        }
    }

    // Remember an interactively-entered path for next time.
    if persist {
        save_host_path(&mut projects, &root, &project, &host, &dest)?;
    }

    println!(
        "restored `{project}` version `{}` to {dest} (log: {})",
        archive.name,
        log.display()
    );
    Ok(())
}

/// `borgport diff <project> <from> <to>`.
pub fn diff(project: String, from: String, to: String) -> Result<()> {
    let root = root::find()?;
    let vault = require_session(&root)?;
    let cfg = GlobalConfig::load(&root.path)?;
    let secret = vault
        .secrets
        .get(&project)
        .with_context(|| format!("no key for `{project}` in the vault"))?;
    let borg = Borg::open(&root.path, &project, secret, &cfg)?;
    let archives = borg.list()?;
    let a = resolve_version(&archives, Some(&from))?;
    let b = resolve_version(&archives, Some(&to))?;
    print!("{}", borg.diff(&a.name, &b.name)?);
    Ok(())
}

/// `borgport edit-project <name> [--path DIR] [--add-host H=P] [--remove-host H]`.
pub fn edit_project(
    project: String,
    path: Option<String>,
    add_host: Vec<String>,
    remove_host: Vec<String>,
) -> Result<()> {
    if path.is_none() && add_host.is_empty() && remove_host.is_empty() {
        bail!("nothing to change — use --path <dir>, --add-host H=P, or --remove-host H");
    }
    let root = root::find()?;
    let mut projects = Projects::load(&root.path)?;
    let pcfg = projects
        .projects
        .get_mut(&project)
        .with_context(|| format!("unknown project `{project}`"))?;
    if let Some(p) = &path {
        pcfg.hosts.insert(hostname(), p.clone());
    }
    for entry in &add_host {
        let (h, p) = entry.split_once('=').unwrap_or((entry.as_str(), ""));
        pcfg.hosts
            .insert(h.trim().to_string(), p.trim().to_string());
    }
    for h in &remove_host {
        pcfg.hosts.remove(h.trim());
    }
    projects.save(&root.path)?;
    println!("updated `{project}`");
    Ok(())
}

/// `borgport archive-project <name>` — deactivate; data is kept.
pub fn archive_project(project: String) -> Result<()> {
    let root = root::find()?;
    let mut projects = Projects::load(&root.path)?;
    let pcfg = projects
        .projects
        .get_mut(&project)
        .with_context(|| format!("unknown project `{project}`"))?;
    pcfg.status = "archived".to_string();
    projects.save(&root.path)?;
    println!("archived `{project}` (data kept; excluded from --all)");
    Ok(())
}

/// `borgport info <project>` — repository stats.
pub fn info(project: String) -> Result<()> {
    let (borg, _root) = open_project(&project)?;
    print!("{}", borg.info()?);
    Ok(())
}

/// `borgport check <project>` — verify repository integrity.
pub fn check(project: String) -> Result<()> {
    let (borg, _root) = open_project(&project)?;
    borg.check()?;
    println!("`{project}`: repository ok");
    Ok(())
}

/// `borgport mount <project> [version]` — mount an archive (needs FUSE).
pub fn mount(project: String, version: Option<String>) -> Result<()> {
    let (borg, root) = open_project(&project)?;
    let archives = borg.list()?;
    let archive = resolve_version(&archives, version.as_deref())?;
    let mountpoint = root.path.join("state/mnt").join(&project);
    borg.mount(&archive.name, &mountpoint)?;
    println!(
        "mounted `{project}` version `{}` at {}",
        archive.name,
        mountpoint.display()
    );
    println!("unmount with `borgport umount {project}`");
    Ok(())
}

/// `borgport umount <project>`.
pub fn umount(project: String) -> Result<()> {
    let (borg, root) = open_project(&project)?;
    let mountpoint = root.path.join("state/mnt").join(&project);
    borg.umount(&mountpoint)?;
    println!("unmounted `{project}`");
    Ok(())
}

/// `borgport list-versions <project>`.
pub fn list_versions(project: String) -> Result<()> {
    let root = root::find()?;
    let vault = require_session(&root)?;
    let cfg = GlobalConfig::load(&root.path)?;
    let secret = vault
        .secrets
        .get(&project)
        .with_context(|| format!("no key for `{project}` in the vault"))?;
    let borg = Borg::open(&root.path, &project, secret, &cfg)?;
    let archives = borg.list()?;
    if archives.is_empty() {
        println!("(no versions yet — run `borgport backup {project}`)");
        return Ok(());
    }
    println!("{:<4} {:<20} ARCHIVE", "#", "WHEN");
    for (i, a) in archives.iter().enumerate() {
        let when = a.start.replace('T', " ");
        println!("{:<4} {:<20} {}", i + 1, when, a.name);
    }
    Ok(())
}

// --- phase 1: diagnostics & listings -----------------------------------

/// `borgport doctor` — tool versions and environment diagnostics.
pub fn doctor() -> Result<()> {
    println!("borgport {}", env!("CARGO_PKG_VERSION"));
    println!("host: {}", hostname());
    print_tool("borg");
    print_tool("age");
    // rsync + FUSE are what let a restore read a mounted archive instead of
    // extracting it, which is the difference between a fast and a slow restore.
    print_tool("rsync");
    println!(
        "fuse: {}",
        if Path::new("/dev/fuse").exists() {
            "/dev/fuse present"
        } else {
            "unavailable (restores extract instead of mounting)"
        }
    );
    match root::find() {
        Ok(r) => {
            println!("stick root: {}", r.path.display());
            match r.check_uuid() {
                UuidCheck::Match => println!("stick uuid: ok"),
                UuidCheck::Skipped => println!("stick uuid: not verified"),
                UuidCheck::Mismatch { expected, actual } => {
                    println!("stick uuid: MISMATCH (expected {expected}, got {actual})")
                }
            }
        }
        Err(e) => println!("stick root: not detected ({e})"),
    }
    Ok(())
}

/// `borgport status` — stick, session and project overview.
pub fn status() -> Result<()> {
    let root = root::find()?;
    println!("stick root: {}", root.path.display());
    match session::load(&root.marker.id)? {
        Some(s) => println!("session: unlocked ({} left)", human_secs(s.seconds_left())),
        None => println!("session: locked"),
    }
    let cfg = GlobalConfig::load(&root.path)?;
    let here = hostname();
    if !cfg.hosts.is_empty() {
        println!("known hosts:");
        for (name, host) in &cfg.hosts {
            let mark = if *name == here { " (this host)" } else { "" };
            let desc = if host.desc.is_empty() {
                String::new()
            } else {
                format!(" — {}", host.desc)
            };
            println!("  {name}{mark}{desc}");
        }
    }
    list_projects_at(&root.path)
}

/// `borgport list-projects` — projects and their availability on this host.
pub fn list_projects() -> Result<()> {
    let root = root::find()?;
    list_projects_at(&root.path)
}

fn list_projects_at(root: &Path) -> Result<()> {
    let projects = Projects::load(root)?;
    let host = hostname();
    if projects.projects.is_empty() {
        println!("(no projects — create one with `borgport new-project <name>`)");
        return Ok(());
    }
    println!("{:<20} {:<9} PATH (this host)", "PROJECT", "STATUS");
    for (name, cfg) in &projects.projects {
        let here = match cfg.path_on(&host) {
            Some(p) => p.to_string(),
            None if cfg.hosts.contains_key(&host) => "(pending)".to_string(),
            None => "-".to_string(),
        };
        println!("{name:<20} {:<9} {here}", cfg.status);
    }
    Ok(())
}

// --- phase 4: destructive operations (fresh master pw + typed confirm) --

/// `borgport prune [project] [--all]` — apply retention (per host).
pub fn prune(project: Option<String>, all: bool) -> Result<()> {
    let root = root::find()?;
    let projects = Projects::load(&root.path)?;
    let (targets, token) = destructive_targets(&projects, project, all)?;

    let (vault, _master) = open_vault_fresh(&root)?;
    confirm_token(&token)?;

    let cfg = GlobalConfig::load(&root.path)?;
    let host = hostname();
    let single = targets.len() == 1;
    for name in targets {
        let pcfg = projects.projects.get(&name).expect("target exists");
        let keep = pcfg.keep.as_ref().unwrap_or(&cfg.defaults.keep);
        let args = keep_args(keep);
        if args.is_empty() {
            // For a single explicit target this is a hard error; under --all we
            // skip it (with a warning) so one unconfigured project doesn't abort
            // the whole run after already pruning others.
            if single {
                bail!("no retention policy configured for `{name}` (set [defaults].keep or the project's keep)");
            }
            eprintln!("skipping `{name}`: no retention policy configured");
            continue;
        }
        let secret = vault
            .secrets
            .get(&name)
            .with_context(|| format!("no key for `{name}` in the vault"))?;
        let borg = Borg::open(&root.path, &name, secret, &cfg)?;
        print!("{}", borg.prune(&args, Some(&host))?);
        println!("pruned `{name}` (host `{host}`)");
    }
    Ok(())
}

/// `borgport delete-version <project> <version>`.
pub fn delete_version(project: String, version: String) -> Result<()> {
    let root = root::find()?;
    let projects = Projects::load(&root.path)?;
    if !projects.projects.contains_key(&project) {
        bail!("unknown project `{project}`");
    }
    let (vault, _master) = open_vault_fresh(&root)?;
    confirm_token(&project)?;

    let cfg = GlobalConfig::load(&root.path)?;
    let secret = vault
        .secrets
        .get(&project)
        .with_context(|| format!("no key for `{project}` in the vault"))?;
    let borg = Borg::open(&root.path, &project, secret, &cfg)?;
    let archives = borg.list()?;
    let archive = resolve_version(&archives, Some(&version))?;
    let name = archive.name.clone();
    borg.delete_archive(&name)?;
    println!(
        "deleted `{project}` version `{name}` (run `borgport compact {project}` to reclaim space)"
    );
    Ok(())
}

/// `borgport delete-project <name>` — remove repo, key, and config entry.
pub fn delete_project(project: String) -> Result<()> {
    let root = root::find()?;
    let mut projects = Projects::load(&root.path)?;
    if !projects.projects.contains_key(&project) {
        bail!("unknown project `{project}`");
    }
    let (mut vault, master) = open_vault_fresh(&root)?;
    confirm_token(&project)?;

    let repo = root.path.join("data/repos").join(&project);
    if repo.exists() {
        fs::remove_dir_all(&repo).with_context(|| format!("removing {}", repo.display()))?;
    }
    vault.secrets.remove(&project);
    vault.save(&root.path.join("data/vault.age"), &master)?;
    projects.projects.remove(&project);
    projects.save(&root.path)?;

    // Keep an active session consistent with the mutated vault.
    if session::load(&root.marker.id)?.is_some() {
        let ttl = ttl_from_config(&root.path);
        session::store(&root.marker.id, &vault.to_toml()?, ttl)?;
    }
    println!("deleted project `{project}` (repo, key, and config entry)");
    Ok(())
}

/// `borgport compact <project>` — reclaim freed space.
pub fn compact(project: String) -> Result<()> {
    let root = root::find()?;
    let projects = Projects::load(&root.path)?;
    if !projects.projects.contains_key(&project) {
        bail!("unknown project `{project}`");
    }
    let (vault, _master) = open_vault_fresh(&root)?;
    confirm_token(&project)?;

    let cfg = GlobalConfig::load(&root.path)?;
    let secret = vault
        .secrets
        .get(&project)
        .with_context(|| format!("no key for `{project}` in the vault"))?;
    let borg = Borg::open(&root.path, &project, secret, &cfg)?;
    borg.compact()?;
    println!("compacted `{project}`");
    Ok(())
}

// --- phase 5: meta backup ----------------------------------------------

/// `borgport snapshot-meta` — snapshot config + binaries into `_meta`.
pub fn snapshot_meta() -> Result<()> {
    let root = root::find()?;
    let cfg = GlobalConfig::load(&root.path)?;
    borg::meta_snapshot(
        &root.path,
        &cfg,
        &["config", "activate.sh", "data/vault.age", "bin"],
    )?;
    println!("meta snapshot created (config + vault + activate.sh + bin)");
    Ok(())
}

/// `borgport export-meta <dest>` — plain tar.gz of config + vault, for a
/// bootstrap-safe off-stick copy (no borg needed to restore it).
pub fn export_meta(dest: String) -> Result<()> {
    let root = root::find()?;
    let items: Vec<&str> = ["config", "activate.sh", "data/vault.age"]
        .into_iter()
        .filter(|p| root.path.join(p).exists())
        .collect();
    if items.is_empty() {
        bail!("nothing to export");
    }
    let status = Command::new("tar")
        .arg("czf")
        .arg(&dest)
        .arg("-C")
        .arg(&root.path)
        .args(&items)
        .status()
        .context("running tar")?;
    if !status.success() {
        bail!("tar failed");
    }
    println!("exported meta (config + vault) to {dest}");
    Ok(())
}

// --- helpers -----------------------------------------------------------

fn resolve_init_dir(path: Option<String>) -> Result<PathBuf> {
    if let Some(p) = path {
        let pb = PathBuf::from(p);
        fs::create_dir_all(&pb).with_context(|| format!("creating {}", pb.display()))?;
        return Ok(pb);
    }
    if let Some(r) = std::env::var_os("BORGPORT_ROOT") {
        return Ok(PathBuf::from(r));
    }
    bail!("specify the stick path: `borgport init <PATH>` (or set BORGPORT_ROOT)")
}

fn write_if_absent(path: &Path, contents: &str) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    fs::write(path, contents).with_context(|| format!("writing {}", path.display()))
}

/// Read the master password: `$BORGPORT_MASTER` if set (scripts/cron),
/// otherwise an interactive no-echo prompt.
fn read_master(confirm: bool) -> Result<String> {
    if let Ok(pw) = std::env::var("BORGPORT_MASTER") {
        if pw.is_empty() {
            bail!("BORGPORT_MASTER is empty");
        }
        return Ok(pw);
    }
    let pw = rpassword::prompt_password("Master password: ").context("reading password")?;
    if confirm {
        let again =
            rpassword::prompt_password("Confirm master password: ").context("reading password")?;
        if pw != again {
            bail!("passwords do not match");
        }
    }
    if pw.is_empty() {
        bail!("empty master password");
    }
    Ok(pw)
}

/// Read a *new* master password for `change-password`: `$BORGPORT_NEW_MASTER`
/// if set (scriptable, distinct from the current-password env var), otherwise
/// an interactive no-echo prompt with confirmation.
fn read_new_master() -> Result<String> {
    if let Ok(pw) = std::env::var("BORGPORT_NEW_MASTER") {
        if pw.is_empty() {
            bail!("BORGPORT_NEW_MASTER is empty");
        }
        return Ok(pw);
    }
    let pw = rpassword::prompt_password("New master password: ").context("reading password")?;
    let again =
        rpassword::prompt_password("Confirm new master password: ").context("reading password")?;
    if pw != again {
        bail!("passwords do not match");
    }
    if pw.is_empty() {
        bail!("empty master password");
    }
    Ok(pw)
}

fn ttl_from_config(root: &Path) -> u64 {
    GlobalConfig::load(root)
        .ok()
        .and_then(|c| c.settings.agent_timeout)
        .and_then(|s| session::parse_ttl(&s).ok())
        .unwrap_or(DEFAULT_TTL)
}

fn random_id() -> Result<String> {
    random_hex(16)
}

/// `bytes` of cryptographic randomness, hex-encoded (2 chars per byte).
///
/// Fails loudly rather than returning weak (all-zero) material: this backs the
/// borg repo passphrase and the stick id, so a silent RNG failure would be a
/// catastrophic, invisible weakness.
fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    let mut f = fs::File::open("/dev/urandom").context("opening /dev/urandom for randomness")?;
    f.read_exact(&mut buf)
        .context("reading randomness from /dev/urandom")?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Reject names that could escape the repos directory, confuse borg, or
/// collide with internal repos. A leading `_` is reserved for internal use
/// (e.g. the unencrypted `_meta` repo backing `snapshot-meta`).
fn validate_project_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with('.')
        && !name.starts_with('_');
    if !ok {
        bail!("invalid project name `{name}` (use letters, digits, '.', '_', '-'; no leading '.' or '_')");
    }
    Ok(())
}

/// Decrypted vault from the active session, or an error telling the user to
/// unlock first.
fn require_session(root: &Root) -> Result<Vault> {
    match session::load(&root.marker.id)? {
        Some(s) => Vault::from_toml(&s.vault_toml),
        None => bail!("locked — run `borgport unlock` first"),
    }
}

/// Find the stick, require an unlocked session, and open the project's repo.
fn open_project(project: &str) -> Result<(Borg, Root)> {
    let root = root::find()?;
    let vault = require_session(&root)?;
    let cfg = GlobalConfig::load(&root.path)?;
    let secret = vault
        .secrets
        .get(project)
        .with_context(|| format!("no key for `{project}` in the vault"))?;
    let borg = Borg::open(&root.path, project, secret, &cfg)?;
    Ok((borg, root))
}

/// Resolve which projects a `backup` invocation targets.
fn backup_targets(
    projects: &Projects,
    project: Option<String>,
    all: bool,
    host: &str,
) -> Result<Vec<String>> {
    if all {
        if project.is_some() {
            bail!("pass either a project or --all, not both");
        }
        let names: Vec<String> = projects
            .projects
            .iter()
            .filter(|(_, c)| c.is_active() && c.path_on(host).is_some())
            .map(|(n, _)| n.clone())
            .collect();
        if names.is_empty() {
            bail!("no active projects with a path on host `{host}`");
        }
        Ok(names)
    } else {
        let name = project.context("specify a project, or use --all")?;
        if !projects.projects.contains_key(&name) {
            bail!("unknown project `{name}`");
        }
        Ok(vec![name])
    }
}

/// Global default excludes followed by the project's own.
fn merged_excludes(cfg: &GlobalConfig, project: &ProjectConfig) -> Vec<String> {
    let mut out = cfg.defaults.exclude.clone();
    out.extend(project.exclude.iter().cloned());
    out
}

/// Targets + confirmation token for a destructive op: a single project (token
/// = its name) or every project (`--all`, token = "all").
fn destructive_targets(
    projects: &Projects,
    project: Option<String>,
    all: bool,
) -> Result<(Vec<String>, String)> {
    if all {
        if project.is_some() {
            bail!("pass either a project or --all, not both");
        }
        let names: Vec<String> = projects.projects.keys().cloned().collect();
        if names.is_empty() {
            bail!("no projects");
        }
        Ok((names, "all".to_string()))
    } else {
        let name = project.context("specify a project, or use --all")?;
        if !projects.projects.contains_key(&name) {
            bail!("unknown project `{name}`");
        }
        Ok((vec![name.clone()], name))
    }
}

/// Re-open the vault with a freshly entered master password (destructive ops
/// ignore the session cache — knowing the master password is the gate).
///
/// Note: in automation `$BORGPORT_MASTER` satisfies this prompt, so under a
/// scripted environment the effective gate for destructive ops is the env var
/// plus the typed confirmation token, not an interactive re-auth. That is an
/// intentional trade-off for cron/scripting; drop `BORGPORT_MASTER` from the
/// environment if you want destructive ops to always demand an interactive
/// password.
fn open_vault_fresh(root: &Root) -> Result<(Vault, String)> {
    let master = read_master(false)?;
    let vault = Vault::open(&root.path.join("data/vault.age"), &master)?;
    Ok((vault, master))
}

/// Require the user to type `token` exactly (anti-fat-finger for destructive
/// operations).
fn confirm_token(token: &str) -> Result<()> {
    use std::io::Write;
    print!("type `{token}` to confirm: ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("reading confirmation")?;
    if line.trim() != token {
        bail!("confirmation did not match `{token}`; aborted");
    }
    Ok(())
}

/// Translate a retention policy into borg `--keep-*` arguments.
fn keep_args(keep: &Keep) -> Vec<String> {
    let mut args = Vec::new();
    let mut push = |flag: &str, value: Option<u32>| {
        if let Some(n) = value {
            args.push(flag.to_string());
            args.push(n.to_string());
        }
    };
    push("--keep-last", keep.last);
    push("--keep-daily", keep.daily);
    push("--keep-weekly", keep.weekly);
    push("--keep-monthly", keep.monthly);
    push("--keep-yearly", keep.yearly);
    args
}

/// Resolve a version reference against the archive list (oldest first):
/// `latest`/none → newest; a 1-based index (as shown by list-versions); or an
/// exact archive name.
fn resolve_version<'a>(
    archives: &'a [borg::Archive],
    spec: Option<&str>,
) -> Result<&'a borg::Archive> {
    if archives.is_empty() {
        bail!("no versions yet — run `borgport backup` first");
    }
    match spec {
        None | Some("latest") => Ok(archives.last().expect("non-empty")),
        Some(s) => {
            if let Ok(idx) = s.parse::<usize>() {
                if idx >= 1 && idx <= archives.len() {
                    return Ok(&archives[idx - 1]);
                }
                bail!("version index {idx} out of range (1..={})", archives.len());
            }
            archives
                .iter()
                .find(|a| a.name == s)
                .with_context(|| format!("no version `{s}`"))
        }
    }
}

/// Prompt for an optional value on an interactive terminal. Returns `None`
/// when stdin is not a TTY (scripts/cron) or the user submits an empty line, so
/// non-interactive callers keep their previous behaviour unchanged.
fn prompt_optional(prompt: &str) -> Result<Option<String>> {
    use std::io::Write;
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    print!("{prompt}");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("reading input")?;
    let trimmed = line.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

/// rustyline helper wiring filename completion into the path prompt. The other
/// three helper traits are satisfied with their defaults — we only want Tab to
/// complete filesystem paths.
struct PathHelper {
    completer: rustyline::completion::FilenameCompleter,
}
impl rustyline::completion::Completer for PathHelper {
    type Candidate = rustyline::completion::Pair;
    fn complete(
        &self,
        line: &str,
        pos: usize,
        ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Self::Candidate>)> {
        self.completer.complete(line, pos, ctx)
    }
}
impl rustyline::hint::Hinter for PathHelper {
    type Hint = String;
}
impl rustyline::highlight::Highlighter for PathHelper {}
impl rustyline::validate::Validator for PathHelper {}
impl rustyline::Helper for PathHelper {}

/// Expand a leading `~` (or `~/…`) against `$HOME`.
fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

/// Turn a (possibly relative, possibly `~`-prefixed) path into an absolute one
/// without requiring it to exist — the config stores absolute paths so a later
/// `cd` on the host never changes where a project restores to.
fn to_absolute(input: &str) -> Result<String> {
    let expanded = expand_tilde(input);
    let abs = std::path::absolute(&expanded)
        .with_context(|| format!("resolving `{input}` to an absolute path"))?;
    Ok(abs.to_string_lossy().into_owned())
}

/// Prompt for a filesystem path with Tab completion. Returns `None` when stdin
/// is not a TTY (scripts/cron) or the user submits an empty line / cancels, so
/// non-interactive callers keep failing fast instead of blocking on input.
fn prompt_path(prompt: &str) -> Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let mut editor: rustyline::Editor<PathHelper, rustyline::history::DefaultHistory> =
        rustyline::Editor::new().context("initialising line editor")?;
    editor.set_helper(Some(PathHelper {
        completer: rustyline::completion::FilenameCompleter::new(),
    }));
    let line = match editor.readline(prompt) {
        Ok(l) => l,
        Err(rustyline::error::ReadlineError::Eof)
        | Err(rustyline::error::ReadlineError::Interrupted) => return Ok(None),
        Err(e) => return Err(e).context("reading path"),
    };
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(to_absolute(trimmed)?))
}

/// Path for an operation's log under `state/logs`, stamped with a UNIX
/// timestamp so successive runs don't clobber each other.
fn op_log_path(root: &Path, op: &str, project: &str) -> PathBuf {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    root.join("state/logs")
        .join(format!("{op}-{project}-{ts}.log"))
}

/// Map the `--verbose`/`--silent` flags to a borg [`Verbosity`]. `--silent`
/// wins if both are somehow set (clap makes them mutually exclusive anyway);
/// the default is a compact live progress line.
fn verbosity_from(verbose: bool, silent: bool) -> Verbosity {
    if silent {
        Verbosity::Silent
    } else if verbose {
        Verbosity::List
    } else {
        Verbosity::Progress
    }
}

/// Persist `dest` as this host's path for `project` in projects.toml.
fn save_host_path(
    projects: &mut Projects,
    root: &Root,
    project: &str,
    host: &str,
    dest: &str,
) -> Result<()> {
    if let Some(pc) = projects.projects.get_mut(project) {
        pc.hosts.insert(host.to_string(), dest.to_string());
        projects.save(&root.path)?;
        println!("saved restore path for host `{host}`: {dest}");
    }
    Ok(())
}

/// Interactive y/N confirmation on stdin.
fn confirm(prompt: &str) -> Result<bool> {
    use std::io::Write;
    print!("{prompt} [y/N] ");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .context("reading confirmation")?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// An archive mounted for the duration of one restore. Unmounting on drop means
/// an aborted, declined or failed restore cannot leave a stray FUSE mount (and
/// with it a held repository lock) behind.
struct MountGuard<'a> {
    borg: &'a Borg,
    path: PathBuf,
}

impl Drop for MountGuard<'_> {
    fn drop(&mut self) {
        let _ = self.borg.umount(&self.path);
        let _ = fs::remove_dir(&self.path);
    }
}

/// Mount `archive` so a restore can read it in place instead of extracting it.
///
/// `None` means the fast path is unavailable — no rsync, no FUSE, or borg
/// refused the mount — and the caller should fall back to extracting. That is a
/// slowdown, not an error, so the reason is reported and the restore continues.
fn try_mount<'a>(
    borg: &'a Borg,
    root: &Root,
    project: &str,
    archive: &str,
) -> Option<MountGuard<'a>> {
    // Probe the two prerequisites first: both checks are far cheaper than
    // starting borg only to have the mount fail.
    if !Path::new("/dev/fuse").exists() {
        eprintln!("note: FUSE unavailable; extracting the archive instead of mounting it");
        return None;
    }
    if !have_tool("rsync") {
        eprintln!("note: rsync not found; extracting the archive instead of mounting it");
        return None;
    }
    let path = root.path.join("state/mnt").join(project);
    // A mount or directory left over from an interrupted run would shadow this
    // one, so clear it first. Both are expected to fail when nothing is there.
    if path.exists() {
        let _ = borg.umount(&path);
        let _ = fs::remove_dir(&path);
    }
    match borg.mount(archive, &path) {
        Ok(()) => {
            println!("mounted version `{archive}` — no extraction needed");
            Some(MountGuard { borg, path })
        }
        Err(e) => {
            eprintln!("note: cannot mount the archive, extracting it instead ({e})");
            let _ = fs::remove_dir(&path);
            None
        }
    }
}

/// Apply the contents of `src` onto `dst` with rsync, deleting extraneous
/// entries when `mirror` is set.
///
/// rsync's quick check (size + mtime) skips files that already match, so only
/// the actual differences are read and written — the point of the mounted fast
/// path. It also replaces read-only files correctly, because it writes a
/// temporary alongside the target and renames over it.
///
/// Ownership is deliberately not restored (`--no-owner --no-group`): that needs
/// root, is out of scope for a per-user tool, and asking for it would make rsync
/// complain on every single file.
fn rsync_tree(
    src: &Path,
    dst: &Path,
    mirror: bool,
    verbosity: Verbosity,
    log: Option<&Path>,
) -> Result<()> {
    let mut cmd = Command::new("rsync");
    cmd.arg("--archive").arg("--no-owner").arg("--no-group");
    if mirror {
        cmd.arg("--delete");
    }
    match verbosity {
        Verbosity::Silent => {}
        Verbosity::Progress => {
            cmd.arg("--info=progress2");
        }
        Verbosity::List => {
            cmd.arg("--verbose");
        }
    }
    if let Some(p) = log {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).ok();
        }
        // rsync appends to the same op log borg writes to, so a restore's
        // record is complete however it was applied.
        cmd.arg(format!("--log-file={}", p.display()));
    }
    // Trailing slashes: copy the *contents* of `src` into `dst`, rather than
    // nesting `src` itself inside it.
    cmd.arg(format!("{}/", src.display()));
    cmd.arg(format!("{}/", dst.display()));

    let status = cmd
        .status()
        .context("failed to run `rsync` (is it installed and on PATH?)")?;
    if !status.success() {
        bail!(
            "rsync failed (exit {})",
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        );
    }
    Ok(())
}

/// Whether an executable is callable on PATH.
fn have_tool(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Recursively copy `src` into `dst`, preserving symlinks (never dereferenced),
/// permission bits and file mtimes. With `mirror`, first delete entries in `dst`
/// that are absent from `src` (at every level).
///
/// `file_type()` from `read_dir` does not follow symlinks, so a symlink is
/// recreated as a symlink rather than having its target copied — and a dangling
/// symlink no longer aborts the whole restore. Ownership is not restored (that
/// needs root and is out of scope for a per-user tool).
///
/// Read-only entries are the tricky part, and they are not exotic: every tree
/// containing a `.git` directory has plenty, since loose objects and packs are
/// mode 0444. Two rules keep those working.
///   * An existing destination entry is unlinked before being written, never
///     overwritten in place — `fs::copy` truncates the target, which fails with
///     EACCES on a read-only file. Unlinking only needs write permission on the
///     parent directory. This also means the copy always ends up with exactly
///     the source's mode instead of inheriting the old file's.
///   * A directory's own mode is applied only after its contents are written,
///     so a read-only directory in the archive cannot lock us out of filling it.
fn copy_tree(src: &Path, dst: &Path, mirror: bool) -> Result<()> {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let src_mode = fs::metadata(src)
        .with_context(|| format!("reading metadata of {}", src.display()))?
        .permissions()
        .mode()
        & 0o7777;
    if !dst.is_dir() {
        // Covers a plain file sitting where the archive has a directory.
        remove_entry(dst)?;
        fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    }
    ensure_writable_dir(dst)?;

    if mirror {
        for entry in fs::read_dir(dst)? {
            let entry = entry?;
            // symlink_metadata avoids following a symlink in `src` when testing
            // presence (a dangling link still counts as present).
            if src.join(entry.file_name()).symlink_metadata().is_err() {
                remove_entry(&entry.path())?;
            }
        }
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            let target = fs::read_link(&from)
                .with_context(|| format!("reading symlink {}", from.display()))?;
            remove_entry(&to)?;
            symlink(&target, &to)
                .with_context(|| format!("recreating symlink {}", to.display()))?;
        } else if ft.is_dir() {
            copy_tree(&from, &to, mirror)?;
        } else {
            remove_entry(&to)?;
            fs::copy(&from, &to)
                .with_context(|| format!("copying {} -> {}", from.display(), to.display()))?;
            // Best-effort mtime preservation (ignore failures on odd
            // filesystems). The handle is opened read-only on purpose: futimens
            // accepts that for a file we own, whereas opening a 0444 copy for
            // writing would fail and silently drop the mtime.
            if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                if let Ok(f) = fs::File::open(&to) {
                    let _ = f.set_modified(mtime);
                }
            }
        }
    }
    // Last, so the directory stayed writable while we were filling it.
    fs::set_permissions(dst, fs::Permissions::from_mode(src_mode))
        .with_context(|| format!("setting mode on {}", dst.display()))?;
    Ok(())
}

/// Delete everything under `dst` that `archived` does not list — the `--mirror`
/// half of a staging-free restore. `archived` holds every path in the archive
/// relative to its content root, which is exactly what walking a staged tree
/// would have told us; borg lists the root itself as `"."`, which is not an
/// entry to match against.
fn prune_absent(dst: &Path, archived: &[String]) -> Result<()> {
    let keep: HashSet<PathBuf> = archived
        .iter()
        .filter(|p| p.as_str() != ".")
        .map(PathBuf::from)
        .collect();
    prune_level(dst, Path::new(""), &keep)
}

fn prune_level(dir: &Path, rel: &Path, keep: &HashSet<PathBuf>) -> Result<()> {
    ensure_writable_dir(dir)?;
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let child = rel.join(entry.file_name());
        if !keep.contains(&child) {
            remove_entry(&entry.path())?;
        } else if entry.file_type()?.is_dir() {
            // `file_type` does not dereference, so a symlink is never descended
            // into — a linked-to tree outside the project stays untouched.
            prune_level(&entry.path(), &child, keep)?;
        }
    }
    Ok(())
}

/// Unlink whatever is at `path` — file, symlink or whole directory tree. A
/// missing path is not an error.
///
/// Used instead of `fs::remove_dir_all`, which cannot delete through a
/// read-only directory: removing an entry needs write+exec on its *parent*, and
/// restored trees may well contain a 0555 directory.
fn remove_entry(path: &Path) -> Result<()> {
    let md = match fs::symlink_metadata(path) {
        Ok(md) => md,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading metadata of {}", path.display())),
    };
    if !md.is_dir() {
        return fs::remove_file(path).with_context(|| format!("removing {}", path.display()));
    }
    ensure_writable_dir(path)?;
    for entry in fs::read_dir(path).with_context(|| format!("reading {}", path.display()))? {
        remove_entry(&entry?.path())?;
    }
    fs::remove_dir(path).with_context(|| format!("removing {}", path.display()))
}

/// Give the owner write+exec on `dir` if they lack it, so entries inside can be
/// created, replaced or unlinked. Callers that recreate a tree restore the
/// intended mode themselves once the contents are in place.
fn ensure_writable_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(dir)
        .with_context(|| format!("reading metadata of {}", dir.display()))?
        .permissions()
        .mode()
        & 0o7777;
    if mode & 0o300 != 0o300 {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o300))
            .with_context(|| format!("making {} writable", dir.display()))?;
    }
    Ok(())
}

fn human_secs(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

fn print_tool(name: &str) {
    let version = Command::new(name)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "(not found)".to_string());
    println!("{name}: {version}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::borg::Archive;

    fn archives(names: &[&str]) -> Vec<Archive> {
        names
            .iter()
            .map(|n| Archive {
                name: n.to_string(),
                start: String::new(),
            })
            .collect()
    }

    #[test]
    fn resolve_version_latest_index_name() {
        let a = archives(&["h-1", "h-2", "h-3"]);
        assert_eq!(resolve_version(&a, None).unwrap().name, "h-3");
        assert_eq!(resolve_version(&a, Some("latest")).unwrap().name, "h-3");
        assert_eq!(resolve_version(&a, Some("1")).unwrap().name, "h-1");
        assert_eq!(resolve_version(&a, Some("h-2")).unwrap().name, "h-2");
        assert!(resolve_version(&a, Some("9")).is_err());
        assert!(resolve_version(&a, Some("nope")).is_err());
        assert!(resolve_version(&[], Some("latest")).is_err());
    }

    #[test]
    fn keep_args_builds_flags() {
        let k = Keep {
            last: Some(30),
            ..Default::default()
        };
        assert_eq!(
            keep_args(&k),
            vec!["--keep-last".to_string(), "30".to_string()]
        );
        let k = Keep {
            daily: Some(7),
            weekly: Some(4),
            ..Default::default()
        };
        assert_eq!(
            keep_args(&k),
            vec![
                "--keep-daily".to_string(),
                "7".to_string(),
                "--keep-weekly".to_string(),
                "4".to_string()
            ]
        );
        assert!(keep_args(&Keep::default()).is_empty());
    }

    /// Build a `src`/`dst` pair under a fresh temp dir.
    fn trees() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        (tmp, src, dst)
    }

    fn write_mode(path: &Path, content: &str, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn copy_tree_replaces_read_only_file() {
        // Git loose objects and packs are mode 0444, so a restore over an
        // existing checkout hits this on essentially every project: truncating
        // such a file in place fails with EACCES.
        let (tmp, src, dst) = trees();
        write_mode(&src.join("obj"), "new", 0o444);
        write_mode(&dst.join("obj"), "old", 0o444);

        copy_tree(&src, &dst, false).unwrap();

        assert_eq!(fs::read_to_string(dst.join("obj")).unwrap(), "new");
        assert_eq!(mode_of(&dst.join("obj")), 0o444, "source mode is preserved");
        remove_entry(tmp.path()).unwrap();
    }

    #[test]
    fn copy_tree_fills_read_only_directory() {
        use std::os::unix::fs::PermissionsExt;

        let (tmp, src, dst) = trees();
        let ro = src.join("ro");
        fs::create_dir(&ro).unwrap();
        write_mode(&ro.join("f"), "content", 0o444);
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();

        copy_tree(&src, &dst, false).unwrap();

        assert_eq!(fs::read_to_string(dst.join("ro/f")).unwrap(), "content");
        assert_eq!(
            mode_of(&dst.join("ro")),
            0o555,
            "the directory mode is applied after its contents"
        );
        remove_entry(tmp.path()).unwrap();
    }

    #[test]
    fn copy_tree_mirror_deletes_inside_read_only_directory() {
        use std::os::unix::fs::PermissionsExt;

        let (tmp, src, dst) = trees();
        fs::create_dir(src.join("d")).unwrap();
        fs::write(src.join("d/keep"), "k").unwrap();
        fs::create_dir(dst.join("d")).unwrap();
        fs::write(dst.join("d/keep"), "k").unwrap();
        fs::write(dst.join("d/stale"), "s").unwrap();
        fs::set_permissions(dst.join("d"), fs::Permissions::from_mode(0o555)).unwrap();

        copy_tree(&src, &dst, true).unwrap();

        assert!(dst.join("d/keep").exists());
        assert!(!dst.join("d/stale").exists(), "mirror removes extra files");
        remove_entry(tmp.path()).unwrap();
    }

    #[test]
    fn copy_tree_replaces_a_file_where_the_archive_has_a_directory() {
        let (tmp, src, dst) = trees();
        fs::create_dir(src.join("x")).unwrap();
        fs::write(src.join("x/inner"), "i").unwrap();
        fs::write(dst.join("x"), "was a file").unwrap();

        copy_tree(&src, &dst, false).unwrap();

        assert_eq!(fs::read_to_string(dst.join("x/inner")).unwrap(), "i");
        remove_entry(tmp.path()).unwrap();
    }

    #[test]
    fn remove_entry_deletes_through_read_only_directories() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let tree = tmp.path().join("tree");
        fs::create_dir_all(tree.join("a/b")).unwrap();
        write_mode(&tree.join("a/b/f"), "x", 0o444);
        fs::set_permissions(tree.join("a/b"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(tree.join("a"), fs::Permissions::from_mode(0o555)).unwrap();
        assert!(
            fs::remove_dir_all(&tree).is_err(),
            "precondition: the plain version cannot do this"
        );

        remove_entry(&tree).unwrap();

        assert!(!tree.exists());
        // A missing path is not an error.
        remove_entry(&tree).unwrap();
    }

    #[test]
    fn prune_absent_removes_unarchived_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let dst = tmp.path().join("dst");
        fs::create_dir_all(dst.join("keep/inner")).unwrap();
        fs::create_dir_all(dst.join("gone/deep")).unwrap();
        fs::write(dst.join("keep/inner/f"), "f").unwrap();
        fs::write(dst.join("keep/extra"), "e").unwrap();
        fs::write(dst.join("gone/deep/g"), "g").unwrap();
        fs::write(dst.join("loose"), "l").unwrap();

        // Exactly what `borg list` reports for such an archive.
        let archived = [".", "keep", "keep/inner", "keep/inner/f", "loose"]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        prune_absent(&dst, &archived).unwrap();

        assert!(dst.join("keep/inner/f").exists());
        assert!(dst.join("loose").exists());
        assert!(!dst.join("keep/extra").exists(), "nested extra file");
        assert!(!dst.join("gone").exists(), "whole unarchived subtree");
    }

    #[test]
    fn validate_project_name_rules() {
        assert!(validate_project_name("ok_name-1.2").is_ok());
        assert!(validate_project_name("../evil").is_err());
        assert!(validate_project_name(".hidden").is_err());
        assert!(validate_project_name("").is_err());
        assert!(validate_project_name("a/b").is_err());
        assert!(validate_project_name("_meta").is_err(), "reserved");
        assert!(
            validate_project_name("_anything").is_err(),
            "reserved prefix"
        );
    }
}
