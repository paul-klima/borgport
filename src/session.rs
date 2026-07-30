//! Session agent — caches the decrypted vault in tmpfs after `unlock`.
//!
//! The cache lives in `$XDG_RUNTIME_DIR` (or `/dev/shm`), mode 0600, and
//! carries an absolute expiry. Expiry is enforced lazily on read (an expired
//! file is deleted), and tmpfs is wiped on reboot/unmount regardless.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Cached session state (decrypted vault + expiry).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    /// Absolute expiry, seconds since the Unix epoch.
    pub expires_at: u64,
    /// The decrypted vault, in its TOML form.
    pub vault_toml: String,
}

impl Session {
    /// Seconds remaining until expiry (0 if already expired).
    pub fn seconds_left(&self) -> u64 {
        self.expires_at.saturating_sub(now())
    }
}

/// Current Unix time in whole seconds.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Base tmpfs directory for borgport runtime state (session + keyfiles).
pub fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/dev/shm"));
    base.join("borgport")
}

fn session_path(stick_id: &str) -> PathBuf {
    runtime_dir().join(format!("session-{stick_id}"))
}

/// Store a session that expires `ttl` seconds from now.
pub fn store(stick_id: &str, vault_toml: &str, ttl: u64) -> Result<()> {
    store_with_expiry(stick_id, vault_toml, now() + ttl)
}

/// Store a session with an explicit absolute expiry (testable).
pub fn store_with_expiry(stick_id: &str, vault_toml: &str, expires_at: u64) -> Result<()> {
    let dir = runtime_dir();
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).ok();

    let session = Session {
        expires_at,
        vault_toml: vault_toml.to_string(),
    };
    let text = toml::to_string(&session).context("serializing session")?;

    let path = session_path(stick_id);
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text.as_bytes()).with_context(|| format!("writing {}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("chmod {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

/// Load the active session, if any. Expired sessions are deleted and treated
/// as absent.
pub fn load(stick_id: &str) -> Result<Option<Session>> {
    let path = session_path(stick_id);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let session: Session = toml::from_str(&text).context("parsing session")?;
    if now() >= session.expires_at {
        let _ = fs::remove_file(&path);
        return Ok(None);
    }
    Ok(Some(session))
}

/// Remove any cached session for this stick.
pub fn clear(stick_id: &str) -> Result<()> {
    let path = session_path(stick_id);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

/// Parse a duration like "15m", "1h", "30s", or a bare number (seconds).
pub fn parse_ttl(s: &str) -> Result<u64> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty duration");
    }
    let (num, mult) = if let Some(n) = s.strip_suffix('s') {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3600)
    } else {
        (s, 1)
    };
    let value: u64 = num
        .trim()
        .parse()
        .with_context(|| format!("invalid duration: {s}"))?;
    Ok(value * mult)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_id(tag: &str) -> String {
        format!("test-{}-{}-{tag}", std::process::id(), now())
    }

    #[test]
    fn store_load_clear_roundtrip() {
        let id = unique_id("rt");
        store(&id, "secrets = {}", 600).unwrap();
        let s = load(&id).unwrap().expect("session present");
        assert_eq!(s.vault_toml, "secrets = {}");
        assert!(s.seconds_left() > 0);
        clear(&id).unwrap();
        assert!(load(&id).unwrap().is_none());
    }

    #[test]
    fn expired_session_is_none_and_removed() {
        let id = unique_id("exp");
        store_with_expiry(&id, "x = 1", now().saturating_sub(1)).unwrap();
        assert!(load(&id).unwrap().is_none());
        // second load also None (file already removed)
        assert!(load(&id).unwrap().is_none());
    }

    #[test]
    fn clear_missing_is_ok() {
        assert!(clear(&unique_id("missing")).is_ok());
    }

    #[test]
    fn parse_ttl_units() {
        assert_eq!(parse_ttl("30s").unwrap(), 30);
        assert_eq!(parse_ttl("15m").unwrap(), 900);
        assert_eq!(parse_ttl("2h").unwrap(), 7200);
        assert_eq!(parse_ttl("45").unwrap(), 45);
        assert!(parse_ttl("").is_err());
        assert!(parse_ttl("abc").is_err());
    }
}
