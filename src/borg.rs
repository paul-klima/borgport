//! Thin wrapper around the `borg` binary (1.4).
//!
//! One [`Borg`] per project repo. The repo key lives only in the vault; it is
//! written to a private RAM directory for the lifetime of the wrapper
//! (`BORG_KEY_FILE`) and removed on drop or Ctrl-C. borg's base, security and
//! cache directories point at the stick, so nothing borg-related is left on
//! the host and the cache is shared by all machines (no resync).

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::config::{Cache, Config};
use crate::tmp::TmpDir;
use crate::vault::ProjectSecret;

/// How a borg run ended. borg exit code 1 means "finished with warnings"
/// (e.g. an unreadable file was skipped) — the archive exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Warning(String),
}

pub struct Borg {
    repo: PathBuf,
    env: Vec<(String, String)>,
    _keys: TmpDir,
}

fn base_env(stick: &Path, cfg: &Config) -> Result<Vec<(String, String)>> {
    let cache = match cfg.settings.cache {
        Cache::Stick => stick.join("state/borg-cache"),
        Cache::Tmpfs => crate::tmp::runtime_dir()?.join("borg-cache"),
    };
    Ok(vec![
        (
            "BORG_BASE_DIR".into(),
            stick.join("state/borg-base").display().to_string(),
        ),
        (
            "BORG_SECURITY_DIR".into(),
            stick.join("state/borg-security").display().to_string(),
        ),
        ("BORG_CACHE_DIR".into(), cache.display().to_string()),
        (
            "BORG_CONFIG_DIR".into(),
            stick.join("state/borg-config").display().to_string(),
        ),
        // The stick mounts at a different path on each machine.
        ("BORG_RELOCATED_REPO_ACCESS_IS_OK".into(), "yes".into()),
        ("BORG_EXIT_CODES".into(), "legacy".into()),
    ])
}

fn command(env: &[(String, String)], cwd: Option<&Path>, args: &[String]) -> Command {
    let mut cmd = Command::new("borg");
    cmd.args(args).stdin(Stdio::null());
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

/// Run borg and capture its output. rc 1 → warning, rc ≥ 2 → error.
fn run(env: &[(String, String)], cwd: Option<&Path>, args: &[String]) -> Result<(Output, Outcome)> {
    let mut cmd = command(env, cwd, args);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = cmd
        .spawn()
        .context("failed to run `borg` — is borgbackup installed (or in the stick's bin/)?")?;
    crate::signals::set_child(child.id());
    let out = child.wait_with_output();
    crate::signals::set_child(0);
    let out = out.context("waiting for borg")?;
    crate::signals::check()?;
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    match out.status.code() {
        Some(0) => Ok((out, Outcome::Ok)),
        Some(1) => Ok((out, Outcome::Warning(err))),
        _ => bail!(
            "borg {} failed:\n{err}",
            args.first().map(String::as_str).unwrap_or("")
        ),
    }
}

/// Run borg showing its progress live on the terminal (stderr), tee'd into
/// `log`. Without a terminal borg runs quietly (no garbled progress lines).
fn run_live(
    env: &[(String, String)],
    cwd: Option<&Path>,
    args: &[String],
    log: &Path,
) -> Result<Outcome> {
    let tty = std::io::stderr().is_terminal();
    let mut args = args.to_vec();
    if tty {
        args.insert(1, "--progress".into());
    }
    let mut cmd = command(env, cwd, &args);
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    // borg writes into our pipe, so it can't see the terminal width; without
    // it long progress lines (deep paths) wrap and `\r` stops overwriting them.
    if tty {
        if let Ok(ws) = rustix::termios::tcgetwinsize(std::io::stderr()) {
            if ws.ws_col > 0 {
                cmd.env("COLUMNS", ws.ws_col.to_string());
            }
        }
    }
    if let Some(p) = log.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let mut logf = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .ok();
    let mut child = cmd
        .spawn()
        .context("failed to run `borg` — is borgbackup installed (or in the stick's bin/)?")?;
    crate::signals::set_child(child.id());
    let mut reader = child.stderr.take().context("borg stderr")?;
    let mut buf = [0u8; 8192];
    let mut captured = Vec::new();
    loop {
        let n = reader.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        if tty {
            let _ = std::io::stderr().write_all(&buf[..n]);
        }
        if let Some(f) = logf.as_mut() {
            let clean: Vec<u8> = buf[..n]
                .iter()
                .map(|&b| if b == b'\r' { b'\n' } else { b })
                .collect();
            let _ = f.write_all(&clean);
        }
        captured.extend_from_slice(&buf[..n]);
    }
    let status = child.wait();
    crate::signals::set_child(0);
    let status = status.context("waiting for borg")?;
    if tty {
        eprint!("\r\x1b[K");
    }
    crate::signals::check()?;
    // Only real messages (not progress lines) for the summary.
    let text = String::from_utf8_lossy(&captured);
    let messages: Vec<&str> = text
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && !l.contains("% ")
                && !l.starts_with("Initializing")
                && !l.contains(" N ")
        })
        .collect();
    let messages = messages.join("\n");
    match status.code() {
        Some(0) => Ok(Outcome::Ok),
        Some(1) => Ok(Outcome::Warning(messages)),
        _ => bail!(
            "borg {} failed (log: {}):\n{messages}",
            args.first().map(String::as_str).unwrap_or(""),
            log.display()
        ),
    }
}

/// Whether this borg can `mount` (it needs llfuse/pyfuse3 built in, and
/// /dev/fuse). borg checks FUSE support before touching the repository, so
/// a dummy call tells without a password.
pub fn fuse_supported() -> bool {
    if !Path::new("/dev/fuse").exists() {
        return false;
    }
    let Ok(out) = Command::new("borg")
        .args([
            "mount",
            "/nonexistent-borgport-probe",
            "/nonexistent-borgport-probe",
        ])
        .env("BORG_EXIT_CODES", "legacy")
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stderr);
    !text.contains("no FUSE support") && !text.contains("not available")
}

/// Create a new keyfile-mode repo; returns the keyfile contents for the vault.
pub fn init_repo(stick: &Path, repo: &Path, passphrase: &str, cfg: &Config) -> Result<String> {
    if repo.exists() {
        bail!("repository already exists at {}", repo.display());
    }
    if let Some(parent) = repo.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let keys = TmpDir::secret()?;
    let keyfile = keys.path().join("new.key");
    let mut env = base_env(stick, cfg)?;
    env.push(("BORG_PASSPHRASE".into(), passphrase.into()));
    env.push(("BORG_KEY_FILE".into(), keyfile.display().to_string()));
    run(
        &env,
        None,
        &[
            "init".into(),
            "--encryption=keyfile-blake2".into(),
            repo.display().to_string(),
        ],
    )?;
    let content = std::fs::read_to_string(&keyfile).context("reading the new borg key")?;
    Ok(content)
}

#[derive(Debug, Clone)]
pub struct Item {
    pub path: String,
    pub kind: char,
    pub size: u64,
    /// Permission bits (from borg's `-rwxr-xr-x`).
    pub mode: u32,
    pub link: String,
}

/// `-rwxr-xr-x` → 0o755 (setuid/sticky bits are not tracked).
fn mode_bits(s: &str) -> u32 {
    s.chars()
        .skip(1)
        .take(9)
        .enumerate()
        .filter(|(_, c)| !matches!(c, '-' | 'S' | 'T'))
        .fold(0, |m, (i, _)| m | (1 << (8 - i)))
}

impl Borg {
    pub fn open(stick: &Path, repo: &Path, secret: &ProjectSecret, cfg: &Config) -> Result<Borg> {
        let keys = TmpDir::secret()?;
        let keyfile = keys.path().join("repo.key");
        crate::fsutil::atomic_write(&keyfile, secret.keyfile.as_bytes(), 0o600)?;
        let mut env = base_env(stick, cfg)?;
        env.push(("BORG_PASSPHRASE".into(), secret.borg_passphrase.clone()));
        env.push(("BORG_KEY_FILE".into(), keyfile.display().to_string()));
        Ok(Borg {
            repo: repo.to_path_buf(),
            env,
            _keys: keys,
        })
    }

    fn spec(&self, archive: &str) -> String {
        format!("{}::{archive}", self.repo.display())
    }

    /// `borg create` of `source` (archived as `.`, so paths are relative and
    /// the folder can live anywhere on the other machine).
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        source: &Path,
        archive: &str,
        patterns_file: &Path,
        comment: &str,
        compression: &str,
        list_files: bool,
        log: &Path,
    ) -> Result<Outcome> {
        let mut args: Vec<String> = vec![
            "create".into(),
            "--compression".into(),
            compression.into(),
            "--patterns-from".into(),
            patterns_file.display().to_string(),
            "--comment".into(),
            comment.into(),
        ];
        if list_files {
            args.push("--list".into());
        }
        args.push(self.spec(archive));
        args.push(".".into());
        run_live(&self.env, Some(source), &args, log)
    }

    /// Extract (part of) an archive into `into`. `patterns_file` restricts
    /// what is extracted.
    pub fn extract(
        &self,
        archive: &str,
        into: &Path,
        patterns_file: Option<&Path>,
        log: &Path,
    ) -> Result<Outcome> {
        std::fs::create_dir_all(into).with_context(|| format!("creating {}", into.display()))?;
        let mut args: Vec<String> = vec!["extract".into()];
        if let Some(p) = patterns_file {
            args.push("--patterns-from".into());
            args.push(p.display().to_string());
        }
        args.push(self.spec(archive));
        run_live(&self.env, Some(into), &args, log)
    }

    /// Items of an archive (path relative to the content root).
    pub fn items(&self, archive: &str) -> Result<Vec<Item>> {
        let (out, _) = run(
            &self.env,
            None,
            &["list".into(), "--json-lines".into(), self.spec(archive)],
        )?;
        #[derive(Deserialize)]
        struct J {
            path: String,
            #[serde(rename = "type")]
            kind: String,
            #[serde(default)]
            size: u64,
            #[serde(default)]
            mode: String,
            #[serde(default)]
            linktarget: String,
        }
        let mut v = Vec::new();
        for line in out.stdout.split(|&b| b == b'\n') {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let j: J = serde_json::from_slice(line).context("parsing `borg list` output")?;
            if j.path == "." {
                continue;
            }
            v.push(Item {
                path: j.path,
                kind: j.kind.chars().next().unwrap_or('?'),
                size: j.size,
                mode: mode_bits(&j.mode),
                link: j.linktarget,
            });
        }
        Ok(v)
    }

    /// Archive names with their comments (for `validate --repair`).
    pub fn archives_with_comments(&self) -> Result<Vec<(String, String)>> {
        let (out, _) = run(
            &self.env,
            None,
            &[
                "list".into(),
                "--format".into(),
                "{name}{TAB}{comment}{NL}".into(),
                self.repo.display().to_string(),
            ],
        )?;
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                l.split_once('\t')
                    .map(|(a, b)| (a.to_string(), b.to_string()))
            })
            .collect())
    }

    /// Delete archives by exact name (never by glob).
    pub fn delete(&self, archives: &[String]) -> Result<()> {
        if archives.is_empty() {
            return Ok(());
        }
        let mut args: Vec<String> = vec!["delete".into(), self.repo.display().to_string()];
        args.extend(archives.iter().cloned());
        run(&self.env, None, &args)?;
        Ok(())
    }

    pub fn compact(&self) -> Result<()> {
        run(
            &self.env,
            None,
            &["compact".into(), self.repo.display().to_string()],
        )?;
        Ok(())
    }

    pub fn check(&self, full: bool) -> Result<Outcome> {
        let mut args: Vec<String> = vec!["check".into()];
        if full {
            args.push("--verify-data".into());
        }
        args.push(self.repo.display().to_string());
        Ok(run(&self.env, None, &args)?.1)
    }

    pub fn mount(&self, archive: &str, at: &Path) -> Result<()> {
        run(
            &self.env,
            None,
            &["mount".into(), self.spec(archive), at.display().to_string()],
        )?;
        Ok(())
    }

    /// Mount the whole repository (every archive as a folder).
    pub fn mount_all(&self, at: &Path) -> Result<()> {
        run(
            &self.env,
            None,
            &[
                "mount".into(),
                self.repo.display().to_string(),
                at.display().to_string(),
            ],
        )?;
        Ok(())
    }

    pub fn umount(&self, at: &Path) -> Result<()> {
        run(
            &self.env,
            None,
            &["umount".into(), at.display().to_string()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mode_strings() {
        assert_eq!(super::mode_bits("-rwxr-xr-x"), 0o755);
        assert_eq!(super::mode_bits("drwx------"), 0o700);
        assert_eq!(super::mode_bits("-rw-r--r--"), 0o644);
        assert_eq!(super::mode_bits("-rwsr-xr-T"), 0o754);
    }
}
