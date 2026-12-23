//! This PC and this process: the description for hello, administrator rights,
//! and starting programs with other rights.

use nh_core::proto::{Hello, Shell};

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
use linux as os;

/// Describes this PC for the hello message: computer name, DOMAIN\user of the
/// account running the helper (on Linux, who sits at the PC, also when it runs
/// as root), Windows version (e.g. "10.0.19045") or Linux (e.g. "Ubuntu
/// 24.04.5 LTS (Linux 6.8.0)"), the language of its scripts and the helpee's
/// language.
pub fn host_info(lang: &str) -> Hello {
    let (computer, user, os_version) = os::describe();
    Hello { computer, user, os_version, lang: lang.into(), shell: Shell::HERE, ..Default::default() }
}

/// Whether this process runs with administrator rights (on Linux: root's).
pub fn is_elevated() -> bool {
    os::is_elevated()
}

#[cfg(all(windows, test))]
pub(crate) use os::user_sid;
#[cfg(all(test, not(windows)))]
pub(crate) use os::PATH;
#[cfg(not(windows))]
pub use os::{adopt_elevated, desktop_user, relaunch_elevated, start_as_shell_user, DesktopUser, SESSION_VARS};
#[cfg(not(windows))]
pub(crate) use os::{as_user, clean_env, own_account, wait};
#[cfg(windows)]
pub use os::{program_files, relaunch_elevated, start_as_shell_user, system_directory};

/// The user's answer to [`relaunch_elevated`]'s question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevation {
    Started,
    Declined,
}

/// `args` as one command line that Windows programs split into the same
/// arguments again.
#[cfg_attr(not(windows), allow(dead_code))]
fn command_line<S: AsRef<str>>(args: impl IntoIterator<Item = S>) -> String {
    let mut out = String::new();
    for arg in args {
        let arg = arg.as_ref();
        if !out.is_empty() {
            out.push(' ');
        }
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
            out.push_str(arg);
            continue;
        }
        out.push('"');
        let mut backslashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => backslashes += 1,
                '"' => {
                    // Those before a quote count double, and one escapes it.
                    out.extend(std::iter::repeat_n('\\', backslashes + 1));
                    backslashes = 0;
                }
                _ => backslashes = 0,
            }
            out.push(c);
        }
        out.extend(std::iter::repeat_n('\\', backslashes));
        out.push('"');
    }
    out
}

#[cfg(windows)]
mod os {
    use super::{command_line, Elevation};
    use anyhow::{anyhow, bail, Context};
    use nh_platform::winutil::{check, from_wide_ptr, wide};
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::{Path, PathBuf},
        ptr::{null, null_mut},
    };
    use windows_sys::{
        core::GUID,
        Wdk::System::SystemServices::RtlGetVersion,
        Win32::{
            Foundation::{ERROR_CANCELLED, HANDLE},
            Security::{
                DuplicateTokenEx, GetTokenInformation, LookupAccountSidW, SecurityImpersonation, TokenElevation,
                TokenPrimary, TokenUser, PSID, TOKEN_ACCESS_MASK, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
                TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
            },
            System::{
                Com::CoTaskMemFree,
                Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
                SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW, OSVERSIONINFOW},
                SystemServices::MAXIMUM_ALLOWED,
                Threading::{
                    CreateProcessWithTokenW, GetCurrentProcess, OpenProcess, OpenProcessToken,
                    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
                },
            },
            UI::{
                Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath, ShellExecuteExW, SHELLEXECUTEINFOW},
                WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL},
            },
        },
    };

    pub use nh_platform::winutil::system_directory;

    fn token(process: HANDLE, access: TOKEN_ACCESS_MASK) -> io::Result<OwnedHandle> {
        let mut h = null_mut();
        // SAFETY: `process` is open, `h` the place for the result.
        check(unsafe { OpenProcessToken(process, access, &mut h) })?;
        // SAFETY: a new handle nobody else owns.
        Ok(unsafe { OwnedHandle::from_raw_handle(h) })
    }

    fn own_token() -> io::Result<OwnedHandle> {
        // SAFETY: a pseudo handle that is always valid.
        token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)
    }

    pub fn is_elevated() -> bool {
        let Ok(t) = own_token() else { return false };
        let (mut e, mut len) = (TOKEN_ELEVATION::default(), 0);
        // SAFETY: the pointer and size describe `e`.
        let ok = unsafe {
            GetTokenInformation(
                t.as_raw_handle(),
                TokenElevation,
                (&raw mut e).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        ok != 0 && e.TokenIsElevated != 0
    }

    /// (computer name, DOMAIN\user, Windows version); "" for what is unknown.
    pub fn describe() -> (String, String, String) {
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        // SAFETY: `v` has its size set.
        unsafe { RtlGetVersion(&mut v) };
        let version = format!("{}.{}.{}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber);
        (computer_name().unwrap_or_default(), account_name().unwrap_or_default(), version)
    }

    fn text(w: &[u16]) -> String {
        String::from_utf16_lossy(w)
    }

    fn computer_name() -> io::Result<String> {
        let mut buf = [0u16; 256];
        let mut n = buf.len() as u32;
        // SAFETY: `buf` has the length given.
        check(unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, buf.as_mut_ptr(), &mut n) })?;
        Ok(text(&buf[..n as usize]))
    }

    /// The account this process runs as: a TOKEN_USER and the SID it points
    /// at, which must not move.
    struct Account(Box<[u64; 32]>); // aligned like the structure, with room for any SID

    impl Account {
        fn own() -> io::Result<Account> {
            let t = own_token()?;
            let (mut user, mut len) = (Box::new([0u64; 32]), 0);
            // SAFETY: the pointer and size describe `user`.
            check(unsafe {
                GetTokenInformation(
                    t.as_raw_handle(),
                    TokenUser,
                    user.as_mut_ptr().cast(),
                    size_of_val(&*user) as u32,
                    &mut len,
                )
            })?;
            Ok(Account(user))
        }

        /// Points into `self`.
        fn sid(&self) -> PSID {
            // SAFETY: `own` put a TOKEN_USER there.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    fn account_name() -> io::Result<String> {
        let account = Account::own()?;
        let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
        let (mut name_len, mut domain_len, mut kind) = (name.len() as u32, domain.len() as u32, 0);
        // SAFETY: the SID is valid while `account` lives; the buffers have the
        // lengths given.
        check(unsafe {
            LookupAccountSidW(
                null(),
                account.sid(),
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        })?;
        Ok(format!(r"{}\{}", text(&domain[..domain_len as usize]), text(&name[..name_len as usize])))
    }

    /// The SID of the user running the tests.
    #[cfg(test)]
    pub fn user_sid() -> String {
        let account = Account::own().unwrap();
        // SAFETY: the SID is valid while `account` lives.
        unsafe { nh_platform::winutil::sid_to_string(account.sid()).unwrap() }
    }

    fn known_folder(id: &GUID) -> io::Result<PathBuf> {
        let mut p = null_mut();
        // SAFETY: `id` is a known folder ID, `p` the place for the result,
        // which is freed whether the call succeeds or not.
        unsafe {
            let hr = SHGetKnownFolderPath(id, 0, null_mut(), &mut p);
            let path =
                if hr >= 0 { Ok(PathBuf::from(from_wide_ptr(p))) } else { Err(io::Error::from_raw_os_error(hr)) };
            CoTaskMemFree(p.cast());
            path
        }
    }

    /// The Program Files folder, not taken from the environment.
    pub fn program_files() -> io::Result<PathBuf> {
        known_folder(&FOLDERID_ProgramFiles)
    }

    /// Starts this program again with administrator rights and the given
    /// arguments, which shows one UAC prompt. Call it on a thread that may
    /// block: it returns once the user has answered.
    pub fn relaunch_elevated<S: AsRef<str>>(args: &[S]) -> io::Result<Elevation> {
        let file = wide(std::env::current_exe()?)?;
        let params = wide(command_line(args))?;
        let dir = std::env::current_dir().and_then(wide).ok();
        let verb = wide("runas")?;
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpParameters: params.as_ptr(),
            lpDirectory: dir.as_ref().map_or(null(), |d| d.as_ptr()),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // SAFETY: every string is NUL-terminated and outlives the call.
        match check(unsafe { ShellExecuteExW(&mut info) }) {
            Ok(()) => Ok(Elevation::Started),
            Err(e) if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Ok(Elevation::Declined),
            Err(e) => Err(e),
        }
    }

    /// The environment block of a user.
    struct Environment(*mut core::ffi::c_void);

    impl Drop for Environment {
        fn drop(&mut self) {
            // SAFETY: made by CreateEnvironmentBlock and freed once.
            unsafe { DestroyEnvironmentBlock(self.0) };
        }
    }

    /// Starts `exe` with `args` as the user who is signed in at the desktop,
    /// not as the (possibly different, elevated) account this process runs as:
    /// it takes the token of the process that owns the shell window
    /// (Explorer), duplicates it as a primary token and starts the program
    /// with it. The caller needs the privilege to do that, which an
    /// administrator's elevated process has. It does not wait for the program.
    pub fn start_as_shell_user<S: AsRef<str>>(exe: &Path, args: &[S]) -> anyhow::Result<()> {
        // SAFETY: no arguments.
        let hwnd = unsafe { GetShellWindow() };
        if hwnd.is_null() {
            bail!("there is no shell window");
        }
        let mut pid = 0;
        // SAFETY: `pid` is the place for the result; a window that is gone gives 0.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == 0 {
            bail!("find the shell process: no process id");
        }
        // SAFETY: the handle is checked and owned.
        let process = unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return Err(io::Error::last_os_error()).context("open the shell process");
            }
            OwnedHandle::from_raw_handle(h)
        };
        let shell = token(process.as_raw_handle(), TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY)
            .context("open the shell token")?;
        let mut primary = null_mut();
        // SAFETY: `shell` is open, `primary` the place for the result.
        check(unsafe {
            DuplicateTokenEx(
                shell.as_raw_handle(),
                MAXIMUM_ALLOWED,
                null(),
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        })
        .context("duplicate the shell token")?;
        // SAFETY: a new handle nobody else owns.
        let primary = unsafe { OwnedHandle::from_raw_handle(primary) };

        // The user's own environment, not the administrator's.
        let mut block = null_mut();
        // SAFETY: `primary` is open, `block` the place for the result.
        let env = (unsafe { CreateEnvironmentBlock(&mut block, primary.as_raw_handle(), 0) } != 0)
            .then(|| Environment(block));
        let flags = if env.is_some() { CREATE_UNICODE_ENVIRONMENT } else { 0 };

        let name = exe.to_str().ok_or_else(|| anyhow!("the program's path is not valid text"))?;
        let program = wide(exe)?;
        let mut line = wide(command_line(std::iter::once(name).chain(args.iter().map(AsRef::as_ref))))?;
        let dir = wide(exe.parent().unwrap_or(exe))?;
        let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        // SAFETY: every string is NUL-terminated and outlives the call; `line`
        // is writable, as the call may change it. No LOGON_WITH_PROFILE: the
        // signed-in user's profile is already loaded.
        check(unsafe {
            CreateProcessWithTokenW(
                primary.as_raw_handle(),
                0,
                program.as_ptr(),
                line.as_mut_ptr(),
                flags,
                env.as_ref().map_or(null(), |e| e.0),
                dir.as_ptr(),
                &si,
                &mut pi,
            )
        })
        .with_context(|| format!("start {} as the signed-in user", exe.display()))?;
        // SAFETY: new handles nobody else owns.
        unsafe {
            drop(OwnedHandle::from_raw_handle(pi.hThread));
            drop(OwnedHandle::from_raw_handle(pi.hProcess));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        for (args, want) in [
            (vec!["a", "b c", ""], r#"a "b c" """#),
            (vec![r"C:\x y\", "z"], r#""C:\x y\\" z"#),
            (vec![r#"say "hi""#, r#"a\"b"#], r#""say \"hi\"" "a\\\"b""#),
            (vec![r"C:\x\"], r"C:\x\"),
        ] {
            assert_eq!(command_line(args), want);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn host() {
        let i = host_info("de");
        assert!(!i.computer.is_empty() && !i.user.is_empty() && i.lang == "de", "{i:?}");
        assert!(i.os_version.contains("(Linux ") && i.shell == Shell::Bash, "{i:?}");
    }

    #[cfg(windows)]
    #[test]
    fn host() {
        let i = host_info("de");
        assert!(!i.computer.is_empty() && i.user.contains('\\') && i.lang == "de", "{i:?}");
        let v: Vec<_> = i.os_version.split('.').collect();
        assert!(v.len() == 3 && v.iter().all(|p| p.parse::<u32>().is_ok()), "{i:?}");
        assert!(system_directory().unwrap().is_dir() && program_files().unwrap().is_dir());
        assert!(user_sid().starts_with("S-1-5-"));
        is_elevated();
    }
}
