//! Small helpers: randomness, hex, time, hostname, prompts.

use anyhow::{Context, Result};
use std::io::{IsTerminal, Read, Write};

/// Fill `buf` from the kernel CSPRNG. Fails loudly: this backs repo
/// passphrases and ids, so silent weak randomness would be catastrophic.
pub fn fill_random(buf: &mut [u8]) -> Result<()> {
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .context("reading randomness from /dev/urandom")
}

pub fn random_hex(bytes: usize) -> Result<String> {
    let mut b = vec![0u8; bytes];
    fill_random(&mut b)?;
    Ok(hex(&b))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Kernel hostname (display only — never used as identity).
pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

pub fn stdin_is_tty() -> bool {
    std::io::stdin().is_terminal()
}

/// Read one line from stdin after printing `prompt` (no TTY needed, so it
/// also works with piped answers). EOF yields `None`.
pub fn prompt_line(prompt: &str) -> Result<Option<String>> {
    print!("{prompt}");
    std::io::stdout().flush().ok();
    let mut line = String::new();
    let n = std::io::stdin()
        .read_line(&mut line)
        .context("reading input")?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_string()))
}

/// y/N question; anything but y/yes (incl. EOF) is "no".
pub fn confirm(prompt: &str) -> Result<bool> {
    Ok(matches!(
        prompt_line(&format!("{prompt} [y/N] "))?
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "y" | "yes"
    ))
}

/// Y/n question (default yes) — only for harmless, helpful actions.
pub fn confirm_default_yes(prompt: &str) -> Result<bool> {
    let a = prompt_line(&format!("{prompt} [Y/n] "))?;
    Ok(match a {
        None => false,
        Some(s) => !matches!(s.to_ascii_lowercase().as_str(), "n" | "no"),
    })
}

/// Validate a short identifier (project name, machine label).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with(['.', '_', '-'])
}

/// Run `cmd --version` and return its first line, if it runs.
pub fn tool_version(cmd: &str) -> Option<String> {
    let out = std::process::Command::new(cmd)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
}

/// Whether `bin` exists on PATH.
pub fn which(bin: &str) -> bool {
    which_path(bin).is_some()
}

/// Where `bin` is found on PATH.
pub fn which_path(bin: &str) -> Option<std::path::PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|d| d.join(bin))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_name("web-app.2"));
        assert!(!valid_name("../x"));
        assert!(!valid_name("_meta"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("a b"));
        assert!(!valid_name(&"a".repeat(65)));
    }
}
