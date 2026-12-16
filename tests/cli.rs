//! End-to-end tests: drive the real `borgport` binary (and real borg) against
//! throw-away sticks. Several PCs are simulated with BORGPORT_TEST_MACHINE_ID;
//! scrypt runs at a low work factor; every fixture has its own runtime dir,
//! so sessions never leak between tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_borgport");
const PW: &str = "correct horse";

/// Strip everything a developer's own borgport shell leaks in (BORGPORT_ROOT,
/// the agent socket, prompt settings, a saved master password) and never
/// prompt on the controlling terminal: tests behave the same in a terminal
/// and in CI.
fn hermetic(c: &mut Command) -> &mut Command {
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("BORGPORT_") {
            c.env_remove(k);
        }
    }
    c.env("BORGPORT_TEST_NO_TTY", "1")
}

fn bin() -> Command {
    let mut c = Command::new(BIN);
    hermetic(&mut c);
    c
}

struct Stick {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Stick {
    /// A fresh stick, set up from machine "A".
    fn new() -> Stick {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("run")).unwrap();
        let s = Stick {
            root: dir.path().join("mnt/borgport"),
            dir,
        };
        let o = s.raw(
            "A",
            &["setup", s.dir.path().join("mnt").to_str().unwrap()],
            Some(PW),
        );
        assert!(o.status.success(), "setup failed: {}", err(&o));
        s
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn cmd(&self, machine: &str, args: &[&str], master: Option<&str>) -> Command {
        let mut c = bin();
        c.args(args)
            .env("BORGPORT_SCRYPT_WORKFACTOR", "10")
            .env("XDG_RUNTIME_DIR", self.dir.path().join("run"))
            .env("HOME", self.dir.path())
            .env("BORGPORT_TEST_MACHINE_ID", machine)
            .env("BORGPORT_SETUP_SKIP_CHECKS", "1")
            .stdin(Stdio::null());
        if self.root.exists() {
            c.env("BORGPORT_ROOT", &self.root);
        }
        if let Some(m) = master {
            c.env("BORGPORT_MASTER", m);
        }
        c
    }

    fn raw(&self, machine: &str, args: &[&str], master: Option<&str>) -> Output {
        self.cmd(machine, args, master).output().unwrap()
    }

    /// Run as `machine` with the master password available.
    fn on(&self, machine: &str, args: &[&str]) -> Output {
        self.raw(machine, args, Some(PW))
    }

    fn ok(&self, machine: &str, args: &[&str]) -> String {
        let o = self.on(machine, args);
        assert!(
            o.status.success(),
            "`{}` failed:\n{}\n{}",
            args.join(" "),
            out(&o),
            err(&o)
        );
        out(&o)
    }

    fn with_stdin(&self, machine: &str, args: &[&str], input: &str) -> Output {
        use std::io::Write;
        let mut c = self.cmd(machine, args, Some(PW));
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// Project `webapp` on machine A with a few files, saved once.
    fn with_project(&self) -> PathBuf {
        let p = self.path("a/webapp");
        write(&p.join("src/main.rs"), "v1");
        write(&p.join("README.md"), "readme");
        write(&p.join("node_modules/dep/index.js"), "dep");
        self.ok("A", &["project", "add", "webapp", p.to_str().unwrap()]);
        self.ok("A", &["save", "webapp", "-m", "first"]);
        p
    }
}

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}
fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}
/// Everything about a folder that must survive a save → get round trip:
/// relative path → kind, mode, and content / link target.
fn tree(root: &Path) -> std::collections::BTreeMap<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let mut m = std::collections::BTreeMap::new();
    fn walk(root: &Path, dir: &Path, m: &mut std::collections::BTreeMap<String, String>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            let md = fs::symlink_metadata(&p).unwrap();
            let mode = md.permissions().mode() & 0o777;
            let v = if md.file_type().is_symlink() {
                format!("link -> {}", fs::read_link(&p).unwrap().display())
            } else if md.is_dir() {
                format!("dir {mode:o}")
            } else if md.is_file() {
                format!(
                    "file {mode:o} {}",
                    String::from_utf8_lossy(&fs::read(&p).unwrap())
                )
            } else {
                "other".into()
            };
            m.insert(rel, v);
            if md.is_dir() {
                walk(root, &p, m);
            }
        }
    }
    walk(root, root, &mut m);
    m
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

// --- setup & basics ------------------------------------------------------

#[test]
fn setup_creates_layout_and_refuses_twice() {
    let s = Stick::new();
    for f in [
        "stick.toml",
        "config.toml",
        "projects.toml",
        "machines.toml",
        "vault.age",
        "borgport",
    ] {
        assert!(s.root.join(f).exists(), "{f} missing");
    }
    let o = s.on("A", &["setup", s.root.to_str().unwrap()]);
    assert!(!o.status.success());
    assert!(err(&o).contains("already a borgport stick"));
}

#[test]
fn dashboard_and_help_without_project() {
    let s = Stick::new();
    assert!(s.ok("A", &[]).contains("No projects yet"));
    let help = out(&bin().arg("--help").output().unwrap());
    assert!(help.contains("Everyday use"));
}

#[test]
fn locked_without_password_exits_4() {
    let s = Stick::new();
    s.with_project();
    s.on("A", &["lock"]);
    let o = s.raw("A", &["log", "webapp"], None);
    assert_eq!(o.status.code(), Some(4), "{}", err(&o));
    assert!(err(&o).contains("unlock"));
}

#[test]
fn session_agent_serves_vault_and_locks() {
    let s = Stick::new();
    s.with_project();
    s.ok("A", &["unlock"]);
    // no password needed while unlocked
    let o = s.raw("A", &["log", "webapp"], None);
    assert!(o.status.success(), "{}", err(&o));
    s.ok("A", &["lock"]);
    assert_eq!(s.raw("A", &["log", "webapp"], None).status.code(), Some(4));
}

#[test]
fn session_expires_when_idle() {
    let s = Stick::new();
    s.with_project();
    s.ok("A", &["lock"]);
    let mut c = s.cmd("A", &["unlock"], Some(PW));
    c.env("BORGPORT_TEST_IDLE_SECS", "1");
    assert!(c.output().unwrap().status.success());
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert_eq!(s.raw("A", &["log", "webapp"], None).status.code(), Some(4));
}

#[test]
fn wrong_password_is_clear() {
    let s = Stick::new();
    s.ok("A", &["lock"]);
    let o = s.raw("A", &["unlock"], Some("nope"));
    assert!(!o.status.success());
    assert!(err(&o).contains("wrong master password"));
}

#[test]
fn config_typo_is_an_error() {
    let s = Stick::new();
    let cfg = s.root.join("config.toml");
    fs::write(&cfg, read(&cfg).replace("cache = ", "cahce = ")).unwrap();
    let o = s.on("A", &[]);
    assert!(!o.status.success());
    assert!(err(&o).contains("cahce"), "{}", err(&o));
}

// --- projects ------------------------------------------------------------

#[test]
fn project_add_stores_absolute_path_and_rejects_dangerous_ones() {
    let s = Stick::new();
    let p = s.path("work/proj");
    fs::create_dir_all(&p).unwrap();
    let o = s
        .cmd("A", &["project", "add", "rel", "."], Some(PW))
        .current_dir(&p)
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert!(read(&s.root.join("projects.toml")).contains(p.to_str().unwrap()));
    for bad in [
        "/",
        s.root.to_str().unwrap(),
        s.dir.path().to_str().unwrap(),
    ] {
        let o = s.on("A", &["project", "add", "bad", bad]);
        assert!(!o.status.success(), "{bad} accepted");
    }
}

#[test]
fn project_inferred_from_cwd_and_typo_suggestion() {
    let s = Stick::new();
    let p = s.with_project();
    write(&p.join("src/main.rs"), "v2");
    let o = s
        .cmd("A", &["save"], Some(PW))
        .current_dir(p.join("src"))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("saved `webapp` as #2"));
    let o = s.on("A", &["log", "webap"]);
    assert!(err(&o).contains("did you mean `webapp`"));
}

#[test]
fn save_skips_unchanged_and_refuses_missing_folder() {
    let s = Stick::new();
    let p = s.with_project();
    assert!(s.ok("A", &["save", "webapp"]).contains("nothing changed"));
    fs::rename(&p, s.path("a/moved")).unwrap();
    let o = s.on("A", &["save", "webapp"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("project move"), "{}", err(&o));
    s.ok(
        "A",
        &[
            "project",
            "move",
            "webapp",
            s.path("a/moved").to_str().unwrap(),
        ],
    );
    assert!(s.ok("A", &["save", "webapp"]).contains("nothing changed"));
}

#[test]
fn save_all_continues_after_a_failure() {
    let s = Stick::new();
    for n in ["aa", "bb"] {
        write(&s.path(&format!("{n}/f")), n);
        s.ok("A", &["project", "add", n, s.path(n).to_str().unwrap()]);
    }
    fs::remove_dir_all(s.path("aa")).unwrap();
    let o = s.on("A", &["save", "--all"]);
    assert!(!o.status.success());
    assert!(
        out(&o).contains("saved `bb` as #1"),
        "bb must still be saved: {}",
        out(&o)
    );
}

// --- the transfer story --------------------------------------------------

#[test]
fn new_pc_gets_project_and_excluded_dirs_never_travel() {
    let s = Stick::new();
    s.with_project();
    let o = s.on("B", &["get", "webapp"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--path"), "suggests --path: {}", err(&o));
    let dest = s.path("b/webapp");
    let o = s.ok("B", &["get", "webapp", "--path", dest.to_str().unwrap()]);
    assert!(o.contains("npm install") || !dest.join("package.json").exists());
    assert_eq!(read(&dest.join("src/main.rs")), "v1");
    assert!(
        !dest.join("node_modules").exists(),
        "excluded dir must not be saved"
    );
    // remembered
    assert!(s.ok("B", &["status", "webapp"]).contains("up to date"));
}

#[test]
fn fast_forward_updates_and_applies_upstream_deletions() {
    let s = Stick::new();
    let a = s.with_project();
    let b = s.path("b/webapp");
    s.ok("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    write(&b.join("node_modules/local/x.js"), "local deps");
    write(&a.join("src/main.rs"), "v2");
    fs::remove_file(a.join("README.md")).unwrap();
    s.ok("A", &["save", "webapp"]);
    assert!(s.ok("B", &["status", "webapp"]).contains("newer on stick"));
    s.ok("B", &["get", "webapp"]);
    assert_eq!(read(&b.join("src/main.rs")), "v2");
    assert!(!b.join("README.md").exists(), "deleted on A → deleted on B");
    assert_eq!(
        read(&b.join("node_modules/local/x.js")),
        "local deps",
        "excluded files untouched"
    );
}

#[test]
fn local_changes_block_get_until_user_chooses() {
    let s = Stick::new();
    let a = s.with_project();
    let b = s.path("b/webapp");
    s.ok("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    write(&a.join("src/main.rs"), "from A");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "from B");
    assert!(s.ok("B", &["status", "webapp"]).contains("diverged"));

    let o = s.on("B", &["get", "webapp"]);
    assert_eq!(o.status.code(), Some(3));
    assert!(out(&o).contains("--save-first"));
    assert_eq!(read(&b.join("src/main.rs")), "from B", "nothing changed");

    let o = s.ok("B", &["get", "webapp", "--save-first"]);
    assert!(o.contains("parked"));
    assert_eq!(read(&b.join("src/main.rs")), "from A");
    // the parked version is not "latest" for A
    assert!(s.ok("A", &["status", "webapp"]).contains("up to date"));
    let log = s.ok("B", &["log", "webapp"]);
    assert!(log.contains("(parked)"));
}

#[test]
fn overwrite_takes_safety_version_and_undo_restores() {
    let s = Stick::new();
    let a = s.with_project();
    let b = s.path("b/webapp");
    s.ok("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    write(&a.join("src/main.rs"), "from A");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "precious local");
    let o = s.ok("B", &["get", "webapp", "--overwrite"]);
    assert!(o.contains("safety version"), "{o}");
    assert_eq!(read(&b.join("src/main.rs")), "from A");
    s.ok("B", &["undo", "webapp"]);
    assert_eq!(read(&b.join("src/main.rs")), "precious local");
}

#[test]
fn untracked_local_files_are_offered_not_deleted() {
    let s = Stick::new();
    let a = s.with_project();
    let b = s.path("b/webapp");
    s.ok("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    write(&b.join("notes.txt"), "mine");
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    // non-interactive: kept and listed
    let o = s.on("B", &["get", "webapp"]);
    assert!(out(&o).contains("notes.txt"));
    assert!(b.join("notes.txt").exists());
    assert_eq!(read(&b.join("src/main.rs")), "v2");
    // explicit: deleted, but a safety version exists
    write(&a.join("src/main.rs"), "v3");
    s.ok("A", &["save", "webapp"]);
    let o = s.ok("B", &["get", "webapp", "--delete-extra"]);
    assert!(!b.join("notes.txt").exists());
    assert!(o.contains("safety version"), "{o}");
}

#[test]
fn get_to_scratch_dir_and_denylist() {
    let s = Stick::new();
    s.with_project();
    let o = s.on("A", &["get", "webapp", "--to", "/"]);
    assert!(!o.status.success());
    let o = s.on(
        "A",
        &["get", "webapp", "--to", s.root.join("x").to_str().unwrap()],
    );
    assert!(!o.status.success(), "inside the stick refused");
    let side = s.path("side");
    s.ok(
        "A",
        &["get", "webapp", "#1", "--to", side.to_str().unwrap()],
    );
    assert_eq!(read(&side.join("src/main.rs")), "v1");
}

#[test]
fn single_file_get() {
    let s = Stick::new();
    let a = s.with_project();
    write(&a.join("src/main.rs"), "broken");
    write(&a.join("README.md"), "keep my readme edit");
    s.ok(
        "A",
        &["get", "webapp", "#1", "--overwrite", "--", "src/main.rs"],
    );
    assert_eq!(read(&a.join("src/main.rs")), "v1");
    assert_eq!(read(&a.join("README.md")), "keep my readme edit");
}

#[test]
fn interrupted_get_resumes() {
    let s = Stick::new();
    let a = s.path("a/many");
    for i in 0..6 {
        write(&a.join(format!("f{i}")), "old");
    }
    s.ok("A", &["project", "add", "many", a.to_str().unwrap()]);
    s.ok("A", &["save", "many"]);
    let b = s.path("b/many");
    s.ok("B", &["get", "many", "--path", b.to_str().unwrap()]);
    for i in 0..6 {
        write(&a.join(format!("f{i}")), "new");
    }
    s.ok("A", &["save", "many"]);
    let mut c = s.cmd("B", &["get", "many"], Some(PW));
    c.env("BORGPORT_TEST_FAIL_AFTER", "3");
    let o = c.output().unwrap();
    assert_eq!(o.status.code(), Some(99), "simulated crash");
    assert!(s.ok("B", &["status", "many"]).contains("get interrupted"));
    let o = s.on("B", &["get", "many"]);
    assert!(err(&o).contains("--resume"));
    s.ok("B", &["get", "many", "--resume"]);
    for i in 0..6 {
        assert_eq!(read(&b.join(format!("f{i}"))), "new");
    }
    assert!(s.ok("B", &["status", "many"]).contains("up to date"));
}

#[test]
fn fifo_and_symlinks_survive_round_trip() {
    let s = Stick::new();
    let a = s.path("a/odd");
    write(&a.join("file with space.txt"), "x");
    std::os::unix::fs::symlink("file with space.txt", a.join("link")).unwrap();
    std::os::unix::fs::symlink("missing", a.join("dangling")).unwrap();
    let st = Command::new("mkfifo").arg(a.join("pipe")).status().unwrap();
    assert!(st.success());
    s.ok("A", &["project", "add", "odd", a.to_str().unwrap()]);
    s.ok("A", &["save", "odd"]);
    s.ok("A", &["status", "odd"]); // must not hang on the fifo
    let b = s.path("b/odd");
    s.ok("B", &["get", "odd", "--path", b.to_str().unwrap()]);
    assert_eq!(
        fs::read_link(b.join("link")).unwrap(),
        PathBuf::from("file with space.txt")
    );
    assert_eq!(
        fs::read_link(b.join("dangling")).unwrap(),
        PathBuf::from("missing")
    );
}

#[test]
fn git_new_commit_counts_as_local_change() {
    let s = Stick::new();
    let a = s.path("a/repo");
    write(&a.join(".git/HEAD"), "ref: refs/heads/main\n");
    write(&a.join(".git/refs/heads/main"), "aaaa\n");
    write(&a.join(".git/index"), "idx1");
    write(&a.join("code.rs"), "1");
    s.ok("A", &["project", "add", "repo", a.to_str().unwrap()]);
    s.ok("A", &["save", "repo"]);
    // index churn alone is noise
    write(&a.join(".git/index"), "idx2");
    assert!(s.ok("A", &["status", "repo"]).contains("up to date"));
    // a new commit is a change
    write(&a.join(".git/refs/heads/main"), "bbbb\n");
    let st = s.ok("A", &["status", "repo"]);
    assert!(st.contains("changed here") && st.contains("git"), "{st}");
}

// --- history, diff, maintenance -----------------------------------------

#[test]
fn log_shows_machines_and_positions_diff_shows_changes() {
    let s = Stick::new();
    let a = s.with_project();
    write(&a.join("src/main.rs"), "v2");
    write(&a.join("NEW.md"), "n");
    s.ok("A", &["save", "webapp", "-m", "second"]);
    let log = s.ok("A", &["log", "webapp"]);
    assert!(
        log.contains("#2") && log.contains("second") && log.contains("this PC"),
        "{log}"
    );
    let d = s.ok("A", &["diff", "webapp", "#1", "#2"]);
    assert!(d.contains("+ NEW.md") && d.contains("~ src/main.rs"), "{d}");
    write(&a.join("src/main.rs"), "v3");
    let d = s.ok("A", &["diff", "webapp"]);
    assert!(
        d.contains("~ src/main.rs") && d.contains("this folder"),
        "{d}"
    );
    let j = s.ok("A", &["log", "webapp", "--json"]);
    assert!(j.trim_start().starts_with('['));
}

#[test]
fn diff_reads_like_git_and_takes_versions_in_the_folder() {
    let s = Stick::new();
    let a = s.with_project();
    write(&a.join("NEW.md"), "n");
    fs::remove_file(a.join("README.md")).unwrap();
    // default: latest → this folder, so a new file is `+` and a deleted one `-`
    let mut c = s.cmd("A", &["diff"], Some(PW));
    c.current_dir(&a);
    let d = out(&c.output().unwrap());
    assert!(d.contains("+ NEW.md") && d.contains("- README.md"), "{d}");
    assert!(
        d.contains("1 added") && d.contains("(#1 → this folder)"),
        "{d}"
    );
    // inside the folder, `diff #1` means version #1 of this project
    let mut c = s.cmd("A", &["diff", "#1"], Some(PW));
    c.current_dir(&a);
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("+ NEW.md"), "{}", out(&o));
    // `here` as the old side reverses it (what `get` would do)
    let d = s.ok("A", &["diff", "webapp", "here", "latest"]);
    assert!(d.contains("- NEW.md") && d.contains("+ README.md"), "{d}");
}

#[test]
fn keep_without_options_only_shows() {
    let s = Stick::new();
    s.with_project();
    let before = read(&s.root.join("projects.toml"));
    let o = s.ok("A", &["project", "keep", "webapp"]);
    assert!(
        o.contains("default from") && o.contains("--monthly-months"),
        "{o}"
    );
    assert_eq!(before, read(&s.root.join("projects.toml")));
    let o = s.ok(
        "A",
        &["project", "keep", "webapp", "--monthly-months", "60"],
    );
    assert!(
        o.contains("60 months") && o.contains("set for this project"),
        "{o}"
    );
}

#[test]
fn unlock_while_unlocked_needs_no_password() {
    let s = Stick::new();
    s.ok("A", &["unlock"]);
    let o = s.raw("A", &["unlock"], None);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&o).contains("already unlocked"), "{}", out(&o));
}

#[test]
fn unlocked_session_covers_project_add_and_rename() {
    let s = Stick::new();
    s.with_project();
    s.ok("A", &["unlock"]);
    let o = s.raw("A", &["project", "rename", "webapp", "shop"], None);
    assert!(o.status.success(), "{}", err(&o));
    let p = s.path("a/other");
    write(&p.join("x"), "x");
    let o = s.raw("A", &["project", "add", "other", p.to_str().unwrap()], None);
    assert!(o.status.success(), "{}", err(&o));
    // after a password change the session knows the new one
    let mut c = s.cmd("A", &["passwd"], Some(PW));
    c.env("BORGPORT_NEW_MASTER", "a new password");
    assert!(c.output().unwrap().status.success());
    let o = s.raw("A", &["project", "rename", "shop", "webapp"], None);
    assert!(o.status.success(), "{}", err(&o));
    // destructive actions still need the password typed
    let o = s.raw("A", &["drop", "webapp", "#1"], None);
    assert!(!o.status.success());
}

#[test]
fn undo_explains_itself() {
    let s = Stick::new();
    s.with_project();
    let o = s.on("A", &["undo", "webapp"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("takes back the most recent `get`"),
        "{}",
        err(&o)
    );
}

#[test]
fn man_page_covers_subcommands() {
    let o = bin().arg("man").output().unwrap();
    let m = out(&o);
    assert!(
        m.contains(".SS \"borgport get\"") && m.contains("EXIT STATUS"),
        "{m}"
    );
}

#[test]
fn cleanup_dry_run_and_drop_respect_protection() {
    let s = Stick::new();
    let a = s.with_project();
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    // nothing old enough to clean
    assert!(s
        .ok("A", &["cleanup", "--dry-run"])
        .contains("nothing to clean"));
    // #2 is this PC's base → protected
    let o = s.on("A", &["drop", "webapp", "#2"]);
    assert!(!o.status.success());
    // #1 can go, after typing the name
    let o = s.with_stdin("A", &["drop", "webapp", "#1"], "webapp\n");
    assert!(o.status.success(), "{}", err(&o));
    assert!(!s.ok("A", &["log", "webapp"]).contains("  #1 "));
    // wrong token: declined
    let o = s.with_stdin("A", &["project", "delete", "webapp"], "nope\n");
    assert_eq!(o.status.code(), Some(3));
}

#[test]
fn concurrent_saves_are_serialised() {
    let s = Stick::new();
    for n in ["p1", "p2"] {
        write(&s.path(&format!("{n}/f")), n);
        s.ok("A", &["project", "add", n, s.path(n).to_str().unwrap()]);
    }
    let c1 = s.cmd("A", &["save", "p1"], Some(PW)).spawn().unwrap();
    let c2 = s.cmd("A", &["save", "p2"], Some(PW)).spawn().unwrap();
    assert!(c1.wait_with_output().unwrap().status.success());
    assert!(c2.wait_with_output().unwrap().status.success());
    s.ok("A", &["validate"]);
    assert!(s.ok("A", &["log", "p1"]).contains("#1"));
    assert!(s.ok("A", &["log", "p2"]).contains("#1"));
}

#[test]
fn space_check_validate() {
    let s = Stick::new();
    s.with_project();
    assert!(s.ok("A", &["space"]).contains("webapp"));
    assert!(s.ok("A", &["check"]).contains("all good"));
    assert!(s.ok("A", &["validate"]).contains("consistent"));
}

#[test]
fn excludes_managed_from_cli() {
    let s = Stick::new();
    let a = s.with_project();
    write(&a.join("dist/bundle.js"), "b");
    write(&a.join("target/keep.txt"), "t");
    s.ok("A", &["project", "exclude", "add", "webapp", "**/dist"]);
    s.ok("A", &["project", "exclude", "rm", "webapp", "**/target"]);
    let l = s.ok("A", &["project", "exclude", "list", "webapp"]);
    assert!(l.contains("**/dist") && l.contains("switched off"));
    s.ok("A", &["save", "webapp"]);
    let b = s.path("b/webapp");
    s.ok("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    assert!(!b.join("dist").exists());
    assert!(b.join("target/keep.txt").exists());
}

// --- second copy ---------------------------------------------------------

#[test]
fn clone_is_read_only_until_promoted() {
    let s = Stick::new();
    s.with_project();
    let copy = s.path("nas");
    assert!(s
        .ok("A", &["stick", "clone", copy.to_str().unwrap()])
        .contains("copy ready"));
    let replica = copy.join("borgport");
    let on_replica = |args: &[&str], input: Option<&str>| {
        let mut c = s.cmd("A", args, Some(PW));
        c.env("BORGPORT_ROOT", &replica);
        if let Some(i) = input {
            use std::io::Write;
            c.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut ch = c.spawn().unwrap();
            ch.stdin.take().unwrap().write_all(i.as_bytes()).unwrap();
            return ch.wait_with_output().unwrap();
        }
        c.output().unwrap()
    };
    let o = on_replica(&["save", "webapp", "--force"], None);
    assert!(!o.status.success());
    assert!(err(&o).contains("replica"));
    assert!(on_replica(&["log", "webapp"], None).status.success());
    let o = on_replica(&["stick", "promote"], Some("y\n"));
    assert!(o.status.success(), "{}", err(&o));
    // the old primary may not overwrite the promoted copy
    let o = s.on("A", &["stick", "clone", copy.to_str().unwrap()]);
    assert!(!o.status.success());
}

#[test]
fn eject_without_unmount_locks() {
    let s = Stick::new();
    s.with_project();
    s.ok("A", &["unlock"]);
    let mut c = s.cmd("A", &["eject"], Some(PW));
    c.env("BORGPORT_TEST_NO_UNMOUNT", "1").current_dir("/");
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(s.raw("A", &["log", "webapp"], None).status.code(), Some(4));
}

#[test]
fn eject_while_locked_asks_no_password() {
    let s = Stick::new();
    s.with_project();
    s.ok("A", &["lock"]);
    let mut c = s.cmd("A", &["eject"], None);
    c.env("BORGPORT_TEST_NO_UNMOUNT", "1").current_dir("/");
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        out(&o).contains("not checking for unsaved changes"),
        "{}",
        out(&o)
    );
}

#[test]
fn old_layout_is_refused_clearly() {
    let t = tempfile::tempdir().unwrap();
    fs::write(t.path().join(".borgport-root"), "id = \"x\"\n").unwrap();
    let o = bin()
        .arg("status")
        .env("BORGPORT_ROOT", t.path())
        .env("XDG_RUNTIME_DIR", t.path())
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(err(&o).contains("0.3"), "{}", err(&o));
}

#[test]
fn man_and_completion() {
    let o = bin().arg("man").output().unwrap();
    assert!(out(&o).starts_with(".ie") || out(&o).contains(".TH"));
    let o = bin().args(["completion", "bash"]).output().unwrap();
    assert!(out(&o).contains("borgport"));
}

// --- whole workflows (found by exploratory testing) ----------------------

/// A and B both at #1, B gets the folder; helper for the multi-PC flows.
fn two_pcs(s: &Stick) -> (PathBuf, PathBuf) {
    let a = s.with_project();
    let b = s.path("b/webapp");
    s.ok("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    (a, b)
}

fn tree_without_excluded(p: &Path) -> std::collections::BTreeMap<String, String> {
    tree(p)
        .into_iter()
        .filter(|(k, _)| !k.starts_with("node_modules"))
        .collect()
}

#[test]
fn saving_an_old_line_never_silently_reverts_the_other_pc() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    write(&a.join("src/main.rs"), "A's work");
    s.ok("A", &["save", "webapp"]); // #2
    write(&b.join("b.txt"), "B's work");
    let o = s.ok("B", &["save", "webapp"]); // #3, based on #1
    assert!(o.contains("two lines"), "{o}");
    // A is not simply "behind": latest doesn't build on A's #2
    let st = s.ok("A", &["status", "webapp"]);
    assert!(
        st.contains("diverged") && st.contains("doesn't build on"),
        "{st}"
    );
    let o = s.on("A", &["get", "webapp"]);
    assert_eq!(o.status.code(), Some(3), "{}", out(&o));
    assert!(
        out(&o).contains("would undo") && out(&o).contains("src/main.rs"),
        "{}",
        out(&o)
    );
    assert_eq!(read(&a.join("src/main.rs")), "A's work");
    // explicit choice switches, and undo comes back
    s.ok("A", &["get", "webapp", "--overwrite"]);
    assert_eq!(read(&a.join("src/main.rs")), "v1");
    assert!(a.join("b.txt").exists());
    s.ok("A", &["undo", "webapp"]);
    assert_eq!(read(&a.join("src/main.rs")), "A's work");
}

#[test]
fn undo_and_redo_are_exact_mirrors() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "mine");
    write(&b.join("extra.txt"), "local only");
    let before = tree_without_excluded(&b);
    s.ok("B", &["get", "webapp", "--overwrite"]);
    let after_get = tree_without_excluded(&b);
    assert!(b.join("extra.txt").exists(), "local-only file kept by get");
    s.ok("B", &["undo", "webapp"]);
    assert_eq!(tree_without_excluded(&b), before);
    // the restored work sits on a safety version: a plain get must ask again
    assert!(s.ok("B", &["status", "webapp"]).contains("diverged"));
    assert_eq!(s.on("B", &["get", "webapp"]).status.code(), Some(3));
    let o = s.ok("B", &["undo", "webapp"]);
    assert!(o.contains("redone"), "{o}");
    assert_eq!(
        tree_without_excluded(&b),
        after_get,
        "redo = the original get"
    );
    // ... and work restored by undo can be saved as a real version
    s.ok("B", &["undo", "webapp"]);
    let o = s.ok("B", &["save", "webapp"]);
    assert!(o.contains("saved `webapp` as #"), "{o}");
}

#[test]
fn partial_get_can_be_undone() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    write(&a.join("src/main.rs"), "v2");
    write(&a.join("README.md"), "readme v2");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "my edit");
    s.ok("B", &["get", "webapp", "--overwrite", "--", "src/main.rs"]);
    assert_eq!(read(&b.join("src/main.rs")), "v2");
    assert_eq!(read(&b.join("README.md")), "readme", "not fetched");
    s.ok("B", &["undo", "webapp"]);
    assert_eq!(read(&b.join("src/main.rs")), "my edit");
    assert_eq!(read(&b.join("README.md")), "readme");
}

#[test]
fn type_changes_between_versions() {
    use std::os::unix::fs::symlink;
    let s = Stick::new();
    let a = s.path("a/types");
    write(&a.join("d/inner"), "in d");
    write(&a.join("x"), "file x");
    fs::create_dir_all(a.join("s")).unwrap();
    write(&a.join("s/k"), "k");
    symlink("x", a.join("l")).unwrap();
    s.ok("A", &["project", "add", "types", a.to_str().unwrap()]);
    s.ok("A", &["save", "types"]);
    let v1 = tree(&a);
    let b = s.path("b/types");
    s.ok("B", &["get", "types", "--path", b.to_str().unwrap()]);
    // swap kinds: dir→file, file→dir, dir→symlink, symlink→dir
    fs::remove_dir_all(a.join("d")).unwrap();
    write(&a.join("d"), "now a file");
    fs::remove_file(a.join("x")).unwrap();
    write(&a.join("x/child"), "now a dir");
    fs::remove_dir_all(a.join("s")).unwrap();
    symlink("d", a.join("s")).unwrap();
    fs::remove_file(a.join("l")).unwrap();
    write(&a.join("l/f"), "l is a dir");
    s.ok("A", &["save", "types"]);
    let v2 = tree(&a);
    s.ok("B", &["get", "types"]);
    assert_eq!(tree(&b), v2);
    assert!(s.ok("B", &["status", "types"]).contains("up to date"));
    s.ok("B", &["undo", "types"]);
    assert_eq!(tree(&b), v1);
    s.ok("B", &["undo", "types"]);
    assert_eq!(tree(&b), v2);
}

#[test]
fn hostile_file_names_round_trip() {
    use std::os::unix::ffi::OsStrExt;
    let s = Stick::new();
    let a = s.path("a/names");
    for n in [
        &b"new\nline"[..],
        b"carriage\rreturn",
        b"caf\xe9.txt",
        b"-dash",
        b"sp ace #1 [x]*?",
    ] {
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join(std::ffi::OsStr::from_bytes(n)), n).unwrap();
    }
    s.ok("A", &["project", "add", "names", a.to_str().unwrap()]);
    s.ok("A", &["save", "names"]);
    assert!(s.ok("A", &["save", "names"]).contains("nothing changed"));
    let b = s.path("b/names");
    s.ok("B", &["get", "names", "--path", b.to_str().unwrap()]);
    assert_eq!(tree(&b), tree(&a));
    assert!(s.ok("B", &["status", "names"]).contains("up to date"));
    // and an update that touches them works too (only those are written)
    fs::write(a.join(std::ffi::OsStr::from_bytes(b"new\nline")), "v2").unwrap();
    s.ok("A", &["save", "names"]);
    s.ok("B", &["get", "names"]);
    assert_eq!(tree(&b), tree(&a));
}

#[test]
fn interrupted_get_then_refused_undo_keeps_the_journal() {
    let s = Stick::new();
    let a = s.path("a/many");
    for i in 0..4 {
        write(&a.join(format!("f{i}")), "v1");
    }
    s.ok("A", &["project", "add", "many", a.to_str().unwrap()]);
    s.ok("A", &["save", "many"]);
    let b = s.path("b/many");
    s.ok("B", &["get", "many", "--path", b.to_str().unwrap()]);
    for i in 0..4 {
        write(&a.join(format!("f{i}")), "v2");
    }
    s.ok("A", &["save", "many"]);
    let mut c = s.cmd("B", &["get", "many"], Some(PW));
    c.env("BORGPORT_TEST_FAIL_AFTER", "1");
    assert_eq!(c.output().unwrap().status.code(), Some(99));
    write(&b.join("f3"), "local");
    let o = s.on("B", &["undo", "many"]);
    assert_eq!(o.status.code(), Some(3), "{}", out(&o));
    assert!(s.ok("B", &["status", "many"]).contains("get interrupted"));
    // the advice works as printed
    let o = s.ok("B", &["get", "many", "--resume", "--save-first"]);
    assert!(o.contains("parked"), "{o}");
    for i in 0..4 {
        assert_eq!(read(&b.join(format!("f{i}"))), "v2");
    }
    assert!(s.ok("B", &["status", "many"]).contains("up to date"));
}

#[test]
fn first_get_into_an_existing_folder() {
    let s = Stick::new();
    s.with_project();
    let b = s.path("b/webapp");
    write(&b.join("src/main.rs"), "B's own copy");
    write(&b.join("notes.txt"), "B only");
    write(&b.join("node_modules/x.js"), "deps");
    let before = tree(&b);
    let o = s.on("B", &["get", "webapp", "--path", b.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(3));
    assert!(
        out(&o).contains("--path"),
        "advice repeats --path: {}",
        out(&o)
    );
    s.ok(
        "B",
        &[
            "get",
            "webapp",
            "--path",
            b.to_str().unwrap(),
            "--overwrite",
        ],
    );
    assert_eq!(read(&b.join("src/main.rs")), "v1");
    assert!(b.join("notes.txt").exists() && b.join("node_modules/x.js").exists());
    s.ok("B", &["undo", "webapp"]);
    assert_eq!(tree(&b), before);
}

#[test]
fn switching_folder_does_not_orphan_unsaved_work() {
    let s = Stick::new();
    let (_a, b) = two_pcs(&s);
    write(&b.join("src/main.rs"), "unsaved");
    let other = s.path("b/elsewhere");
    let o = s.on("B", &["get", "webapp", "--path", other.to_str().unwrap()]);
    assert_eq!(o.status.code(), Some(3));
    assert!(err(&o).contains("unsaved"), "{}", err(&o));
    assert!(!other.exists());
}

#[test]
fn save_first_still_applies_deletions_from_the_other_pc() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    fs::remove_file(a.join("README.md")).unwrap();
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "mine");
    write(&b.join("mine.txt"), "new here");
    s.ok("B", &["get", "webapp", "--save-first"]);
    assert!(!b.join("README.md").exists(), "deleted on A");
    assert!(b.join("mine.txt").exists(), "local-only file kept");
    assert_eq!(read(&b.join("src/main.rs")), "v2");
    let log = s.ok("B", &["log", "webapp"]);
    assert!(log.contains("(parked)"), "{log}");
}

#[test]
fn excludes_added_later_dont_make_other_pcs_diverged() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    s.ok("A", &["project", "exclude", "add", "webapp", "README.md"]);
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    let st = s.ok("B", &["status", "webapp"]);
    assert!(st.contains("newer on stick"), "{st}");
    s.ok("B", &["get", "webapp"]);
    assert_eq!(
        read(&b.join("README.md")),
        "readme",
        "excluded: never touched"
    );
}

#[test]
fn dry_runs_change_nothing() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "mine");
    write(&b.join("extra"), "x");
    let snap = || (tree(&s.root), tree(&b), tree(&a));
    let before = snap();
    for args in [
        &["save", "webapp", "--dry-run"][..],
        &["get", "webapp", "--dry-run"],
        &[
            "get",
            "webapp",
            "--dry-run",
            "--overwrite",
            "--delete-extra",
        ],
        &["get", "webapp", "--dry-run", "--save-first"],
        &["cleanup", "--dry-run"],
    ] {
        let o = s.on("B", args);
        assert!(o.status.code() != Some(1), "{args:?}: {}", err(&o));
        assert!(snap() == before, "{args:?} changed something");
    }
}

#[test]
fn lost_version_list_is_not_restarted_from_one() {
    let s = Stick::new();
    let a = s.with_project();
    fs::remove_file(s.root.join("meta/webapp/versions.age")).unwrap();
    write(&a.join("src/main.rs"), "v2");
    let o = s.on("A", &["save", "webapp"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("validate --repair"), "{}", err(&o));
    s.ok("A", &["validate", "--repair"]);
    let o = s.ok("A", &["save", "webapp"]);
    assert!(o.contains("as #2"), "{o}");
}

#[test]
fn repaired_indexes_dont_invent_changes() {
    let s = Stick::new();
    let a = s.with_project();
    fs::remove_dir_all(s.root.join("meta/webapp/index")).unwrap();
    assert_eq!(s.on("A", &["validate"]).status.code(), Some(2));
    s.ok("A", &["validate", "--repair"]);
    assert!(s.ok("A", &["validate"]).contains("consistent"));
    let d = s.ok("A", &["diff", "webapp"]);
    assert!(d.contains("no differences"), "{d}");
    let _ = a;
}

#[test]
fn old_stick_refuses_writes_after_a_promote() {
    let s = Stick::new();
    s.with_project();
    let copy = s.path("copy");
    s.ok("A", &["stick", "clone", copy.to_str().unwrap()]);
    let mut c = s.cmd("A", &["stick", "promote"], Some(PW));
    c.env("BORGPORT_ROOT", copy.join("borgport"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = c.spawn().unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    let o = s.on("A", &["save", "webapp", "--force"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("was replaced"), "{}", err(&o));
}

#[test]
fn cleanup_keeps_each_pcs_newest_parked_version() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    for k in [
        "--all-days",
        "--daily-days",
        "--weekly-weeks",
        "--monthly-months",
    ] {
        s.ok("A", &["project", "keep", "webapp", k, "0"]);
    }
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "set aside");
    s.ok("B", &["get", "webapp", "--save-first"]);
    let o = s.ok("A", &["cleanup", "--dry-run"]);
    assert!(!o.contains("parked"), "{o}");
}

#[test]
fn paths_after_dashes_are_relative_to_the_current_folder() {
    let s = Stick::new();
    let a = s.with_project();
    write(&a.join("src/main.rs"), "broken");
    let mut c = s.cmd(
        "A",
        &["get", "#1", "--overwrite", "--", "main.rs"],
        Some(PW),
    );
    c.current_dir(a.join("src"));
    let o = c.output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(read(&a.join("src/main.rs")), "v1");
}

#[test]
fn redo_after_save_first_repeats_the_original_get() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    fs::remove_file(a.join("README.md")).unwrap();
    s.ok("A", &["save", "webapp"]);
    write(&b.join("README.md"), "edited here, deleted on A");
    write(&b.join("new_b.txt"), "only here");
    let o = s.ok("B", &["get", "webapp", "--save-first"]);
    assert!(
        o.contains("now replaced or deleted") && o.contains("README.md"),
        "{o}"
    );
    let after_get = tree_without_excluded(&b);
    s.ok("B", &["undo", "webapp"]);
    assert_eq!(read(&b.join("README.md")), "edited here, deleted on A");
    s.ok("B", &["undo", "webapp"]);
    assert_eq!(tree_without_excluded(&b), after_get);
}

#[test]
fn refused_undo_gives_advice_that_works() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s);
    write(&a.join("src/main.rs"), "v2");
    s.ok("A", &["save", "webapp"]);
    write(&b.join("src/main.rs"), "mine");
    s.ok("B", &["get", "webapp", "--overwrite"]); // safety #3
    write(&b.join("src/main.rs"), "edited after the get");
    let o = s.on("B", &["undo", "webapp"]);
    assert_eq!(o.status.code(), Some(3));
    let advice = out(&o);
    let cmd = advice
        .lines()
        .find(|l| l.trim_start().starts_with("borgport get"))
        .unwrap()
        .trim()
        .to_string();
    let args: Vec<&str> = cmd.split_whitespace().skip(1).collect();
    s.ok("B", &args);
    assert_eq!(
        read(&b.join("src/main.rs")),
        "mine",
        "back to before the get"
    );
}

#[test]
fn three_pcs_save_first_still_warns_about_the_other_line() {
    let s = Stick::new();
    let (a, b) = two_pcs(&s); // A, B at #1
    write(&a.join("src/main.rs"), "A's line");
    s.ok("A", &["save", "webapp"]); // #2
    let c = s.path("c/webapp");
    s.ok("C", &["get", "webapp", "--path", c.to_str().unwrap()]); // C at #2
    write(&b.join("b.txt"), "B");
    s.ok("B", &["save", "webapp"]); // #3 from #1
    write(&c.join("README.md"), "C edits");
    let o = s.on("C", &["get", "webapp", "--save-first"]);
    assert_eq!(o.status.code(), Some(3), "{}", out(&o));
    assert!(
        out(&o).contains("would undo") && out(&o).contains("src/main.rs"),
        "{}",
        out(&o)
    );
    assert!(
        !out(&o).contains("README.md\n    b.txt"),
        "only #2's own changes listed"
    );
    assert_eq!(read(&c.join("src/main.rs")), "A's line");
}

#[test]
fn save_refused_while_a_get_is_interrupted() {
    let s = Stick::new();
    let (a, _b) = two_pcs(&s);
    write(&a.join("src/main.rs"), "v2");
    write(&a.join("README.md"), "r2");
    s.ok("A", &["save", "webapp"]);
    let mut c = s.cmd("B", &["get", "webapp"], Some(PW));
    c.env("BORGPORT_TEST_FAIL_AFTER", "1");
    assert_eq!(c.output().unwrap().status.code(), Some(99));
    let o = s.on("B", &["save", "webapp"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--resume"), "{}", err(&o));
}

#[test]
fn shell_install_adds_one_line_and_uninstall_removes_it() {
    let s = Stick::new();
    let rc = s.path(".bashrc");
    fs::write(&rc, "PS1='$ '\n").unwrap();
    let mut c = s.cmd("A", &["shell", "install"], None);
    c.env("SHELL", "/bin/bash");
    assert!(c.output().unwrap().status.success());
    s.raw("A", &["shell", "install"], None); // twice: still one block
    let text = read(&rc);
    assert_eq!(text.matches("# >>> borgport").count(), 1, "{text}");
    let cfg = s.path(".config/borgport");
    assert!(cfg.join("activate.sh").is_file());
    assert!(read(&s.root.join("stick.toml")).contains(read(&cfg.join("sticks")).trim()));
    // the installed copy is in auto mode and finds the stick
    let o = hermetic(&mut Command::new("bash"))
        .arg("-c")
        .arg(format!(
            "source {}; _bp_tick; echo root=$BORGPORT_ROOT",
            cfg.join("activate.sh").display()
        ))
        .env("HOME", s.dir.path())
        .env("BORGPORT_SEARCH", &s.root)
        .output()
        .unwrap();
    assert!(
        out(&o).contains(&format!("root={}", s.root.display())),
        "{}{}",
        out(&o),
        err(&o)
    );
    let mut c = s.cmd("A", &["shell", "uninstall"], None);
    c.env("SHELL", "/bin/bash");
    assert!(c.output().unwrap().status.success());
    assert_eq!(read(&rc), "PS1='$ '\n");
    assert!(!cfg.join("activate.sh").exists());
}

/// What the shell completion offers for `words` (the last one is being typed).
fn complete_words(cwd: &Path, words: &[&str]) -> Vec<String> {
    let o = bin()
        .arg("--")
        .args(words)
        .current_dir(cwd)
        .env("COMPLETE", "bash")
        .env("_CLAP_COMPLETE_INDEX", (words.len() - 1).to_string())
        .env("_CLAP_IFS", "\n")
        .env_remove("BORGPORT_ROOT")
        .output()
        .unwrap();
    out(&o).lines().map(|l| l.trim_end().to_string()).collect()
}

#[test]
fn every_path_argument_completes_folders() {
    let t = tempfile::tempdir().unwrap();
    fs::create_dir_all(t.path().join("Sprunggelenk Juni 2026/sub")).unwrap();
    fs::write(t.path().join("Sprunggelenk Juni 2026/a.txt"), "x").unwrap();
    let want = vec!["Sprunggelenk Juni 2026/".to_string()];
    for words in [
        &["bp", "project", "add", "x", "Spr"][..],
        &["bp", "project", "move", "x", "Spr"],
        &["bp", "get", "--to", "Spr"],
        &["bp", "get", "--path", "Spr"],
        &["bp", "setup", "Spr"],
        &["bp", "stick", "clone", "Spr"],
        // after `--` (the engine would otherwise complete project/version)
        &["bp", "get", "--", "Spr"],
        &["bp", "get", "x", "--", "Spr"],
        &["bp", "diff", "--", "Spr"],
        &["bp", "diff", "x", "#1", "--", "Spr"],
    ] {
        assert_eq!(complete_words(t.path(), words), want, "{words:?}");
    }
    let inside = complete_words(t.path(), &["bp", "get", "--", "Sprunggelenk Juni 2026/"]);
    assert_eq!(
        inside,
        [
            "Sprunggelenk Juni 2026/a.txt",
            "Sprunggelenk Juni 2026/sub/"
        ]
    );
    assert!(complete_words(t.path(), &["bp", "get", "x", "la"]).contains(&"latest".to_string()));
}
