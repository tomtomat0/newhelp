//! In a temp folder, with a systemctl that keeps the service's state in files.

use std::os::unix::fs::{symlink, PermissionsExt};
use std::process::Command;

use super::*;
use crate::linuxutil::tests::fake_tool;

const SYSTEMCTL: &str = r#"
d=$(dirname "$0")
echo "$*" >> $d/log
unit=$d/../etc/systemd/system/newhelp.service
wants=$d/../etc/systemd/system/multi-user.target.wants
case "$1" in
show) echo ActiveState=$(cat $d/state) ;;
enable) [ -e $d/enable-fails ] && { echo no D-Bus >&2; exit 1; }; mkdir -p $wants && ln -sf $unit $wants/newhelp.service ;;
disable) rm -f $wants/newhelp.service ;;
start) [ -e $unit ] || { echo Unit newhelp.service not found. >&2; exit 5; }; echo active > $d/state ;;
stop) echo deactivating > $d/state; [ -e $d/stuck ] || { sleep 0.3; echo inactive > $d/state; } > /dev/null 2>&1 & ;;
esac"#;

struct Rig {
    tmp: tempfile::TempDir,
    sys: LinuxSystem,
}

fn rig() -> Rig {
    let tmp = tempfile::tempdir().unwrap();
    let tools = tmp.path().join("tools");
    for dir in [tools.clone(), tmp.path().join("etc/systemd/system")] {
        make_dirs(&dir).unwrap();
    }
    fake_tool(&tools, "systemctl", SYSTEMCTL);
    fake_tool(&tools, "restorecon", r#"echo "restorecon $*" >> $(dirname "$0")/log"#);
    fake_tool(&tools, "update-desktop-database", r#"echo "menu $*" >> $(dirname "$0")/log"#);
    fs::write(tools.join("state"), "inactive").unwrap();
    let me = rustix::process::geteuid().as_raw().to_string();
    let sys = LinuxSystem {
        root: tmp.path().into(),
        tools: Tools::in_dir(&tools),
        trusted: Arc::new(move |uid| uid == me),
        has_systemd: || true,
    };
    Rig { tmp, sys }
}

impl Rig {
    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }
    fn log(&self) -> Vec<String> {
        let log = fs::read_to_string(self.path("tools/log")).unwrap_or_default();
        let _ = fs::remove_file(self.path("tools/log"));
        log.replace(self.tmp.path().to_str().unwrap(), "").lines().map(String::from).collect()
    }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

#[test]
fn paths() {
    let sys = linux();
    assert_eq!(exe_path(&*sys), Path::new("/opt/newhelp/bin/helper"));
    assert_eq!(install_dir(&*sys), Path::new("/opt/newhelp"));
    assert_eq!(main_shortcut(&*sys), Path::new("/usr/local/share/applications/newhelp.desktop"));
    // Asking works for everybody and everywhere.
    sys.service().unwrap();
    sys.installed_version().unwrap();
}

#[test]
fn program() {
    let r = rig();
    let exe = exe_path(&r.sys);
    let (old, new) = (r.path("old"), r.path("new"));
    fs::write(&old, "old").unwrap();
    fs::write(&new, "new").unwrap();
    assert!(!r.sys.same_file(&old, &exe).unwrap());
    assert!(r.sys.same_file(&exe, &old).is_err());
    assert!(r.sys.copy_file(&r.path("missing"), &exe).is_err());
    assert!(!r.path("opt").exists(), "made for nothing");
    r.sys.copy_file(&old, &exe).unwrap();
    r.sys.copy_file(&new, &exe).unwrap();
    assert!(r.sys.same_file(&new, &exe).unwrap() && !r.sys.same_file(&old, &exe).unwrap());
    assert_eq!((mode(&exe), mode(&r.path("opt/newhelp")), mode(&r.path("opt/newhelp/bin"))), (0o755, 0o755, 0o755));
    assert_eq!(r.sys.file_size(&exe).unwrap(), 3);
    assert_eq!(fs::read_dir(exe.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(r.log(), ["restorecon -R /opt/newhelp"; 2]);

    assert_eq!(r.sys.installed_version().unwrap(), "");
    r.sys.set_uninstall_entry(&UninstallEntry { display_version: "1.2.3".into(), ..Default::default() }).unwrap();
    assert_eq!(r.sys.installed_version().unwrap(), "1.2.3");
    assert_eq!(mode(&r.path("opt/newhelp/version")), 0o644);
    r.sys.remove_uninstall_entry().unwrap();
    r.sys.remove_uninstall_entry().unwrap();
    assert_eq!(r.sys.installed_version().unwrap(), "");

    r.sys.remove_all(&install_dir(&r.sys)).unwrap();
    r.sys.remove_all(&install_dir(&r.sys)).unwrap();
    assert!(!r.path("opt/newhelp").exists() && r.path("opt").exists());
}

/// Root runs what is there: it must be nobody else's.
#[test]
fn program_folder_of_someone_else() {
    let refused = |r: &Rig| {
        fs::write(r.path("new"), "new").unwrap();
        assert!(r.sys.copy_file(&r.path("new"), &exe_path(&r.sys)).is_err());
        assert!(r.sys.set_uninstall_entry(&UninstallEntry::default()).is_err());
    };
    let set = |path: PathBuf, mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    let r = rig();
    make_dirs(&r.path("opt/newhelp")).unwrap();
    set(r.path("opt/newhelp"), 0o777);
    refused(&r);
    let r = rig();
    make_dirs(&r.path("opt")).unwrap();
    make_dirs(&r.path("elsewhere")).unwrap();
    symlink(r.path("elsewhere"), r.path("opt/newhelp")).unwrap();
    refused(&r);
    let r = rig();
    make_dirs(&r.path("opt")).unwrap();
    set(r.path("opt"), 0o777);
    refused(&r);
    let mut r = rig();
    r.sys.trusted = Arc::new(|_| false);
    refused(&r);
}

/// It goes on with the old file, and what is installed from is this program,
/// not what has its place by now.
#[test]
fn running_programs() {
    let r = rig();
    let exe = exe_path(&r.sys);
    r.sys.copy_file(Path::new("/bin/sleep"), &exe).unwrap();
    let mut sleeper = crate::linuxutil::retry_busy(|| Command::new(&exe).arg("60").spawn()).unwrap();
    let pid = sleeper.id();
    fs::write(r.path("new"), "new program").unwrap();
    r.sys.copy_file(&r.path("new"), &exe).unwrap();
    assert_eq!(fs::read(&exe).unwrap(), b"new program");
    r.sys.delete_at_reboot(&exe).unwrap();
    assert!(!exe.exists());
    assert!(r.sys.wait_process(pid, Duration::from_millis(100)).is_err());
    sleeper.kill().unwrap();
    r.sys.wait_process(pid, Duration::from_secs(10)).unwrap(); // also while nobody has looked after it
    sleeper.wait().unwrap();
    r.sys.wait_process(pid, Duration::ZERO).unwrap();
    assert!(r.sys.wait_process(0, Duration::ZERO).is_err());

    let me = std::env::current_exe().unwrap();
    r.sys.copy_file(&me, &exe).unwrap();
    assert!(fs::read(&exe).unwrap() == fs::read(&me).unwrap() && r.sys.same_file(&me, &exe).unwrap());
}

/// Checks `file` as the desktops' own tool does, where it is installed.
fn validate(file: &Path) {
    match Command::new("desktop-file-validate").arg(file).output() {
        Ok(out) => assert!(out.status.success() && out.stdout.is_empty(), "{out:?}"),
        Err(_) => eprintln!("skipped: no desktop-file-validate"),
    }
}

#[test]
fn menu_entries() {
    let r = rig();
    let menu = "usr/local/share/applications";
    let exe = Path::new("/opt/newhelp/bin/helper");
    let main = main_shortcut(&r.sys);
    let args = shortcut_args(Layout::Linux, "ws://10.0.0.5:8080", false).unwrap();
    r.sys.create_shortcut(&main, exe, &args, "NewHelp").unwrap();
    let text = r.read(&format!("{menu}/newhelp.desktop"));
    for line in [
        "Name=NewHelp",
        "Exec=/opt/newhelp/bin/helper --relay ws://10.0.0.5:8080 --no-lan",
        "Actions=uninstall;",
        "[Desktop Action uninstall]",
        "Exec=/opt/newhelp/bin/helper uninstall",
        "Name[de]=NewHelp deinstallieren",
        &format!("Icon={}", r.sys.icon().display()),
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\nin\n{text}");
    }
    validate(&main);
    let off = turn_off_shortcut(&r.sys, "de");
    assert_eq!(off, turn_off_shortcut(&r.sys, "en"));
    r.sys.create_shortcut(&off, exe, TURN_OFF_ARGS, "whatever the language").unwrap();
    let text = r.read(&format!("{menu}/newhelp-turn-off.desktop"));
    for line in [
        "Name=NewHelp – Turn off access",
        "Name[de]=NewHelp – Zugriff beenden",
        "Exec=/opt/newhelp/bin/helper agent --turn-off",
    ] {
        assert!(text.lines().any(|l| l == line), "{line}\nin\n{text}");
    }
    assert!(!text.contains("uninstall"));
    validate(&off);
    r.sys.create_shortcut(&main, exe, "", "NewHelp").unwrap();
    assert!(r.read(&format!("{menu}/newhelp.desktop")).contains("Exec=/opt/newhelp/bin/helper\n"));

    let icon = fs::read(r.sys.icon()).unwrap();
    assert_eq!(icon[16..24], [0, 0, 1, 0, 0, 0, 1, 0], "not 256 x 256");
    assert_eq!((mode(&main), mode(&r.sys.icon())), (0o644, 0o644));
    assert_eq!(r.log(), [format!("menu -q /{menu}"), format!("menu -q /{menu}"), format!("menu -q /{menu}")]);
    r.sys.remove_file(&main).unwrap();
    r.sys.remove_file(&main).unwrap();
    assert_eq!(r.log().len(), 1);
    r.sys.remove_uninstall_entry().unwrap();
    assert!(!r.sys.icon().exists());
    assert!(r.sys.create_shortcut(&main, Path::new("/x\ny"), "", "").is_err());
}

#[test]
fn pictures() {
    assert!(largest_picture(ICONS).is_some());
    for bad in [&b""[..], &ICONS[..5], &ICONS[..60], &ICONS[..ICONS.len() - 1], &[0; 200]] {
        assert_eq!(largest_picture(bad), None);
    }
}

#[test]
fn service_life() {
    let r = rig();
    let unit = "etc/systemd/system/newhelp.service";
    let wants = r.path("etc/systemd/system/multi-user.target.wants/newhelp.service");
    let second = Duration::from_secs(20);
    assert_eq!(r.sys.service().unwrap(), ServiceState::Missing);
    r.sys.stop_service(second).unwrap();
    r.sys.delete_service().unwrap();
    assert!(r.sys.start_service().unwrap_err().to_string().contains("not found"));

    r.sys.create_service(Path::new("/opt/newhelp/bin/helper")).unwrap();
    assert!(r.read(unit).contains("\nExecStart=\"/opt/newhelp/bin/helper\" service\n"));
    assert_eq!(mode(&r.path(unit)), 0o644);
    assert!(fs::symlink_metadata(&wants).is_ok());
    assert_eq!(r.sys.service().unwrap(), ServiceState::Stopped);
    r.log();
    r.sys.start_service().unwrap();
    assert_eq!(r.sys.service().unwrap(), ServiceState::Running);
    r.sys.stop_service(second).unwrap();
    assert_eq!(r.sys.service().unwrap(), ServiceState::Stopped);
    let log = r.log();
    assert_eq!(log[..2], ["start newhelp.service", "show --property=ActiveState newhelp.service"]);
    assert!(log.contains(&"stop --no-block newhelp.service".into()));

    // It deletes itself while it runs.
    r.sys.start_service().unwrap();
    r.sys.delete_service().unwrap();
    assert!(!r.path(unit).exists() && fs::symlink_metadata(&wants).is_err());
    assert_eq!(r.sys.service().unwrap(), ServiceState::Missing);
    // Set up again before it has ended: the old one goes first.
    r.log();
    r.sys.create_service(Path::new("/opt/newhelp/bin/helper")).unwrap();
    let log = r.log();
    assert_eq!(log[1], "stop --no-block newhelp.service");
    assert_eq!(log[log.len() - 2..], ["daemon-reload", "enable newhelp.service"]);

    fs::write(r.path("tools/stuck"), "").unwrap();
    r.sys.start_service().unwrap();
    assert!(r.sys.stop_service(Duration::from_millis(300)).unwrap_err().to_string().contains("did not stop"));
    fs::write(r.path("tools/state"), "failed").unwrap();
    assert_eq!(r.sys.service().unwrap(), ServiceState::Stopped);
    r.sys.delete_service().unwrap();
    // One that can't be enabled is not left behind.
    fs::write(r.path("tools/enable-fails"), "").unwrap();
    let e = r.sys.create_service(Path::new("/opt/newhelp/bin/helper")).unwrap_err();
    assert!(e.to_string().contains("no D-Bus") && !r.path(unit).exists(), "{e:#}");
}

#[test]
fn without_systemd() {
    let mut r = rig();
    r.sys.has_systemd = || false;
    assert!(!r.sys.has_services());
    assert_eq!(r.sys.service().unwrap(), ServiceState::Missing);
    let e = r.sys.create_service(Path::new("/opt/newhelp/bin/helper")).unwrap_err();
    assert_eq!(e.to_string(), i18n::t("en", "no_systemd"));
    r.sys.stop_service(Duration::ZERO).unwrap();
    r.sys.delete_service().unwrap();
    assert!(r.log().is_empty());
}
