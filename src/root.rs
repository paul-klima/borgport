//! Stick-root discovery and identity check.
//!
//! `activate.sh` exports `BORGPORT_ROOT`; every command resolves the stick
//! through [`find`], which also validates the `.borgport-root` marker and
//! (best-effort) the filesystem UUID recorded in it.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Marker file at the stick root identifying a borgport install.
pub const MARKER: &str = ".borgport-root";

/// Parsed `.borgport-root` marker.
#[derive(Debug, Serialize, Deserialize)]
pub struct Marker {
    /// Random install id, stable across mounts.
    pub id: String,
    /// Expected filesystem UUID of the stick partition (set at `init`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_uuid: Option<String>,
}

/// Resolved stick root.
pub struct Root {
    pub path: PathBuf,
    pub marker: Marker,
}

/// Outcome of the UUID identity check.
#[derive(Debug, PartialEq, Eq)]
pub enum UuidCheck {
    /// No expected UUID recorded, or the actual UUID could not be read.
    Skipped,
    Match,
    Mismatch {
        expected: String,
        actual: String,
    },
}

/// Environment override to proceed past a filesystem-UUID mismatch.
pub const SKIP_UUID_ENV: &str = "BORGPORT_SKIP_UUID_CHECK";

/// Locate and validate the stick root from `$BORGPORT_ROOT`.
///
/// Besides checking the marker, this enforces the recorded filesystem UUID: a
/// `Mismatch` (clone or wrong device) aborts unless `$BORGPORT_SKIP_UUID_CHECK`
/// is set. `Match`/`Skipped` proceed.
pub fn find() -> Result<Root> {
    let path = match std::env::var_os("BORGPORT_ROOT") {
        Some(p) => PathBuf::from(p),
        None => bail!("BORGPORT_ROOT is not set — run `source <stick>/BACKUP/activate.sh` first"),
    };
    if !path.is_dir() {
        bail!("BORGPORT_ROOT is not a directory: {}", path.display());
    }
    let marker_path = path.join(MARKER);
    let raw = std::fs::read_to_string(&marker_path).with_context(|| {
        format!(
            "no {} found at {} — not a borgport stick (run `borgport init`?)",
            MARKER,
            path.display()
        )
    })?;
    let marker: Marker = toml::from_str(&raw)
        .with_context(|| format!("invalid marker {}", marker_path.display()))?;
    let root = Root { path, marker };

    if let UuidCheck::Mismatch { expected, actual } = root.check_uuid() {
        if std::env::var_os(SKIP_UUID_ENV).is_none() {
            bail!(
                "stick UUID mismatch: marker expects {expected}, mounted filesystem is {actual}.\n\
                 This looks like a clone or the wrong device. If this is intentional, \
                 re-run with {SKIP_UUID_ENV}=1."
            );
        }
    }
    Ok(root)
}

impl Root {
    /// Compare the recorded UUID with the actual filesystem UUID of the mount.
    ///
    /// A `Mismatch` means the stick differs from the one `init` ran on (clone
    /// or wrong device); [`find`] rejects it unless `$BORGPORT_SKIP_UUID_CHECK`
    /// is set.
    pub fn check_uuid(&self) -> UuidCheck {
        let Some(expected) = self.marker.fs_uuid.as_deref() else {
            return UuidCheck::Skipped;
        };
        match fs_uuid(&self.path) {
            Some(actual) if actual == expected => UuidCheck::Match,
            Some(actual) => UuidCheck::Mismatch {
                expected: expected.to_string(),
                actual,
            },
            None => UuidCheck::Skipped,
        }
    }
}

/// Read the filesystem UUID backing `path` via `findmnt` (util-linux).
pub fn fs_uuid(path: &Path) -> Option<String> {
    let out = Command::new("findmnt")
        .args(["-no", "UUID", "--target"])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let uuid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!uuid.is_empty()).then_some(uuid)
}
