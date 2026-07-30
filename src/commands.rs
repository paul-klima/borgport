//! Command handlers. Phase 1 wired: doctor/status/list-projects/completion.
//! Phase 2 wired: init/unlock/lock. The rest are `pending` stubs.

use anyhow::{bail, Context, Result};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{GlobalConfig, Projects};
use crate::root::{self, UuidCheck};
use crate::session;
use crate::vault::Vault;

/// Default session lifetime when config has no `agent_timeout`.
const DEFAULT_TTL: u64 = 900;

/// Uniform "not implemented yet" result for stubbed commands.
pub fn pending(cmd: &str, phase: u8) -> Result<()> {
    bail!("`{cmd}` is not implemented yet (planned for phase {phase})")
}

/// Current hostname (Linux), used to key the per-project whitelist.
pub fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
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
            id: random_id(),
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

/// `borgport lock` — wipe the cached session.
pub fn lock() -> Result<()> {
    let root = root::find()?;
    session::clear(&root.marker.id)?;
    println!("locked");
    Ok(())
}

// --- phase 1: diagnostics & listings -----------------------------------

/// `borgport doctor` — tool versions and environment diagnostics.
pub fn doctor() -> Result<()> {
    println!("borgport {}", env!("CARGO_PKG_VERSION"));
    println!("host: {}", hostname());
    print_tool("borg");
    print_tool("age");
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
    list_projects_at(&root.path)
}

/// `borgport list-projects` — projects and their availability on this host.
pub fn list_projects() -> Result<()> {
    let root = root::find()?;
    list_projects_at(&root.path)
}

fn list_projects_at(root: &Path) -> Result<()> {
    let projects = Projects::load(root)?;
    let _global = GlobalConfig::load(root)?; // validated; defaults used in later phases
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

fn ttl_from_config(root: &Path) -> u64 {
    GlobalConfig::load(root)
        .ok()
        .and_then(|c| c.settings.agent_timeout)
        .and_then(|s| session::parse_ttl(&s).ok())
        .unwrap_or(DEFAULT_TTL)
}

fn random_id() -> String {
    let mut buf = [0u8; 16];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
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
