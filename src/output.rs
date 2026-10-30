//! Output helpers and the exit-code contract.
//!
//! Exit codes: 0 ok · 1 error · 2 completed with warnings · 3 declined or
//! nothing done on purpose · 4 locked (password needed, none available) ·
//! 130 interrupted.

use std::fmt;

/// An error carrying a specific exit code. Use via `bail!(Exit::…)`.
#[derive(Debug)]
pub struct Exit {
    pub code: u8,
    pub msg: String,
}

impl Exit {
    pub fn warnings(msg: impl Into<String>) -> Exit {
        Exit {
            code: 2,
            msg: msg.into(),
        }
    }
    pub fn declined(msg: impl Into<String>) -> Exit {
        Exit {
            code: 3,
            msg: msg.into(),
        }
    }
    pub fn locked(msg: impl Into<String>) -> Exit {
        Exit {
            code: 4,
            msg: msg.into(),
        }
    }
    pub fn interrupted() -> Exit {
        Exit {
            code: 130,
            msg: "interrupted".into(),
        }
    }
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for Exit {}

/// Human-readable byte size (binary units).
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// "5m ago", "3h ago", "2d ago", or a date for anything older than 60 days.
pub fn age(ts: i64) -> String {
    let d = crate::util::now() - ts;
    if d < 0 {
        return "in the future (clock skew?)".into();
    }
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86_399 => format!("{}h ago", d / 3600),
        86_400..=5_183_999 => format!("{}d ago", d / 86_400),
        _ => date(ts),
    }
}

/// UTC date `YYYY-MM-DD` (civil-from-days, no chrono dependency).
pub fn date(ts: i64) -> String {
    let (y, m, d) = civil(ts.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// UTC `YYYY-MM-DD HH:MM`.
pub fn datetime(ts: i64) -> String {
    let secs = ts.rem_euclid(86_400);
    format!("{} {:02}:{:02}", date(ts), secs / 3600, (secs % 3600) / 60)
}

/// Days since epoch → (year, month, day). Howard Hinnant's algorithm.
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Print a JSON value (for `--json`).
pub fn json(v: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(v).unwrap_or_else(|_| "null".into())
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(bytes(10), "10 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_793_358_432), "2026-10-30");
        assert_eq!(datetime(3600 * 25 + 60), "1970-01-02 01:01");
    }
}
