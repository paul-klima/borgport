//! `setup`: turn a folder on a mounted (LUKS) stick into a borgport stick.

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{Config, Machines, Projects, Role, StickInfo, FORMAT};
use crate::fsutil;
use crate::stick::{self, Ctx};
use crate::util;
use crate::vault::Vault;

fn findmnt(path: &Path, cols: &str) -> Option<String> {
    let out = Command::new("findmnt")
        .args(["-no", cols, "--target"])
        .arg(path)
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// (source device, fs type, is it on dm-crypt?)
fn medium(path: &Path) -> (Option<String>, Option<String>, bool) {
    let src = findmnt(path, "SOURCE");
    let fstype = findmnt(path, "FSTYPE");
    let crypt = src.as_deref().is_some_and(|s| {
        Command::new("lsblk")
            .args(["-no", "TYPE", s])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).contains("crypt"))
            .unwrap_or(false)
    });
    (src, fstype, crypt)
}

fn print_format_help(dev: Option<&str>) {
    let dev = dev
        .filter(|d| d.starts_with("/dev/"))
        .unwrap_or("/dev/sdX1");
    println!(
        "To prepare the stick (this ERASES it — double-check the device with `lsblk`):\n\
         \n  sudo umount {dev}\
         \n  sudo cryptsetup luksFormat --type luks2 {dev}\
         \n  sudo cryptsetup open {dev} borgstick\
         \n  sudo mkfs.ext4 -L BORGSTICK /dev/mapper/borgstick\
         \n  sudo cryptsetup close borgstick\
         \n\nThen unplug/replug it (your desktop asks for the LUKS passphrase and mounts it), and:\
         \n  sudo chown \"$USER:\" /media/$USER/BORGSTICK      # or wherever it is mounted\
         \n  <unpacked borgport>/borgport setup /media/$USER/BORGSTICK\n"
    );
}

pub fn setup(dir: Option<String>, unencrypted_ok: bool) -> Result<()> {
    let target = match dir {
        Some(d) => fsutil::to_absolute(&d)?,
        None => std::env::current_exe()?
            .canonicalize()?
            .parent()
            .context("binary has no parent dir")?
            .to_path_buf(),
    };
    let root: PathBuf = if target.file_name().is_some_and(|n| n == stick::DIR_NAME) {
        target
    } else {
        target.join(stick::DIR_NAME)
    };
    if stick::is_root(&root) {
        bail!(
            "{} is already a borgport stick — just use it (run `borgport`)",
            root.display()
        );
    }
    let probe = root
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("/"))
        .to_path_buf();
    let (src, fstype, crypt) = medium(&probe);
    let skip = unencrypted_ok || std::env::var_os("BORGPORT_SETUP_SKIP_CHECKS").is_some();
    if !skip {
        if let Some(fs) = fstype.as_deref() {
            if matches!(
                fs,
                "vfat" | "exfat" | "ntfs" | "ntfs3" | "fuseblk" | "msdos"
            ) {
                println!(
                    "{} is formatted as {fs}, which can't store permissions and symlinks.",
                    probe.display()
                );
                print_format_help(src.as_deref());
                bail!("stick not prepared");
            }
        }
        if !crypt {
            println!("{} is not on an encrypted (LUKS) device.", probe.display());
            print_format_help(src.as_deref());
            println!("(Keeping the stick unencrypted anyway? `borgport setup {} --unencrypted-ok` — repos are still borg-encrypted, but file names in config are readable.)", root.display());
            bail!("stick not prepared");
        }
    }

    println!("Setting up a new borgport stick in {}", root.display());
    println!("\nChoose the master password. It unlocks everything on this stick.");
    println!("There is NO way to recover it — if you forget it, all versions are lost. Write it down somewhere safe.\n");
    let master = match stick::master_from_env()? {
        Some(p) => p,
        None => super::session::read_new_master()?,
    };

    for d in [
        "repos",
        "meta",
        "state/borg-base",
        "state/borg-security",
        "state/borg-cache",
        "state/borg-config",
        "state/logs",
        "state/tmp",
        "bin",
    ] {
        fsutil::create_private_dir(&root.join(d))?;
    }
    fsutil::create_private_dir(&root)?;
    // Make the stick self-contained: copy this binary onto it.
    let exe = std::env::current_exe()?.canonicalize()?;
    let dest_exe = root.join("borgport");
    if exe != dest_exe {
        std::fs::copy(&exe, &dest_exe).context("copying borgport onto the stick")?;
    }
    let _ = std::os::unix::fs::symlink("borgport", root.join("bp"));
    if let Some(dir) = exe.parent() {
        // Bundled helper tools next to the binary (release tarball layout).
        for tool in ["borg", "delta", "difft"] {
            let src = dir.join("bin").join(tool);
            if src.is_file() && !root.join("bin").join(tool).exists() {
                let _ = std::fs::copy(&src, root.join("bin").join(tool));
            }
        }
        let act = dir.join("activate.sh");
        if act.is_file() && act != root.join("activate.sh") {
            let _ = std::fs::copy(&act, root.join("activate.sh"));
        }
    }
    if !root.join("activate.sh").exists() {
        fsutil::atomic_write(
            &root.join("activate.sh"),
            include_str!("../../assets/activate.sh").as_bytes(),
            0o644,
        )?;
    }

    let (recipient, identity) = crate::meta::new_meta_key();
    fsutil::atomic_write(
        &root.join("config.toml"),
        Config::template().as_bytes(),
        0o600,
    )?;
    Projects::default().save(&root)?;
    Machines::default().save(&root)?;
    let vault = Vault {
        meta_identity: identity,
        ..Default::default()
    };
    vault.save(&root.join("vault.age"), &master)?;
    StickInfo {
        format: FORMAT,
        set_id: util::random_hex(8)?,
        role: Role::Primary,
        generation: 1,
        meta_recipient: recipient,
        fs_uuid: findmnt(&probe, "UUID"),
        created: util::now(),
        last_clone: None,
        cloned_from: None,
    }
    .save(&root)?;

    std::env::set_var("BORGPORT_ROOT", &root);
    let ctx = Ctx::open()?; // registers this PC (asks for its name)
    ctx.start_session(&vault, &master)?;
    if root.join("bin/borg").is_file() || util::which("borg") {
        // fine
    } else {
        println!(
            "⚠ no `borg` found — put the borg binary into {}/bin/",
            root.display()
        );
    }
    println!(
        "\nDone. Stick ready at {} — this PC is `{}`.\n\
         \n  cd ~/code/myproject && {0}/borgport project add     # track a folder\
         \n  borgport save -m \"first\"                             # save a version\
         \n  borgport                                             # overview, on any PC\
         \n\nTip: `{0}/borgport shell install` (once per PC) makes `bp` appear by itself whenever the stick is plugged in.",
        root.display(),
        ctx.label()
    );
    Ok(())
}
