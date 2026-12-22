//! These touch the real system only as a standard user may (files in a temp
//! folder, a key of their own in HKCU); what needs administrator rights uses a
//! service name of its own and is skipped without them.

use std::process::{Child, Command};

use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_LEVEL};

use super::*;
use crate::device::win::tests::{dir_sddl_for_user, file_sddl_for_user, trust_user};
use crate::device::{trusted_owners, Error};
use crate::winutil::is_wine;

fn test_system() -> WinSystem {
    WinSystem {
        service: "NewHelpTestService",
        root: Root::CurrentUser,
        uninstall_key: format!(r"Software\NewHelpTest-{}", std::process::id()),
    }
}

/// Not a test: started by the tests below with SLEEPER set, it is a process
/// that runs for a while.
#[test]
fn sleeper_process() {
    if std::env::var_os("SLEEPER").is_some() {
        std::thread::sleep(Duration::from_secs(60));
    }
}

struct Sleeper(Child);

impl Sleeper {
    /// Starts `exe`, a copy of this test program, which sleeps.
    fn start(exe: &Path) -> Sleeper {
        let args = ["--exact", "install::win_system::tests::sleeper_process"];
        Sleeper(Command::new(exe).args(args).env("SLEEPER", "1").spawn().unwrap())
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn folders() {
    let sys = test_system();
    let dir = sys.program_dir();
    assert!(dir.is_absolute() && dir.ends_with("NewHelp"), "{}", dir.display());
    assert_eq!(exe_path(&sys), dir.join("helper.exe"));
    let menu = sys.start_menu_dir().to_string_lossy().to_lowercase();
    assert!(menu.ends_with(r"\start menu\programs"), "{menu}");
}

#[test]
fn files() {
    let tmp = tempfile::tempdir().unwrap();
    let sys = test_system();
    let [a, b, c, missing] = ["a", "b", "c", "missing"].map(|n| tmp.path().join(n));
    fs::write(&a, "same").unwrap();
    fs::write(&b, "same").unwrap();
    fs::write(&c, "other").unwrap();
    assert!(sys.same_file(&a, &b).unwrap());
    assert!(!sys.same_file(&a, &c).unwrap());
    assert!(!sys.same_file(&a, &missing).unwrap());
    assert!(sys.same_file(&missing, &a).is_err());

    let dst = tmp.path().join(r"Program Files\NewHelp\helper.exe");
    sys.copy_file(&a, &dst).unwrap();
    sys.copy_file(&c, &dst).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), b"other");
    assert_eq!(sys.file_size(&dst).unwrap(), 5);
    assert_eq!(fs::read_dir(dst.parent().unwrap()).unwrap().count(), 1);
    assert!(sys.copy_file(&missing, &dst).is_err());

    let mut perms = fs::metadata(&b).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&b, perms).unwrap();
    sys.remove_file(&b).unwrap();
    sys.remove_file(&b).unwrap();
    assert!(!b.exists());

    let dir = tmp.path().join("Program Files");
    sys.remove_all(&dir).unwrap();
    sys.remove_all(&dir).unwrap();
    assert!(!dir.exists());
}

/// A program that runs can't be overwritten, but it must still be replaced
/// (the one-time helper started from the Start menu while a newer one
/// installs).
#[test]
fn copy_replaces_running_program() {
    let tmp = tempfile::tempdir().unwrap();
    let sys = test_system();
    let running = tmp.path().join("helper.exe");
    sys.copy_file(&std::env::current_exe().unwrap(), &running).unwrap();
    let _sleeper = Sleeper::start(&running);
    let new = tmp.path().join("new.exe");
    fs::write(&new, "new program").unwrap();
    sys.copy_file(&new, &running).unwrap();
    assert_eq!(fs::read(&running).unwrap(), b"new program");
    // The running program was moved aside.
    let names: Vec<_> =
        fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    assert!(!names.iter().any(|n| n.ends_with(".tmp")), "{names:?}");
}

/// Like a virus scanner that looks at the program there.
#[test]
fn copy_waits_for_a_file_in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let (new, dst) = (tmp.path().join("new.exe"), tmp.path().join("helper.exe"));
    fs::write(&new, "new").unwrap();
    fs::write(&dst, "old").unwrap();
    let scanner = File::options().read(true).share_mode(1).open(&dst).unwrap(); // others may read
    let scan = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(scanner);
    });
    test_system().copy_file(&new, &dst).unwrap();
    scan.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), b"new");
}

#[test]
fn wait_process() {
    let sys = test_system();
    let mut s = Sleeper::start(&std::env::current_exe().unwrap());
    let pid = s.0.id();
    assert!(sys.wait_process(pid, Duration::from_millis(100)).is_err());
    s.0.kill().unwrap();
    sys.wait_process(pid, Duration::from_secs(10)).unwrap();
}

#[test]
fn shortcuts() {
    let tmp = tempfile::tempdir().unwrap();
    let sys = test_system();
    let target = tmp.path().join(r"Prog Files\helper.exe");
    fs::create_dir(target.parent().unwrap()).unwrap();
    fs::write(&target, "MZ").unwrap();
    // The German turn-off name: an en dash and an umlaut in the description.
    let lnk = tmp.path().join("NewHelp – Zugriff beenden.lnk");
    let desc = "NewHelp – Zugriff beenden (für 'Anna')";
    sys.create_shortcut(&lnk, &target, TURN_OFF_ARGS, desc).unwrap();
    let [to, args, about, dir] = read_shortcut(&lnk);
    assert_eq!([args.as_str(), about.as_str()], [TURN_OFF_ARGS, desc]);
    // Windows may write a short name of the temporary folder in full.
    let same = |a: &str, b: &Path| fs::canonicalize(a).unwrap() == fs::canonicalize(b).unwrap();
    assert!(same(&to, &target) && same(&dir, target.parent().unwrap()), "{to} in {dir}");
    // Made again with no arguments, it replaces the old one.
    sys.create_shortcut(&lnk, &target, "", "NewHelp").unwrap();
    assert_eq!(read_shortcut(&lnk)[1..3], ["", "NewHelp"]);
    assert!(sys.create_shortcut(&tmp.path().join(r"missing\x.lnk"), &target, "", "").is_err());
}

/// Target, arguments, description and working directory.
fn read_shortcut(lnk: &Path) -> [String; 4] {
    let lnk = lnk.to_owned();
    let read = move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
        link.cast::<IPersistFile>().unwrap().Load(&HSTRING::from(&*lnk), Default::default()).unwrap();
        let mut bufs = [[0u16; 1024]; 4];
        link.GetPath(&mut bufs[0], null_mut(), 0).unwrap();
        link.GetArguments(&mut bufs[1]).unwrap();
        link.GetDescription(&mut bufs[2]).unwrap();
        link.GetWorkingDirectory(&mut bufs[3]).unwrap();
        bufs.map(|b| winutil::from_wide_ptr(b.as_ptr()).into_string().unwrap())
    };
    std::thread::spawn(read).join().unwrap()
}

#[test]
fn uninstall_entry() {
    let sys = test_system();
    assert_eq!(sys.installed_version().unwrap(), "");
    sys.remove_uninstall_entry().unwrap();
    let e = UninstallEntry { display_version: "1.2.3".into(), estimated_size_kb: 77, ..Default::default() };
    sys.set_uninstall_entry(&e).unwrap();
    assert_eq!(sys.installed_version().unwrap(), "1.2.3");
    let k = RegKey::open(Root::CurrentUser, &sys.uninstall_key, KEY_QUERY_VALUE).unwrap();
    assert_eq!(["EstimatedSize", "NoModify", "NoRepair"].map(|n| k.get_dword(n).unwrap()), [77, 1, 1]);
    drop(k);
    sys.remove_uninstall_entry().unwrap();
    assert_eq!(sys.installed_version().unwrap(), "");
}

/// Asking for a service works as a standard user; the rest is skipped then.
#[test]
fn service() {
    let sys = test_system();
    windows().service().unwrap();
    assert_eq!(sys.service().unwrap(), ServiceState::Missing);
    sys.stop_service(Duration::ZERO).unwrap();
    sys.delete_service().unwrap();
    assert!(sys.start_service().is_err());

    let exe = Path::new(r"C:\Program Files\NewHelp\helper.exe");
    match sys.create_service(exe) {
        Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| is(e, ERROR_ACCESS_DENIED)) => return,
        // Wine can't restart services after an error exit code.
        Err(e) if is_wine() && e.downcast_ref::<io::Error>().is_some_and(|e| is(e, ERROR_INVALID_LEVEL)) => {
            assert_eq!(sys.service().unwrap(), ServiceState::Missing, "left behind");
            drop(sys.new_service(exe).unwrap());
        }
        r => r.unwrap(),
    }
    let key = r"SYSTEM\CurrentControlSet\Services\NewHelpTestService";
    let made = RegKey::open(Root::LocalMachine, key, KEY_QUERY_VALUE)
        .and_then(|k| Ok((k.get_string("ImagePath")?, k.get_dword("Start")?)));
    let state = sys.service();
    let stopped = sys.stop_service(Duration::from_secs(1));
    sys.delete_service().unwrap();
    assert_eq!(made.unwrap(), ("\"C:\\Program Files\\NewHelp\\helper.exe\" service".into(), 2));
    assert_eq!(state.unwrap(), ServiceState::Stopped);
    stopped.unwrap();
}

/// A [`DataCopy`] for the user running the tests.
fn data_copy(tmp: &Path) -> DataCopy {
    DataCopy {
        dir: tmp.join("NewHelp"),
        sddl: file_sddl_for_user(),
        dir_sddl: dir_sddl_for_user(),
        trusted: trust_user(),
        ..DataCopy::new()
    }
}

/// The uninstaller's copy of itself is held so that no one can change, replace,
/// rename or delete it (or rename the folder) until it has been started, and
/// starts while held.
#[test]
fn data_copy_is_held() {
    let tmp = tempfile::tempdir().unwrap();
    let me = std::env::current_exe().unwrap();
    let c = data_copy(tmp.path());
    let held = c.place(&me, "uninstall-0123abcd.exe").unwrap();
    let path = held.path().to_owned();
    assert_eq!(path, c.dir.join("uninstall-0123abcd.exe"));
    assert!(test_system().same_file(&me, &path).unwrap());
    assert!(File::options().write(true).open(&path).is_err(), "opened for writing");
    assert!(fs::remove_file(&path).is_err(), "deleted");
    assert!(fs::rename(&path, c.dir.join("x")).is_err(), "renamed");
    let other = c.dir.join("other");
    fs::write(&other, "MZ planted").unwrap();
    assert!(fs::rename(&other, &path).is_err(), "replaced");
    assert!(fs::rename(&c.dir, tmp.path().join("y")).is_err(), "folder renamed");
    let sleeper = Sleeper::start(&path); // starting it works while it is held
    drop(held);

    // The name is taken now: it is refused and the file left alone.
    assert!(c.place(&me, "uninstall-0123abcd.exe").is_err());
    assert!(path.exists());
    drop(sleeper);
}

#[test]
fn data_copy_refuses() {
    let tmp = tempfile::tempdir().unwrap();
    let me = std::env::current_exe().unwrap();
    let mut c = data_copy(tmp.path());
    for name in ["", ".", "..", r"..\x.exe", "a/b.exe", "c:x.exe"] {
        assert!(c.place(&me, name).is_err(), "{name}");
    }
    assert!(!c.dir.exists());

    // Content that isn't the program's when it is checked.
    c.after_write = |p| fs::write(p, "MZ not the program").unwrap();
    assert!(c.place(&me, "changed.exe").is_err());
    assert!(!c.dir.join("changed.exe").exists(), "left behind");

    // A folder of someone who isn't trusted.
    c.trusted = Arc::new(|_| false);
    let e = c.place(&me, "x.exe").err().unwrap();
    assert!(matches!(e.downcast_ref::<Error>(), Some(Error::Unsafe(_))), "{e:#}");
    assert!(trusted_owners()("S-1-5-18"));
}
