//! `project …` and `machine …`.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

use crate::cli::{ExcludeCmd, MachineCmd, ProjectCmd};
use crate::config::{Keep, Machines, Project, Projects, Status};
use crate::fsutil;
use crate::stick::{confirm_destructive, Ctx};
use crate::util;
use crate::vault::ProjectSecret;

pub fn project(cmd: ProjectCmd) -> Result<()> {
    match cmd {
        ProjectCmd::Add { name, path } => add(name, path),
        ProjectCmd::List => list(),
        ProjectCmd::Move { project, new_path } => move_(project, new_path),
        ProjectCmd::Rename { project, new_name } => rename(project, new_name),
        ProjectCmd::Archive { project } => set_status(project, Status::Archived),
        ProjectCmd::Unarchive { project } => set_status(project, Status::Active),
        ProjectCmd::Delete { project } => delete(project),
        ProjectCmd::Exclude { cmd } => exclude(cmd),
        ProjectCmd::Keep {
            project,
            all_days,
            daily_days,
            weekly_weeks,
            monthly_months,
            safety_days,
            safety_min,
            reset,
        } => keep(
            project,
            [
                all_days,
                daily_days,
                weekly_weeks,
                monthly_months,
                safety_days,
                safety_min,
            ],
            reset,
        ),
    }
}

/// A path that must not overlap another project's folder on this machine.
fn check_overlap(ctx: &Ctx, path: &Path, except: Option<&str>) -> Result<()> {
    for (n, p) in &ctx.projects.projects {
        if Some(n.as_str()) == except {
            continue;
        }
        if let Some(other) = p.paths.get(&ctx.machine) {
            if path.starts_with(other) || other.starts_with(path) {
                bail!(
                    "{} overlaps the folder of project `{n}` ({})",
                    path.display(),
                    other.display()
                );
            }
        }
    }
    Ok(())
}

pub fn add(name: Option<String>, path: Option<String>) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let path: PathBuf = match path {
        Some(p) => fsutil::to_absolute(&p)?,
        None => std::env::current_dir().context("reading current directory")?,
    };
    // Resolve symlinks, so one folder can't become two projects.
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    fsutil::check_workspace_path(&path, &ctx.stick.root)?;
    if !path.is_dir() {
        bail!("{} is not an existing folder", path.display());
    }
    let name = match name {
        Some(n) => n,
        None => path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .context(
                "can't derive a name from the folder — give one: borgport project add <name>",
            )?,
    };
    if !util::valid_name(&name) {
        bail!("invalid project name `{name}` (letters, digits, '.', '_', '-'; not starting with '.', '_' or '-')");
    }
    let _lock = ctx.stick.lock()?;
    ctx.reload_projects()?;
    if let Some(existing) = ctx.projects.projects.get(&name) {
        if existing.paths.get(&ctx.machine) == Some(&path) {
            bail!(
                "{} already is the project `{name}` — `borgport save` saves it",
                path.display()
            );
        }
        bail!("project `{name}` already exists — on another PC? fetch it: borgport get {name} --path {}", path.display());
    }
    check_overlap(&ctx, &path, None)?;
    let (mut vault, master) = ctx.vault_for_change()?;
    let repo = ctx.stick.repo(&name);
    let passphrase = util::random_hex(32)?;
    let keyfile = crate::borg::init_repo(&ctx.stick.root, &repo, &passphrase, &ctx.cfg)?;
    vault.projects.insert(
        name.clone(),
        ProjectSecret {
            borg_passphrase: passphrase,
            keyfile,
        },
    );
    if let Err(e) = vault.save(&ctx.stick.vault_path(), &master) {
        let _ = fsutil::remove_entry(&repo);
        return Err(e);
    }
    let mut proj = Project {
        created: util::now(),
        ..Default::default()
    };
    proj.paths.insert(ctx.machine.clone(), path.clone());
    let excludes = proj.excludes(&ctx.cfg);
    ctx.projects.projects.insert(name.clone(), proj);
    ctx.projects.save(&ctx.stick.root)?;
    ctx.refresh_session(&vault)?;
    println!("added project `{name}` → {}", path.display());
    println!("never saved: {}", excludes.join(", "));
    println!("  (change with `borgport project exclude add|rm {name} <pattern>`)");
    println!("next: borgport save {name}");
    Ok(())
}

fn list() -> Result<()> {
    let ctx = Ctx::open()?;
    if ctx.projects.projects.is_empty() {
        println!("no projects — inside a project folder run: borgport project add");
        return Ok(());
    }
    let w = ctx
        .projects
        .projects
        .keys()
        .map(String::len)
        .max()
        .unwrap_or(7)
        .max(7);
    println!(
        "{:<w$}  {:<8}  {:<5}  FOLDER ON THIS PC",
        "PROJECT", "STATUS", "PCs"
    );
    for (n, p) in &ctx.projects.projects {
        let here = p
            .paths
            .get(&ctx.machine)
            .map(|x| x.display().to_string())
            .unwrap_or_else(|| "– (get it: borgport get ".to_string() + n + ")");
        let status = match p.status {
            Status::Active => "active",
            Status::Archived => "archived",
        };
        println!("{n:<w$}  {status:<8}  {:<5}  {here}", p.paths.len());
    }
    Ok(())
}

fn move_(project: String, new_path: String) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let path = fsutil::to_absolute(&new_path)?;
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    fsutil::check_workspace_path(&path, &ctx.stick.root)?;
    let _lock = ctx.stick.lock()?;
    ctx.reload_projects()?;
    ctx.projects.get(&project)?;
    check_overlap(&ctx, &path, Some(&project))?;
    let machine = ctx.machine.clone();
    ctx.projects
        .get_mut(&project)?
        .paths
        .insert(machine, path.clone());
    ctx.projects.save(&ctx.stick.root)?;
    println!("`{project}` on this PC is now at {}", path.display());
    if !path.exists() {
        println!("(the folder doesn't exist yet — `borgport get {project}` fills it)");
    } else {
        println!("check it: borgport status {project}");
    }
    Ok(())
}

fn rename(project: String, new_name: String) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    if !util::valid_name(&new_name) {
        bail!("invalid project name `{new_name}`");
    }
    let _lock = ctx.stick.lock()?;
    ctx.reload_projects()?;
    ctx.projects.get(&project)?;
    if ctx.projects.projects.contains_key(&new_name) {
        bail!("project `{new_name}` already exists");
    }
    let (mut vault, master) = ctx.vault_for_change()?;
    let secret = vault
        .projects
        .remove(&project)
        .context("project key missing from vault")?;
    vault.projects.insert(new_name.clone(), secret);
    std::fs::rename(ctx.stick.repo(&project), ctx.stick.repo(&new_name))
        .context("renaming repository")?;
    if ctx.stick.meta_dir(&project).exists() {
        std::fs::rename(ctx.stick.meta_dir(&project), ctx.stick.meta_dir(&new_name))
            .context("renaming meta data")?;
    }
    vault.save(&ctx.stick.vault_path(), &master)?;
    let p = ctx.projects.projects.remove(&project).unwrap();
    ctx.projects.projects.insert(new_name.clone(), p);
    ctx.projects.save(&ctx.stick.root)?;
    ctx.refresh_session(&vault)?;
    println!("renamed `{project}` → `{new_name}` (folders on your PCs keep their names)");
    Ok(())
}

fn set_status(project: String, status: Status) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    let _lock = ctx.stick.lock()?;
    ctx.reload_projects()?;
    let p = ctx.projects.get_mut(&project)?;
    if p.status == status {
        println!(
            "`{project}` is already {}",
            if status == Status::Active {
                "active"
            } else {
                "archived"
            }
        );
        return Ok(());
    }
    p.status = status;
    ctx.projects.save(&ctx.stick.root)?;
    match status {
        Status::Archived => println!(
            "archived `{project}` — hidden from the overview and `save --all`; versions kept"
        ),
        Status::Active => println!("`{project}` is active again"),
    }
    Ok(())
}

fn delete(project: String) -> Result<()> {
    let mut ctx = Ctx::open()?;
    ctx.stick.require_primary()?;
    ctx.projects.get(&project)?;
    let size = fsutil::dir_size(&ctx.stick.repo(&project));
    let (mut vault, master) = confirm_destructive(
        &ctx,
        &format!(
            "This deletes project `{project}` and ALL its versions ({}) from the stick.\n\
             Folders on your PCs are not touched.",
            crate::output::bytes(size)
        ),
        &project,
    )?;
    let _lock = ctx.stick.lock()?;
    ctx.reload_projects()?;
    fsutil::remove_entry(&ctx.stick.repo(&project))?;
    fsutil::remove_entry(&ctx.stick.meta_dir(&project))?;
    vault.projects.remove(&project);
    vault.save(&ctx.stick.vault_path(), &master)?;
    ctx.projects.projects.remove(&project);
    ctx.projects.save(&ctx.stick.root)?;
    ctx.refresh_session(&vault)?;
    println!("deleted project `{project}`");
    Ok(())
}

fn exclude(cmd: ExcludeCmd) -> Result<()> {
    let mut ctx = Ctx::open()?;
    match cmd {
        ExcludeCmd::List { project } => {
            let name = ctx.resolve_project(project)?;
            let p = ctx.projects.get(&name)?;
            println!("never saved for `{name}` (globs relative to the project folder):");
            if p.excludes(&ctx.cfg).is_empty() && p.include.is_empty() {
                println!("  (nothing)");
            }
            for e in p.excludes(&ctx.cfg) {
                let origin = if p.exclude.contains(&e) {
                    "project"
                } else {
                    "default"
                };
                println!("  {e:<30} ({origin})");
            }
            for i in &p.include {
                println!("  {i:<30} (default — switched off for this project)");
            }
            println!(
                "this project:  borgport project exclude add|rm {name} <pattern>\n\
                 all projects:  [defaults] exclude in {}",
                ctx.stick.root.join("config.toml").display()
            );
        }
        ExcludeCmd::Add { project, pattern } => {
            ctx.stick.require_primary()?;
            crate::scan::validate_glob(&pattern)?;
            let _lock = ctx.stick.lock()?;
            ctx.reload_projects()?;
            let p = ctx.projects.get_mut(&project)?;
            p.include.retain(|i| i != &pattern);
            if !p.exclude.contains(&pattern) && !ctx.cfg.defaults.exclude.contains(&pattern) {
                p.exclude.push(pattern.clone());
            }
            ctx.projects.save(&ctx.stick.root)?;
            println!("`{project}`: `{pattern}` will not be saved from now on (existing versions keep it)");
            if !pattern.contains('/') && !pattern.starts_with("**") {
                println!(
                    "  note: this matches only at the top level — use `**/{pattern}` for any depth"
                );
            }
        }
        ExcludeCmd::Rm { project, pattern } => {
            ctx.stick.require_primary()?;
            let _lock = ctx.stick.lock()?;
            ctx.reload_projects()?;
            let is_default = ctx.cfg.defaults.exclude.contains(&pattern);
            let p = ctx.projects.get_mut(&project)?;
            let had = p.exclude.contains(&pattern);
            p.exclude.retain(|e| e != &pattern);
            if is_default && !p.include.contains(&pattern) {
                p.include.push(pattern.clone());
            } else if !had {
                bail!("`{pattern}` is not excluded for `{project}` (see `borgport project exclude list {project}`)");
            }
            ctx.projects.save(&ctx.stick.root)?;
            println!("`{project}`: `{pattern}` will be saved from now on");
        }
    }
    Ok(())
}

fn keep(project: Option<String>, set: [Option<u32>; 6], reset: bool) -> Result<()> {
    let mut ctx = Ctx::open()?;
    let project = ctx.resolve_project(project)?;
    let changing = reset || set.iter().any(Option::is_some);
    if changing {
        ctx.stick.require_primary()?;
        let _lock = ctx.stick.lock()?;
        ctx.reload_projects()?;
        let default = ctx.cfg.defaults.keep.clone();
        let p = ctx.projects.get_mut(&project)?;
        if reset {
            p.keep = None;
        } else {
            let mut k: Keep = p.keep.clone().unwrap_or(default);
            let fields = [
                &mut k.all_days,
                &mut k.daily_days,
                &mut k.weekly_weeks,
                &mut k.monthly_months,
                &mut k.safety_days,
                &mut k.safety_min,
            ];
            for (f, v) in fields.into_iter().zip(set) {
                if let Some(v) = v {
                    *f = v;
                }
            }
            p.keep = Some(k);
        }
        ctx.projects.save(&ctx.stick.root)?;
    }
    let p = ctx.projects.get(&project)?;
    let (k, origin) = match &p.keep {
        Some(k) => (k.clone(), "set for this project".to_string()),
        None => (
            ctx.cfg.defaults.keep.clone(),
            format!(
                "default from {}",
                ctx.stick.root.join("config.toml").display()
            ),
        ),
    };
    println!("`{project}` — `borgport cleanup` keeps, per PC ({origin}):");
    println!(
        "  every version of the last {} days       --all-days",
        k.all_days
    );
    println!(
        "  then one per day for {} days            --daily-days",
        k.daily_days
    );
    println!(
        "  then one per week for {} weeks          --weekly-weeks",
        k.weekly_weeks
    );
    println!(
        "  then one per month for {} months        --monthly-months",
        k.monthly_months
    );
    println!(
        "  safety versions: {} days, newest {} always  --safety-days / --safety-min",
        k.safety_days, k.safety_min
    );
    println!("  always: each PC's newest version and every PC's current version");
    if !changing {
        println!("change: borgport project keep {project} --monthly-months 60   (back to default: --reset)");
    }
    Ok(())
}

// --- machines ------------------------------------------------------------

pub fn machine(cmd: MachineCmd) -> Result<()> {
    let ctx = Ctx::open()?;
    match cmd {
        MachineCmd::List => {
            println!(
                "{:<16} {:<20} {:<12} PROJECTS",
                "PC", "HOSTNAME", "LAST SEEN"
            );
            for (id, m) in &ctx.machines.machines {
                let n = ctx
                    .projects
                    .projects
                    .values()
                    .filter(|p| p.paths.contains_key(id))
                    .count();
                let me = if *id == ctx.machine {
                    "  ← this PC"
                } else {
                    ""
                };
                println!(
                    "{:<16} {:<20} {:<12} {n}{me}",
                    m.label,
                    m.hostname,
                    crate::output::age(m.last_seen)
                );
            }
        }
        MachineCmd::Rename { old, new } => {
            ctx.stick.require_primary()?;
            if !util::valid_name(&new) {
                bail!("invalid name `{new}`");
            }
            let _lock = ctx.stick.lock()?;
            let mut ms = Machines::load(&ctx.stick.root)?;
            if ms.by_label(&new).is_some() {
                bail!("`{new}` is already used");
            }
            let id = ms
                .by_label(&old)
                .with_context(|| format!("unknown PC `{old}` (see `borgport machine list`)"))?
                .to_string();
            ms.machines.get_mut(&id).unwrap().label = new.clone();
            ms.save(&ctx.stick.root)?;
            println!("renamed PC `{old}` → `{new}` (old versions show the new name)");
        }
        MachineCmd::Forget { label } => {
            ctx.stick.require_primary()?;
            let id = ctx
                .machines
                .by_label(&label)
                .with_context(|| format!("unknown PC `{label}`"))?
                .to_string();
            if id == ctx.machine {
                println!("note: that's this PC — it will register again next time");
            }
            if !util::confirm(&format!(
                "Forget PC `{label}` (its folders and positions; versions stay)?"
            ))? {
                bail!(crate::output::Exit::declined("nothing changed"));
            }
            let _lock = ctx.stick.lock()?;
            let mut ms = Machines::load(&ctx.stick.root)?;
            ms.machines.remove(&id);
            ms.save(&ctx.stick.root)?;
            let mut ps = Projects::load(&ctx.stick.root)?;
            for (name, p) in ps.projects.iter_mut() {
                p.paths.remove(&id);
                for sub in ["ws", "wsidx", "journal"] {
                    let _ = std::fs::remove_file(
                        ctx.stick.meta_dir(name).join(sub).join(format!("{id}.age")),
                    );
                }
            }
            ps.save(&ctx.stick.root)?;
            println!("forgot PC `{label}`");
        }
    }
    Ok(())
}
