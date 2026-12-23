//! Which files a script that only reads may open.
//!
//! Some files do something when they are opened or read: devices, much of
//! /proc and /sys, and pipes. Others hold secrets only root can read. A path
//! is text in which `*` stands for a part that is not known (a pattern, the
//! name of a file).

/// The class folders of /sys that hold plain facts.
const SYS_CLASSES: &[&str] = &[
    "backlight",
    "block",
    "bluetooth",
    "dmi",
    "drm",
    "hwmon",
    "ieee80211",
    "input",
    "leds",
    "net",
    "nvme",
    "power_supply",
    "powercap",
    "rfkill",
    "rtc",
    "scsi_disk",
    "scsi_host",
    "sound",
    "thermal",
    "tty",
    "watchdog",
];
/// The attributes of a device in /sys that are plain facts.
const DEVICE_FACTS: &[&str] = &[
    "bcdDevice",
    "busnum",
    "class",
    "current_link_speed",
    "current_link_width",
    "device",
    "devnum",
    "enable",
    "idProduct",
    "idVendor",
    "label",
    "manufacturer",
    "max_link_speed",
    "max_link_width",
    "modalias",
    "model",
    "name",
    "numa_node",
    "power_state",
    "product",
    "rev",
    "revision",
    "serial",
    "speed",
    "state",
    "subsystem_device",
    "subsystem_vendor",
    "type",
    "uevent",
    "vendor",
    "version",
];
/// The files right in /proc that are plain facts. Not kmsg, which hands every
/// message out only once, nor kcore, the memory.
const PROC_FILES: &[&str] = &[
    "buddyinfo",
    "cgroups",
    "cmdline",
    "consoles",
    "cpuinfo",
    "crypto",
    "devices",
    "diskstats",
    "dma",
    "fb",
    "filesystems",
    "interrupts",
    "iomem",
    "ioports",
    "loadavg",
    "locks",
    "mdstat",
    "meminfo",
    "misc",
    "modules",
    "mounts",
    "partitions",
    "schedstat",
    "slabinfo",
    "softirqs",
    "stat",
    "swaps",
    "uptime",
    "version",
    "version_signature",
    "vmstat",
    "zoneinfo",
];
/// The files of a process. Not environ, where passwords are, nor mem, fd and
/// what else leads elsewhere.
const PROCESS_FILES: &[&str] = &[
    "autogroup",
    "cgroup",
    "cmdline",
    "comm",
    "io",
    "limits",
    "loginuid",
    "maps",
    "mountinfo",
    "mounts",
    "mountstats",
    "oom_adj",
    "oom_score",
    "oom_score_adj",
    "sched",
    "schedstat",
    "sessionid",
    "smaps",
    "smaps_rollup",
    "stat",
    "statm",
    "status",
    "wchan",
];
/// What may be read in /run, where pipes are too.
const RUN_FILES: &[&str] = &[
    "NetworkManager/no-stub-resolv.conf",
    "NetworkManager/resolv.conf",
    "motd.dynamic",
    "os-release",
    "reboot-required",
    "reboot-required.pkgs",
    "resolvconf/resolv.conf",
    "systemd/netif/links/*",
    "systemd/netif/leases/*",
    "systemd/netif/state",
    "systemd/resolve/resolv.conf",
    "systemd/resolve/stub-resolv.conf",
    "utmp",
];
/// Files that hold secrets: password hashes, keys, stored passwords. `**`
/// stands for anything below; `~` for a home folder.
const SECRETS: &[&str] = &[
    "etc/shadow",
    "etc/shadow-",
    "etc/gshadow",
    "etc/gshadow-",
    "etc/security/opasswd",
    "etc/ssh/ssh_host_*_key",
    "etc/ssl/private/**",
    "etc/pki/tls/private/**",
    "etc/letsencrypt/**",
    "etc/NetworkManager/system-connections/**",
    "etc/netplan/**",
    "etc/wpa_supplicant/**",
    "etc/wireguard/**",
    "etc/openvpn/**",
    "etc/ipsec.secrets",
    "etc/ipsec.d/private/**",
    "etc/ppp/*-secrets",
    "etc/krb5.keytab",
    "etc/cryptsetup-keys.d/**",
    "etc/credstore/**",
    "etc/credstore.encrypted/**",
    "etc/polkit-1/localauthority/**",
    "var/lib/newhelp/**",
    "var/lib/iwd/**",
    "var/lib/samba/private/**",
    "var/lib/sss/**",
    "var/lib/bluetooth/**",
    "var/lib/systemd/credential.secret",
    "var/lib/AccountsService/**",
    "var/lib/docker/**",
    "var/spool/cron/**",
    "var/backups/**",
    "~/.ssh/**",
    "~/.gnupg/**",
    "~/.pki/**",
    "~/.password-store/**",
    "~/.aws/**",
    "~/.azure/**",
    "~/.kube/**",
    "~/.docker/**",
    "~/.netrc",
    "~/.pgpass",
    "~/.my.cnf",
    "~/.git-credentials",
    "~/.*_history",
    "~/.smbcredentials",
    "~/.local/share/keyrings/**",
    "~/.local/share/kwalletd/**",
    "~/.mozilla/**",
    "~/.thunderbird/**",
    "~/.config/google-chrome/**",
    "~/.config/chromium/**",
    "~/.config/BraveSoftware/**",
    "~/.config/microsoft-edge/**",
    "~/.config/vivaldi/**",
    "~/.config/opera/**",
    "~/.config/gcloud/**",
    "~/.config/rclone/**",
    "~/.config/gh/**",
    "~/.var/app/**",
    "~/snap/**",
    "~/.vnc/**",
    "~/.config/remmina/**",
    "~/.local/share/remmina/**",
];
/// What in ~/.ssh is no secret.
const SSH_PUBLIC: &[&str] = &["authorized_keys", "config", "known_hosts"];
/// Where only root (or a service) makes files, so that no user can have put a
/// link to elsewhere among those a pattern finds.
const PATTERN_ROOTS: &[&str] = &[
    "bin",
    "boot",
    "etc",
    "lib",
    "lib64",
    "opt",
    "proc",
    "root",
    "run",
    "sbin",
    "sys",
    "usr",
    "var/cache",
    "var/lib",
    "var/log",
];

/// The parts of `path`, seen from /, where every script starts. An error if
/// one is or may be "..", which may lead anywhere.
fn parts(path: &str) -> Result<Vec<&str>, String> {
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.iter().any(|p| p.contains('.') && *p != "." && p.chars().all(|c| c == '.' || c == '*')) {
        return Err(format!("reading {path:?} is not known to be read-only: write the path without \"..\""));
    }
    if parts.starts_with(&["var", "run"]) {
        parts.remove(0);
    }
    Ok(parts)
}

/// Whether some name fits both patterns.
fn overlap(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    // fits[j]: what is left of `a` from i and of `b` from j can be the same.
    let mut fits = vec![false; b.len() + 1];
    for i in (0..=a.len()).rev() {
        let below = fits.clone();
        for j in (0..=b.len()).rev() {
            fits[j] = match (a.get(i), b.get(j)) {
                (None, None) => true,
                (Some('*'), _) if below[j] => true,
                (_, Some('*')) if fits[j + 1] => true,
                (Some('*'), Some(_)) => fits[j + 1],
                (Some(_), Some('*')) => below[j],
                (Some(x), Some(y)) => x == y && below[j + 1],
                _ => false,
            };
        }
    }
    fits[0]
}

/// Whether `parts` can be (or, if `above`, be above) a file that `pattern`
/// names.
fn names(parts: &[&str], pattern: &[&str], above: bool) -> bool {
    match (parts.split_first(), pattern.split_first()) {
        (_, Some((&"**", _))) => above || !parts.is_empty(),
        (None, None) => true,
        (None, Some(_)) => above,
        (Some((p, parts)), Some((q, pattern))) => overlap(p, q) && names(parts, pattern, above),
        (Some(_), None) => false,
    }
}

/// Whether the file (or, if `above`, something below the folder) is a secret.
fn is_secret(parts: &[&str], above: bool) -> bool {
    let hit = |pattern: &str, home: &[&str]| {
        let rest = pattern.strip_prefix("~/").unwrap_or(pattern);
        names(parts, &home.iter().copied().chain(rest.split('/')).collect::<Vec<_>>(), above)
    };
    if let [.., ".ssh", name] = parts {
        if SSH_PUBLIC.contains(name) || name.ends_with(".pub") {
            return false;
        }
    }
    SECRETS.iter().any(|s| match s.starts_with('~') {
        true => hit(s, &["root"]) || hit(s, &["home", "*"]) || hit(s, &["var", "home", "*"]),
        false => hit(s, &[]),
    })
}

/// Whether a file in /proc only tells facts, by its parts after "proc".
fn in_proc(parts: &[&str]) -> bool {
    let process = |p: &str| p == "self" || p.chars().all(|c| c.is_ascii_digit() || c == '*');
    match parts {
        [file] => PROC_FILES.contains(file),
        ["net", ..] => matches!(parts[1..], [_] | ["bonding" | "dev_snmp6" | "stat" | "vlan", _]),
        ["sys", "fs", x, ..] if overlap(x, "binfmt_misc") => false,
        ["sys", x, _, ..] => !x.contains('*'),
        ["asound", ..] => true,
        ["bus", "input" | "pci", "devices"] | ["scsi", "scsi"] => true,
        ["pressure", _] => true,
        [p, "net", file] if process(p) => !file.contains('*'),
        [p, file] => process(p) && PROCESS_FILES.contains(file),
        _ => false,
    }
}

/// Whether a file in /sys only tells facts, by its parts after "sys".
fn in_sys(parts: &[&str]) -> bool {
    // An attribute of a class's device, or of the device behind it.
    let attribute = |rest: &[&str]| match rest.iter().position(|p| overlap(p, "device")) {
        Some(i) if i + 1 < rest.len() => {
            rest.len() == i + 2 && rest[i] == "device" && DEVICE_FACTS.contains(&rest[i + 1])
        }
        _ => rest.len() <= 3 && !rest.iter().any(|p| overlap(p, "subsystem") || overlap(p, "driver")),
    };
    match parts {
        ["class", class, _, rest @ ..] if !rest.is_empty() => SYS_CLASSES.contains(class) && attribute(rest),
        ["block", _, rest @ ..] if !rest.is_empty() => attribute(rest),
        ["bus", "pci" | "usb", "devices", _, file] => DEVICE_FACTS.contains(file),
        ["devices", "system", "cpu" | "memory" | "node", _, ..] => true,
        ["devices", "virtual", "dmi", "id", _] => true,
        ["module", _, "version" | "refcnt" | "initstate" | "srcversion"] | ["module", _, "parameters", _] => true,
        ["fs", "cgroup", _, ..] | ["kernel", "mm", _, _, ..] => true,
        ["firmware", "efi", "fw_platform_size"] => true,
        ["power", "disk" | "mem_sleep" | "state"] => true,
        _ => false,
    }
}

/// Whether the file at `parts` of the root folder does nothing but give its
/// content, and that is no secret.
fn check_file(path: &str, parts: &[&str]) -> Result<(), String> {
    let no = |why: &str| Err(format!("reading {path} is not known to be read-only{why}"));
    match parts {
        [] => return Ok(()), // the root folder: no program reads a folder
        ["dev", "null" | "stdin"] => return Ok(()),
        ["proc", rest @ ..] if in_proc(rest) => return Ok(()),
        ["sys", rest @ ..] if in_sys(rest) => return Ok(()),
        ["run", rest @ ..] if RUN_FILES.iter().any(|f| f.split('/').eq(rest.iter().copied()) || run_file(f, rest)) => {
            return Ok(())
        }
        ["dev" | "proc" | "sys" | "run", ..] => return no(""),
        // Folders where a name can be another computer's.
        ["net" | "afs" | "inet" | "inet4" | "inet6", ..] => return no(": it may be on another computer"),
        [first, ..] if first.contains('*') => return no(": it may be a device"),
        _ => {}
    }
    if is_secret(parts, false) {
        return Err(format!("{path} holds secrets, so reading it needs approval"));
    }
    let root = |r: &&str| r.split('/').zip(parts).all(|(r, p)| r == *p) && r.split('/').count() < parts.len();
    if parts.iter().any(|p| p.contains('*')) && !PATTERN_ROOTS.iter().any(root) {
        return no(": what the pattern finds there may be links; name the files");
    }
    Ok(())
}

/// Whether `rest` is the file `pattern` of [`RUN_FILES`], whose last part may
/// be anything.
fn run_file(pattern: &str, rest: &[&str]) -> bool {
    let pattern: Vec<&str> = pattern.split('/').collect();
    pattern.len() == rest.len() && pattern.iter().zip(rest).all(|(q, p)| q == p || *q == "*")
}

/// Why opening and reading the file at `path` may be more than reading, if so.
pub fn check_read(path: &str) -> Result<(), String> {
    let parts = parts(path)?;
    check_file(path, &parts)?;
    if matches!(parts[..], ["proc" | "sys" | "dev", ..]) || path.contains('*') {
        return Ok(()); // links there are the system's own
    }
    check_disk(path, &parts)
}

/// Follows links, which the user may have made: where they lead must be fine
/// too. (A link can change until the script runs; this is no more than care.)
#[cfg(unix)]
fn check_disk(path: &str, parts: &[&str]) -> Result<(), String> {
    use std::os::unix::fs::FileTypeExt;
    let at = format!("/{}", parts.join("/"));
    let Ok(real) = std::fs::canonicalize(&at) else { return Ok(()) }; // nothing there, or not yet
    let real = real.to_string_lossy();
    if real != at {
        check_file(&format!("{path} ({real})"), &self::parts(&real)?)?;
    }
    if real == "/dev/null" {
        return Ok(());
    }
    match std::fs::metadata(&at) {
        Ok(m) if m.file_type().is_fifo() || m.file_type().is_socket() => {
            Err(format!("{path} is no file but a connection to a program"))
        }
        Ok(m) if m.file_type().is_char_device() || m.file_type().is_block_device() => {
            Err(format!("{path} is a device, not a file"))
        }
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn check_disk(_: &str, _: &[&str]) -> Result<(), String> {
    Ok(())
}

/// Why reading every file below the folder at `path` may be more than
/// reading, if so.
pub fn check_read_all(path: &str) -> Result<(), String> {
    check_read(path)?;
    let parts = parts(path)?;
    if parts.is_empty() || matches!(parts[0], "dev" | "proc" | "sys" | "run") {
        return Err(format!("reading everything in {path} is not known to be read-only"));
    }
    if is_secret(&parts, true) {
        return Err(format!("there are secrets in {path}, so reading everything in it needs approval"));
    }
    Ok(())
}

/// Whether the file at the real path `path` holds secrets.
#[cfg(not(windows))]
pub fn is_secret_file(path: &str) -> bool {
    parts(path).is_ok_and(|parts| is_secret(&parts, false))
}

/// Whether the file at the real path `path` in /proc, /sys or the like may be
/// read: it only tells facts.
#[cfg(any(not(windows), test))]
pub fn only_facts(path: &str) -> bool {
    parts(path).is_ok_and(|parts| match &parts[..] {
        ["proc", rest @ ..] => in_proc(rest),
        // Links in /sys/class and /sys/block lead to the devices' folders.
        ["sys", "devices", .., "device", file] => DEVICE_FACTS.contains(file),
        ["sys", "devices", rest @ ..] => {
            in_sys(&parts[1..])
                || rest.iter().rposition(|p| SYS_CLASSES.contains(p)).is_some_and(|i| {
                    let below = &rest[i..];
                    below.len() >= 3 && in_sys(&[&["class"], below].concat())
                })
        }
        ["sys", rest @ ..] => in_sys(rest),
        _ => false,
    })
}

/// Why looking at `path` (its name, size, owner …) may reach another computer.
pub fn check_look(path: &str) -> Result<(), String> {
    match path.split('/').find(|p| !p.is_empty()) {
        Some("net" | "afs") if path.starts_with('/') => {
            Err(format!("looking at {path} is not known to be read-only: it may be on another computer"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_names() {
        for (a, b, want) in [
            ("shadow", "shadow", true),
            ("sh*", "shadow", true),
            ("*dow", "shadow", true),
            ("*x*", "shadow", false),
            ("s*w", "*ado*", true),
            ("ssh_host_rsa_key", "ssh_host_*_key", true),
            ("ssh_host_rsa_key.pub", "ssh_host_*_key", false),
            ("*.pub", "ssh_host_*_key", false),
            ("*", "", true),
            ("", "a", false),
            ("**", "ab", true),
        ] {
            assert_eq!((overlap(a, b), overlap(b, a)), (want, want), "{a} {b}");
        }
    }

    #[test]
    fn facts() {
        for ok in [
            "/proc/cpuinfo",
            "/proc/1/status",
            "/proc/sys/vm/swappiness",
            "/sys/class/net/lo/operstate",
            "/sys/devices/pci0000:00/0000:00:03.0/net/eth0/operstate",
            "/sys/devices/virtual/net/lo/statistics/rx_bytes",
            "/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor",
            "/sys/devices/LNXSYSTM:00/PNP0C0A:00/power_supply/BAT0/capacity",
        ] {
            assert!(only_facts(ok), "{ok}");
        }
        for bad in [
            "/proc/kmsg",
            "/proc/kcore",
            "/proc/1/environ",
            "/proc/1/mem",
            "/proc/1/fd/3",
            "/proc/sysrq-trigger",
            "/proc/1/root/etc/shadow",
            "/sys/kernel/debug/x",
            "/sys/kernel/tracing/trace_pipe",
            "/sys/devices/pci0000:00/0000:00:03.0/rom",
            "/sys/devices/pci0000:00/0000:00:03.0/resource0",
            "/etc/passwd",
        ] {
            assert!(!only_facts(bad), "{bad}");
        }
    }
}
