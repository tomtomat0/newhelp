use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use nh_core::i18n;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::process::{pidfd_open, Pid, PidfdFlags};
use sha2::{Digest, Sha256};

use super::*;
use crate::device::{linux::open_trusted_dir, trusted_owners, Trusted};
use crate::linuxutil::{make_dirs, sync_dir, systemd_runs, write_file, Tools};

const UNIT: &str = "newhelp.service";
/// How long one call of systemctl may take, starting the service included.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a tool that brings the desktop up to date may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);

/// Has the picture of the menu entries, a PNG of 256 × 256.
const ICONS: &[u8] = include_bytes!("../../../winui/assets/newhelp.ico");

/// The real [`System`]. Everything but the paths, `same_file`, `file_size`,
/// `installed_version`, `has_services`, `service` and `wait_process` needs root.
pub fn linux() -> Arc<dyn System> {
    Arc::new(LinuxSystem {
        root: "/".into(),
        tools: Tools::new(),
        trusted: trusted_owners(),
        has_systemd: systemd_runs,
    })
}

/// Tests use a folder, tools and an owner of their own.
struct LinuxSystem {
    /// What all paths are in.
    root: PathBuf,
    tools: Tools,
    /// Who must own the program folder.
    trusted: Trusted,
    has_systemd: fn() -> bool,
}

/// Opens the program at `path`. If it is this one, it is what runs, not what
/// may have taken its place since: a one-time helper is in a folder of the
/// user, but is installed for root to run.
fn open_program(path: &Path) -> io::Result<File> {
    if std::env::current_exe().is_ok_and(|exe| exe == path) {
        return File::open("/proc/self/exe");
    }
    File::open(path)
}

fn file_hash(path: &Path) -> io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    io::copy(&mut open_program(path)?, &mut h)?;
    Ok(h.finalize().into())
}

/// `r`, but nothing there is fine.
fn missing_ok(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

impl System for LinuxSystem {
    fn program_dir(&self) -> PathBuf {
        self.root.join("opt/newhelp/bin")
    }

    fn start_menu_dir(&self) -> PathBuf {
        self.root.join("usr/local/share/applications")
    }

    fn same_file(&self, a: &Path, b: &Path) -> Result<bool> {
        let ha = file_hash(a).with_context(|| a.display().to_string())?;
        match file_hash(b) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            hb => Ok(ha == hb?),
        }
    }

    /// The new file has the mode 0755 and the owner of this process. A program
    /// that runs from `dst` goes on with the old file.
    fn copy_file(&self, src: &Path, dst: &Path) -> Result<()> {
        // First, so that nothing is made if there is nothing to copy.
        let mut from = open_program(src).with_context(|| src.display().to_string())?;
        self.make_program_dirs()?;
        write_file(dst, &mut from, 0o755)?;
        // With SELinux the service may only run what is labelled as a program.
        self.tool("restorecon", &[Path::new("-R"), &install_dir(self)]);
        Ok(())
    }

    fn file_size(&self, path: &Path) -> Result<u64> {
        Ok(fs::metadata(path).with_context(|| path.display().to_string())?.len())
    }

    fn remove_all(&self, path: &Path) -> Result<()> {
        let is_dir = match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            m => m?.is_dir(),
        };
        // A link is removed as itself.
        Ok(missing_ok(if is_dir { fs::remove_dir_all(path) } else { fs::remove_file(path) })?)
    }

    fn remove_file(&self, path: &Path) -> Result<()> {
        match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            r => r?,
        }
        if path.parent() == Some(&self.start_menu_dir()) {
            self.update_menu();
        }
        Ok(())
    }

    /// The program's own entry gets the "Uninstall" action and the picture both
    /// use.
    fn create_shortcut(&self, lnk: &Path, target: &Path, args: &str, desc: &str) -> Result<()> {
        let icon = self.icon();
        let picture = largest_picture(ICONS).ok_or_else(|| anyhow!("no picture for the menu entry"))?;
        for (path, mut content) in [(&*icon, picture), (lnk, desktop_entry(lnk, target, args, desc, &icon)?.as_bytes())]
        {
            path.parent().map_or(Ok(()), make_dirs)?;
            write_file(path, &mut content, 0o644)?;
        }
        self.update_menu();
        Ok(())
    }

    fn set_uninstall_entry(&self, e: &UninstallEntry) -> Result<()> {
        self.make_program_dirs()?;
        write_file(&self.version_file(), &mut format!("{}\n", e.display_version).as_bytes(), 0o644)
    }

    fn installed_version(&self) -> Result<String> {
        match fs::read_to_string(self.version_file()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            v => Ok(v.with_context(|| self.version_file().display().to_string())?.trim().into()),
        }
    }

    fn remove_uninstall_entry(&self) -> Result<()> {
        missing_ok(fs::remove_file(self.version_file()))?;
        Ok(missing_ok(fs::remove_file(self.icon()))?)
    }

    fn has_services(&self) -> bool {
        (self.has_systemd)() && self.tools.find("systemctl").is_some()
    }

    /// [`ServiceState::Missing`] is also a service that was deleted while it
    /// ran and is ending.
    fn service(&self) -> Result<ServiceState> {
        if !fs::exists(self.unit_file())? || !self.has_services() {
            return Ok(ServiceState::Missing);
        }
        Ok(if self.active()? { ServiceState::Running } else { ServiceState::Stopped })
    }

    fn create_service(&self, exe: &Path) -> Result<()> {
        if !self.has_services() {
            bail!("{}", i18n::t("en", "no_systemd"));
        }
        // One that was turned off just now may still be ending; the start
        // would then do nothing.
        self.stop_service(STOP_TIMEOUT)?;
        write_file(&self.unit_file(), &mut unit(exe)?.as_bytes(), 0o644)?;
        self.systemctl(&["daemon-reload"]).and_then(|()| self.systemctl(&["enable", UNIT])).inspect_err(|_| {
            let _ = self.delete_service();
        })
    }

    fn start_service(&self) -> Result<()> {
        self.systemctl(&["start", UNIT])
    }

    fn stop_service(&self, timeout: Duration) -> Result<()> {
        if !self.has_services() || !self.active()? {
            return Ok(());
        }
        self.systemctl(&["stop", "--no-block", UNIT])?;
        let deadline = Instant::now() + timeout;
        while self.active()? {
            if Instant::now() > deadline {
                bail!("service {UNIT} did not stop within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    /// systemd lets a service without its unit file run until it ends, and
    /// starts it no more.
    fn delete_service(&self) -> Result<()> {
        let unit = self.unit_file();
        if !fs::exists(&unit)? {
            return Ok(());
        }
        // The link that this removes is removed below in any case.
        let _ = self.systemctl(&["disable", UNIT]);
        missing_ok(fs::remove_file(unit.with_file_name("multi-user.target.wants").join(UNIT)))?;
        missing_ok(fs::remove_file(&unit))?;
        unit.parent().into_iter().for_each(sync_dir);
        if self.has_services() {
            self.systemctl(&["daemon-reload"])?;
            // Else a failed one is still listed.
            let _ = self.systemctl(&["reset-failed", UNIT]);
        }
        Ok(())
    }

    fn wait_process(&self, pid: u32, timeout: Duration) -> Result<()> {
        let raw = i32::try_from(pid).ok().and_then(Pid::from_raw).ok_or_else(|| anyhow!("no process ID: {pid}"))?;
        let process = match pidfd_open(raw, PidfdFlags::empty()) {
            Err(Errno::SRCH) => return Ok(()), // no such process: it has ended
            p => p.map_err(io::Error::from).with_context(|| format!("process {pid}"))?,
        };
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let left = Timespec::try_from(left).ok();
            match poll(&mut [PollFd::new(&process, PollFlags::IN)], left.as_ref()) {
                Ok(0) => bail!("process {pid} still runs after {timeout:?}"),
                Ok(_) => return Ok(()),
                Err(Errno::INTR) => {}
                Err(e) => return Err(io::Error::from(e).into()),
            }
        }
    }

    fn delete_at_reboot(&self, path: &Path) -> Result<()> {
        self.remove_file(path)
    }

    fn firewall_allow(&self, rule: &str, exe: &Path) -> Result<()> {
        firewall::allow(rule, exe)
    }

    fn firewall_remove(&self, rule: &str) -> Result<()> {
        firewall::remove(rule)
    }

    fn firewall_clean(&self) -> Result<()> {
        firewall::remove_leftovers()
    }
}

impl LinuxSystem {
    fn version_file(&self) -> PathBuf {
        install_dir(self).join("version")
    }

    fn icon(&self) -> PathBuf {
        self.root.join("usr/local/share/icons/hicolor/256x256/apps/newhelp.png")
    }

    fn unit_file(&self) -> PathBuf {
        self.root.join("etc/systemd/system").join(UNIT)
    }

    /// Makes the folders of the program, or checks those that are there: root
    /// runs what is in them, so nobody else may be able to change it.
    fn make_program_dirs(&self) -> Result<()> {
        let (all, bin) = (install_dir(self), self.program_dir());
        if let Some(opt) = all.parent() {
            make_dirs(opt)?;
            // Whoever may rename the folder in it can put another in its place.
            let m = fs::metadata(opt)?;
            if !(self.trusted)(&m.uid().to_string()) || m.mode() & 0o1002 == 0o002 {
                bail!("{} can be changed by other users", opt.display());
            }
        }
        for dir in [all, bin] {
            open_trusted_dir(&dir, true, &*self.trusted)?;
        }
        Ok(())
    }

    /// Runs a tool that this PC may have and that is not needed.
    fn tool(&self, name: &str, args: &[&Path]) {
        if self.tools.find(name).is_some() {
            let _ = self.tools.run(name, args, TOOL_TIMEOUT);
        }
    }

    /// Tells the desktops that the menu entries have changed.
    fn update_menu(&self) {
        self.tool("update-desktop-database", &[Path::new("-q"), &self.start_menu_dir()]);
    }

    fn systemctl(&self, args: &[&str]) -> Result<()> {
        self.tools.run_ok("systemctl", args, SYSTEMCTL_TIMEOUT).map(drop)
    }

    /// Whether the service runs, or is starting, stopping or waiting to be
    /// started again.
    fn active(&self) -> Result<bool> {
        let state = self.tools.run_ok("systemctl", &["show", "--property=ActiveState", UNIT], SYSTEMCTL_TIMEOUT)?;
        match state.trim().strip_prefix("ActiveState=") {
            Some("inactive" | "failed") => Ok(false),
            Some(state) if !state.is_empty() => Ok(true),
            _ => bail!("systemctl does not say whether {UNIT} runs"),
        }
    }
}

/// The largest picture in an .ico file, if it is a PNG.
fn largest_picture(ico: &[u8]) -> Option<&[u8]> {
    let number = |at: usize, len: usize| {
        let b = ico.get(at..at + len)?;
        Some(b.iter().rev().fold(0usize, |n, b| n << 8 | usize::from(*b)))
    };
    // A 16-byte entry begins with the width, 0 for 256, and ends with the
    // picture's size and place.
    let entries = (0..number(4, 2)?).map(|i| 6 + 16 * i);
    let largest = entries.max_by_key(|e| number(*e, 1).map(|width| if width == 0 { 256 } else { width }))?;
    let (size, place) = (number(largest + 8, 4)?, number(largest + 12, 4)?);
    ico.get(place..place.checked_add(size)?).filter(|p| p.starts_with(b"\x89PNG\r\n\x1a\n"))
}

/// The content of the menu entry `lnk`: the program's own, or the one that
/// turns permanent access off. `args` is quoted already.
fn desktop_entry(lnk: &Path, target: &Path, args: &str, desc: &str, icon: &Path) -> Result<String> {
    let text = |p: &Path| {
        let p = p.to_str().filter(|p| !p.contains(|c: char| c.is_control()));
        p.map(String::from).ok_or_else(|| anyhow!("{lnk:?} can't name {target:?}"))
    };
    let (exe, icon) = (desktop_quote(&text(target)?), text(icon)?.replace('\\', r"\\"));
    let args = if args.is_empty() { String::new() } else { format!(" {args}") };
    let entry = |name: &str, more: &str| {
        format!(
            "[Desktop Entry]\nVersion=1.0\nType=Application\n{name}\nIcon={icon}\nExec={exe}{args}\nTerminal=false\n\
             StartupNotify=false\nCategories=Network;RemoteAccess;\n{more}"
        )
    };
    if lnk.file_name().is_some_and(|name| name == TURN_OFF_DESKTOP_NAME) {
        let [en, de] = ["en", "de"].map(|lang| i18n::t(lang, "turn_off_shortcut"));
        return Ok(entry(&format!("Name={en}\nName[de]={de}"), ""));
    }
    Ok(entry(
        &format!(
            "Name={desc}\nGenericName=Remote Support\nGenericName[de]=Fernhilfe\n\
             Comment=Let someone you trust help you on this PC\n\
             Comment[de]=Lassen Sie sich auf diesem PC von jemandem helfen, dem Sie vertrauen"
        ),
        &format!(
            "Keywords=help;support;remote;\nKeywords[de]=Hilfe;Helfer;Support;Fernwartung;\nActions=uninstall;\n\n\
             [Desktop Action uninstall]\nName=Uninstall NewHelp\nName[de]=NewHelp deinstallieren\nIcon={icon}\n\
             Exec={exe} uninstall\n"
        ),
    ))
}

/// The unit of the service.
///
/// It is not shut in, on purpose: the supporter's scripts run in it and do
/// whatever an administrator has to (install packages, change files anywhere,
/// load modules, run programs as other users), and every such setting is
/// handed down to them. What is set only makes it dependable:
///
/// - a stop asks the service alone, which tells the supporter and ends its
///   scripts; what is left after that is killed;
/// - a script that uses up the memory does not take the service with it;
/// - `/run/newhelp`, for the sockets of the parts in the users' sessions, is
///   made by systemd and only root can write to it;
/// - the key in the service's memory gets into no core dump.
fn unit(exe: &Path) -> Result<String> {
    let exe = exe.to_str().filter(|e| !e.contains(|c: char| c.is_control()));
    let exe = exe.ok_or_else(|| anyhow!("the service can't run {exe:?}"))?;
    let exe = exe.replace('\\', r"\\").replace('"', "\\\"").replace('%', "%%");
    Ok(format!(
        "# Made by NewHelp, which removes it when permanent access is turned off.
[Unit]
Description=NewHelp: permanent access for your supporter / Dauerhafter Zugang für Ihren Helfer
After=network.target dbus.service systemd-logind.service firewalld.service ufw.service
StartLimitIntervalSec=0

[Service]
Type=exec
ExecStart=\"{exe}\" service
User=root
Restart=on-failure
RestartSec=10
KillMode=mixed
TimeoutStopSec=25
OOMPolicy=continue
LimitCORE=0:infinity
RuntimeDirectory=newhelp
RuntimeDirectoryMode=0755
SyslogIdentifier=newhelp

[Install]
WantedBy=multi-user.target
"
    ))
}

#[cfg(test)]
#[path = "linux_system_tests.rs"]
mod tests;
