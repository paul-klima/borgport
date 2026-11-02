//! Session agent: keeps the decrypted vault in memory after `unlock`.
//!
//! `unlock` starts a small background process (`borgport __agent`) that holds
//! the vault in RAM only — nothing is written to disk — and answers requests
//! on a unix socket in the private runtime directory (only our uid may talk
//! to it). It exits, wiping the vault, when the session has been idle for
//! `idle` seconds, after `max` seconds in total, when the stick disappears,
//! or on `lock`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
enum Request {
    Get,
    Put { vault: String },
    Status,
    Stop,
}

#[derive(Serialize, Deserialize, Default)]
struct Response {
    ok: bool,
    #[serde(default)]
    vault: Option<String>,
    /// The master password, so vault changes (project add/rename) don't
    /// have to ask again. It unlocks nothing the vault itself doesn't.
    #[serde(default)]
    master: Option<String>,
    #[serde(default)]
    idle_left: u64,
    #[serde(default)]
    max_left: u64,
}

pub fn socket_path(set_id: &str) -> Result<PathBuf> {
    Ok(crate::tmp::runtime_dir()?.join(format!("agent-{set_id}.sock")))
}

fn request(set_id: &str, req: &Request) -> Option<Response> {
    request_pid(set_id, req).map(|(r, _)| r)
}

/// Like `request`, also returning the agent's pid (from the socket's peer
/// credentials).
fn request_pid(set_id: &str, req: &Request) -> Option<(Response, i32)> {
    let sock = socket_path(set_id).ok()?;
    let mut s = UnixStream::connect(&sock).ok()?;
    let pid = rustix::net::sockopt::socket_peercred(&s)
        .ok()
        .map(|c| c.pid.as_raw_nonzero().get())
        .unwrap_or(0);
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let mut line = serde_json::to_string(req).ok()?;
    line.push('\n');
    s.write_all(line.as_bytes()).ok()?;
    let mut resp = String::new();
    BufReader::new(s).read_line(&mut resp).ok()?;
    Some((serde_json::from_str(&resp).ok()?, pid))
}

/// What the session handed to the agent at start (read from its stdin).
#[derive(Serialize, Deserialize)]
struct Handover {
    vault: String,
    master: String,
}

/// The cached vault (TOML), refreshing the idle timer. `None` = locked.
pub fn get(set_id: &str) -> Option<String> {
    request(set_id, &Request::Get).and_then(|r| r.vault)
}

/// The cached master password (refreshing the idle timer). `None` = locked.
pub fn master(set_id: &str) -> Option<String> {
    request(set_id, &Request::Get).and_then(|r| r.master)
}

/// Replace the cached vault (after it changed on disk). No-op when locked.
pub fn put(set_id: &str, vault_toml: &str) {
    let _ = request(
        set_id,
        &Request::Put {
            vault: vault_toml.to_string(),
        },
    );
}

/// (idle seconds left, total seconds left) of the running session.
pub fn status(set_id: &str) -> Option<(u64, u64)> {
    request(set_id, &Request::Status)
        .filter(|r| r.ok)
        .map(|r| (r.idle_left, r.max_left))
}

/// End the session. Waits (up to 5 s) until the agent process is gone —
/// its binary lives on the stick, so the stick can't be unmounted before.
pub fn stop(set_id: &str) -> bool {
    let Some((resp, pid)) = request_pid(set_id, &Request::Stop) else {
        return false;
    };
    if pid > 0 {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while proc.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    resp.ok
}

/// Start an agent holding `vault_toml` (replacing a running one).
pub fn start(
    stick_root: &Path,
    set_id: &str,
    vault_toml: &str,
    master: &str,
    idle: u64,
    max: u64,
) -> Result<()> {
    stop(set_id);
    let exe = std::env::current_exe().context("locating borgport binary")?;
    let mut cmd = Command::new(exe);
    cmd.arg("__agent")
        .arg(stick_root)
        .arg(set_id)
        .arg(idle.to_string())
        .arg(max.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir("/");
    // Detach from the terminal's session so Ctrl-C in the shell or closing
    // this command doesn't kill the agent.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            let _ = rustix::process::setsid();
            Ok(())
        });
    }
    let mut child = cmd.spawn().context("starting session agent")?;
    child
        .stdin
        .take()
        .context("agent stdin")?
        .write_all(
            serde_json::to_string(&Handover {
                vault: vault_toml.to_string(),
                master: master.to_string(),
            })?
            .as_bytes(),
        )
        .context("handing vault to agent")?;
    // Wait until it answers.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if status(set_id).is_some() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    bail!("session agent did not start")
}

/// Agent main loop (`borgport __agent <root> <set_id> <idle> <max>`).
pub fn serve(root: PathBuf, set_id: String, idle: u64, max: u64) -> Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let Handover {
        mut vault,
        mut master,
    } = serde_json::from_str(&input).context("reading the session handover")?;
    wipe(&mut input);
    let sock = socket_path(&set_id)?;
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).context("binding agent socket")?;
    listener.set_nonblocking(true)?;
    let me = rustix::process::getuid();
    let started = Instant::now();
    let mut last_use = Instant::now();
    let mut last_check = Instant::now();
    let stick_marker = root.join("stick.toml");

    let result = loop {
        if last_use.elapsed().as_secs() >= idle || started.elapsed().as_secs() >= max {
            break Ok(());
        }
        if last_check.elapsed() >= Duration::from_secs(2) {
            last_check = Instant::now();
            let present = std::fs::read_to_string(&stick_marker)
                .map(|s| s.contains(&set_id))
                .unwrap_or(false);
            if !present {
                break Ok(());
            }
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let peer_ok = rustix::net::sockopt::socket_peercred(&stream)
                    .map(|c| c.uid == me)
                    .unwrap_or(false);
                if !peer_ok {
                    continue;
                }
                stream.set_nonblocking(false).ok();
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let mut resp = Response {
                    ok: true,
                    ..Default::default()
                };
                let mut stop = false;
                match serde_json::from_str::<Request>(&line) {
                    Ok(Request::Get) => {
                        last_use = Instant::now();
                        resp.vault = Some(vault.clone());
                        resp.master = Some(master.clone());
                    }
                    Ok(Request::Put { vault: v }) => {
                        last_use = Instant::now();
                        vault = v;
                    }
                    Ok(Request::Status) => {}
                    Ok(Request::Stop) => stop = true,
                    Err(_) => resp.ok = false,
                }
                resp.idle_left = idle.saturating_sub(last_use.elapsed().as_secs());
                resp.max_left = max.saturating_sub(started.elapsed().as_secs());
                let mut out = serde_json::to_string(&resp).unwrap_or_default();
                out.push('\n');
                let _ = stream.write_all(out.as_bytes());
                if stop {
                    break Ok(());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => break Err(e.into()),
        }
    };
    // Best-effort wipe of the plaintext before exit.
    wipe(&mut vault);
    wipe(&mut master);
    let _ = std::fs::remove_file(&sock);
    result
}

fn wipe(s: &mut str) {
    // SAFETY: zero bytes are valid UTF-8.
    unsafe {
        for b in s.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
}
