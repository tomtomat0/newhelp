use super::*;
use crate::{SelfUpdate, UpdateError, SUPPORTER};
use anyhow::ensure;
use nh_core::version;
use std::{fs, time::Duration};
use tokio_util::sync::CancellationToken;

struct Rig {
    dir: tempfile::TempDir,
    g: GitHub,
    s: SelfUpdate,
}

/// Version 1.0.0 of the supporter program, and `v` on GitHub.
async fn rig(v: &str) -> Rig {
    let (public, key) = new_key();
    let g = GitHub::new(NEW_BODY).await;
    g.publish(SUPPORTER, v, NEW_BODY, &key);
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("supporter.exe");
    fs::write(&exe, OLD_BODY).unwrap();
    let s = SelfUpdate {
        clients: vec![g.client()],
        key: Some(public),
        product: SUPPORTER,
        current: version::parse("1.0.0").unwrap(),
        exe,
        log: Arc::new(|_| {}),
        try_new: Some(Arc::new(|_| Ok(()))),
        ready: None,
    };
    Rig { dir, g, s }
}

impl Rig {
    async fn run(&self) -> Result<Option<String>, UpdateError> {
        self.s.run(&CancellationToken::new()).await
    }
    fn files(&self) -> Vec<String> {
        let mut f: Vec<_> =
            fs::read_dir(self.dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        f.sort();
        f
    }
    /// The program is as it was, with nothing beside it.
    #[track_caller]
    fn unchanged(&self) {
        assert_eq!(self.files(), ["supporter.exe"]);
        assert_eq!(fs::read(&self.s.exe).unwrap(), OLD_BODY);
    }
}

#[tokio::test]
async fn installs() {
    let mut r = rig("1.1.0").await;
    fs::write(r.dir.path().join("supporter.new.exe"), "half a down").unwrap();
    let exe = r.s.exe.clone();
    r.s.try_new = Some(Arc::new(move |p| {
        ensure!(fs::read(p)? == NEW_BODY && fs::read(&exe)? == OLD_BODY, "tried the wrong file, or too late");
        Ok(())
    }));
    assert_eq!(r.run().await.unwrap().as_deref(), Some("1.1.0"));
    assert_eq!(fs::read(&r.s.exe).unwrap(), NEW_BODY);
    assert_eq!(r.files(), ["supporter.exe", "supporter.old.exe"]);
    // The same (old) process, or another one, checks again: done already, and
    // the old one goes when it is not running.
    assert_eq!(r.run().await.unwrap(), None);
    assert_eq!(r.files(), ["supporter.exe"]);
}

#[tokio::test]
async fn leaves_the_program() {
    let r = rig("1.0.0").await;
    assert_eq!(r.run().await.unwrap(), None);
    r.unchanged();

    let mut r = rig("1.1.0").await;
    r.s.ready = Some(Arc::new(|m| {
        assert_eq!(m.version, "1.1.0");
        Err(UpdateError::NotNeeded)
    }));
    assert_eq!(r.run().await.unwrap(), None);
    r.unchanged();

    let cancel = CancellationToken::new();
    let c = cancel.clone();
    r.s.ready = Some(Arc::new(move |_| {
        c.cancel();
        Ok(())
    }));
    assert!(r.s.run(&cancel).await.is_err());
    r.unchanged();
    r.s.ready = None;

    r.s.try_new = Some(Arc::new(|_| anyhow::bail!("boom")));
    assert!(r.run().await.is_err());
    r.unchanged();
    r.s.try_new = None; // really run it: it is no program
    assert!(r.run().await.is_err());
    r.unchanged();

    r.g.files.lock().unwrap().1 = vec![b'x'; NEW_BODY.len()];
    assert!(r.run().await.is_err());
    r.unchanged();
    r.s.key = Some(new_key().0);
    assert!(r.run().await.unwrap_err().is_bad_signature());
    r.unchanged();
    r.s.key = None;
    assert_eq!(r.run().await.unwrap(), None);
    r.unchanged();
}

#[tokio::test(flavor = "multi_thread")]
async fn several_at_once() {
    let r = rig("1.1.0").await;
    let runs: Vec<_> = (0..8)
        .map(|_| {
            let s = r.s.clone();
            tokio::spawn(async move { drop(s.run(&CancellationToken::new()).await) })
            // losers may fail
        })
        .collect();
    for t in runs {
        t.await.unwrap();
    }
    // They may all have been in each other's way, but the program is whole.
    let now = fs::read(&r.s.exe).unwrap();
    assert!(now == OLD_BODY || now == NEW_BODY);
    r.s.run(&CancellationToken::new()).await.unwrap();
    assert_eq!(fs::read(&r.s.exe).unwrap(), NEW_BODY);
}

#[tokio::test]
async fn in_a_loop() {
    let r = rig("1.1.0").await;
    let cancel = CancellationToken::new();
    assert_eq!(r.s.run_loop(&cancel, Duration::ZERO).await.as_deref(), Some("1.1.0"));
    cancel.cancel();
    assert_eq!(r.s.run_loop(&cancel, Duration::from_secs(3600)).await, None);
}

#[cfg(windows)]
mod running {
    use super::*;
    use crate::VERSION_ARG;

    const CHILD: &str = "NEWHELP_SELF_CHILD";

    /// In a copy of this test program (see `replaced`): updates it.
    #[tokio::test]
    async fn child() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        let exe = std::env::current_exe().unwrap();
        // Bytes after a program's end do not matter.
        let body = [&fs::read(&exe).unwrap()[..], b"the new one"].concat();
        let (public, key) = new_key();
        let g = GitHub::new(&body).await;
        g.publish(SUPPORTER, "1.1.0", &body, &key);
        let s = SelfUpdate { clients: vec![g.client()], key: Some(public), exe, try_new: None, ..rig("1.1.0").await.s };
        println!("updated to {:?}", s.run(&CancellationToken::new()).await);
    }

    /// Replaces a program that is running, with the real check that the new one
    /// starts. As a program, this one takes [`VERSION_ARG`] for the name of tests
    /// to run, of which there are none.
    #[tokio::test]
    async fn replaced() {
        use std::process::{Command, Stdio};
        let body = fs::read(std::env::current_exe().unwrap()).unwrap();
        if body.len() as u64 + 100 > crate::manifest::MAX_SIZE {
            println!("skipped: this program is larger than an update may be");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let file = |n: &str| dir.path().join(n);
        let exe = file("supporter.exe");
        let update = || {
            let out = Command::new(&exe)
                .args(["--exact", "tests::self_update::running::child", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(out.contains(r#"updated to Ok(Some("1.1.0"))"#), "{out}");
        };
        fs::write(&exe, &body).unwrap();
        update();
        assert!(fs::read(&exe).unwrap().ends_with(b"the new one"));
        assert!(fs::read(file("supporter.old.exe")).unwrap() == body);
        assert!(Command::new(&exe).arg(VERSION_ARG).stdout(Stdio::null()).status().unwrap().success());
        // Again, while the previous program still runs.
        fs::write(&exe, &body).unwrap();
        let mut old = Command::new(file("supporter.old.exe"))
            .args(["--exact", "tests::self_update::running::waiting", "--nocapture"])
            .env(CHILD, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut out = std::io::BufReader::new(old.stdout.take().unwrap());
        while !line.contains("waiting now") {
            assert!(std::io::BufRead::read_line(&mut out, &mut line).unwrap() > 0, "{line}");
        }
        update();
        assert!(file("supporter.old.exe").exists() && file("supporter.old2.exe").exists());
        drop(old.stdin.take()); // it ends
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        old.wait().unwrap();
    }

    /// In a copy of this test program: runs until its input ends.
    #[test]
    fn waiting() {
        if std::env::var_os(CHILD).is_some() {
            println!("waiting now");
            let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        }
    }
}
