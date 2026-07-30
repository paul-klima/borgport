//! Master-password vault (`data/vault.age`).
//!
//! An age-encrypted TOML blob holding per-project borg secrets. Encryption
//! uses age's scrypt passphrase mode, so a single master password unlocks
//! everything. The vault is safe to copy off the (LUKS) stick — without the
//! master password it is useless.

use age::secrecy::SecretString;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// scrypt work factor (log2 N). Tunable via env so tests can run fast.
fn work_factor() -> u8 {
    std::env::var("BORGPORT_SCRYPT_WORKFACTOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(18)
}

/// Encrypt `plaintext` with a scrypt passphrase.
pub fn encrypt(passphrase: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut recipient = age::scrypt::Recipient::new(SecretString::from(passphrase.to_owned()));
    recipient.set_work_factor(work_factor());
    age::encrypt(&recipient, plaintext).context("age encryption failed")
}

/// Decrypt an age scrypt blob. Fails on a wrong passphrase or tampering.
pub fn decrypt(passphrase: &str, ciphertext: &[u8]) -> Result<Vec<u8>> {
    let identity = age::scrypt::Identity::new(SecretString::from(passphrase.to_owned()));
    age::decrypt(&identity, ciphertext)
        .context("vault decryption failed (wrong master password or corrupt vault)")
}

/// Decrypted vault contents.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Vault {
    #[serde(default)]
    pub secrets: BTreeMap<String, ProjectSecret>,
}

/// Per-project borg secret material.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectSecret {
    /// Borg repository passphrase.
    pub borg_passphrase: String,
    /// Exported borg keyfile contents (keyfile mode), if any.
    #[serde(default)]
    pub keyfile: Option<String>,
}

impl Vault {
    /// Serialize to TOML (the plaintext form kept in the session cache).
    pub fn to_toml(&self) -> Result<String> {
        toml::to_string(self).context("serializing vault")
    }

    /// Parse from the TOML plaintext form.
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).context("parsing vault contents")
    }

    /// Open and decrypt a vault file.
    pub fn open(path: &Path, passphrase: &str) -> Result<Self> {
        let ct = fs::read(path).with_context(|| format!("reading vault {}", path.display()))?;
        let pt = decrypt(passphrase, &ct)?;
        let text = String::from_utf8(pt).context("vault is not valid UTF-8")?;
        Self::from_toml(&text)
    }

    /// Encrypt and write the vault atomically (write temp, then rename).
    pub fn save(&self, path: &Path, passphrase: &str) -> Result<()> {
        let text = self.to_toml()?;
        let ct = encrypt(passphrase, text.as_bytes())?;
        let tmp = path.with_extension("age.tmp");
        fs::write(&tmp, &ct).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fast() {
        std::env::set_var("BORGPORT_SCRYPT_WORKFACTOR", "10");
    }

    #[test]
    fn roundtrip_ok() {
        fast();
        let ct = encrypt("hunter2", b"secret data").unwrap();
        assert_ne!(ct, b"secret data");
        let pt = decrypt("hunter2", &ct).unwrap();
        assert_eq!(pt, b"secret data");
    }

    #[test]
    fn wrong_passphrase_fails() {
        fast();
        let ct = encrypt("correct", b"x").unwrap();
        assert!(decrypt("wrong", &ct).is_err());
    }

    #[test]
    fn tamper_fails() {
        fast();
        let mut ct = encrypt("pw", b"payload").unwrap();
        let last = ct.len() - 1;
        ct[last] ^= 0xff;
        assert!(decrypt("pw", &ct).is_err());
    }

    #[test]
    fn vault_toml_roundtrip() {
        let mut v = Vault::default();
        v.secrets.insert(
            "a".into(),
            ProjectSecret {
                borg_passphrase: "p".into(),
                keyfile: Some("KEY".into()),
            },
        );
        let text = v.to_toml().unwrap();
        assert_eq!(Vault::from_toml(&text).unwrap(), v);
    }
}
