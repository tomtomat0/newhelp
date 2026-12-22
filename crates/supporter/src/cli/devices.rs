//! `supporter devices`: the PCs with permanent access.

use super::{key::read_line, manager, take_no_lan, Io};
use anyhow::{anyhow, bail, Result};
use nh_core::CancellationToken;
use std::{future::Future, time::Duration};
use supporter::{
    config::Files,
    devices::same_name,
    manager::{RelayState, Removed},
    Manager,
};

const LIMIT: Duration = Duration::from_secs(30);

pub async fn run(files: &Files, args: &[String], io: &mut Io<'_>) -> Result<()> {
    let (args, no_lan) = take_no_lan(args);
    match args[..] {
        [] => list(&*manager(files, !no_lan)?, io).await,
        // Whether the PC is in the local network does not matter.
        ["remove", target] => remove(&*manager(files, false)?, io, target).await,
        _ => bail!("usage: supporter devices [remove NAME|ID] [--no-lan]"),
    }
}

async fn limited<T>(f: impl Future<Output = supporter::Result<T>>) -> Result<T> {
    Ok(tokio::time::timeout(LIMIT, f).await.map_err(|_| anyhow!("the relay did not answer in time"))??)
}

/// If the relay can't be asked, the PCs are listed without their state there
/// and it is an error.
async fn list(m: &Manager, io: &mut Io<'_>) -> Result<()> {
    let (infos, relay) = limited(m.devices(&CancellationToken::new())).await?;
    if infos.is_empty() {
        writeln!(io.out, "No PCs with permanent access.")?;
    }
    for i in infos {
        writeln!(io.out, "{}", i.line(&relay))?;
    }
    relay.problem().map_or(Ok(()), |p| Err(anyhow!(p)))
}

/// Removes the PC whose name or ID is `target`, once the supporter says yes.
async fn remove(m: &Manager, io: &mut Io<'_>, target: &str) -> Result<()> {
    let (infos, relay) = limited(m.devices(&CancellationToken::new())).await?;
    let found = infos.into_iter().find(|i| i.id == target.trim() || same_name(&i.name, target.trim()));
    let name = match found {
        Some(i) => i.name,
        None if matches!(relay, RelayState::Down(_)) => target.into(),
        None => bail!("no PC with permanent access has the name or ID {target:?} (see `supporter devices`)"),
    };
    write!(
        io.out,
        "Remove permanent access to {name:?}? The PC keeps NewHelp installed but you can no longer connect. [y/N] "
    )?;
    io.out.flush()?;
    let answer = read_line(io.input).unwrap_or_default();
    if !["y", "yes"].contains(&String::from_utf8_lossy(&answer).trim().to_lowercase().as_str()) {
        writeln!(io.out, "Nothing removed.")?;
        return Ok(());
    }
    let removed = limited(m.remove_device(target)).await?;
    writeln!(io.out, "Removed {name:?}.")?;
    if removed != Removed::Everywhere {
        let why = if removed == Removed::HereOnly { "No relay is set up" } else { "The relay did not know the PC" };
        writeln!(
            io.out,
            "{why}, so the PC was not told: it still trusts your key until permanent access is turned off there."
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use supporter::devices::{Device, DeviceList};

    async fn run_with(files: &Files, args: &str, typed: &str) -> (Result<()>, String) {
        let mut out = vec![];
        let args: Vec<String> = args.split_whitespace().map(String::from).collect();
        let r = run(files, &args, &mut Io { input: &mut typed.as_bytes(), out: &mut out, stdin: false }).await;
        (r, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn without_a_relay() {
        let t = tempfile::tempdir().unwrap();
        let files = Files::in_dir(t.path());
        let (r, out) = run_with(&files, "--no-lan", "").await;
        assert_eq!((r.is_ok(), out.as_str()), (true, "No PCs with permanent access.\n"));
        let l = DeviceList::new(&files);
        let id = "07".repeat(16);
        let public_key = SigningKey::from_bytes(&[1; 32]).verifying_key().to_bytes().to_vec();
        l.put(Device { id: id.clone(), name: "Office".into(), public_key, paired: None }).unwrap();
        let (_, out) = run_with(&files, "--no-lan", "").await;
        assert!(out.starts_with("Office  not in this local network") && out.contains(&id), "{out}");
        assert!(run_with(&files, "remove nope", "y\n")
            .await
            .0
            .unwrap_err()
            .to_string()
            .contains("no PC with permanent access"));
        for no in ["", "n\n", "\n", "maybe\n"] {
            let (r, out) = run_with(&files, "remove office", no).await;
            assert!(r.is_ok() && out.ends_with("[y/N] Nothing removed.\n"), "{out}");
        }
        assert_eq!(l.list().unwrap().len(), 1);
        let (r, out) = run_with(&files, "remove office", "YES\n").await;
        assert!(r.is_ok() && out.contains("Removed \"Office\".\n") && out.contains("still trusts your key"), "{out}");
        assert!(l.list().unwrap().is_empty());
        assert!(run_with(&files, "rm x", "").await.0.unwrap_err().to_string().starts_with("usage:"));
    }
}
