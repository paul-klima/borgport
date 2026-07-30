//! Configuration model and loaders.
//!
//! Two files live under `<stick>/BACKUP/config/`:
//!   - `config.toml`  — global settings, host registry, defaults
//!   - `projects.toml` — per-project host→path whitelist and overrides

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Hardcoded compression default; overridable via `[settings] compression`.
pub const DEFAULT_COMPRESSION: &str = "zstd,6";

// --- Global config (config.toml) ---------------------------------------

#[derive(Debug, Default, Deserialize)]
pub struct GlobalConfig {
    #[serde(default)]
    pub settings: Settings,
    /// Known hosts (hostname -> metadata); the registry `new-project` offers.
    #[serde(default)]
    pub hosts: BTreeMap<String, Host>,
    #[serde(default)]
    pub defaults: Defaults,
}

#[derive(Debug, Default, Deserialize)]
pub struct Settings {
    /// How long `unlock` keeps keys cached, e.g. "15m".
    #[serde(default)]
    pub agent_timeout: Option<String>,
    /// Where the borg cache lives.
    #[serde(default)]
    pub cache: Cache,
    /// Diff tool for restore previews: "auto" | "meld" | "delta" | "git" | "builtin".
    #[serde(default)]
    pub diff_tool: Option<String>,
    /// Borg compression; falls back to [`DEFAULT_COMPRESSION`] when unset.
    #[serde(default)]
    pub compression: Option<String>,
}

impl Settings {
    /// Effective compression string passed to borg.
    pub fn compression(&self) -> &str {
        self.compression.as_deref().unwrap_or(DEFAULT_COMPRESSION)
    }
}

/// Location of the borg chunks/files cache.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cache {
    /// Host-local `~/.cache/borg` — fast IO, resyncs on host switch.
    Host,
    /// On the stick — serial access avoids resyncs, portable. (default)
    #[default]
    Stick,
    /// tmpfs/RAM — fastest IO, host stays clean, rebuilt each session.
    Tmpfs,
}

#[derive(Debug, Default, Deserialize)]
pub struct Host {
    #[serde(default)]
    pub desc: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct Defaults {
    #[serde(default)]
    pub keep: Keep,
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// Retention policy. `last` keeps the N most recent versions; the tiered
/// fields mirror borg's keep-daily/weekly/monthly/yearly.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Keep {
    pub last: Option<u32>,
    pub daily: Option<u32>,
    pub weekly: Option<u32>,
    pub monthly: Option<u32>,
    pub yearly: Option<u32>,
}

impl GlobalConfig {
    pub fn load(root: &Path) -> Result<Self> {
        let path = root.join("config/config.toml");
        let raw =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
    }
}

// --- Projects (projects.toml) ------------------------------------------

/// Top-level project registry loaded from `config/projects.toml`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Projects {
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectConfig>,
}

impl Projects {
    fn path(root: &Path) -> PathBuf {
        root.join("config/projects.toml")
    }

    pub fn load(root: &Path) -> Result<Self> {
        let path = Self::path(root);
        let raw =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
    }

    /// Load, or return an empty registry if the file does not exist yet.
    pub fn load_or_default(root: &Path) -> Result<Self> {
        let path = Self::path(root);
        match fs::read_to_string(&path) {
            Ok(raw) => toml::from_str(&raw).with_context(|| format!("parsing {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Serialize and write the registry atomically.
    pub fn save(&self, root: &Path) -> Result<()> {
        let path = Self::path(root);
        let body = toml::to_string(self).context("serializing projects")?;
        let text = format!(
            "# Managed by borgport — prefer `borgport new-project`/`edit-project`.\n\n{body}"
        );
        let tmp = path.with_extension("toml.tmp");
        fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("renaming into {}", path.display()))?;
        Ok(())
    }
}

/// One project's backup configuration.
#[derive(Debug, Serialize, Deserialize)]
pub struct ProjectConfig {
    /// `active` or `archived` — archived projects drop out of `--all`.
    #[serde(default = "default_status")]
    pub status: String,
    /// Whitelist: hostname -> path on that host. Empty value = path pending.
    #[serde(default)]
    pub hosts: BTreeMap<String, String>,
    /// Per-project exclude patterns, extending the global defaults.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// Per-project retention override; falls back to the global default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Keep>,
}

fn default_status() -> String {
    "active".to_string()
}

impl ProjectConfig {
    /// Path of this project on `hostname`, if whitelisted with a known path.
    ///
    /// Returns `None` when the host is not whitelisted or its path is still
    /// pending (empty string).
    pub fn path_on(&self, hostname: &str) -> Option<&str> {
        self.hosts
            .get(hostname)
            .map(String::as_str)
            .filter(|path| !path.is_empty())
    }

    /// Whether this project is active (eligible for `backup --all`).
    pub fn is_active(&self) -> bool {
        self.status == "active"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compression_falls_back_to_default() {
        let s = Settings::default();
        assert_eq!(s.compression(), DEFAULT_COMPRESSION);
        let s = Settings {
            compression: Some("lz4".into()),
            ..Settings::default()
        };
        assert_eq!(s.compression(), "lz4");
    }

    #[test]
    fn cache_defaults_to_stick() {
        assert_eq!(Cache::default(), Cache::Stick);
    }

    #[test]
    fn projects_parse_with_pending_and_archived() {
        let toml = r#"
            [projects.a]
            status = "active"
            [projects.a.hosts]
            laptop = "/home/me/a"
            nas = ""

            [projects.b]
            status = "archived"
            [projects.b.hosts]
        "#;
        let p: Projects = toml::from_str(toml).unwrap();
        let a = &p.projects["a"];
        assert!(a.is_active());
        assert_eq!(a.path_on("laptop"), Some("/home/me/a"));
        assert_eq!(a.path_on("nas"), None, "empty path counts as pending");
        assert_eq!(a.path_on("unknown"), None);
        assert!(!p.projects["b"].is_active());
    }

    #[test]
    fn cache_deserializes_lowercase() {
        #[derive(Deserialize)]
        struct W {
            cache: Cache,
        }
        let w: W = toml::from_str(r#"cache = "tmpfs""#).unwrap();
        assert_eq!(w.cache, Cache::Tmpfs);
    }
}
