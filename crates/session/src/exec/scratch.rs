//! A folder for the temporary files of a script that nobody approved: `sort`,
//! say, writes there what does not fit in memory, and leaves it when it is
//! killed. It is only for its owner, is watched, so that such a script can't
//! fill the disk, and goes with the script.

use rand::RngCore;
use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

/// Where it is made: first where files are on the disk, not in memory.
const PLACES: &[&str] = &["/var/tmp", "/tmp"];
/// The most it may hold, if the disk has twice as much left.
const MAX_BYTES: u64 = 2 << 30;
/// How often that is looked at.
const PAUSE: Duration = Duration::from_millis(300);

pub struct Scratch {
    /// `None` if there is no place for it.
    dir: Option<PathBuf>,
    max: u64,
}

impl Scratch {
    pub fn new() -> Scratch {
        let dir = PLACES.iter().find_map(|place| make(Path::new(place)).ok());
        let free = |dir: &PathBuf| Some(rustix::fs::statvfs(dir).ok()?).map(|s| s.f_bavail.saturating_mul(s.f_frsize));
        let free = dir.as_ref().and_then(free).unwrap_or(0);
        Scratch { dir, max: MAX_BYTES.min(free / 2) }
    }

    /// What TMPDIR is to be. Without a place it is one where nobody can make
    /// files: then only what needs them fails.
    pub fn path(&self) -> OsString {
        self.dir.as_ref().map_or("/proc".into(), |d| d.into())
    }

    /// Returns once there is too much in it.
    pub async fn full(&self) {
        let Some(dir) = &self.dir else { return std::future::pending().await };
        loop {
            tokio::time::sleep(PAUSE).await;
            if size(dir) > self.max {
                return;
            }
        }
    }
}

/// The script is being ended, but may not be over yet and still make files.
impl Drop for Scratch {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else { return };
        let gone = move |dir: &Path| matches!(fs::remove_dir_all(dir), Err(e) if e.kind() == io::ErrorKind::NotFound);
        if gone(&dir) || gone(&dir) {
            return;
        }
        thread::spawn(move || {
            for _ in 0..100 {
                thread::sleep(Duration::from_millis(100));
                if gone(&dir) {
                    return;
                }
            }
        });
    }
}

/// Makes a new folder in `place`, only for this account.
fn make(place: &Path) -> io::Result<PathBuf> {
    let mut random = [0u8; 8];
    rand::rng().fill_bytes(&mut random);
    let dir = place.join(format!("newhelp-{}", hex::encode(random)));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

/// How much of the disk the files right in `dir` take.
fn size(dir: &Path) -> u64 {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    files.filter_map(|f| f.metadata().ok()).map(|m| m.blocks() * 512).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{BashExecutor, Executor};
    use nh_core::CancellationToken;
    use std::time::Instant;

    const SECOND: Duration = Duration::from_secs(1);

    async fn gone(dir: &str) {
        assert!(dir.contains("/newhelp-"), "{dir}");
        let start = Instant::now();
        while Path::new(dir).exists() {
            assert!(start.elapsed() < 10 * SECOND, "{dir} is still there");
            tokio::time::sleep(SECOND / 50).await;
        }
    }

    #[tokio::test]
    async fn temporary_files_go_with_the_script() {
        let e = BashExecutor::new(0);
        let go = CancellationToken::new();
        let r = e.run_read_only(&go, "echo $TMPDIR; stat -c %a $TMPDIR; mktemp", 60 * SECOND).await.unwrap();
        let lines: Vec<&str> = r.stdout.lines().collect();
        assert_eq!((lines[1], lines[2].starts_with(lines[0])), ("700", true), "{r:?}");
        gone(lines[0]).await;

        // One that is ended.
        let script = "echo $TMPDIR; seq 1 99999999999 | sort -S 1M";
        let r = e.run_read_only(&go, script, 2 * SECOND).await.unwrap();
        assert!(r.timed_out, "{r:?}");
        gone(r.stdout.trim()).await;

        // An approved script leaves what it likes.
        assert_eq!(e.run(&go, "echo ${TMPDIR-none}", 60 * SECOND).await.unwrap().stdout, "none\n");
    }

    #[tokio::test]
    async fn too_much_is_noticed() {
        let mut s = Scratch::new();
        s.max = 1 << 20;
        let dir = PathBuf::from(s.path());
        fs::write(dir.join("a"), vec![1; 1 << 19]).unwrap();
        assert!(tokio::time::timeout(PAUSE * 3, s.full()).await.is_err());
        fs::write(dir.join("b"), vec![1; 1 << 20]).unwrap();
        tokio::time::timeout(60 * SECOND, s.full()).await.unwrap();
        drop(s);
        gone(dir.to_str().unwrap()).await;
    }
}
