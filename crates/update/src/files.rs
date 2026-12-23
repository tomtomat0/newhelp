//! Files on the disk, and starting the watchdog.

use anyhow::{ensure, Context};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

/// Checks that the file `p` is `size` bytes with SHA-256 `sum` (64 lowercase
/// hex digits).
pub fn file_matches(p: &Path, sum: &str, size: u64) -> anyhow::Result<()> {
    let name = p.file_name().unwrap_or_default().display();
    let f = fs::File::open(p).with_context(|| format!("open {}", p.display()))?;
    let mut hash = Sha256::new();
    let n = io::copy(&mut f.take(size + 1), &mut hash)?;
    ensure!(n == size, "update: {name} is not {size} bytes");
    ensure!(hex::encode(hash.finalize()) == sum, "update: {name} does not match its SHA-256");
    Ok(())
}

/// Moves `from` over `to` in one step: after a power loss `to` is the whole
/// old or the whole new file. It fails if `to` is a running program.
#[cfg(windows)]
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    let wide = |p: &Path| {
        let mut w: Vec<u16> = p.as_os_str().encode_wide().collect();
        if w.contains(&0) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        w.push(0);
        Ok(w)
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both are NUL-terminated and live until the call returns.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Moves `from` over `to` in one step: after a power loss `to` is the whole
/// old or the whole new file. A program that runs from `to` goes on with the
/// old one.
#[cfg(not(windows))]
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    to.parent().into_iter().for_each(nh_platform::linuxutil::sync_dir);
    Ok(())
}

/// Lets everybody run the downloaded file `p` (on Windows there is nothing to
/// do).
pub(crate) fn make_program(p: &Path) -> io::Result<()> {
    #[cfg(not(windows))]
    fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let _ = p;
    Ok(())
}

/// Starts `exe update-watch` on its own: no console, its own process group
/// and, if the service runs in a job that allows it, outside that job, so it
/// outlives the service.
#[cfg(windows)]
pub fn start_watchdog(exe: &Path) -> anyhow::Result<()> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
    };
    const FLAGS: u32 = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    let start = |flags| {
        Command::new(exe)
            .arg("update-watch")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    // A job that does not allow breakaway refuses the flag.
    start(FLAGS | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(FLAGS))?;
    Ok(())
}

/// Starts `exe update-watch` as a service of its own
/// (newhelp-update-….service), which systemd forgets once it has ended: what
/// the NewHelp service starts itself, systemd ends together with it. An error
/// if it does not run.
#[cfg(not(windows))]
pub fn start_watchdog(exe: &Path) -> anyhow::Result<()> {
    use std::ffi::{OsStr, OsString};
    let mut id = [0; 8];
    rustix::rand::getrandom(&mut id, rustix::rand::GetRandomFlags::empty()).map_err(io::Error::from)?;
    let unit = OsString::from(format!("--unit=newhelp-update-{}", hex::encode(id)));
    let options = ["--quiet", "--collect", "--service-type=exec", "--description=NewHelp update"].map(OsStr::new);
    let command = [OsStr::new("--"), exe.as_os_str(), OsStr::new("update-watch")];
    let args = [&options[..], &[&*unit], &command].concat();
    nh_platform::linuxutil::Tools::new().run_ok("systemd-run", &args, std::time::Duration::from_secs(60))?;
    Ok(())
}
