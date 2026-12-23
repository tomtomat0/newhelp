//! Linux: root's rights by pkexec or sudo, and the person at the PC when this
//! process has them.
//!
//! [`relaunch_elevated`] starts `program elevated NAME=VALUE… -- ARGS`. The
//! variables say how to reach the person's desktop, which pkexec and sudo leave
//! out; [`adopt_elevated`], the first thing that copy calls, takes them over.

use super::Elevation;
use anyhow::{anyhow, Context};
use rustix::{
    process::{getuid, set_parent_process_death_signal, setsid, Gid, Uid},
    thread::{set_thread_groups, set_thread_res_gid, set_thread_res_uid},
};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, IsTerminal, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, PermissionsExt},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// Where programs are looked for, whatever PATH says: it may be the user's
/// while this process has root's rights.
pub const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The variables a copy with root's rights takes over from the user's session.
pub const SESSION_VARS: [&str; 12] = [
    "DISPLAY",
    "XAUTHORITY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_SESSION_TYPE",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_ID",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_MESSAGES",
];
/// Those of them that say how to speak to the person.
const LANGUAGE_VARS: &[&str] = &["LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES"];

/// The first argument of a copy started with root's rights.
const ELEVATED: &str = "elevated";
/// What that copy prints once it runs on its own.
const STARTED: &str = "started";

/// How long a tool of the system may take to look an account up.
const LOOKUP_LIMIT: Duration = Duration::from_secs(10);

// --- Accounts ---

/// An account of this PC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

/// Who sits at the PC while this process has root's rights.
pub type DesktopUser = Account;

impl Account {
    /// From a line of /etc/passwd.
    fn parse(line: &str) -> Option<Account> {
        let f: Vec<&str> = line.trim_end_matches('\n').split(':').collect();
        let &[name, _, uid, gid, _, home, _] = &f[..] else { return None };
        let home = if home.starts_with('/') { home } else { "/" };
        Some(Account { name: name.into(), uid: uid.parse().ok()?, gid: gid.parse().ok()?, home: home.into() })
    }

    /// The account with this ID, from /etc/passwd or wherever else the PC has
    /// its accounts (which only the system's own getent knows).
    pub fn of(uid: u32) -> Option<Account> {
        let find = |text: &str| text.lines().filter_map(Account::parse).find(|a| a.uid == uid);
        let passwd = fs::read("/etc/passwd").unwrap_or_default();
        find(&String::from_utf8_lossy(&passwd)).or_else(|| find(&tool("getent", &["passwd", &uid.to_string()])?))
    }

    /// Every group the account is in, its own first.
    fn groups(&self) -> Vec<Gid> {
        let own = Gid::from_raw(self.gid);
        let ids = tool("id", &["-G", "--", &self.name]).unwrap_or_default();
        let others = ids.split_whitespace().filter_map(|g| g.parse().ok()).map(Gid::from_raw).filter(|g| *g != own);
        std::iter::once(own).chain(others).collect()
    }
}

/// The account this process runs as.
pub fn own_account() -> Account {
    let uid = rustix::process::geteuid().as_raw();
    Account::of(uid).unwrap_or_else(|| Account {
        name: if uid == 0 { "root".into() } else { uid.to_string() },
        uid,
        gid: rustix::process::getegid().as_raw(),
        home: if uid == 0 { "/root".into() } else { "/".into() },
    })
}

/// The whole environment of a script run as `account`: nothing of this
/// process's own, which the user (or whoever started it) has chosen. The
/// locale is in every glibc of today and in musl; it is not set as LC_ALL, so
/// that a system without it makes no noise.
pub fn clean_env(account: &Account) -> Vec<(&'static str, OsString)> {
    let mut env = vec![
        ("PATH", PATH.into()),
        ("HOME", account.home.clone().into()),
        ("USER", account.name.clone().into()),
        ("LOGNAME", account.name.clone().into()),
        ("SHELL", "/bin/bash".into()),
        ("LANG", "C.UTF-8".into()),
        ("TERM", "dumb".into()),
    ];
    let runtime = PathBuf::from(format!("/run/user/{}", account.uid));
    if fs::symlink_metadata(&runtime).is_ok_and(|m| m.is_dir() && m.uid() == account.uid) {
        env.push(("XDG_RUNTIME_DIR", runtime.into()));
    }
    env
}

/// The file of a program of the system, `None` if the PC does not have it.
fn find(name: &str) -> Option<PathBuf> {
    let runs = |p: &PathBuf| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    env::split_paths(PATH).map(|dir| dir.join(name)).find(runs)
}

/// What a tool of the system prints, `None` if it fails.
fn tool(name: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(find(name)?)
        .args(args)
        .env_clear()
        .env("PATH", PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let read = thread::spawn(move || {
        let mut out = Vec::new();
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let ok = wait(&mut child, LOOKUP_LIMIT);
    let out = read.join().ok()?.ok()?;
    ok.then(|| String::from_utf8_lossy(&out).into_owned())
}

/// Waits for `child` and says whether it succeeded; one that takes longer than
/// `limit` is killed.
pub(crate) fn wait(child: &mut Child, limit: Duration) -> bool {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if start.elapsed() < limit => thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

// --- This PC ---

pub fn is_elevated() -> bool {
    rustix::process::geteuid().is_root()
}

/// (host name, who is at the PC, system); "" for what is unknown.
pub fn describe() -> (String, String, String) {
    let uname = rustix::system::uname();
    let user = desktop_user().unwrap_or_else(own_account).name;
    let release = ["/etc/os-release", "/usr/lib/os-release"].iter().find_map(|p| fs::read_to_string(p).ok());
    let system = os_version(&release.unwrap_or_default(), &uname.release().to_string_lossy());
    (uname.nodename().to_string_lossy().into_owned(), user, system)
}

/// Such as "Ubuntu 24.04.5 LTS (Linux 6.8.0)", from os-release and the
/// kernel's release.
fn os_version(release: &str, kernel: &str) -> String {
    let field = |name: &str| {
        let value = release.lines().find_map(|l| l.trim().strip_prefix(name)?.strip_prefix('='))?.trim();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
        let value = quote.map_or(value, |q| value.trim_matches(q));
        let value = value.replace("\\\"", "\"").replace("\\$", "$").replace("\\\\", "\\");
        (!value.is_empty()).then_some(value)
    };
    let name = field("PRETTY_NAME").or_else(|| field("NAME")).unwrap_or_else(|| "Linux".into());
    let number = |c: char| c.is_ascii_digit() || c == '.';
    match kernel.split(|c| !number(c)).next() {
        Some(kernel) if !kernel.is_empty() => format!("{name} (Linux {})", kernel.trim_end_matches('.')),
        _ => name,
    }
}

// --- Root's rights ---

/// Whether `value` may be the value of the session variable `name`.
fn valid(name: &str, value: &str) -> bool {
    let plain = !value.is_empty() && value.len() <= 4096 && !value.contains(|c: char| c.is_control());
    let path = value.starts_with('/') && !value.split('/').any(|part| part == "..");
    let word = value.chars().all(|c| c.is_ascii_alphanumeric() || "._:@-+/".contains(c));
    plain
        && match name {
            "XAUTHORITY" | "XDG_RUNTIME_DIR" => path,
            "WAYLAND_DISPLAY" | "DISPLAY" => word && !value.contains(".."),
            // Others start programs or reach other computers.
            "DBUS_SESSION_BUS_ADDRESS" => value.split(';').all(|a| {
                let options = a.strip_prefix("unix:").unwrap_or_default();
                options.starts_with("path=/") || options.starts_with("abstract=")
            }),
            _ => word,
        }
}

/// The session's variables this process has.
fn session_vars(names: &[&'static str]) -> Vec<(&'static str, String)> {
    let var = |name: &&'static str| Some((*name, env::var(name).ok().filter(|v| valid(name, v))?));
    names.iter().filter_map(var).collect()
}

/// Where an X client looks for its key while XAUTHORITY is not set, `home` being
/// its user's: a copy with another HOME has to be told.
fn default_authority(home: &Path) -> Option<(&'static str, String)> {
    let file = home.join(".Xauthority");
    let path = file.to_str().filter(|p| valid("XAUTHORITY", p) && file.is_file())?;
    Some(("XAUTHORITY", path.into()))
}

/// Whether the program started with `args` talks to the person in the
/// terminal: it is told to, or there is no desktop.
fn in_terminal<S: AsRef<str>>(args: &[S], desktop: bool) -> bool {
    !desktop || args.iter().any(|a| matches!(a.as_ref(), "--console" | "-console"))
}

fn is_desktop(name: &str) -> bool {
    matches!(name, "DISPLAY" | "WAYLAND_DISPLAY")
}

/// Starts this program again with root's rights and the given arguments: the
/// desktop asks for the password (pkexec), or the terminal does where that is
/// not possible (sudo). Call it on a thread that may block: it returns once the
/// user has answered and the copy runs on its own, so this process may end. A
/// copy that works in the terminal has it until it ends, and this waits so long.
pub fn relaunch_elevated<S: AsRef<str>>(args: &[S]) -> io::Result<Elevation> {
    let exe = env::current_exe()?;
    if !exe.is_file() {
        return Err(io::Error::other("the program's file is gone; download and start it again"));
    }
    let mut vars = session_vars(&SESSION_VARS);
    if vars.iter().any(|(name, _)| *name == "DISPLAY") && env::var_os("XAUTHORITY").is_none() {
        vars.extend(env::var_os("HOME").and_then(|home| default_authority(Path::new(&home))));
    }
    let terminal = in_terminal(args, vars.iter().any(|(name, _)| is_desktop(name)));
    let mut command = vec![exe.clone().into_os_string()];
    if !is_elevated() {
        command.push(ELEVATED.into());
        command.extend(vars.iter().map(|(name, value)| format!("{name}={value}").into()));
        command.push("--".into());
    }
    command.extend(args.iter().map(|a| a.as_ref().into()));

    let tty = OpenOptions::new().read(true).write(true).open("/dev/tty").is_ok_and(|t| t.is_terminal());
    match (terminal, is_elevated()) {
        (true, true) => run_here(None, &command).map(|_| Elevation::Started),
        (false, true) => {
            let mut cmd = Command::new(&exe);
            detached(cmd.args(&command[1..]))?;
            Ok(Elevation::Started)
        }
        (true, false) => ask_in_terminal(&command, tty),
        (false, false) => ask_on_desktop(&command, tty),
    }
}

/// Starts `cmd` in a session of its own, without the terminal, and does not
/// wait for it.
fn detached(cmd: &mut Command) -> io::Result<()> {
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: only a system call.
    unsafe {
        cmd.pre_exec(|| {
            let _ = setsid();
            Ok(())
        })
    };
    let mut child = cmd.spawn()?;
    // No zombie while this process goes on.
    thread::spawn(move || child.wait());
    Ok(())
}

/// Runs `command`, with `by` before it, in this terminal and waits for its end.
fn run_here(by: Option<&Path>, command: &[OsString]) -> io::Result<bool> {
    let all: Vec<&OsStr> = by.map(Path::as_os_str).into_iter().chain(command.iter().map(|a| &**a)).collect();
    let mut child = Command::new(all[0]).args(&all[1..]).spawn()?;
    // Ctrl+C is for the program that has the terminal now.
    // SAFETY: ignoring a signal, and putting back what was there.
    let before = unsafe { libc::signal(libc::SIGINT, libc::SIG_IGN) };
    let status = child.wait();
    // SAFETY: as above.
    unsafe { libc::signal(libc::SIGINT, before) };
    status.map(|s| s.success())
}

fn ask_in_terminal(command: &[OsString], tty: bool) -> io::Result<Elevation> {
    if !tty {
        return Err(io::Error::other("without a desktop, start this program in a terminal"));
    }
    if let Some(sudo) = find("sudo") {
        // Asked for on its own, so that a refusal is told apart from how the
        // program ends.
        if !run_here(Some(&sudo), &["-v".into()])? {
            return Ok(Elevation::Declined);
        }
        run_here(Some(&sudo), &[&["--".into()], command].concat())?;
        return Ok(Elevation::Started);
    }
    let Some(pkexec) = find("pkexec") else {
        return Err(io::Error::other("neither sudo nor pkexec is on this PC; start this program as root"));
    };
    let status = Command::new(pkexec).args(command).status()?;
    Ok(if matches!(status.code(), Some(126 | 127)) { Elevation::Declined } else { Elevation::Started })
}

fn ask_on_desktop(command: &[OsString], tty: bool) -> io::Result<Elevation> {
    let refused = match find("pkexec") {
        Some(pkexec) => match start_as_root(Command::new(pkexec).args(command), false)? {
            Answer::Started => return Ok(Elevation::Started),
            // The question was closed.
            Answer::Not(Some(126), _) => return Ok(Elevation::Declined),
            // Not allowed, or nothing on this desktop can ask.
            Answer::Not(_, why) if why.contains("Not authorized") => {
                "the password was wrong, or this user may not give administrator rights".into()
            }
            Answer::Not(_, why) => why,
        },
        None => "pkexec is not on this PC".into(),
    };
    match find("sudo").filter(|_| tty) {
        Some(sudo) => Ok(match start_as_root(Command::new(sudo).arg("--").args(command), true)? {
            Answer::Started => Elevation::Started,
            Answer::Not(..) => Elevation::Declined,
        }),
        None => Err(io::Error::other(format!("no administrator rights: {refused}"))),
    }
}

enum Answer {
    Started,
    /// Not, with this exit code and what was said about it.
    Not(Option<i32>, String),
}

/// Runs `cmd`, which asks for the password, until the copy it starts says that
/// it runs. `errors`: what it says is for the terminal.
fn start_as_root(cmd: &mut Command, errors: bool) -> io::Result<Answer> {
    // Pkexec refuses to work with a SHELL it does not know, and needs nothing
    // of the environment but the language.
    cmd.env_clear().env("PATH", PATH).envs(session_vars(LANGUAGE_VARS));
    cmd.envs(env::var_os("TERM").map(|t| ("TERM", t)));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(if errors { Stdio::inherit() } else { Stdio::piped() });
    let mut child = cmd.spawn()?;
    let mut said = String::new();
    if let Some(out) = child.stdout.take() {
        let _ = out.take(4096).read_to_string(&mut said);
    }
    let mut why = String::new();
    if let Some(err) = child.stderr.take() {
        let _ = err.take(4096).read_to_string(&mut why);
    }
    let status = child.wait()?;
    if said.lines().any(|l| l == STARTED) {
        return Ok(Answer::Started);
    }
    let why = match why.split_whitespace().collect::<Vec<_>>().join(" ") {
        why if !why.is_empty() => why,
        _ => match status.signal() {
            Some(s) => format!("ended by signal {s}"),
            None => format!("exit code {}", status.code().unwrap_or(-1)),
        },
    };
    Ok(Answer::Not(status.code(), why))
}

/// The user who got this process root's rights by pkexec or sudo.
fn asking_uid() -> Option<u32> {
    let uid = |name| env::var(name).ok()?.parse().ok().filter(|uid| *uid != 0);
    (is_elevated() && getuid().is_root()).then(|| uid("PKEXEC_UID").or_else(|| uid("SUDO_UID")))?
}

/// Who sits at the PC when this process has root's rights by their leave
/// (pkexec or sudo); `None` otherwise.
pub fn desktop_user() -> Option<DesktopUser> {
    Account::of(asking_uid()?)
}

/// For a copy that [`relaunch_elevated`] started, takes the variables of the
/// user's session from `args` (the arguments after the program's name), makes
/// it a process of its own, tells the waiting one and returns the arguments
/// that are left. Anyone else's arguments are returned as they are.
///
/// Call it first thing in main, while there is only one thread. The process
/// that returns is another one than before.
pub fn adopt_elevated(args: Vec<String>) -> Vec<String> {
    let Some(vars) = args.strip_prefix(&[ELEVATED.to_string()]) else { return args };
    let end = vars.iter().position(|a| a == "--").unwrap_or(vars.len());
    let rest = vars.get(end + 1..).unwrap_or_default().to_vec();
    if asking_uid().is_none() {
        return rest;
    }
    let vars: Vec<_> = vars[..end].iter().filter_map(|a| session_var(a)).collect();

    // Nothing else of an environment the user may have had a say in.
    let keep = ["PKEXEC_UID", "SUDO_UID", "TERM"].map(|name| (name, env::var_os(name)));
    for name in env::vars_os().map(|(name, _)| name).collect::<Vec<_>>() {
        env::remove_var(name);
    }
    let clean = clean_env(&own_account()).into_iter().filter(|(name, _)| *name != "XDG_RUNTIME_DIR");
    for (name, value) in clean.chain(keep.into_iter().filter_map(|(n, v)| Some((n, v?)))) {
        env::set_var(name, value);
    }
    for (name, value) in &vars {
        env::set_var(name, value);
    }
    let _ = env::set_current_dir("/"); // not a folder of the user's
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
    // Pkexec has it end with the process that asked.
    let _ = set_parent_process_death_signal(None);
    if !in_terminal(&rest, vars.iter().any(|(name, _)| is_desktop(name))) {
        detach();
    }
    rest
}

/// A `NAME=VALUE` argument, if it is one of the session's variables.
fn session_var(arg: &str) -> Option<(&'static str, &str)> {
    let (name, value) = arg.split_once('=')?;
    let name = SESSION_VARS.into_iter().find(|n| *n == name)?;
    valid(name, value).then_some((name, value))
}

/// Goes on in a new process with a session of its own and without the
/// terminal, and says on stdout that it runs; the old one ends, and with it the
/// pkexec or sudo above it.
fn detach() {
    let ready = io::pipe();
    // SAFETY: there is only one thread, so the child may go on as usual.
    let pid = unsafe { libc::fork() };
    if pid > 0 {
        if let Ok((mut wait, tell)) = ready {
            drop(tell);
            let _ = wait.read(&mut [0]);
        }
        // SAFETY: always succeeds; what the program has set up is its child's.
        unsafe { libc::_exit(0) };
    }
    // The child, or (if there could be none) the process as it was.
    let _ = setsid();
    let mut out = io::stdout();
    let _ = writeln!(out, "{STARTED}").and_then(|()| out.flush());
    if let Ok(null) = OpenOptions::new().read(true).write(true).open("/dev/null") {
        for fd in 0..3 {
            // SAFETY: both are open; what was at `fd` is not used by number.
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
    }
}

// --- Programs with the user's rights ---

/// `exe` run as `user`, with none of root's rights, groups or environment but
/// what leads to the user's desktop.
pub(crate) fn as_user(user: &DesktopUser, exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear().envs(clean_env(user)).envs(session_vars(&SESSION_VARS)).current_dir("/");
    let (groups, uid, gid) = (user.groups(), Uid::from_raw(user.uid), Gid::from_raw(user.gid));
    // SAFETY: only system calls, on memory made before the fork. In the child
    // there is only this thread.
    unsafe {
        cmd.pre_exec(move || {
            set_thread_groups(&groups)?;
            set_thread_res_gid(gid, gid, gid)?;
            set_thread_res_uid(uid, uid, uid)?;
            Ok(())
        })
    };
    cmd
}

/// Starts `exe` with `args` as the user who sits at the PC, not with the root's
/// rights this process has. It does not wait for the program.
pub fn start_as_shell_user<S: AsRef<str>>(exe: &Path, args: &[S]) -> anyhow::Result<()> {
    let mut cmd = match desktop_user() {
        Some(user) => as_user(&user, exe),
        None if !is_elevated() => Command::new(exe),
        None => return Err(anyhow!("it is not known who sits at the PC")),
    };
    cmd.args(args.iter().map(AsRef::as_ref));
    detached(&mut cmd).with_context(|| format!("start {} as the signed-in user", exe.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts() {
        let a = Account::parse("oma:x:1001:1002:Oma Test,,,:/home/oma:/bin/bash\n").unwrap();
        assert_eq!((&*a.name, a.uid, a.gid, a.home.to_str()), ("oma", 1001, 1002, Some("/home/oma")));
        assert_eq!(Account::parse("x:x:1:1:::").unwrap().home, Path::new("/"));
        for bad in ["", "root", "a:x:b:1::/:", "+::::::", "a:x:-1:1::/:", "a:x:1:1::/:sh:more"] {
            assert_eq!(Account::parse(bad), None, "{bad}");
        }
        let root = Account::of(0).unwrap();
        assert_eq!((&*root.name, root.gid, root.home.to_str()), ("root", 0, Some("/root")));
        assert_eq!(root.groups()[0], Gid::ROOT);
        assert_eq!(Account::of(4_000_000_001), None);
        assert_eq!(own_account().uid, rustix::process::geteuid().as_raw());
    }

    #[test]
    fn versions() {
        let ubuntu = "PRETTY_NAME=\"Ubuntu 24.04.5 LTS\"\nNAME=\"Ubuntu\"\n";
        assert_eq!(os_version(ubuntu, "6.8.0-45-generic"), "Ubuntu 24.04.5 LTS (Linux 6.8.0)");
        assert_eq!(os_version("NAME=Arch\nPRETTY_NAME=\n", "6.18.44.arch1-1"), "Arch (Linux 6.18.44)");
        assert_eq!(os_version("PRETTY_NAME='A \\\"B\\\"'", "6.1+"), "A \"B\" (Linux 6.1)");
        assert_eq!(os_version("", ""), "Linux");
    }

    #[test]
    fn session_variables() {
        for (arg, ok) in [
            ("DISPLAY=:0", true),
            ("DISPLAY=localhost:10.0", true),
            ("DISPLAY=", false),
            ("DISPLAY=:0\nX=1", false),
            ("DISPLAY=../../x:0", false),
            ("WAYLAND_DISPLAY=wayland-0", true),
            ("WAYLAND_DISPLAY=/run/user/1000/wayland-0", true),
            ("XAUTHORITY=/run/user/1000/.mutter-Xwaylandauth.ABC", true),
            ("XAUTHORITY=x", false),
            ("XAUTHORITY=/run/../etc/shadow", false),
            ("DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus,guid=12", true),
            ("DBUS_SESSION_BUS_ADDRESS=unix:abstract=/tmp/dbus-x;unix:path=/run/user/1000/bus", true),
            ("DBUS_SESSION_BUS_ADDRESS=unixexec:path=/home/oma/x", false),
            ("DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus;unixexec:path=/home/oma/x", false),
            ("DBUS_SESSION_BUS_ADDRESS=tcp:host=example.org,port=1", false),
            ("XDG_CURRENT_DESKTOP=ubuntu:GNOME", true),
            ("LANG=de_DE.UTF-8", true),
            ("LANG=x y", false),
            ("PATH=/home/oma", false),
            ("LD_PRELOAD=/home/oma/x.so", false),
            ("display=:0", false),
            ("DISPLAY", false),
        ] {
            assert_eq!(session_var(arg).is_some(), ok, "{arg}");
        }
    }

    #[test]
    fn authority_without_a_variable() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(default_authority(home.path()), None);
        let file = home.path().join(".Xauthority");
        fs::create_dir(&file).unwrap();
        assert_eq!(default_authority(home.path()), None);
        fs::remove_dir(&file).unwrap();
        fs::write(&file, "").unwrap();
        let found = default_authority(home.path()).unwrap();
        assert_eq!(found, ("XAUTHORITY", file.to_str().unwrap().to_string()));
        assert_eq!(session_var(&format!("{}={}", found.0, found.1)), Some((found.0, &*found.1)));
        assert_eq!(default_authority(Path::new("relative")), None);
    }

    #[test]
    fn terminals() {
        assert!(in_terminal(&["--started"], false) && !in_terminal(&["--started"], true));
        assert!(in_terminal(&["--console", "--no-lan"], true) && in_terminal(&["-console"], true));
        assert!(!in_terminal::<&str>(&[], true));
    }

    /// Arguments of a process nobody gave root's rights are not taken over.
    #[test]
    fn adopting() {
        let v = |a: &[&str]| a.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        for args in [&["--started"][..], &[], &["install", "elevated", "--"]] {
            assert_eq!(adopt_elevated(v(args)), v(args));
        }
        if asking_uid().is_none() {
            let display = env::var_os("DISPLAY");
            assert_eq!(
                adopt_elevated(v(&["elevated", "DISPLAY=:77", "--", "--started", "--"])),
                v(&["--started", "--"])
            );
            assert!(adopt_elevated(v(&["elevated", "DISPLAY=:77"])).is_empty());
            assert_eq!(env::var_os("DISPLAY"), display);
            assert_eq!(desktop_user(), None);
        }
    }

    #[test]
    fn environment() {
        let account = Account { name: "oma".into(), uid: 4_000_000_001, gid: 1, home: "/home/oma".into() };
        let env = clean_env(&account);
        let get = |name| env.iter().find(|(n, _)| *n == name).and_then(|(_, v)| v.to_str());
        assert_eq!((get("PATH"), get("HOME"), get("USER")), (Some(PATH), Some("/home/oma"), Some("oma")));
        assert_eq!((get("LANG"), get("XDG_RUNTIME_DIR"), env.len()), (Some("C.UTF-8"), None, 7));
    }

    #[test]
    fn tools() {
        assert!(
            find("sh").is_some() && find("no-such-tool").is_none() && find("../bin/sh").is_none_or(|p| p.is_file())
        );
        assert_eq!(tool("id", &["-u"]).unwrap().trim(), rustix::process::geteuid().as_raw().to_string());
        assert_eq!(tool("id", &["--no-such-option"]), None);
        let mut sleep = Command::new("sleep").arg("60").spawn().unwrap();
        let start = Instant::now();
        assert!(!wait(&mut sleep, Duration::from_millis(50)) && start.elapsed() < Duration::from_secs(30));
    }
}
