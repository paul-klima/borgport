//! Master-password vault (`vault.age`): borg secrets of every project plus
//! the identity that decrypts the meta data. age scrypt passphrase mode, so a
//! single master password unlocks everything. There is deliberately no
//! recovery path — losing the master password loses the data.

use age::secrecy::SecretString;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::fsutil;

/// scrypt work factor (log2 N). Tests lower it via env for speed.
fn work_factor() -> u8 {
    std::env::var("BORGPORT_SCRYPT_WORKFACTOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18)
}

pub fn encrypt(passphrase: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut r = age::scrypt::Recipient::new(SecretString::from(passphrase.to_owned()));
    r.set_work_factor(work_factor());
    age::encrypt(&r, plaintext).context("age encryption failed")
}

pub fn decrypt(passphrase: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
    let id = age::scrypt::Identity::new(SecretString::from(passphrase.to_owned()));
    age::decrypt(&id, ciphertext)
        .map_err(|_| anyhow::anyhow!("wrong master password (or the vault file is damaged)"))
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProjectSecret {
    pub borg_passphrase: String,
    /// Exported borg keyfile (keyfile mode — the key lives only here).
    pub keyfile: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Vault {
    /// age X25519 identity for `meta/`.
    pub meta_identity: String,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectSecret>,
}

impl Vault {
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string(self).context("serializing vault")
    }
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).context("parsing vault contents")
    }
    pub fn open(path: &Path, master: &str) -> Result<Self> {
        let ct = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let pt = decrypt(master, &ct)?;
        Self::from_toml(&String::from_utf8(pt).context("vault is not UTF-8")?)
    }
    pub fn save(&self, path: &Path, master: &str) -> Result<()> {
        let ct = encrypt(master, self.to_toml()?.as_bytes())?;
        fsutil::atomic_write(path, &ct, 0o600)
    }
    pub fn secret(&self, project: &str) -> Result<&ProjectSecret> {
        self.projects.get(project).with_context(|| {
            format!("no key for project `{project}` in the vault (run `borgport validate`)")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast() {
        std::env::set_var("BORGPORT_SCRYPT_WORKFACTOR", "10");
    }

    #[test]
    fn roundtrip_and_wrong_password() {
        fast();
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("vault.age");
        let mut v = Vault {
            meta_identity: "id".into(),
            ..Default::default()
        };
        v.projects.insert(
            "a".into(),
            ProjectSecret {
                borg_passphrase: "p".into(),
                keyfile: "k".into(),
            },
        );
        v.save(&p, "pw").unwrap();
        assert_eq!(Vault::open(&p, "pw").unwrap(), v);
        let e = Vault::open(&p, "nope").unwrap_err().to_string();
        assert!(e.contains("wrong master password"), "{e}");
    }
}
