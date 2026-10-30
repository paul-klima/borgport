//! Configuration files on the stick (all strictly parsed — a typo is an
//! error naming the file and key, never a silently ignored setting):
//!
//! - `stick.toml`    identity of the stick (format, set id, role, …)
//! - `config.toml`   settings + defaults (hand-editable)
//! - `projects.toml` projects, their excludes/retention and per-machine paths
//! - `machines.toml` machine registry (id → label, …)

use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::fsutil;

pub const FORMAT: u32 = 4;
pub const DEFAULT_COMPRESSION: &str = "zstd,6";

/// Default exclude globs (relative to the project folder; `**/` = any depth).
pub const DEFAULT_EXCLUDES: &[&str] = &[
    "**/node_modules",
    "**/.venv",
    "**/__pycache__",
    "**/target",
    "**/*.tmp",
    "**/.cache",
];

fn load_toml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    toml::from_str(&raw).map_err(|e| anyhow::anyhow!("invalid {}:\n{e}", path.display()))
}

fn save_toml<T: Serialize>(path: &Path, header: &str, value: &T) -> Result<()> {
    let body = toml::to_string(value).context("serializing config")?;
    fsutil::atomic_write(path, format!("{header}{body}").as_bytes(), 0o600)
}

// --- stick.toml ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Primary,
    Replica,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StickInfo {
    pub format: u32,
    /// Shared by a stick and its replicas (machine ids are derived from it).
    pub set_id: String,
    pub role: Role,
    /// Bumped by `stick promote`; a clone never overwrites a newer generation.
    pub generation: u32,
    /// age recipient for the encrypted meta data (identity lives in the vault).
    pub meta_recipient: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_uuid: Option<String>,
    pub created: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_clone: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloned_from: Option<String>,
}

impl StickInfo {
    pub fn load(root: &Path) -> Result<Self> {
        let s: StickInfo = load_toml(&root.join("stick.toml"))?;
        if s.format != FORMAT {
            bail!(
                "this stick uses borgport format {} but this borgport needs format {FORMAT}",
                s.format
            );
        }
        Ok(s)
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        save_toml(
            &root.join("stick.toml"),
            "# borgport stick identity — do not edit.\n\n",
            self,
        )
    }
}

// --- config.toml --------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffTool {
    #[default]
    Auto,
    Meld,
    Delta,
    Git,
    Builtin,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cache {
    /// On the stick: shared by all machines (no resync on host switch).
    #[default]
    Stick,
    /// RAM: host stays clean, rebuilt each session.
    Tmpfs,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub compression: String,
    pub diff_tool: DiffTool,
    pub cache: Cache,
    /// Lock after this many minutes without a borgport command.
    pub idle_minutes: u64,
    /// Lock at the latest this many minutes after unlocking.
    pub max_minutes: u64,
    /// Remind to `stick clone` after this many days (0 = never).
    pub clone_reminder_days: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            compression: DEFAULT_COMPRESSION.into(),
            diff_tool: DiffTool::Auto,
            cache: Cache::Stick,
            idle_minutes: 15,
            max_minutes: 120,
            clone_reminder_days: 30,
        }
    }
}

/// Retention, applied per machine. Versions newer than `all_days` are all
/// kept; then one per day / week / month for the given spans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Keep {
    pub all_days: u32,
    pub daily_days: u32,
    pub weekly_weeks: u32,
    pub monthly_months: u32,
    /// Safety versions (taken before overwriting local changes) expire after
    /// this many days; the newest `safety_min` are always kept.
    pub safety_days: u32,
    pub safety_min: u32,
}

impl Default for Keep {
    fn default() -> Self {
        Keep {
            all_days: 7,
            daily_days: 30,
            weekly_weeks: 26,
            monthly_months: 24,
            safety_days: 30,
            safety_min: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Defaults {
    pub exclude: Vec<String>,
    pub keep: Keep,
}

impl Default for Defaults {
    fn default() -> Self {
        Defaults {
            exclude: DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect(),
            keep: Keep::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub settings: Settings,
    pub defaults: Defaults,
}

impl Config {
    pub fn load(root: &Path) -> Result<Self> {
        let c: Config = load_toml(&root.join("config.toml"))?;
        c.validate()
            .with_context(|| format!("invalid {}", root.join("config.toml").display()))?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        validate_compression(&self.settings.compression)?;
        if self.settings.idle_minutes == 0 || self.settings.max_minutes == 0 {
            bail!("settings.idle_minutes and settings.max_minutes must be > 0");
        }
        for p in &self.defaults.exclude {
            crate::scan::validate_glob(p)?;
        }
        Ok(())
    }

    /// The commented template written by `setup`.
    pub fn template() -> &'static str {
        include_str!("../templates/config.toml")
    }
}

/// Accept the compression specs borg understands (`none`, `lz4`, `zstd,N`,
/// `zlib,N`, `lzma,N`, optionally prefixed by `auto,`).
pub fn validate_compression(s: &str) -> Result<()> {
    let spec = s.strip_prefix("auto,").unwrap_or(s);
    let (algo, level) = match spec.split_once(',') {
        Some((a, l)) => (a, Some(l)),
        None => (spec, None),
    };
    let range = match algo {
        "none" | "lz4" => None,
        "zstd" => Some(1..=22),
        "zlib" | "lzma" => Some(0..=9),
        _ => bail!("unknown compression `{s}` (use e.g. zstd,6 · lz4 · zlib,6 · lzma,6 · none)"),
    };
    match (range, level) {
        (None, None) => Ok(()),
        (None, Some(_)) => bail!("compression `{algo}` takes no level"),
        (Some(_), None) => Ok(()),
        (Some(r), Some(l)) => match l.parse::<u32>() {
            Ok(n) if r.contains(&n) => Ok(()),
            _ => bail!("compression level in `{s}` must be within {r:?}"),
        },
    }
}

// --- projects.toml ------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Active,
    Archived,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    #[serde(default)]
    pub status: Status,
    /// Extra excludes on top of `[defaults].exclude`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    /// Default excludes this project opts out of.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep: Option<Keep>,
    /// machine id → absolute path of the project folder on that machine.
    #[serde(default)]
    pub paths: BTreeMap<String, PathBuf>,
    pub created: i64,
}

impl Project {
    /// Effective exclude globs (defaults minus opt-outs, plus own).
    pub fn excludes(&self, cfg: &Config) -> Vec<String> {
        let mut v: Vec<String> = cfg
            .defaults
            .exclude
            .iter()
            .filter(|e| !self.include.contains(e))
            .cloned()
            .collect();
        for e in &self.exclude {
            if !v.contains(e) {
                v.push(e.clone());
            }
        }
        v
    }

    pub fn keep<'a>(&'a self, cfg: &'a Config) -> &'a Keep {
        self.keep.as_ref().unwrap_or(&cfg.defaults.keep)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Projects {
    #[serde(default)]
    pub projects: BTreeMap<String, Project>,
}

impl Projects {
    pub fn load(root: &Path) -> Result<Self> {
        let p: Projects = load_toml(&root.join("projects.toml"))?;
        for (name, proj) in &p.projects {
            if !crate::util::valid_name(name) {
                bail!("projects.toml: invalid project name `{name}`");
            }
            for e in proj.exclude.iter().chain(proj.include.iter()) {
                crate::scan::validate_glob(e)
                    .with_context(|| format!("projects.toml: project `{name}`"))?;
            }
            for path in proj.paths.values() {
                if !path.is_absolute() {
                    bail!(
                        "projects.toml: project `{name}` has a relative path {}",
                        path.display()
                    );
                }
            }
        }
        Ok(p)
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        save_toml(
            &root.join("projects.toml"),
            "# Managed by borgport — use `borgport project …` to change it.\n\n",
            self,
        )
    }

    pub fn get(&self, name: &str) -> Result<&Project> {
        self.projects.get(name).with_context(|| self.unknown(name))
    }

    pub fn get_mut(&mut self, name: &str) -> Result<&mut Project> {
        let msg = self.unknown(name);
        self.projects.get_mut(name).context(msg)
    }

    fn unknown(&self, name: &str) -> String {
        let close = self
            .projects
            .keys()
            .find(|k| similar(k, name))
            .map(|k| format!(" — did you mean `{k}`?"))
            .unwrap_or_else(|| " (see `borgport project list`)".into());
        format!("unknown project `{name}`{close}")
    }
}

/// Cheap "did you mean": same length ±1 and ≤ 2 differing positions, or a
/// prefix relation.
fn similar(a: &str, b: &str) -> bool {
    if a.starts_with(b) || b.starts_with(a) {
        return true;
    }
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    // count mismatches allowing one skipped char in the longer string
    let mut i = 0;
    let mut j = 0;
    let mut diff = 0;
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
        } else {
            diff += 1;
            if short.len() < long.len() {
                j += 1;
            } else {
                i += 1;
                j += 1;
            }
        }
    }
    diff + (long.len() - j) + (short.len() - i) <= 2
}

// --- machines.toml ------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub label: String,
    #[serde(default)]
    pub hostname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_fs_uuid: Option<String>,
    #[serde(default)]
    pub last_seen: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machines {
    #[serde(default)]
    pub machines: BTreeMap<String, Machine>,
}

impl Machines {
    pub fn load(root: &Path) -> Result<Self> {
        load_toml(&root.join("machines.toml"))
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        save_toml(
            &root.join("machines.toml"),
            "# Managed by borgport — use `borgport machine …` to change it.\n\n",
            self,
        )
    }
    /// Label for a machine id (falls back to a short id).
    pub fn label(&self, id: &str) -> String {
        self.machines
            .get(id)
            .map(|m| m.label.clone())
            .unwrap_or_else(|| format!("?{}", &id[..id.len().min(6)]))
    }
    pub fn by_label(&self, label: &str) -> Option<&str> {
        self.machines
            .iter()
            .find(|(_, m)| m.label == label)
            .map(|(id, _)| id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_and_matches_defaults() {
        let c: Config = toml::from_str(Config::template()).unwrap();
        c.validate().unwrap();
        assert_eq!(c.settings.compression, DEFAULT_COMPRESSION);
        assert_eq!(c.defaults.keep, Keep::default());
    }

    #[test]
    fn typos_are_errors() {
        assert!(toml::from_str::<Config>("[settings]\ncahce = \"stick\"\n").is_err());
        assert!(toml::from_str::<Config>("[defaults]\nexcludes = []\n").is_err());
        assert!(
            toml::from_str::<Projects>("[projects.a]\nstatus = \"actve\"\ncreated = 0\n").is_err()
        );
    }

    #[test]
    fn compression_validation() {
        for ok in ["zstd,6", "lz4", "none", "auto,zstd,3", "zlib,9", "zstd"] {
            validate_compression(ok).unwrap();
        }
        for bad in ["zstd,99", "lz4,3", "gzip", "zstd,x"] {
            assert!(validate_compression(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn did_you_mean() {
        assert!(similar("notes", "notess"));
        assert!(similar("webapp", "webap"));
        assert!(similar("thesis", "thesls"));
        assert!(!similar("photos", "webapp"));
    }

    #[test]
    fn excludes_merge() {
        let cfg = Config::default();
        let p = Project {
            exclude: vec!["**/dist".into()],
            include: vec!["**/target".into()],
            ..Default::default()
        };
        let e = p.excludes(&cfg);
        assert!(e.contains(&"**/dist".to_string()));
        assert!(!e.contains(&"**/target".to_string()));
        assert!(e.contains(&"**/node_modules".to_string()));
    }
}
