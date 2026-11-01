//! Terminal styling: colours and a progress line.
//!
//! Only plain ANSI SGR codes (16 colours, bold, dim) and `\r` + `ESC[K` are
//! used — every terminal from the Linux console over xterm/GNOME/Konsole to
//! kitty and ghostty understands them, and nothing depends on terminfo (so a
//! missing `xterm-kitty` / `xterm-ghostty` entry over SSH doesn't matter).
//!
//! Colours are on when the stream is a terminal, unless `NO_COLOR` is set or
//! `TERM=dumb`; `FORCE_COLOR` / `CLICOLOR_FORCE` turn them on for pipes.

use std::io::{IsTerminal, Write};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

fn env_set(k: &str) -> bool {
    std::env::var_os(k).is_some_and(|v| !v.is_empty() && v != "0")
}

fn decide(is_tty: bool) -> bool {
    if env_set("NO_COLOR") {
        return false;
    }
    if env_set("FORCE_COLOR") || env_set("CLICOLOR_FORCE") {
        return true;
    }
    is_tty && std::env::var("TERM").map_or(true, |t| t != "dumb")
}

fn out_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| decide(std::io::stdout().is_terminal()))
}

fn err_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| decide(std::io::stderr().is_terminal()))
}

fn paint(on: bool, code: &str, s: &str) -> String {
    if on {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// Styles for stdout.
pub fn green(s: &str) -> String {
    paint(out_on(), "32", s)
}
pub fn yellow(s: &str) -> String {
    paint(out_on(), "33", s)
}
pub fn red(s: &str) -> String {
    paint(out_on(), "31", s)
}
pub fn cyan(s: &str) -> String {
    paint(out_on(), "36", s)
}
pub fn bold(s: &str) -> String {
    paint(out_on(), "1", s)
}
pub fn dim(s: &str) -> String {
    paint(out_on(), "2", s)
}

/// Styles for stderr (errors, warnings, notes).
pub fn err_red(s: &str) -> String {
    paint(err_on(), "1;31", s)
}
pub fn err_yellow(s: &str) -> String {
    paint(err_on(), "33", s)
}

/// `s` left-aligned in `w` visible columns (ANSI codes don't count).
pub fn pad(s: &str, w: usize) -> String {
    let visible = visible_width(s);
    format!("{s}{}", " ".repeat(w.saturating_sub(visible)))
}

fn visible_width(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        match (esc, c) {
            (false, '\x1b') => esc = true,
            (true, 'm') => esc = false,
            (true, _) => {}
            (false, _) => n += 1,
        }
    }
    n
}

/// A single self-overwriting status line on stderr ("scanning … 12 345
/// files"), shown only on a terminal and only if the job takes a moment.
pub struct Progress {
    on: bool,
    what: &'static str,
    start: Instant,
    last: Instant,
    shown: bool,
}

impl Progress {
    pub fn new(what: &'static str) -> Progress {
        let now = Instant::now();
        Progress {
            on: std::io::stderr().is_terminal()
                && std::env::var("TERM").map_or(true, |t| t != "dumb"),
            what,
            start: now,
            last: now,
            shown: false,
        }
    }

    pub fn tick(&mut self, n: u64, unit: &str) {
        if !self.on {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.start) < Duration::from_millis(400)
            || now.duration_since(self.last) < Duration::from_millis(100)
        {
            return;
        }
        self.last = now;
        self.shown = true;
        let mut e = std::io::stderr().lock();
        let _ = write!(e, "\r\x1b[K{} … {n} {unit}", self.what);
        let _ = e.flush();
    }

    pub fn done(&mut self) {
        if self.shown {
            eprint!("\r\x1b[K");
            self.shown = false;
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        self.done();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad_ignores_escapes() {
        assert_eq!(pad("\x1b[32mok\x1b[0m", 4), "\x1b[32mok\x1b[0m  ");
        assert_eq!(pad("abc", 2), "abc");
    }
}
