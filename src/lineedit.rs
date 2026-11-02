//! A small line editor for interactive folder questions: the answer is
//! pre-filled and editable, and TAB completes folder names (bash-style:
//! common prefix first, a second TAB lists the candidates).
//!
//! The whole line is one path, so names with spaces need no quoting.
//! Without a terminal it falls back to reading a plain line.

use anyhow::{bail, Context, Result};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

/// Ask for a folder. `default` is pre-filled. `None` = end of input.
pub fn read_path(prompt: &str, default: &str) -> Result<Option<String>> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() || !std::io::stdout().is_terminal() {
        let a = crate::util::prompt_line(&format!("{prompt}[{default}]: "))?;
        return Ok(a.map(|a| if a.is_empty() { default.to_string() } else { a }));
    }
    let _raw = RawMode::enter()?;
    let mut ed = Editor {
        buf: default.chars().collect(),
        cur: default.chars().count(),
        prompt: prompt.to_string(),
        last_tab: false,
    };
    ed.redraw();
    let mut input = stdin.lock();
    loop {
        let Some(key) = read_key(&mut input)? else {
            println!("\r");
            return Ok(None);
        };
        let tab = key == Key::Tab;
        match key {
            Key::Enter => {
                print!("\r\n");
                return Ok(Some(ed.buf.iter().collect::<String>().trim().to_string()));
            }
            Key::CtrlC => {
                print!("^C\r\n");
                std::io::stdout().flush().ok();
                bail!(crate::output::Exit::interrupted());
            }
            Key::CtrlD if ed.buf.is_empty() => {
                print!("\r\n");
                return Ok(None);
            }
            Key::Char(c) => {
                ed.buf.insert(ed.cur, c);
                ed.cur += 1;
            }
            Key::Backspace if ed.cur > 0 => {
                ed.cur -= 1;
                ed.buf.remove(ed.cur);
            }
            Key::Delete if ed.cur < ed.buf.len() => {
                ed.buf.remove(ed.cur);
            }
            Key::Left if ed.cur > 0 => ed.cur -= 1,
            Key::Right if ed.cur < ed.buf.len() => ed.cur += 1,
            Key::Home => ed.cur = 0,
            Key::End => ed.cur = ed.buf.len(),
            Key::CtrlU => {
                ed.buf.drain(..ed.cur);
                ed.cur = 0;
            }
            Key::CtrlW => {
                let mut i = ed.cur;
                while i > 0 && ed.buf[i - 1] == '/' {
                    i -= 1;
                }
                while i > 0 && ed.buf[i - 1] != '/' {
                    i -= 1;
                }
                ed.buf.drain(i..ed.cur);
                ed.cur = i;
            }
            Key::Tab => {
                let before: String = ed.buf[..ed.cur].iter().collect();
                let (done, candidates) = complete(&before);
                if done != before {
                    let rest: Vec<char> = ed.buf[ed.cur..].to_vec();
                    ed.buf = done.chars().chain(rest).collect();
                    ed.cur = done.chars().count();
                } else if candidates.len() > 1 && ed.last_tab {
                    print!("\r\n");
                    for c in candidates.iter().take(60) {
                        print!("{c}  ");
                    }
                    if candidates.len() > 60 {
                        print!("… ({} more)", candidates.len() - 60);
                    }
                    print!("\r\n");
                } else if candidates.is_empty() {
                    print!("\x07"); // bell: nothing matches
                }
            }
            _ => {}
        }
        ed.last_tab = tab;
        ed.redraw();
    }
}

struct Editor {
    buf: Vec<char>,
    cur: usize,
    prompt: String,
    last_tab: bool,
}

impl Editor {
    fn redraw(&self) {
        let text: String = self.buf.iter().collect();
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "\r\x1b[K{}{text}", self.prompt);
        let back = self.buf.len() - self.cur;
        if back > 0 {
            let _ = write!(out, "\x1b[{back}D");
        }
        let _ = out.flush();
    }
}

/// Complete the folder path `input` (as typed: `~/…`, relative or
/// absolute). Returns the new text and the matching folder names.
pub fn complete(input: &str) -> (String, Vec<String>) {
    let (dir_part, prefix) = match input.rfind('/') {
        Some(i) => (&input[..=i], &input[i + 1..]),
        None => ("", input),
    };
    let dir: PathBuf = if dir_part.is_empty() {
        PathBuf::from(".")
    } else {
        crate::fsutil::expand_tilde(dir_part)
    };
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return (input.to_string(), Vec::new());
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| is_dir(&e.path()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(prefix) && (prefix.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort();
    match names.len() {
        0 => (input.to_string(), names),
        1 => (format!("{dir_part}{}/", names[0]), names),
        _ => {
            let common = common_prefix(&names);
            (format!("{dir_part}{common}"), names)
        }
    }
}

fn is_dir(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

fn common_prefix(names: &[String]) -> String {
    let first: Vec<char> = names[0].chars().collect();
    let mut n = first.len();
    for other in &names[1..] {
        n = n.min(
            first
                .iter()
                .zip(other.chars())
                .take_while(|(a, b)| **a == *b)
                .count(),
        );
    }
    first[..n].iter().collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Key {
    Char(char),
    Enter,
    Tab,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    CtrlC,
    CtrlD,
    CtrlU,
    CtrlW,
    Other,
}

fn byte(r: &mut impl Read) -> Result<Option<u8>> {
    let mut b = [0u8; 1];
    match r.read(&mut b).context("reading the terminal")? {
        0 => Ok(None),
        _ => Ok(Some(b[0])),
    }
}

fn read_key(r: &mut impl Read) -> Result<Option<Key>> {
    let Some(b) = byte(r)? else { return Ok(None) };
    Ok(Some(match b {
        b'\r' | b'\n' => Key::Enter,
        b'\t' => Key::Tab,
        0x7f | 0x08 => Key::Backspace,
        0x03 => Key::CtrlC,
        0x04 => Key::CtrlD,
        0x15 => Key::CtrlU,
        0x17 => Key::CtrlW,
        0x01 => Key::Home,
        0x05 => Key::End,
        0x1b => match byte(r)? {
            Some(b'[') | Some(b'O') => match byte(r)? {
                Some(b'C') => Key::Right,
                Some(b'D') => Key::Left,
                Some(b'H') => Key::Home,
                Some(b'F') => Key::End,
                Some(d @ b'0'..=b'9') => {
                    // ESC [ n ~  (3 = Delete, 1/7 = Home, 4/8 = End)
                    let mut code = vec![d];
                    while let Some(x) = byte(r)? {
                        if x == b'~' {
                            break;
                        }
                        code.push(x);
                        if code.len() > 4 {
                            break;
                        }
                    }
                    match code.as_slice() {
                        b"3" => Key::Delete,
                        b"1" | b"7" => Key::Home,
                        b"4" | b"8" => Key::End,
                        _ => Key::Other,
                    }
                }
                _ => Key::Other,
            },
            _ => Key::Other,
        },
        c if c < 0x20 => Key::Other,
        c => {
            // UTF-8: read the continuation bytes
            let len = match c {
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => 1,
            };
            let mut v = vec![c];
            for _ in 1..len {
                match byte(r)? {
                    Some(x) => v.push(x),
                    None => break,
                }
            }
            match std::str::from_utf8(&v).ok().and_then(|s| s.chars().next()) {
                Some(ch) => Key::Char(ch),
                None => Key::Other,
            }
        }
    }))
}

/// Terminal in raw mode for the lifetime of the guard.
struct RawMode {
    saved: rustix::termios::Termios,
}

impl RawMode {
    fn enter() -> Result<RawMode> {
        let stdin = std::io::stdin();
        let saved = rustix::termios::tcgetattr(&stdin).context("reading terminal settings")?;
        let mut raw = saved.clone();
        raw.make_raw();
        // keep output post-processing (\n → \r\n) for everything else
        raw.output_modes = saved.output_modes;
        rustix::termios::tcsetattr(&stdin, rustix::termios::OptionalActions::Flush, &raw)
            .context("setting terminal mode")?;
        Ok(RawMode { saved })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = rustix::termios::tcsetattr(
            std::io::stdin(),
            rustix::termios::OptionalActions::Flush,
            &self.saved,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completes_folders_with_spaces() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().display().to_string();
        std::fs::create_dir_all(t.path().join("Sprunggelenk Juni 2026")).unwrap();
        std::fs::create_dir_all(t.path().join("Sprint")).unwrap();
        std::fs::create_dir_all(t.path().join(".hidden")).unwrap();
        std::fs::write(t.path().join("Sprungfile"), "x").unwrap();
        let (s, c) = complete(&format!("{base}/Spr"));
        assert_eq!(s, format!("{base}/Spr"));
        assert_eq!(c, ["Sprint", "Sprunggelenk Juni 2026"]);
        let (s, _) = complete(&format!("{base}/Sprun"));
        assert_eq!(s, format!("{base}/Sprunggelenk Juni 2026/"));
        let (_, c) = complete(&format!("{base}/"));
        assert!(!c.contains(&".hidden".to_string()) && !c.contains(&"Sprungfile".to_string()));
        let (_, c) = complete(&format!("{base}/.h"));
        assert_eq!(c, [".hidden"]);
    }

    #[test]
    fn keys() {
        let mut r: &[u8] = b"a\x1b[D\x1b[3~\t\r\xc3\xa4";
        let mut keys = Vec::new();
        while let Some(k) = read_key(&mut r).unwrap() {
            keys.push(k);
        }
        assert_eq!(
            keys,
            [
                Key::Char('a'),
                Key::Left,
                Key::Delete,
                Key::Tab,
                Key::Enter,
                Key::Char('ä')
            ]
        );
    }
}
