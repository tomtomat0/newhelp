//! `supporter key export` and `supporter key import`: moving the supporter's
//! key and paired PCs to another PC.

use super::Io;
use anyhow::{bail, Context, Result};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
};
use supporter::{
    config::Files,
    keys::{self, MIN_PASSPHRASE},
    Error,
};

/// The most bytes of an export file read.
const MAX_FILE: u64 = 1 << 20;

pub fn run(files: &Files, args: &[String], io: &mut Io<'_>) -> Result<()> {
    let force = args.iter().any(|a| a == "--force");
    let rest: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--force").collect();
    match rest[..] {
        ["export", file] if !force => export(files, Path::new(file), io),
        ["import", file] => import(files, Path::new(file), force, io),
        _ => bail!("usage: supporter key export FILE | supporter key import FILE [--force]"),
    }
}

/// Writes the key and the paired PCs, encrypted with a passphrase asked
/// twice, to `file`, which must not exist yet.
fn export(files: &Files, file: &Path, io: &mut Io<'_>) -> Result<()> {
    let name = file.display();
    if file.try_exists().with_context(|| name.to_string())? {
        bail!("{name} already exists; it is not overwritten");
    }
    let pass = read_passphrase("Passphrase for the export file (at least 10 characters): ", io)?;
    if String::from_utf8_lossy(&pass).chars().count() < MIN_PASSPHRASE {
        bail!("the passphrase needs at least {MIN_PASSPHRASE} characters");
    }
    if pass != read_passphrase("Repeat the passphrase: ", io)? {
        bail!("the passphrases differ; nothing was written");
    }
    let data = keys::export(files, &pass)?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(file).with_context(|| name.to_string())?;
    if let Err(e) = f.write_all(&data).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(file);
        return Err(e).with_context(|| name.to_string());
    }
    writeln!(io.out, "Wrote {name}. Keep it and the passphrase safe: together they give access to every paired PC.")?;
    Ok(())
}

/// Reads a file written by [`export`]. A different key already here is only
/// replaced with `force`, which also replaces the paired PCs.
fn import(files: &Files, file: &Path, force: bool, io: &mut Io<'_>) -> Result<()> {
    let mut data = vec![];
    let f = std::fs::File::open(file).with_context(|| file.display().to_string())?;
    let pass = read_passphrase("Passphrase of the export file: ", io)?;
    f.take(MAX_FILE).read_to_end(&mut data).with_context(|| file.display().to_string())?;
    match keys::import(files, &data, &pass, force) {
        Err(Error::KeyExists) => bail!(
            "a different supporter key already exists here; --force replaces it and the paired PCs (they stay reachable only with the imported key)"
        ),
        r => r?,
    }
    let key = keys::load_or_create(files)?;
    writeln!(io.out, "Imported the key and the paired PCs.")?;
    writeln!(io.out, "Supporter key fingerprint: {}", keys::fingerprint(&key.verifying_key()))?;
    Ok(())
}

/// Asks for a passphrase. On a console or terminal what is typed is not shown.
fn read_passphrase(prompt: &str, io: &mut Io<'_>) -> Result<Vec<u8>> {
    write!(io.out, "{prompt}")?;
    io.out.flush()?;
    if let Some(hidden) = io.stdin.then(console::hide).transpose()?.flatten() {
        let line = read_line(io.input);
        drop(hidden);
        writeln!(io.out)?;
        return Ok(line?);
    }
    Ok(read_line(io.input)?)
}

/// A line without its line break; the end of the input without one is an
/// error.
pub fn read_line(input: &mut dyn BufRead) -> io::Result<Vec<u8>> {
    let mut line = vec![];
    if input.read_until(b'\n', &mut line)? == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the input ended"));
    }
    if line.pop_if(|b| *b == b'\n').is_some() {
        line.pop_if(|b| *b == b'\r');
    }
    Ok(line)
}

#[cfg(windows)]
mod console {
    use anyhow::{Context, Result};
    use std::io;
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::Console::{GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE},
    };

    /// While it lives, the console does not show what is typed.
    pub struct Hidden(HANDLE, u32);

    /// `None` if stdin is not the console but a pipe or a file.
    pub fn hide() -> Result<Option<Hidden>> {
        let mut mode = 0;
        // SAFETY: no memory is passed.
        let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        // SAFETY: mode is a valid place for the result; a bad handle is only an error.
        if unsafe { GetConsoleMode(h, &mut mode) } == 0 {
            return Ok(None);
        }
        // SAFETY: h is a console handle.
        if unsafe { SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) } == 0 {
            return Err(io::Error::last_os_error()).context("could not switch off the display of what you type");
        }
        Ok(Some(Hidden(h, mode)))
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: h is still the console handle it was.
            unsafe { SetConsoleMode(self.0, self.1) };
        }
    }
}

#[cfg(not(windows))]
mod console {
    use anyhow::{Context, Result};
    use rustix::{
        stdio::stdin,
        termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions, Termios},
    };

    /// While it lives, the terminal does not show what is typed.
    pub struct Hidden(Termios);

    /// `None` if stdin is not a terminal but a pipe or a file.
    pub fn hide() -> Result<Option<Hidden>> {
        let Ok(mode) = tcgetattr(stdin()) else { return Ok(None) };
        let mut quiet = mode.clone();
        quiet.local_modes -= LocalModes::ECHO;
        // Ctrl-C would leave the terminal like that.
        let shown = mode.clone();
        let interrupted = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
        if let Ok(mut interrupted) = interrupted {
            tokio::spawn(async move {
                if interrupted.recv().await.is_some() {
                    let _ = tcsetattr(stdin(), OptionalActions::Now, &shown);
                    eprintln!();
                    std::process::exit(130);
                }
            });
        }
        // What was typed before is not the passphrase.
        tcsetattr(stdin(), OptionalActions::Flush, &quiet)
            .context("could not switch off the display of what you type")?;
        Ok(Some(Hidden(mode)))
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            let _ = tcsetattr(stdin(), OptionalActions::Now, &self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_with(files: &Files, args: &[&str], typed: &str) -> Result<String> {
        let mut out = vec![];
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run(files, &args, &mut Io { input: &mut typed.as_bytes(), out: &mut out, stdin: false })?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn export_then_import() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (Files::in_dir(t.path().join("a")), Files::in_dir(t.path().join("b")));
        let key = keys::load_or_create(&a).unwrap();
        let path = t.path().join("out.json");
        let file = path.to_str().unwrap();
        for (typed, want) in
            [("short\nshort\n", "at least 10"), ("long enough\nlong enouch\n", "differ"), ("", "input ended")]
        {
            let e = format!("{:#}", run_with(&a, &["export", file], typed).unwrap_err());
            assert!(e.contains(want) && !path.exists(), "{typed:?}: {e}");
        }
        let out = run_with(&a, &["export", file], "long enough\r\nlong enough\n").unwrap();
        assert!(out.contains(&format!("Wrote {file}. Keep it")), "{out}");
        assert!(run_with(&a, &["export", file], "long enough\nlong enough\n")
            .unwrap_err()
            .to_string()
            .contains("not overwritten"));

        let out = run_with(&b, &["import", file], "long enough").unwrap();
        assert!(out.contains(&keys::fingerprint(&key.verifying_key())), "{out}");
        let c = Files::in_dir(t.path().join("c"));
        keys::load_or_create(&c).unwrap();
        assert!(run_with(&c, &["import", file], "long enough\n")
            .unwrap_err()
            .to_string()
            .contains("--force replaces it"));
        run_with(&c, &["import", "--force", file], "long enough\n").unwrap();
        assert_eq!(keys::load_or_create(&c).unwrap().to_bytes(), key.to_bytes());
        for bad in [&["export"][..], &["export", file, "--force"], &["import", file, "x"], &["nope", file], &[]] {
            assert!(run_with(&a, bad, "").unwrap_err().to_string().starts_with("usage:"), "{bad:?}");
        }
    }
}
