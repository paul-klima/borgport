//! End-to-end tests: drive the real `borgport` binary (and real borg) against
//! throw-away sticks. Several PCs are simulated with BORGPORT_TEST_MACHINE_ID;
//! scrypt runs at a low work factor; every fixture has its own runtime dir,
//! so sessions never leak between tests.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_borgport");
const PW: &str = "correct horse";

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
        let mut c = Command::new(BIN);
        c.args(args)
            .env("BORGPORT_SCRYPT_WORKFACTOR", "10")
            .env("XDG_RUNTIME_DIR", self.dir.path().join("run"))
            .env("HOME", self.dir.path())
            .env("BORGPORT_TEST_MACHINE_ID", machine)
            .env("BORGPORT_SETUP_SKIP_CHECKS", "1")
            .env_remove("BORGPORT_MASTER")
            .env_remove("BORGPORT_ROOT")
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
    let help = out(&Command::new(BIN).arg("--help").output().unwrap());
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
    assert!(d.contains("1 added") && d.contains("in this folder"), "{d}");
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
    assert!(err(&o).contains("takes back a `get`"), "{}", err(&o));
}

#[test]
fn man_page_covers_subcommands() {
    let o = Command::new(BIN).arg("man").output().unwrap();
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
    assert!(!s.ok("A", &["log", "webapp"]).contains("#1 "));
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
    let o = Command::new(BIN)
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
    let o = Command::new(BIN).arg("man").output().unwrap();
    assert!(out(&o).starts_with(".ie") || out(&o).contains(".TH"));
    let o = Command::new(BIN)
        .args(["completion", "bash"])
        .output()
        .unwrap();
    assert!(out(&o).contains("borgport"));
}
