//! End-to-end CLI tests: drive the real `borgport` binary against isolated
//! temporary "sticks". scrypt runs at a low work factor for speed, and each
//! fixture gets its own XDG_RUNTIME_DIR so session files stay isolated and
//! are cleaned up with the temp dir.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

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

    /// Run a stick command feeding `input` to stdin (for confirmations).
    fn run_in_stick_stdin(&self, args: &[&str], master: Option<&str>, input: &str) -> Output {
        use std::io::Write;
        let mut c = self.cmd(args);
        c.env("BORGPORT_ROOT", &self.root);
        if let Some(m) = master {
            c.env("BORGPORT_MASTER", m);
        }
        c.stdin(Stdio::piped());
        c.stdout(Stdio::piped());
        c.stderr(Stdio::piped());
        let mut child = c.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// Create a source directory with one file, return its path as a string.
    fn source_with_file(&self, dir: &str, file: &str, content: &str) -> String {
        let d = self._dir.path().join(dir);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(file), content).unwrap();
        d.to_string_lossy().into_owned()
    }

    /// init is assumed done: create a project from a fresh source dir + back up.
    fn prepare_backup(&self, name: &str, file: &str, content: &str) {
        let src = self.source_with_file(&format!("{name}_src"), file, content);
        let host = hostname();
        assert!(self
            .run_in_stick(
                &["new-project", name, "--host", &format!("{host}={src}")],
                Some("pw"),
            )
            .status
            .success());
        assert!(self.run_in_stick(&["backup", name], None).status.success());
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap()
        .trim()
        .to_string()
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
fn change_password_reencrypts_vault() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());

    // Change master pw -> pw2 (old via BORGPORT_MASTER, new via BORGPORT_NEW_MASTER).
    let mut c = f.cmd(&["change-password"]);
    c.env("BORGPORT_ROOT", &f.root);
    c.env("BORGPORT_MASTER", "pw");
    c.env("BORGPORT_NEW_MASTER", "pw2");
    let o = c.output().unwrap();
    assert!(o.status.success(), "change-password failed: {}", stderr(&o));

    // Old password no longer unlocks; new one does.
    let o = f.run_in_stick(&["unlock"], Some("pw"));
    assert!(!o.status.success(), "old password must stop working");
    let o = f.run_in_stick(&["unlock"], Some("pw2"));
    assert!(
        o.status.success(),
        "new password should unlock: {}",
        stderr(&o)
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
fn new_project_backup_list_flow() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let src = f.source_with_file("proj_a", "hello.txt", "hello world");
    let host = hostname();

    let o = f.run_in_stick(
        &[
            "new-project",
            "projekt-a",
            "--host",
            &format!("{host}={src}"),
        ],
        Some("pw"),
    );
    assert!(o.status.success(), "new-project failed: {}", stderr(&o));

    // Repo + config were created.
    assert!(f.root.join("data/repos/projekt-a").is_dir());
    let projects = std::fs::read_to_string(f.root.join("config/projects.toml")).unwrap();
    assert!(projects.contains("projekt-a"), "{projects}");

    // backup uses the session refreshed by new-project (no re-unlock).
    let o = f.run_in_stick(&["backup", "projekt-a"], None);
    assert!(o.status.success(), "backup failed: {}", stderr(&o));

    // list-versions shows exactly one archive named <host>-<time>.
    let o = f.run_in_stick(&["list-versions", "projekt-a"], None);
    assert!(o.status.success(), "list-versions failed: {}", stderr(&o));
    let out = stdout(&o);
    assert!(out.contains(&host), "archive should carry hostname: {out}");
    assert!(out.lines().count() >= 2, "expected a version row: {out}");
}

#[test]
fn backup_unknown_project_fails() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    // establish a session
    assert!(f.run_in_stick(&["unlock"], Some("pw")).status.success());
    let o = f.run_in_stick(&["backup", "does-not-exist"], None);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("unknown project"), "{}", stderr(&o));
}

#[test]
fn list_versions_locked_fails() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let src = f.source_with_file("proj_b", "f.txt", "data");
    let host = hostname();
    assert!(f
        .run_in_stick(
            &[
                "new-project",
                "projekt-b",
                "--host",
                &format!("{host}={src}")
            ],
            Some("pw"),
        )
        .status
        .success());
    // lock, then a session-requiring command must fail
    assert!(f.run_in_stick(&["lock"], None).status.success());
    let o = f.run_in_stick(&["list-versions", "projekt-b"], None);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("unlock"), "{}", stderr(&o));
}

#[test]
fn new_project_rejects_bad_name() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let o = f.run_in_stick(&["new-project", "../evil"], Some("pw"));
    assert!(!o.status.success());
    assert!(
        stderr(&o).contains("invalid project name"),
        "{}",
        stderr(&o)
    );
}

#[test]
fn restore_transfer_to_new_target() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "hello.txt", "hello world");

    // Restore to a different path than the source (transfer semantics).
    let target = f._dir.path().join("restored");
    let o = f.run_in_stick(
        &[
            "restore",
            "proj",
            "--target",
            target.to_str().unwrap(),
            "--force",
        ],
        None,
    );
    assert!(o.status.success(), "restore failed: {}", stderr(&o));
    let got = std::fs::read_to_string(target.join("hello.txt")).unwrap();
    assert_eq!(got, "hello world");
}

#[test]
fn restore_to_missing_path_skips_diff_and_logs() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "hello.txt", "hello world");

    // Destination does not exist and no --force: the diff preview must be
    // skipped (no confirmation prompt to hang on) and the restore must apply.
    let target = f._dir.path().join("fresh");
    let o = f.run_in_stick(
        &["restore", "proj", "--target", target.to_str().unwrap()],
        None,
    );
    assert!(o.status.success(), "restore failed: {}", stderr(&o));
    assert!(
        stdout(&o).contains("skipping diff preview"),
        "should announce skip: {}",
        stdout(&o)
    );
    assert_eq!(
        std::fs::read_to_string(target.join("hello.txt")).unwrap(),
        "hello world"
    );

    // A restore log was written under state/logs.
    let logs: Vec<_> = std::fs::read_dir(f.root.join("state/logs"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("restore-proj-"))
        .collect();
    assert!(!logs.is_empty(), "expected a restore log file");
}

#[test]
fn restore_without_path_non_tty_fails_fast() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    // Back up from an explicit source, then drop this host's path so restore
    // has no configured destination. With stdin not a TTY, it must not block on
    // the path prompt — it fails fast with guidance.
    f.prepare_backup("proj", "hello.txt", "hi");
    let host = hostname();
    assert!(f
        .run_in_stick(&["edit-project", "proj", "--remove-host", &host], None)
        .status
        .success());

    let o = f.run_in_stick(&["restore", "proj"], None);
    assert!(!o.status.success(), "restore without a path should fail");
    assert!(stderr(&o).contains("has no path on host"), "{}", stderr(&o));
}

#[test]
fn restore_abort_leaves_target_untouched() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "hello.txt", "NEW content");

    let target = f._dir.path().join("dest");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("hello.txt"), "OLD content").unwrap();

    // builtin diff, answer "n" -> abort, nothing changed.
    let o = f.run_in_stick_stdin(
        &[
            "restore",
            "proj",
            "--target",
            target.to_str().unwrap(),
            "--tool",
            "builtin",
        ],
        None,
        "n\n",
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(stdout(&o).contains("aborted"), "{}", stdout(&o));
    assert!(
        stdout(&o).contains("hello.txt"),
        "diff should list the file"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("hello.txt")).unwrap(),
        "OLD content"
    );
}

/// Read-only files in the target used to abort a restore with EACCES: the copy
/// truncated them in place instead of replacing them. They are not an edge case
/// — every `.git` directory is full of them (loose objects and packs are 0444).
#[test]
fn restore_replaces_read_only_files_in_target() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    // A read-only file inside a read-only directory, as git lays them out.
    let src = f._dir.path().join("ro_src");
    std::fs::create_dir_all(src.join("objects/ab")).unwrap();
    std::fs::write(src.join("objects/ab/obj"), "NEW").unwrap();
    std::fs::set_permissions(src.join("objects/ab/obj"), PermissionsExt::from_mode(0o444)).unwrap();
    std::fs::set_permissions(src.join("objects/ab"), PermissionsExt::from_mode(0o555)).unwrap();
    let host = hostname();
    assert!(f
        .run_in_stick(
            &[
                "new-project",
                "ro",
                "--host",
                &format!("{host}={}", src.to_str().unwrap()),
            ],
            Some("pw"),
        )
        .status
        .success());
    assert!(f.run_in_stick(&["backup", "ro"], None).status.success());

    // Same layout in the target, but with stale content.
    let target = f._dir.path().join("ro_dest");
    std::fs::create_dir_all(target.join("objects/ab")).unwrap();
    std::fs::write(target.join("objects/ab/obj"), "OLD").unwrap();
    std::fs::set_permissions(
        target.join("objects/ab/obj"),
        PermissionsExt::from_mode(0o444),
    )
    .unwrap();
    std::fs::set_permissions(target.join("objects/ab"), PermissionsExt::from_mode(0o555)).unwrap();

    // No --force, so this goes through the diff preview and the copy.
    let o = f.run_in_stick_stdin(
        &[
            "restore",
            "ro",
            "--target",
            target.to_str().unwrap(),
            "--tool",
            "builtin",
        ],
        None,
        "y\n",
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(
        std::fs::read_to_string(target.join("objects/ab/obj")).unwrap(),
        "NEW"
    );

    // Leave nothing behind that the temp dir cannot clean up.
    std::fs::set_permissions(target.join("objects/ab"), PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::set_permissions(src.join("objects/ab"), PermissionsExt::from_mode(0o755)).unwrap();
}

/// `--force --mirror` over a populated target: extraneous entries go, read-only
/// ones are replaced, and no staging tree is left behind.
#[test]
fn restore_force_mirror_replaces_read_only_files() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "keep.txt", "NEW");

    let target = f._dir.path().join("fm_dest");
    std::fs::create_dir_all(target.join("stale_dir")).unwrap();
    std::fs::write(target.join("keep.txt"), "OLD").unwrap();
    std::fs::set_permissions(target.join("keep.txt"), PermissionsExt::from_mode(0o444)).unwrap();
    std::fs::write(target.join("stale_dir/x"), "x").unwrap();

    let o = f.run_in_stick(
        &[
            "restore",
            "proj",
            "--target",
            target.to_str().unwrap(),
            "--force",
            "--mirror",
        ],
        None,
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(
        std::fs::read_to_string(target.join("keep.txt")).unwrap(),
        "NEW"
    );
    assert!(
        !target.join("stale_dir").exists(),
        "mirror should delete extraneous directories"
    );
    assert!(
        !f.root.join("state/restore/proj").exists(),
        "no staging tree when nothing has to be diffed"
    );
}

#[test]
fn diff_between_versions_shows_change() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let src = f.source_with_file("d_src", "f.txt", "one");
    let host = hostname();
    assert!(f
        .run_in_stick(
            &["new-project", "d", "--host", &format!("{host}={src}")],
            Some("pw"),
        )
        .status
        .success());
    assert!(f.run_in_stick(&["backup", "d"], None).status.success());
    std::fs::write(format!("{src}/f.txt"), "two, changed").unwrap();
    assert!(f.run_in_stick(&["backup", "d"], None).status.success());

    let o = f.run_in_stick(&["diff", "d", "1", "2"], None);
    assert!(o.status.success(), "diff failed: {}", stderr(&o));
    assert!(
        stdout(&o).contains("f.txt"),
        "diff should mention the file: {}",
        stdout(&o)
    );
}

#[test]
fn backup_all_backs_up_current_host_projects() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "x");
    let o = f.run_in_stick(&["backup", "--all"], None);
    assert!(o.status.success(), "backup --all failed: {}", stderr(&o));
    assert!(stdout(&o).contains("backed up"), "{}", stdout(&o));
}

#[test]
fn man_page_is_roff() {
    let f = Fixture::new();
    let o = f.run(&["man"]);
    assert!(o.status.success());
    let s = stdout(&o);
    assert!(s.contains(".TH"), "not roff: {s}");
    assert!(s.contains("borgport"), "{s}");
}

#[test]
fn snapshot_meta_creates_meta_repo() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let o = f.run_in_stick(&["snapshot-meta"], None);
    assert!(o.status.success(), "snapshot-meta failed: {}", stderr(&o));
    assert!(
        f.root.join("data/repos/_meta").is_dir(),
        "_meta repo should exist"
    );
}

#[test]
fn export_meta_writes_tarball_with_vault() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let dest = f._dir.path().join("meta.tar.gz");
    let o = f.run_in_stick(&["export-meta", dest.to_str().unwrap()], None);
    assert!(o.status.success(), "export-meta failed: {}", stderr(&o));
    assert!(dest.exists(), "tarball should exist");
    let listing = Command::new("tar").arg("tzf").arg(&dest).output().unwrap();
    let names = String::from_utf8_lossy(&listing.stdout);
    assert!(
        names.contains("data/vault.age"),
        "tar missing vault: {names}"
    );
    assert!(names.contains("config"), "tar missing config: {names}");
}

#[test]
fn prune_keeps_last_per_policy() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "v1");
    assert!(f.run_in_stick(&["backup", "proj"], None).status.success());
    assert!(f.run_in_stick(&["backup", "proj"], None).status.success());

    // retention: keep only the newest version
    std::fs::write(
        f.root.join("config/config.toml"),
        "[defaults]\nkeep = { last = 1 }\n",
    )
    .unwrap();

    let o = f.run_in_stick_stdin(&["prune", "proj"], Some("pw"), "proj\n");
    assert!(o.status.success(), "prune failed: {}", stderr(&o));

    let o = f.run_in_stick(&["list-versions", "proj"], None);
    // header line + exactly one version row
    assert_eq!(
        stdout(&o).lines().count(),
        2,
        "expected 1 version: {}",
        stdout(&o)
    );
}

#[test]
fn delete_version_removes_one() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "v1");
    assert!(f.run_in_stick(&["backup", "proj"], None).status.success());

    let o = f.run_in_stick_stdin(&["delete-version", "proj", "1"], Some("pw"), "proj\n");
    assert!(o.status.success(), "delete-version failed: {}", stderr(&o));
    let o = f.run_in_stick(&["list-versions", "proj"], None);
    assert_eq!(
        stdout(&o).lines().count(),
        2,
        "expected 1 left: {}",
        stdout(&o)
    );
}

#[test]
fn delete_project_removes_repo_and_config() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "v1");

    let o = f.run_in_stick_stdin(&["delete-project", "proj"], Some("pw"), "proj\n");
    assert!(o.status.success(), "delete-project failed: {}", stderr(&o));
    assert!(
        !f.root.join("data/repos/proj").exists(),
        "repo should be gone"
    );
    let cfg = std::fs::read_to_string(f.root.join("config/projects.toml")).unwrap();
    assert!(
        !cfg.contains("[projects.proj]"),
        "config entry should be gone: {cfg}"
    );
}

#[test]
fn compact_succeeds() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "v1");
    let o = f.run_in_stick_stdin(&["compact", "proj"], Some("pw"), "proj\n");
    assert!(o.status.success(), "compact failed: {}", stderr(&o));
    assert!(stdout(&o).contains("compacted"), "{}", stdout(&o));
}

#[test]
fn destructive_wrong_token_aborts() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "v1");

    let o = f.run_in_stick_stdin(&["delete-project", "proj"], Some("pw"), "WRONG\n");
    assert!(!o.status.success(), "wrong token must abort");
    assert!(
        stderr(&o).contains("confirmation did not match"),
        "{}",
        stderr(&o)
    );
    assert!(
        f.root.join("data/repos/proj").exists(),
        "repo must survive an aborted delete"
    );
}

#[test]
fn destructive_wrong_master_fails() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "v1");

    let o = f.run_in_stick_stdin(&["delete-project", "proj"], Some("WRONGPW"), "proj\n");
    assert!(!o.status.success(), "wrong master must abort");
    assert!(f.root.join("data/repos/proj").exists(), "repo must survive");
}

#[test]
fn new_project_with_path_sets_current_host() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    let src = f.source_with_file("np_src", "f.txt", "hi");
    // --path shorthand sets the current host's path directly.
    let o = f.run_in_stick(&["new-project", "np", "--path", &src], Some("pw"));
    assert!(
        o.status.success(),
        "new-project --path failed: {}",
        stderr(&o)
    );
    let o = f.run_in_stick(&["list-projects"], None);
    assert!(
        stdout(&o).contains(&src),
        "path should be set: {}",
        stdout(&o)
    );
    // backup works immediately (no edit-project needed)
    assert!(f.run_in_stick(&["backup", "np"], None).status.success());
}

#[test]
fn edit_project_path_shortcut() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    // create with pending path, then set it via --path
    assert!(f
        .run_in_stick(&["new-project", "np"], Some("pw"))
        .status
        .success());
    let src = f.source_with_file("np2_src", "f.txt", "hi");
    let o = f.run_in_stick(&["edit-project", "np", "--path", &src], None);
    assert!(o.status.success(), "edit --path failed: {}", stderr(&o));
    let o = f.run_in_stick(&["list-projects"], None);
    assert!(stdout(&o).contains(&src), "{}", stdout(&o));
}

#[test]
fn edit_project_without_changes_errors() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    assert!(f
        .run_in_stick(&["new-project", "np"], Some("pw"))
        .status
        .success());
    let o = f.run_in_stick(&["edit-project", "np"], None);
    assert!(!o.status.success(), "no-op edit should fail");
    assert!(stderr(&o).contains("nothing to change"), "{}", stderr(&o));
}

#[test]
fn edit_project_add_remove_host() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "x");
    let host = hostname();
    let o = f.run_in_stick(
        &[
            "edit-project",
            "proj",
            "--add-host",
            "nas=/srv/proj",
            "--remove-host",
            &host,
        ],
        None,
    );
    assert!(o.status.success(), "{}", stderr(&o));
    let cfg = std::fs::read_to_string(f.root.join("config/projects.toml")).unwrap();
    assert!(cfg.contains("nas"), "added host missing: {cfg}");
    assert!(cfg.contains("/srv/proj"), "added path missing: {cfg}");
    assert!(!cfg.contains(&host), "removed host should be gone: {cfg}");
}

#[test]
fn archive_project_excluded_from_all() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "x");
    assert!(f
        .run_in_stick(&["archive-project", "proj"], None)
        .status
        .success());
    let cfg = std::fs::read_to_string(f.root.join("config/projects.toml")).unwrap();
    assert!(cfg.contains("archived"), "{cfg}");
    let o = f.run_in_stick(&["backup", "--all"], None);
    assert!(!o.status.success(), "archived project must drop from --all");
    assert!(stderr(&o).contains("no active projects"), "{}", stderr(&o));
}

#[test]
fn info_and_check_ok() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "f.txt", "hello");
    let o = f.run_in_stick(&["info", "proj"], None);
    assert!(o.status.success(), "info failed: {}", stderr(&o));
    assert!(!stdout(&o).trim().is_empty());
    let o = f.run_in_stick(&["check", "proj"], None);
    assert!(o.status.success(), "check failed: {}", stderr(&o));
    assert!(stdout(&o).contains("ok"), "{}", stdout(&o));
}

#[test]
fn restore_preserves_symlinks() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    assert!(f.init("pw").status.success());

    // Source dir with a regular file and a symlink to it.
    let src = f._dir.path().join("sym_src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("real.txt"), "payload").unwrap();
    symlink("real.txt", src.join("link.txt")).unwrap();
    let host = hostname();
    assert!(f
        .run_in_stick(
            &[
                "new-project",
                "sym",
                "--host",
                &format!("{host}={}", src.to_str().unwrap())
            ],
            Some("pw"),
        )
        .status
        .success());
    assert!(f.run_in_stick(&["backup", "sym"], None).status.success());

    let target = f._dir.path().join("sym_out");
    let o = f.run_in_stick(
        &[
            "restore",
            "sym",
            "--target",
            target.to_str().unwrap(),
            "--force",
        ],
        None,
    );
    assert!(o.status.success(), "restore failed: {}", stderr(&o));
    // The link must come back as a symlink, not a dereferenced copy.
    let meta = std::fs::symlink_metadata(target.join("link.txt")).unwrap();
    assert!(
        meta.file_type().is_symlink(),
        "link.txt should be restored as a symlink"
    );
    assert_eq!(
        std::fs::read_link(target.join("link.txt")).unwrap(),
        std::path::Path::new("real.txt")
    );
}

#[test]
fn restore_mirror_deletes_extraneous() {
    let f = Fixture::new();
    assert!(f.init("pw").status.success());
    f.prepare_backup("proj", "keep.txt", "keep");

    let target = f._dir.path().join("dest2");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("extra.txt"), "remove me").unwrap();

    let o = f.run_in_stick(
        &[
            "restore",
            "proj",
            "--target",
            target.to_str().unwrap(),
            "--force",
            "--mirror",
        ],
        None,
    );
    assert!(o.status.success(), "{}", stderr(&o));
    assert!(target.join("keep.txt").exists());
    assert!(
        !target.join("extra.txt").exists(),
        "mirror should delete extraneous files"
    );
}
