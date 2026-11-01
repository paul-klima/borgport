//! Interrupt handling (Ctrl-C, SIGTERM, SIGHUP).
//!
//! A watcher thread owns the signals. While a child (borg) runs, the signal
//! is recorded and passed on to it, so it winds down cleanly and releases its
//! repository lock; we then unwind normally. When no child runs, the watcher wipes every registered secret/temp
//! path and exits with 130 — so a decrypted key never outlives the process.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Mutex;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static CHILD: AtomicI32 = AtomicI32::new(0);
static CLEANUP: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static MOUNTS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Install the watcher. Call once at startup.
pub fn install() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP]) else {
        return;
    };
    std::thread::spawn(move || {
        for sig in signals.forever() {
            INTERRUPTED.store(true, Ordering::SeqCst);
            let child = CHILD.load(Ordering::SeqCst);
            if child > 0 {
                // Make sure the child stops too (a terminal Ctrl-C reaches it
                // anyway; a `kill` aimed at us alone would not). borg treats a
                // repeated SIGINT like the first one: abort cleanly.
                if let Some(pid) = rustix::process::Pid::from_raw(child) {
                    let s = if sig == SIGINT {
                        rustix::process::Signal::INT
                    } else {
                        rustix::process::Signal::TERM
                    };
                    let _ = rustix::process::kill_process(pid, s);
                }
                continue;
            }
            emergency_cleanup();
            eprintln!("\ninterrupted — temporary files and keys removed");
            std::process::exit(130);
        }
    });
}

/// Whether an interrupt arrived (checked by long-running loops).
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Bail out of a long loop if the user pressed Ctrl-C.
pub fn check() -> anyhow::Result<()> {
    if interrupted() {
        anyhow::bail!(crate::output::Exit::interrupted());
    }
    Ok(())
}

/// Mark `pid` as the running child (0 = none).
pub fn set_child(pid: u32) {
    CHILD.store(pid as i32, Ordering::SeqCst);
}

/// Register a path to delete if the process is killed by a signal.
pub fn register_cleanup(path: &Path) {
    if let Ok(mut v) = CLEANUP.lock() {
        v.push(path.to_path_buf());
    }
}

/// Unregister a path (normal cleanup already happened).
pub fn unregister_cleanup(path: &Path) {
    if let Ok(mut v) = CLEANUP.lock() {
        v.retain(|p| p != path);
    }
}

/// Register a FUSE mount point to unmount if the process is interrupted.
pub fn register_mount(path: &Path) {
    if let Ok(mut v) = MOUNTS.lock() {
        v.push(path.to_path_buf());
    }
}

pub fn unregister_mount(path: &Path) {
    if let Ok(mut v) = MOUNTS.lock() {
        v.retain(|p| p != path);
    }
}

fn emergency_cleanup() {
    let mounts = MOUNTS.lock().map(|v| v.clone()).unwrap_or_default();
    for m in mounts {
        let ok = std::process::Command::new("borg")
            .arg("umount")
            .arg(&m)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            for tool in ["fusermount3", "fusermount"] {
                if std::process::Command::new(tool)
                    .arg("-u")
                    .arg(&m)
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    break;
                }
            }
        }
    }
    let paths = CLEANUP.lock().map(|v| v.clone()).unwrap_or_default();
    for p in paths.iter().rev() {
        let _ = crate::fsutil::remove_entry(p);
    }
}
