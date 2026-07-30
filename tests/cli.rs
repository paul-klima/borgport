//! End-to-end CLI tests: drive the real `borgport` binary against isolated
//! temporary "sticks". scrypt runs at a low work factor for speed, and each
//! fixture gets its own XDG_RUNTIME_DIR so session files stay isolated and
//! are cleaned up with the temp dir.

use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_borgport");

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    runtime: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("BACKUP");
        let runtime = dir.path().join("run");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&runtime).unwrap();
        Fixture {
            _dir: dir,
            root,
            runtime,
        }
    }

    /// Base command with a clean, fast, isolated environment.
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        c.args(args);
        c.env("BORGPORT_SCRYPT_WORKFACTOR", "10");
        c.env("XDG_RUNTIME_DIR", &self.runtime);
        c.env_remove("BORGPORT_ROOT");
        c.env_remove("BORGPORT_MASTER");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    /// Run a command with the stick root (and optional master password) set.
    fn run_in_stick(&self, args: &[&str], master: Option<&str>) -> Output {
        let mut c = self.cmd(args);
        c.env("BORGPORT_ROOT", &self.root);
        if let Some(m) = master {
            c.env("BORGPORT_MASTER", m);
        }
        c.output().unwrap()
    }

    fn init(&self, master: &str) -> Output {
        let mut c = self.cmd(&["init"]);
        c.arg(&self.root);
        c.env("BORGPORT_MASTER", master);
        c.output().unwrap()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn init_creates_structure_and_vault() {
    let f = Fixture::new();
    let o = f.init("pw");
    assert!(o.status.success(), "init failed: {}", stderr(&o));
    for p in [
        "config/config.toml",
        "config/projects.toml",
        "activate.sh",
        ".borgport-root",
        "data/vault.age",
    ] {
        assert!(f.root.join(p).exists(), "missing {p}");
    }
    let marker = std::fs::read_to_string(f.root.join(".borgport-root")).unwrap();
    assert!(marker.contains("id ="), "marker has no id: {marker}");
}

#[test]
fn init_refuses_to_overwrite_vault() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let o = f.init("pw2");
    assert!(!o.status.success(), "second init should fail");
    assert!(
        stderr(&o).contains("vault already exists"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn unlock_status_lock_cycle() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());

    let o = f.run_in_stick(&["unlock"], Some("pw"));
    assert!(o.status.success(), "unlock failed: {}", stderr(&o));

    let o = f.run_in_stick(&["status"], None);
    assert!(stdout(&o).contains("unlocked"), "status: {}", stdout(&o));

    let o = f.run_in_stick(&["lock"], None);
    assert!(o.status.success());

    let o = f.run_in_stick(&["status"], None);
    assert!(
        stdout(&o).contains("session: locked"),
        "status: {}",
        stdout(&o)
    );
}

#[test]
fn unlock_wrong_password_fails() {
    let f = Fixture::new();
    assert!(f.init("right").status.success());
    let o = f.run_in_stick(&["unlock"], Some("wrong"));
    assert!(!o.status.success(), "unlock with wrong pw should fail");
    assert!(stderr(&o).contains("decryption failed"), "{}", stderr(&o));
}

#[test]
fn list_projects_empty_after_init() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let o = f.run_in_stick(&["list-projects"], None);
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("no projects"), "{}", stdout(&o));
}

#[test]
fn doctor_reports_tool_versions() {
    let f = Fixture::new();
    let o = f.run(&["doctor"]);
    assert!(o.status.success());
    let s = stdout(&o);
    assert!(s.contains("borgport"), "{s}");
    assert!(s.contains("borg"), "{s}");
}

#[test]
fn completion_bash_generates_script() {
    let f = Fixture::new();
    let o = f.run(&["completion", "bash"]);
    assert!(o.status.success());
    assert!(stdout(&o).contains("_borgport"), "{}", stdout(&o));
}

#[test]
fn commands_require_stick_root() {
    let f = Fixture::new();
    let o = f.run(&["status"]);
    assert!(!o.status.success(), "status without root should fail");
    assert!(stderr(&o).contains("BORGPORT_ROOT"), "{}", stderr(&o));
}

#[test]
fn stub_command_reports_phase() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let o = f.run_in_stick(&["backup", "projekt-a"], None);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("phase 3"), "{}", stderr(&o));
}
