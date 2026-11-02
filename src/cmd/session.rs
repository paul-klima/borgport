//! unlock / lock / passwd.

use anyhow::{bail, Result};

use crate::stick::{self, Ctx};

pub fn unlock() -> Result<()> {
    let ctx = Ctx::open()?;
    // Already unlocked: touching the session resets the idle timer.
    if crate::agent::get(&ctx.stick.info.set_id).is_some() {
        if let Some((idle, max)) = crate::agent::status(&ctx.stick.info.set_id) {
            println!(
                "already unlocked — idle timer reset ({} idle, {} at the latest); `borgport lock` locks now",
                mins(idle),
                mins(max)
            );
            return Ok(());
        }
    }
    let (vault, master) = ctx.vault_fresh()?;
    ctx.start_session(&vault, &master)?;
    let (idle, max) = stick::session_limits(&ctx.cfg);
    println!(
        "unlocked — locks after {} idle, after {} at the latest, or when the stick is removed",
        mins(idle),
        mins(max)
    );
    Ok(())
}

fn mins(s: u64) -> String {
    if s >= 120 {
        format!("{} min", s.div_ceil(60))
    } else {
        format!("{s} s")
    }
}

pub fn lock() -> Result<()> {
    let st = stick::Stick::open()?;
    if crate::agent::stop(&st.info.set_id) {
        println!("locked");
    } else {
        println!("was not unlocked");
    }
    Ok(())
}

pub fn passwd() -> Result<()> {
    let ctx = Ctx::open()?;
    let (vault, current) = ctx.vault_fresh()?;
    let new = match std::env::var("BORGPORT_NEW_MASTER") {
        Ok(p) if !p.is_empty() => p,
        Ok(_) => bail!("BORGPORT_NEW_MASTER is empty"),
        Err(_) => read_new_master()?,
    };
    if new == current {
        bail!("the new password is the same as the current one");
    }
    let _lock = ctx.stick.lock()?;
    vault.save(&ctx.stick.vault_path(), &new)?;
    if crate::agent::status(&ctx.stick.info.set_id).is_some() {
        ctx.start_session(&vault, &new)?;
    }
    println!("master password changed");
    println!("note: copies made earlier with `stick clone` still open with the old password until you clone again");
    Ok(())
}

/// New master password, typed twice.
pub fn read_new_master() -> Result<String> {
    if !stick::has_tty() {
        bail!("no terminal to ask for the new password on (scripts: BORGPORT_NEW_MASTER / BORGPORT_MASTER)");
    }
    loop {
        let a = stick::prompt_master("New master password: ")?;
        if a.chars().count() < 8 {
            println!("  please use at least 8 characters");
            continue;
        }
        let b = stick::prompt_master("Repeat it: ")?;
        if a == b {
            return Ok(a);
        }
        println!("  the two entries differ — again");
    }
}
