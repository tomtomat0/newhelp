//! `supporter update`, and looking for new versions while the MCP server runs.

use anyhow::{anyhow, bail, Result};
use nh_core::{
    version::{self, V},
    CancellationToken,
};
use nh_update::{decide, github, release_key, Manifest, SelfUpdate, UpdateError, SUPPORTER_HERE, VERSION_ARG};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

/// How long after `supporter mcp` starts it looks for a new version: not while
/// Claude Code is still connecting.
const FIRST_CHECK: Duration = Duration::from_secs(15);

/// How long the installed program may take to say its version.
const ASK_TIMEOUT: Duration = Duration::from_secs(30);

/// The updater of this program; `None` if no release key is built in.
fn updater() -> Result<Option<SelfUpdate>> {
    let Some(key) = release_key() else { return Ok(None) };
    let exe = std::env::current_exe()?;
    let installed = exe.clone();
    Ok(Some(SelfUpdate {
        clients: vec![github(SUPPORTER_HERE)],
        key: Some(key),
        product: SUPPORTER_HERE,
        current: version::current(),
        exe,
        log: Arc::new(log),
        try_new: None,
        ready: Some(Arc::new(move |m| still_newer(m, installed_version(&installed)))),
    }))
}

/// Whether `m` is newer than the program installed now: this process may have
/// been started from an older one. A program that does not say its version may
/// be replaced.
fn still_newer(m: &Manifest, installed: Option<V>) -> Result<(), UpdateError> {
    match installed {
        Some(v) if !decide(m, v, "") => Err(UpdateError::NotNeeded),
        _ => Ok(()),
    }
}

fn installed_version(exe: &Path) -> Option<V> {
    let mut child = Command::new(exe)
        .arg(VERSION_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if started.elapsed() > ASK_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().ok().filter(|o| o.status.success())?;
    version::parse(std::str::from_utf8(&out.stdout).ok()?.trim()).ok()
}

/// Writes to stderr: stdout is the MCP connection.
fn log(line: &str) {
    eprintln!("supporter: {line}");
}

/// Looks for new versions until `stop`.
pub fn in_background(stop: CancellationToken) {
    match updater() {
        Err(e) => log(&format!("{e:#}")),
        Ok(None) => {}
        Ok(Some(u)) => {
            tokio::spawn(async move {
                if let Some(v) = u.run_loop(&stop, FIRST_CHECK).await {
                    log(&format!("version {v} is installed and is used from the next start on"));
                }
            });
        }
    }
}

pub async fn run(args: &[String], out: &mut dyn Write) -> Result<()> {
    if !args.is_empty() {
        bail!("usage: supporter update");
    }
    let Some(u) = updater()? else { bail!("this build does not update itself (no release key built in)") };
    let cancel = CancellationToken::new();
    let run = u.run(&cancel);
    tokio::pin!(run);
    let installed = tokio::select! {
        r = &mut run => r,
        _ = tokio::signal::ctrl_c() => {
            cancel.cancel();
            run.await
        }
    };
    // Its text already has the causes.
    match installed.map_err(|e| anyhow!("{e}"))? {
        None => writeln!(out, "Version {} is the newest one.", version::VERSION)?,
        Some(v) => writeln!(out, "Installed version {v}. Restart Claude Code to use it.")?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_only_an_older_program() {
        let m = Manifest { version: "1.5.0".into(), ..Default::default() };
        let v = |s| version::parse(s).ok();
        for (installed, newer) in [(v("1.4.9"), true), (v("1.5.0"), false), (v("2.0.0"), false), (None, true)] {
            assert_eq!(still_newer(&m, installed).is_ok(), newer, "{installed:?}");
        }
        assert!(installed_version(Path::new("/does/not/exist")).is_none());
    }

    #[tokio::test]
    async fn developer_builds_do_not_update() {
        let e = run(&[], &mut Vec::new()).await.unwrap_err();
        assert_eq!(e.to_string(), "this build does not update itself (no release key built in)");
        assert_eq!(run(&["x".into()], &mut Vec::new()).await.unwrap_err().to_string(), "usage: supporter update");
    }
}
