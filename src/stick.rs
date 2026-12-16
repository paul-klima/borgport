//! The stick: discovery, layout, machine identity and the per-command
//! context (config, projects, machines, vault access).

use anyhow::{bail, Context, Result};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::config::{Config, Machine, Machines, Projects, Role, StickInfo};
use crate::fsutil::{self, StickLock};
use crate::meta::Meta;
use crate::output::Exit;
use crate::util;
use crate::vault::Vault;

/// Name of the stick directory inside the mount (`<mount>/borgport`).
pub const DIR_NAME: &str = "borgport";

pub struct Stick {
    pub root: PathBuf,
    pub info: StickInfo,
    /// Highest generation of this stick set this PC has seen (a promoted
    /// copy raises it; an older stick is then refused for writing).
    pub seen_generation: u32,
}

/// Does `dir` look like a stick root?
pub fn is_root(dir: &Path) -> bool {
    dir.join("stick.toml").is_file()
}

/// Locate the stick: `$BORGPORT_ROOT`, the directory of the running binary
/// (it lives on the stick), or a `borgport/` folder on a mounted medium.
pub fn locate() -> Result<PathBuf> {
    if let Some(r) = std::env::var_os("BORGPORT_ROOT") {
        let p = PathBuf::from(r);
        return check_dir(&p).map(|_| p);
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.canonicalize().ok())
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        for cand in [dir.clone(), dir.join(".."), dir.join("../..")] {
            if is_root(&cand) {
                return Ok(cand.canonicalize().unwrap_or(cand));
            }
        }
    }
    let user = std::env::var("USER").unwrap_or_default();
    let mut found = Vec::new();
    for base in [
        format!("/run/media/{user}"),
        format!("/media/{user}"),
        "/media".into(),
        "/mnt".into(),
    ] {
        let Ok(rd) = std::fs::read_dir(&base) else {
            continue;
        };
        for e in rd.flatten() {
            let cand = e.path().join(DIR_NAME);
            if is_root(&cand) {
                found.push(cand);
            }
        }
    }
    match found.len() {
        0 => bail!(
            "no borgport stick found — plug it in (and unlock LUKS), or run the borgport binary on the stick.\n\
             New stick? Run `borgport setup <mount>/borgport`."
        ),
        1 => Ok(found.remove(0)),
        _ => bail!(
            "several borgport sticks are mounted ({}) — run the binary from the one you mean, or set BORGPORT_ROOT",
            found.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")
        ),
    }
}

fn check_dir(p: &Path) -> Result<()> {
    if p.join(".borgport-root").exists() && !is_root(p) {
        bail!(
            "{} is a stick from borgport 0.3 or older; this version uses a new, incompatible layout.\n\
             Set up a fresh stick with `borgport setup`.",
            p.display()
        );
    }
    if !is_root(p) {
        bail!("{} is not a borgport stick (no stick.toml)", p.display());
    }
    Ok(())
}

impl Stick {
    pub fn open() -> Result<Stick> {
        let root = locate()?;
        check_dir(&root)?;
        check_owner(&root)?;
        let info = StickInfo::load(&root)?;
        // Tools bundled on the stick (borg, delta, …) win over the host's.
        let bin = root.join("bin");
        if bin.is_dir() {
            let mut paths = vec![bin];
            if let Some(p) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&p));
            }
            if let Ok(joined) = std::env::join_paths(paths) {
                std::env::set_var("PATH", joined);
            }
        }
        let seen_generation = remember_generation(&info);
        crate::cmd::shellcmd::refresh_installed();
        Ok(Stick {
            root,
            info,
            seen_generation,
        })
    }

    pub fn lock(&self) -> Result<StickLock> {
        StickLock::acquire(&self.root.join("state/lock"))
    }

    pub fn vault_path(&self) -> PathBuf {
        self.root.join("vault.age")
    }
    pub fn repo(&self, project: &str) -> PathBuf {
        self.root.join("repos").join(project)
    }
    pub fn meta_dir(&self, project: &str) -> PathBuf {
        self.root.join("meta").join(project)
    }

    /// Refuse writes on a replica.
    pub fn require_primary(&self) -> Result<()> {
        if self.info.role == Role::Replica {
            bail!(
                "this is a replica (made by `stick clone`) — it is read-only.\n\
                 Use the primary stick, or if the primary is lost: `borgport stick promote`."
            );
        }
        if self.seen_generation > self.info.generation {
            bail!(
                "this stick was replaced: this PC has used a promoted copy of it (generation {} > {}).\n\
                 Saving here would create a second, conflicting primary. Use the new primary, and\n\
                 refresh this stick from it: borgport stick clone {}   (run on the new primary)",
                self.seen_generation,
                self.info.generation,
                self.root.parent().unwrap_or(&self.root).display()
            );
        }
        Ok(())
    }
}

/// The stick must belong to us. Different uid on this PC → explain and
/// suggest sudo (a recursive chown would just break the other PCs).
fn check_owner(root: &Path) -> Result<()> {
    let me = rustix::process::geteuid().as_raw();
    let owner = std::fs::metadata(root.join("stick.toml"))
        .map(|m| m.uid())
        .unwrap_or(me);
    if owner == me || me == 0 {
        return Ok(());
    }
    let args: Vec<String> = std::env::args().collect();
    bail!(
        "this stick belongs to user id {owner}, but you are user id {me} on this PC.\n\
         borgport keeps the stick owner-only, so it can't be used as-is here. Options:\n  \
         • run it as that uid:   sudo -u '#{owner}' -E {}\n  \
         • or give your user the same uid on all PCs (recommended long-term)",
        args.join(" ")
    )
}

// --- machine identity --------------------------------------------------

fn machine_source() -> String {
    if let Ok(v) = std::env::var("BORGPORT_TEST_MACHINE_ID") {
        return v;
    }
    for p in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(s) = std::fs::read_to_string(p) {
            let s = s.trim().to_string();
            if !s.is_empty() {
                let salt = salt_path().and_then(|p| std::fs::read_to_string(p).ok());
                return match salt {
                    Some(salt) => format!("{s}:{}", salt.trim()),
                    None => s,
                };
            }
        }
    }
    util::hostname()
}

/// Record the stick generation in this PC's config; returns the highest
/// generation seen for this stick set (best effort: no HOME, no record).
pub fn remember_generation(info: &StickInfo) -> u32 {
    let Some(home) = std::env::var_os("HOME") else {
        return info.generation;
    };
    let file = PathBuf::from(home)
        .join(".config/borgport")
        .join(format!("generation-{}", info.set_id));
    let seen: u32 = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    if info.generation > seen {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ =
            crate::fsutil::atomic_write(&file, format!("{}\n", info.generation).as_bytes(), 0o600);
    }
    seen.max(info.generation)
}

/// Host-side salt, written only when a cloned VM must be told apart.
fn salt_path() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/borgport/machine-salt"))
}

/// Stable id of this machine for a stick set.
pub fn machine_id(set_id: &str) -> String {
    let h = blake3::hash(format!("{}\0{set_id}", machine_source()).as_bytes());
    util::hex(&h.as_bytes()[..8])
}

fn root_fs_uuid() -> Option<String> {
    let out = std::process::Command::new("findmnt")
        .args(["-no", "UUID", "--target", "/"])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Derive a label from the hostname: lowercase, safe chars, unique.
fn default_label(machines: &Machines) -> String {
    let mut base: String = util::hostname()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    base = base.trim_matches('-').to_string();
    if base.is_empty() {
        base = "pc".into();
    }
    let mut label = base.clone();
    let mut n = 2;
    while machines.by_label(&label).is_some() {
        label = format!("{base}-{n}");
        n += 1;
    }
    label
}

// --- per-command context -----------------------------------------------

pub struct Ctx {
    pub stick: Stick,
    pub cfg: Config,
    pub projects: Projects,
    pub machines: Machines,
    pub machine: String,
}

impl Ctx {
    /// Open the stick and register this machine if it's new (asks for a label
    /// on a terminal). Read-only commands on a replica still work.
    pub fn open() -> Result<Ctx> {
        let stick = Stick::open()?;
        crate::tmp::sweep(Some(&stick.root));
        let cfg = Config::load(&stick.root)?;
        let projects = Projects::load(&stick.root)?;
        let machines = Machines::load(&stick.root)?;
        let machine = machine_id(&stick.info.set_id);
        let mut ctx = Ctx {
            stick,
            cfg,
            projects,
            machines,
            machine,
        };
        ctx.register_machine()?;
        Ok(ctx)
    }

    fn register_machine(&mut self) -> Result<()> {
        let host = util::hostname();
        let now = util::now();
        let fs_uuid = root_fs_uuid();
        if let Some(m) = self.machines.machines.get(&self.machine) {
            let looks_cloned = m.hostname != host
                && m.root_fs_uuid.is_some()
                && fs_uuid.is_some()
                && m.root_fs_uuid != fs_uuid;
            if looks_cloned && util::stdin_is_tty() && self.stick.info.role == Role::Primary {
                println!(
                    "This PC has the same machine id as `{}` (hostname was `{}`, now `{host}`).",
                    m.label, m.hostname
                );
                if !util::confirm_default_yes("Is this the same machine (renamed or reinstalled)?")?
                {
                    self.split_cloned_machine()?;
                    return self.register_machine();
                }
            }
            let stale =
                m.hostname != host || now - m.last_seen > 86_400 || m.root_fs_uuid != fs_uuid;
            if stale && self.stick.info.role == Role::Primary {
                {
                    let _lock = self.stick.lock()?;
                    let mut fresh = Machines::load(&self.stick.root)?;
                    if let Some(m) = fresh.machines.get_mut(&self.machine) {
                        m.hostname = host;
                        m.last_seen = now;
                        m.root_fs_uuid = fs_uuid;
                    }
                    fresh.save(&self.stick.root)?;
                    self.machines = fresh;
                }
            }
            return Ok(());
        }
        if self.stick.info.role == Role::Replica {
            return Ok(()); // read-only: unknown machines just show a short id
        }
        let _lock = self.stick.lock()?;
        let mut fresh = Machines::load(&self.stick.root)?;
        if !fresh.machines.contains_key(&self.machine) {
            let suggested = default_label(&fresh);
            let label = if util::stdin_is_tty() {
                println!("This PC is new to this stick.");
                loop {
                    let a = util::prompt_line(&format!("Name for this PC [{suggested}]: "))?
                        .unwrap_or_default();
                    let a = if a.is_empty() { suggested.clone() } else { a };
                    if !util::valid_name(&a) {
                        println!("  use letters, digits, '-', '_' or '.'");
                    } else if fresh.by_label(&a).is_some() {
                        println!("  `{a}` is already used by another PC");
                    } else {
                        break a;
                    }
                }
            } else {
                suggested
            };
            fresh.machines.insert(
                self.machine.clone(),
                Machine {
                    label: label.clone(),
                    hostname: host,
                    root_fs_uuid: fs_uuid,
                    last_seen: now,
                },
            );
            fresh.save(&self.stick.root)?;
            eprintln!("registered this PC as `{label}` (rename: borgport machine rename)");
        }
        self.machines = fresh;
        Ok(())
    }

    fn split_cloned_machine(&mut self) -> Result<()> {
        let p = salt_path().context("$HOME not set")?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        fsutil::atomic_write(&p, util::random_hex(16)?.as_bytes(), 0o600)?;
        self.machine = machine_id(&self.stick.info.set_id);
        println!("ok — this PC gets its own identity on the stick.");
        Ok(())
    }

    pub fn label(&self) -> String {
        self.machines.label(&self.machine)
    }

    /// Re-read projects.toml (call after taking the lock, before modifying).
    pub fn reload_projects(&mut self) -> Result<()> {
        self.projects = Projects::load(&self.stick.root)?;
        Ok(())
    }

    /// The project folder on this machine, if known.
    pub fn path_here(&self, project: &str) -> Option<PathBuf> {
        self.projects
            .projects
            .get(project)
            .and_then(|p| p.paths.get(&self.machine))
            .cloned()
    }

    /// Project named on the command line, or the one whose folder contains
    /// the current directory.
    /// Like `resolve_project`, for commands with version arguments after the
    /// project: `borgport diff #3` inside a project folder means version #3
    /// of this folder's project, so the arguments shift one place right.
    pub fn resolve_project_versions(
        &self,
        name: Option<String>,
        versions: &mut [&mut Option<String>],
    ) -> Result<String> {
        if let Some(n) = &name {
            let looks_like_version = !self.projects.projects.contains_key(n)
                && (n.starts_with('#')
                    || n.parse::<u32>().is_ok()
                    || n == "latest"
                    || n == "here"
                    || self.machines.by_label(n).is_some());
            if looks_like_version {
                if versions.last().is_some_and(|v| v.is_some()) {
                    bail!("`{n}` is not a project — too many arguments (see --help)");
                }
                let mut carry = name;
                for v in versions.iter_mut() {
                    carry = std::mem::replace(*v, carry);
                }
                return self.resolve_project(None);
            }
        }
        self.resolve_project(name)
    }

    pub fn resolve_project(&self, name: Option<String>) -> Result<String> {
        if let Some(n) = name {
            self.projects.get(&n)?;
            return Ok(n);
        }
        let cwd = std::env::current_dir().context("reading current directory")?;
        let mut best: Option<(&String, usize)> = None;
        for (name, p) in &self.projects.projects {
            if let Some(path) = p.paths.get(&self.machine) {
                if cwd.starts_with(path) {
                    let depth = path.components().count();
                    if best.is_none_or(|(_, d)| depth > d) {
                        best = Some((name, depth));
                    }
                }
            }
        }
        match best {
            Some((n, _)) => {
                eprintln!("project: {n} (from current folder)");
                Ok(n.clone())
            }
            None => bail!(
                "which project? Name it, or run this inside a project folder (see `borgport project list`)"
            ),
        }
    }

    // --- vault access ---------------------------------------------------

    /// The vault: from the running session, `$BORGPORT_MASTER`, or a password
    /// prompt (which then starts a session).
    pub fn vault(&self) -> Result<Vault> {
        if let Some(t) = crate::agent::get(&self.stick.info.set_id) {
            return Vault::from_toml(&t);
        }
        if let Some(pw) = master_from_env()? {
            return Vault::open(&self.stick.vault_path(), &pw);
        }
        if !has_tty() {
            bail!(Exit::locked(
                "locked — run `borgport unlock` first (scripts: set BORGPORT_MASTER)"
            ));
        }
        let pw = prompt_master("Master password: ")?;
        let v = Vault::open(&self.stick.vault_path(), &pw)?;
        self.start_session(&v, &pw)?;
        Ok(v)
    }

    /// Vault plus master password, for changes that re-encrypt the vault
    /// (project add/rename): from the running session if unlocked,
    /// otherwise asked for (which starts a session). The vault is always
    /// read from the stick, so it is current.
    pub fn vault_for_change(&self) -> Result<(Vault, String)> {
        if let Some(pw) = crate::agent::master(&self.stick.info.set_id) {
            let v = Vault::open(&self.stick.vault_path(), &pw).map_err(|_| {
                anyhow::anyhow!(
                    "the master password was changed (on another PC?) since this session was unlocked — \
                     run `borgport lock`, then try again"
                )
            })?;
            return Ok((v, pw));
        }
        let (v, pw) = self.vault_fresh()?;
        if master_from_env()?.is_none() {
            self.start_session(&v, &pw)?;
        }
        Ok((v, pw))
    }

    /// The vault if it can be had without asking (running session or
    /// `$BORGPORT_MASTER`).
    pub fn vault_if_unlocked(&self) -> Option<Vault> {
        if let Some(t) = crate::agent::get(&self.stick.info.set_id) {
            return Vault::from_toml(&t).ok();
        }
        let pw = master_from_env().ok()??;
        Vault::open(&self.stick.vault_path(), &pw).ok()
    }

    /// Vault opened with a freshly entered master password (for changes to
    /// the vault and destructive actions). Returns the password too.
    pub fn vault_fresh(&self) -> Result<(Vault, String)> {
        let pw = match master_from_env()? {
            Some(pw) => pw,
            None if has_tty() => prompt_master("Master password: ")?,
            None => bail!(Exit::locked(
                "this needs the master password — no terminal to ask on (scripts: BORGPORT_MASTER)"
            )),
        };
        let v = Vault::open(&self.stick.vault_path(), &pw)?;
        Ok((v, pw))
    }

    pub fn start_session(&self, v: &Vault, master: &str) -> Result<()> {
        let (idle, max) = session_limits(&self.cfg);
        crate::agent::start(
            &self.stick.root,
            &self.stick.info.set_id,
            &v.to_toml()?,
            master,
            idle,
            max,
        )
    }

    /// Keep a running session in sync after the vault changed.
    pub fn refresh_session(&self, v: &Vault) -> Result<()> {
        crate::agent::put(&self.stick.info.set_id, &v.to_toml()?);
        Ok(())
    }

    pub fn meta(&self, project: &str, vault: &Vault) -> Result<Meta> {
        Meta::open(
            &self.stick.root,
            project,
            &self.stick.info.meta_recipient,
            &vault.meta_identity,
        )
    }
}

pub fn session_limits(cfg: &Config) -> (u64, u64) {
    let test = |k: &str| std::env::var(k).ok().and_then(|v| v.parse().ok());
    (
        test("BORGPORT_TEST_IDLE_SECS").unwrap_or(cfg.settings.idle_minutes * 60),
        test("BORGPORT_TEST_MAX_SECS").unwrap_or(cfg.settings.max_minutes * 60),
    )
}

pub fn master_from_env() -> Result<Option<String>> {
    match std::env::var("BORGPORT_MASTER") {
        Ok(pw) if pw.is_empty() => bail!("BORGPORT_MASTER is set but empty"),
        Ok(pw) => Ok(Some(pw)),
        Err(_) => Ok(None),
    }
}

/// A controlling terminal is available for password prompts.
pub fn has_tty() -> bool {
    // The test suite sets this so a developer's terminal never turns a test
    // into an interactive password prompt.
    if std::env::var_os("BORGPORT_TEST_NO_TTY").is_some() {
        return false;
    }
    std::fs::File::open("/dev/tty").is_ok()
}

pub fn prompt_master(prompt: &str) -> Result<String> {
    let pw = rpassword::prompt_password(prompt).context("reading password")?;
    if pw.is_empty() {
        bail!("empty master password");
    }
    Ok(pw)
}

/// Destructive-action gate: fresh master password + typing `token`.
/// Returns the vault and master password.
pub fn confirm_destructive(ctx: &Ctx, what: &str, token: &str) -> Result<(Vault, String)> {
    println!("{what}");
    let (v, pw) = ctx.vault_fresh()?;
    let a = util::prompt_line(&format!("type `{token}` to confirm: "))?.unwrap_or_default();
    if a != token {
        bail!(Exit::declined(format!(
            "confirmation did not match `{token}` — nothing changed"
        )));
    }
    Ok((v, pw))
}
