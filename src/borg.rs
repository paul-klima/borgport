//! Thin wrapper around the `borg` binary.
//!
//! Each [`Borg`] is bound to one project's repository. The borg key lives only
//! in the vault; it is materialized to a tmpfs keyfile for the lifetime of the
//! wrapper (via `BORG_KEY_FILE`) and removed on drop. borg state (base,
//! security, cache) is pointed at stick/tmpfs/host paths per config, so the
//! host stays clean and repos remain portable across mount points.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::config::{Cache, GlobalConfig};
use crate::session;
use crate::vault::ProjectSecret;

/// A borg context for one project repo (keyfile materialized in tmpfs).
pub struct Borg {
    repo: PathBuf,
    env: Vec<(String, String)>,
    _keyfile: KeyfileGuard,
}

/// One archive (version) in a repo.
#[derive(Debug, Clone)]
pub struct Archive {
    pub name: String,
    pub start: String,
}

/// How much borg should report during `create`/`extract`.
///
/// `Progress` (the default) shows a compact, live-updating status line;
/// `List` prints one line per file (`--verbose`); `Silent` suppresses borg's
/// own output entirely, leaving only borgport's status messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verbosity {
    Silent,
    Progress,
    List,
}

impl Verbosity {
    /// The borg reporting flags for this level (empty when silent).
    fn flags(self) -> &'static [&'static str] {
        match self {
            Verbosity::Silent => &[],
            Verbosity::Progress => &["--progress"],
            Verbosity::List => &["--list"],
        }
    }
}

/// Removes the materialized tmpfs keyfile when the borg context is dropped.
struct KeyfileGuard {
    path: PathBuf,
}
impl Drop for KeyfileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn keys_dir() -> PathBuf {
    session::runtime_dir().join("keys")
}

fn repo_path(root: &Path, project: &str) -> PathBuf {
    root.join("data/repos").join(project)
}

fn write_keyfile(path: &Path, content: &str) -> Result<()> {
    let dir = keys_dir();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).ok();
    fs::write(path, content).with_context(|| format!("writing keyfile {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod {}", path.display()))?;
    Ok(())
}

/// Build the borg environment for a repo (paths + passphrase + keyfile).
fn borg_env(
    root: &Path,
    cfg: &GlobalConfig,
    passphrase: &str,
    keyfile: &Path,
) -> Vec<(String, String)> {
    let mut env = vec![
        ("BORG_PASSPHRASE".to_string(), passphrase.to_string()),
        ("BORG_KEY_FILE".to_string(), keyfile.display().to_string()),
        (
            "BORG_BASE_DIR".to_string(),
            root.join("state/borg-base").display().to_string(),
        ),
        (
            "BORG_SECURITY_DIR".to_string(),
            root.join("state/borg-security").display().to_string(),
        ),
        // The stick mounts at a different path on each host.
        (
            "BORG_RELOCATED_REPO_ACCESS_IS_OK".to_string(),
            "yes".to_string(),
        ),
    ];
    if let Some(dir) = cache_dir(root, cfg) {
        env.push(("BORG_CACHE_DIR".to_string(), dir.display().to_string()));
    }
    env
}

/// Resolve the borg cache directory per the `cache` setting.
fn cache_dir(root: &Path, cfg: &GlobalConfig) -> Option<PathBuf> {
    match cfg.settings.cache {
        Cache::Stick => Some(root.join("state/borg-cache")),
        Cache::Tmpfs => Some(session::runtime_dir().join("borg-cache")),
        Cache::Host => std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache/borg")),
    }
}

/// Environment for the unencrypted `_meta` repo (no key/passphrase).
fn meta_env(root: &Path, cfg: &GlobalConfig) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "BORG_BASE_DIR".to_string(),
            root.join("state/borg-base").display().to_string(),
        ),
        (
            "BORG_SECURITY_DIR".to_string(),
            root.join("state/borg-security").display().to_string(),
        ),
        (
            "BORG_RELOCATED_REPO_ACCESS_IS_OK".to_string(),
            "yes".to_string(),
        ),
        (
            "BORG_UNKNOWN_UNENCRYPTED_REPO_ACCESS_IS_OK".to_string(),
            "yes".to_string(),
        ),
    ];
    if let Some(dir) = cache_dir(root, cfg) {
        env.push(("BORG_CACHE_DIR".to_string(), dir.display().to_string()));
    }
    env
}

/// Snapshot config + binaries into the unencrypted `_meta` repo (created on
/// first use). Paths are relative to `root`; missing ones are skipped.
pub fn meta_snapshot(root: &Path, cfg: &GlobalConfig, paths: &[&str]) -> Result<()> {
    let repo = root.join("data/repos/_meta");
    let env = meta_env(root, cfg);
    if !repo.exists() {
        if let Some(parent) = repo.parent() {
            fs::create_dir_all(parent)?;
        }
        run_borg(
            &env,
            None,
            &["init", "--encryption=none", &repo.display().to_string()],
        )?;
    }
    let existing: Vec<String> = paths
        .iter()
        .filter(|p| root.join(p).exists())
        .map(|p| p.to_string())
        .collect();
    if existing.is_empty() {
        bail!("nothing to snapshot");
    }
    let archive = format!("{}::meta-{{utcnow:%Y-%m-%dT%H:%M:%S.%f}}", repo.display());
    let mut args = vec!["create".to_string(), archive];
    args.extend(existing);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_borg(&env, Some(root), &refs)?;
    Ok(())
}

fn run_borg(env: &[(String, String)], cwd: Option<&Path>, args: &[&str]) -> Result<Output> {
    let mut cmd = Command::new("borg");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .context("failed to run `borg` (is borgbackup installed and on PATH?)")?;
    if !out.status.success() {
        bail!(
            "borg {} failed:\n{}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out)
}

/// Run borg with its output streamed live to our stderr (so the user sees
/// progress on long operations) and, when `log` is set, tee'd into a log file.
///
/// Unlike [`run_borg`], nothing is buffered until exit — `extract`/`create` can
/// print per-file lines as they go. borg writes its `--list`/progress channel to
/// stderr; we read it in raw chunks (not lines) so carriage-return progress
/// updates stream immediately. In the log copy, `\r` becomes `\n` for readability.
fn run_borg_streamed(
    env: &[(String, String)],
    cwd: Option<&Path>,
    args: &[&str],
    log: Option<&Path>,
) -> Result<()> {
    let mut cmd = Command::new("borg");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.stdout(Stdio::inherit());
    cmd.stderr(Stdio::piped());

    let mut logfile = match log {
        Some(p) => {
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).ok();
            }
            Some(
                fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .with_context(|| format!("opening log {}", p.display()))?,
            )
        }
        None => None,
    };

    let mut child = cmd
        .spawn()
        .context("failed to run `borg` (is borgbackup installed and on PATH?)")?;
    let mut reader = child.stderr.take().expect("stderr was piped");
    let mut err = std::io::stderr();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).context("reading borg output")?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        let _ = err.write_all(chunk);
        let _ = err.flush();
        if let Some(f) = logfile.as_mut() {
            let cleaned: Vec<u8> = chunk
                .iter()
                .map(|&b| if b == b'\r' { b'\n' } else { b })
                .collect();
            let _ = f.write_all(&cleaned);
        }
    }
    let status = child.wait().context("waiting for borg")?;
    if !status.success() {
        bail!(
            "borg {} failed (exit {})",
            args.first().copied().unwrap_or(""),
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".into())
        );
    }
    Ok(())
}

/// Initialise a new keyfile-mode repo and return the generated keyfile
/// contents (to be stored in the vault). The on-disk keyfile is removed.
pub fn init_repo(
    root: &Path,
    project: &str,
    passphrase: &str,
    cfg: &GlobalConfig,
) -> Result<String> {
    let repo = repo_path(root, project);
    if repo.exists() {
        bail!("repository already exists at {}", repo.display());
    }
    if let Some(parent) = repo.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let keyfile = keys_dir().join(format!("{project}.init.borgkey"));
    fs::create_dir_all(keys_dir()).ok();
    let _ = fs::remove_file(&keyfile);

    let env = borg_env(root, cfg, passphrase, &keyfile);
    run_borg(
        &env,
        None,
        &["init", "-e", "keyfile-blake2", &repo.display().to_string()],
    )?;

    let content = fs::read_to_string(&keyfile)
        .with_context(|| format!("reading generated keyfile {}", keyfile.display()))?;
    let _ = fs::remove_file(&keyfile);
    Ok(content)
}

impl Borg {
    /// Open an existing project repo, materializing its key from the vault.
    pub fn open(
        root: &Path,
        project: &str,
        secret: &ProjectSecret,
        cfg: &GlobalConfig,
    ) -> Result<Self> {
        let content = secret
            .keyfile
            .as_deref()
            .context("project has no keyfile stored in the vault")?;
        let keyfile = keys_dir().join(format!("{project}.borgkey"));
        write_keyfile(&keyfile, content)?;
        let env = borg_env(root, cfg, &secret.borg_passphrase, &keyfile);
        Ok(Borg {
            repo: repo_path(root, project),
            env,
            _keyfile: KeyfileGuard { path: keyfile },
        })
    }

    fn repo_str(&self) -> String {
        self.repo.display().to_string()
    }

    /// Create an archive named `{hostname}-{utc}` from `source`.
    ///
    /// borg runs with `source` as its working directory and archives `.`, so
    /// stored paths are relative to the source root — making cross-host
    /// restore/transfer independent of the absolute path on either host.
    pub fn create(
        &self,
        source: &Path,
        excludes: &[String],
        compression: &str,
        comment: Option<&str>,
        verbosity: Verbosity,
        log: Option<&Path>,
    ) -> Result<()> {
        let archive = format!(
            "{}::{{hostname}}-{{utcnow:%Y-%m-%dT%H:%M:%S.%f}}",
            self.repo_str()
        );
        // Report per `verbosity`; `--stats` adds a concise closing summary
        // (not a per-file flood) unless the caller asked for silence.
        let mut args: Vec<String> = vec!["create".into()];
        for f in verbosity.flags() {
            args.push((*f).into());
        }
        if verbosity != Verbosity::Silent {
            args.push("--stats".into());
        }
        args.push("--compression".into());
        args.push(compression.into());
        for e in excludes {
            args.push("--exclude".into());
            args.push(e.clone());
        }
        if let Some(c) = comment {
            args.push("--comment".into());
            args.push(c.into());
        }
        args.push(archive);
        args.push(".".into());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_borg_streamed(&self.env, Some(source), &refs, log)?;
        Ok(())
    }

    /// Extract an archive's contents into `into` (which becomes the content
    /// root, since archives store paths relative to the source). Output is
    /// streamed live per `verbosity` and, when `log` is set, tee'd to a log file.
    pub fn extract(
        &self,
        archive: &str,
        into: &Path,
        verbosity: Verbosity,
        log: Option<&Path>,
    ) -> Result<()> {
        fs::create_dir_all(into).with_context(|| format!("creating {}", into.display()))?;
        let spec = format!("{}::{}", self.repo_str(), archive);
        let mut args: Vec<String> = vec!["extract".into()];
        for f in verbosity.flags() {
            args.push((*f).into());
        }
        args.push(spec);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_borg_streamed(&self.env, Some(into), &refs, log)?;
        Ok(())
    }

    /// Structural diff between two archives (`borg diff`).
    pub fn diff(&self, from: &str, to: &str) -> Result<String> {
        let spec = format!("{}::{}", self.repo_str(), from);
        let out = run_borg(&self.env, None, &["diff", &spec, to])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Prune archives by a retention policy. `match_host`, when set, limits
    /// pruning to that host's archives (`sh:<host>-*`), so each host keeps its
    /// own history. Returns borg's list/stats output.
    pub fn prune(&self, keep: &[String], match_host: Option<&str>) -> Result<String> {
        let mut args: Vec<String> = vec!["prune".into(), "--list".into(), "--stats".into()];
        args.extend(keep.iter().cloned());
        if let Some(host) = match_host {
            args.push("--glob-archives".into());
            args.push(format!("{host}-*"));
        }
        args.push(self.repo_str());
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run_borg(&self.env, None, &refs)?;
        Ok(format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ))
    }

    /// Delete a single archive.
    pub fn delete_archive(&self, name: &str) -> Result<()> {
        let spec = format!("{}::{}", self.repo_str(), name);
        run_borg(&self.env, None, &["delete", &spec])?;
        Ok(())
    }

    /// Compact the repository to reclaim freed space.
    pub fn compact(&self) -> Result<()> {
        run_borg(&self.env, None, &["compact", &self.repo_str()])?;
        Ok(())
    }

    /// Repository info/stats (`borg info`).
    pub fn info(&self) -> Result<String> {
        let out = run_borg(&self.env, None, &["info", &self.repo_str()])?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Verify repository integrity (`borg check`).
    pub fn check(&self) -> Result<()> {
        run_borg(&self.env, None, &["check", &self.repo_str()])?;
        Ok(())
    }

    /// Mount an archive as a filesystem (`borg mount`; needs FUSE).
    pub fn mount(&self, archive: &str, mountpoint: &Path) -> Result<()> {
        fs::create_dir_all(mountpoint)
            .with_context(|| format!("creating {}", mountpoint.display()))?;
        let spec = format!("{}::{}", self.repo_str(), archive);
        run_borg(
            &self.env,
            None,
            &["mount", &spec, &mountpoint.display().to_string()],
        )?;
        Ok(())
    }

    /// Unmount a mounted archive (`borg umount`).
    pub fn umount(&self, mountpoint: &Path) -> Result<()> {
        run_borg(
            &self.env,
            None,
            &["umount", &mountpoint.display().to_string()],
        )?;
        Ok(())
    }

    /// Every path stored in an archive, relative to its content root.
    ///
    /// Because `create` archives `.`, borg lists the root itself as `"."` and
    /// everything below it without a leading `./` (`sub`, `sub/file`), so the
    /// result is directly comparable to paths walked from a restore target.
    /// This is what lets `--mirror` decide what to delete without first
    /// materializing the archive into a staging tree.
    pub fn list_paths(&self, archive: &str) -> Result<Vec<String>> {
        let spec = format!("{}::{}", self.repo_str(), archive);
        let out = run_borg(&self.env, None, &["list", "--json-lines", &spec])?;
        #[derive(Deserialize)]
        struct ItemJson {
            path: String,
        }
        let mut paths = Vec::new();
        for line in out.stdout.split(|&b| b == b'\n') {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let item: ItemJson =
                serde_json::from_slice(line).context("parsing `borg list --json-lines` output")?;
            paths.push(item.path);
        }
        Ok(paths)
    }

    /// List archives (versions), oldest first.
    pub fn list(&self) -> Result<Vec<Archive>> {
        let out = run_borg(&self.env, None, &["list", "--json", &self.repo_str()])?;
        #[derive(Deserialize)]
        struct ListOut {
            archives: Vec<ArchiveJson>,
        }
        #[derive(Deserialize)]
        struct ArchiveJson {
            name: String,
            #[serde(default)]
            start: String,
        }
        let parsed: ListOut =
            serde_json::from_slice(&out.stdout).context("parsing `borg list --json` output")?;
        Ok(parsed
            .archives
            .into_iter()
            .map(|a| Archive {
                name: a.name,
                start: a.start,
            })
            .collect())
    }
}
