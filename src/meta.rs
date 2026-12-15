//! Per-project meta data on the stick, age-encrypted to the stick's meta key
//! (so a replica in a plain NAS folder leaks no file names):
//!
//! ```text
//! meta/<project>/versions.age      the version log (#seq → machine, parent, …)
//! meta/<project>/index/<seq>.age   file index of each version
//! meta/<project>/ws/<machine>.age  workspace record: base, undo info
//! meta/<project>/wsidx/<machine>.age  scan of the folder at the last save/get
//! ```
//!
//! The version log is mirrored into each archive's borg comment (JSON), so it
//! can be rebuilt from the repository (`validate --repair`).

use age::x25519;
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::fsutil;
use crate::scan::Index;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionKind {
    /// Made by `save`.
    Save,
    /// Made automatically before local changes were overwritten.
    Safety,
    /// Local changes set aside by `get --save-first`: kept like a normal
    /// version, but never offered to other PCs as "latest".
    Parked,
}

impl VersionKind {
    /// Short tag for listings ("" for normal versions).
    pub fn tag(self) -> &'static str {
        match self {
            VersionKind::Save => "",
            VersionKind::Safety => "safety",
            VersionKind::Parked => "parked",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub seq: u32,
    pub archive: String,
    pub machine: String,
    pub kind: VersionKind,
    /// The version this one was based on (the machine's base at save time).
    pub parent: Option<u32>,
    pub message: Option<String>,
    pub time: i64,
    pub files: u64,
    pub bytes: u64,
    /// Change counts relative to the parent.
    pub added: u32,
    pub changed: u32,
    pub removed: u32,
    pub tool: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Versions {
    pub list: Vec<Version>,
}

impl Versions {
    pub fn get(&self, seq: u32) -> Option<&Version> {
        self.list.iter().find(|v| v.seq == seq)
    }
    pub fn next_seq(&self) -> u32 {
        self.list.iter().map(|v| v.seq).max().unwrap_or(0) + 1
    }
    /// Newest regular version (safety versions never count as "latest").
    pub fn latest(&self) -> Option<&Version> {
        self.list
            .iter()
            .filter(|v| v.kind == VersionKind::Save)
            .max_by_key(|v| v.seq)
    }
    pub fn latest_from(&self, machine: &str) -> Option<&Version> {
        self.list
            .iter()
            .filter(|v| v.kind == VersionKind::Save && v.machine == machine)
            .max_by_key(|v| v.seq)
    }
    /// The newest version both `a` and `b` build on (their common ancestor).
    pub fn common_ancestor(&self, a: u32, b: u32) -> Option<u32> {
        let mut of_b = std::collections::HashSet::new();
        let mut cur = Some(b);
        while let Some(s) = cur.filter(|s| of_b.insert(*s)) {
            cur = self.get(s).and_then(|v| v.parent);
        }
        let mut cur = Some(a);
        let mut seen = std::collections::HashSet::new();
        while let Some(s) = cur.filter(|s| seen.insert(*s)) {
            if of_b.contains(&s) {
                return Some(s);
            }
            cur = self.get(s).and_then(|v| v.parent);
        }
        None
    }

    /// Is `ancestor` on the parent chain of `seq` (or equal)?
    pub fn descends_from(&self, seq: u32, ancestor: u32) -> bool {
        let mut cur = Some(seq);
        let mut guard = 0;
        while let Some(s) = cur {
            if s == ancestor {
                return true;
            }
            cur = self.get(s).and_then(|v| v.parent);
            guard += 1;
            if guard > 100_000 {
                break;
            }
        }
        false
    }
}

/// Undo information kept after a `get`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undo {
    pub base_before: Option<u32>,
    pub safety: Option<u32>,
    pub target: u32,
    /// Running `undo` now goes forward again (redo of the get).
    #[serde(default)]
    pub redo: bool,
    /// The get only fetched some paths: undo restores the safety version,
    /// there is no redo.
    #[serde(default)]
    pub partial: bool,
    /// For a partial get: the paths it fetched.
    #[serde(default)]
    pub paths: Vec<String>,
    /// How the original get ran (its starting version, and whether local
    /// content was replaced), so a redo repeats it exactly.
    #[serde(default)]
    pub redo_base: Option<u32>,
    #[serde(default)]
    pub redo_overwrite: bool,
}

/// A machine's workspace record for one project (small; the folder's scan
/// is stored separately so listing every machine's base stays cheap).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Workspace {
    /// Version last saved from / got into this folder.
    pub base: Option<u32>,
    pub updated: i64,
    pub undo: Option<Undo>,
}

/// In-progress `get` (written before touching the workspace).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Journal {
    pub target: u32,
    pub base_before: Option<u32>,
    pub safety: Option<u32>,
    pub dest: PathBuf,
    pub started: i64,
}

/// Access to one project's meta directory.
///
/// The meta store uses classic X25519 age keys, which age 0.13 deprecates in
/// favour of post-quantum (`age::pq`) keys. They stay for now: existing sticks
/// store X25519 keys in stick.toml and the vault, and switching needs a
/// migration (see the CHANGELOG).
#[allow(deprecated)]
pub struct Meta {
    dir: PathBuf,
    recipient: x25519::Recipient,
    identity: x25519::Identity,
}

impl Meta {
    #[allow(deprecated)] // X25519 meta keys, see `Meta`
    pub fn open(stick: &Path, project: &str, recipient: &str, identity: &str) -> Result<Meta> {
        Ok(Meta {
            dir: stick.join("meta").join(project),
            recipient: x25519::Recipient::from_str(recipient)
                .map_err(|e| anyhow::anyhow!("bad meta recipient in stick.toml: {e}"))?,
            identity: x25519::Identity::from_str(identity)
                .map_err(|e| anyhow::anyhow!("bad meta identity in vault: {e}"))?,
        })
    }

    fn read<T: DeserializeOwned>(&self, rel: &str) -> Result<Option<T>> {
        let p = self.dir.join(rel);
        let ct = match fs::read(&p) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("reading {}", p.display())),
        };
        let pt = age::decrypt(&self.identity, &ct)
            .with_context(|| format!("decrypting {} (corrupt?)", p.display()))?;
        let v = ciborium::from_reader(pt.as_slice()).with_context(|| {
            format!(
                "decoding {} (corrupt or from another version?)",
                p.display()
            )
        })?;
        Ok(Some(v))
    }

    fn write<T: Serialize>(&self, rel: &str, v: &T) -> Result<()> {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            fsutil::create_private_dir(parent)?;
        }
        let mut pt = Vec::new();
        ciborium::into_writer(v, &mut pt).context("encoding meta data")?;
        let ct = age::encrypt(&self.recipient, &pt).context("encrypting meta data")?;
        fsutil::atomic_write(&p, &ct, 0o600)
    }

    pub fn versions(&self) -> Result<Versions> {
        Ok(self.read("versions.age")?.unwrap_or_default())
    }
    pub fn save_versions(&self, v: &Versions) -> Result<()> {
        self.write("versions.age", v)
    }

    pub fn index(&self, seq: u32) -> Result<Index> {
        match self.read(&format!("index/{seq}.age"))? {
            Some(i) => Ok(i),
            None => {
                bail!("file index of version #{seq} is missing (run `borgport validate --repair`)")
            }
        }
    }
    pub fn save_index(&self, seq: u32, idx: &Index) -> Result<()> {
        self.write(&format!("index/{seq}.age"), idx)
    }
    pub fn remove_index(&self, seq: u32) {
        let _ = fs::remove_file(self.dir.join(format!("index/{seq}.age")));
    }

    pub fn workspace(&self, machine: &str) -> Result<Option<Workspace>> {
        self.read(&format!("ws/{machine}.age"))
    }
    pub fn save_workspace(&self, machine: &str, ws: &Workspace) -> Result<()> {
        self.write(&format!("ws/{machine}.age"), ws)
    }
    /// Scan of the folder at the last save/get (the stat cache).
    pub fn workspace_index(&self, machine: &str) -> Result<Option<Index>> {
        self.read(&format!("wsidx/{machine}.age"))
    }
    pub fn save_workspace_index(&self, machine: &str, idx: &Index) -> Result<()> {
        self.write(&format!("wsidx/{machine}.age"), idx)
    }
    /// All machine ids with a workspace record.
    pub fn workspace_machines(&self) -> Vec<String> {
        let Ok(rd) = fs::read_dir(self.dir.join("ws")) else {
            return Vec::new();
        };
        rd.flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_string_lossy()
                    .strip_suffix(".age")
                    .map(str::to_string)
            })
            .collect()
    }

    pub fn journal(&self, machine: &str) -> Result<Option<Journal>> {
        self.read(&format!("journal/{machine}.age"))
    }
    pub fn save_journal(&self, machine: &str, j: &Journal) -> Result<()> {
        self.write(&format!("journal/{machine}.age"), j)
    }
    pub fn clear_journal(&self, machine: &str) {
        let p = self.dir.join(format!("journal/{machine}.age"));
        let _ = fs::remove_file(&p);
        if let Some(d) = p.parent() {
            fsutil::sync_dir(d);
        }
    }
}

/// Generate a new meta key pair: (recipient, identity).
#[allow(deprecated)] // X25519 meta keys, see `Meta`
pub fn new_meta_key() -> (String, String) {
    use age::secrecy::ExposeSecret;
    let id = x25519::Identity::generate();
    (
        id.to_public().to_string(),
        id.to_string().expose_secret().to_string(),
    )
}

/// JSON for a borg `--comment`: borg expands `{placeholders}` in comments,
/// so braces are doubled.
pub fn borg_comment(v: &Version) -> String {
    serde_json::to_string(v)
        .unwrap_or_default()
        .replace('{', "{{")
        .replace('}', "}}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(seq: u32, parent: Option<u32>, kind: VersionKind, machine: &str) -> Version {
        Version {
            seq,
            archive: format!("v{seq}"),
            machine: machine.into(),
            kind,
            parent,
            message: None,
            time: seq as i64,
            files: 0,
            bytes: 0,
            added: 0,
            changed: 0,
            removed: 0,
            tool: "t".into(),
        }
    }

    #[test]
    fn latest_and_chain() {
        let vs = Versions {
            list: vec![
                v(1, None, VersionKind::Save, "a"),
                v(2, Some(1), VersionKind::Save, "b"),
                v(3, Some(1), VersionKind::Safety, "a"),
                v(4, Some(2), VersionKind::Save, "a"),
            ],
        };
        assert_eq!(vs.latest().unwrap().seq, 4);
        assert_eq!(vs.latest_from("b").unwrap().seq, 2);
        assert!(vs.descends_from(4, 1));
        assert!(!vs.descends_from(3, 2));
        assert_eq!(vs.next_seq(), 5);
    }

    #[test]
    fn encrypted_roundtrip() {
        let t = tempfile::tempdir().unwrap();
        let (r, i) = new_meta_key();
        let m = Meta::open(t.path(), "p", &r, &i).unwrap();
        let mut vs = Versions::default();
        vs.list
            .push(v(1, None, VersionKind::Save, "SECRET_MACHINE_MARKER"));
        m.save_versions(&vs).unwrap();
        assert_eq!(m.versions().unwrap().list, vs.list);
        let raw = fs::read(t.path().join("meta/p/versions.age")).unwrap();
        let marker = b"SECRET_MACHINE_MARKER";
        assert!(
            !raw.windows(marker.len()).any(|w| w == marker),
            "file is encrypted"
        );
        assert!(m.workspace("x").unwrap().is_none());
    }

    #[test]
    fn comment_braces_escaped() {
        let mut x = v(1, None, VersionKind::Save, "a");
        x.message = Some("fix {bug}".into());
        let c = borg_comment(&x);
        assert!(c.starts_with("{{") && c.contains("{{bug}}"));
    }
}
