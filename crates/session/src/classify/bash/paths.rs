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
/// Files that hold secrets: password hashes, keys, stored passwords, what was
/// in memory. `**` stands for anything below; `~` for a home folder; a `*` at
/// the end is for copies (see [`fits`]).
const SECRETS: &[&str] = &[
    // Accounts.
    "etc/shadow*",
    "etc/gshadow*",
    "etc/security/opasswd*",
    "etc/krb5.keytab*",
    "etc/ldap.secret",
    "etc/libnss-ldap.secret",
    "etc/pam_ldap.secret",
    "etc/sssd/**",
    "var/cache/debconf/passwords.dat*",
    "var/kerberos/**",
    "var/lib/AccountsService/**",
    "var/lib/fprint/**",
    "var/lib/krb5kdc/**",
    "var/lib/ldap/**",
    "var/lib/samba/private/**",
    "var/lib/sss/**",
    "tmp/krb5cc*",
    // The answers given to an installer.
    "root/*ks.cfg",
    "var/lib/cloud/**",
    "var/log/anaconda/*ks.cfg*",
    "var/log/installer/*user-data*",
    // Keys.
    "boot/efi/EFI/*/user.cfg",
    "boot/grub/user.cfg",
    "boot/grub2/user.cfg",
    "crypto_keyfile.bin",
    "etc/credstore/**",
    "etc/credstore.encrypted/**",
    "etc/cryptsetup-keys.d/**",
    "etc/cups/ssl/**",
    "etc/keys/**",
    "etc/letsencrypt/**",
    "etc/luks/**",
    "etc/luks-keys/**",
    "etc/munge/**",
    "etc/pki/tls/private/**",
    "etc/ssh/ssh_host_*_key",
    "etc/ssl/private/**",
    "var/lib/acme/**",
    "var/lib/private/**",
    "var/lib/systemd/credential.secret",
    "var/lib/tor/**",
    "var/lib/ubuntu-advantage/private/**",
    // Networks.
    "etc/NetworkManager/system-connections/**",
    "etc/hostapd/**",
    "etc/ipsec.d/private/**",
    "etc/ipsec.secrets*",
    "etc/iwd/**",
    "etc/netctl/**",
    "etc/netplan/**",
    "etc/openvpn/**",
    "etc/ppp/*-secrets*",
    "etc/swanctl/**",
    "etc/sysconfig/network-scripts/keys-*",
    "etc/vpnc/**",
    "etc/wireguard/**",
    "etc/wpa_supplicant/**",
    "usr/lib/NetworkManager/system-connections/**",
    "var/lib/NetworkManager/secret_key",
    "var/lib/bluetooth/**",
    "var/lib/connman/**",
    "var/lib/iwd/**",
    // Passwords of services and for them.
    "etc/apt/auth.conf",
    "etc/apt/auth.conf.d/**",
    "etc/ceph/**",
    "etc/cups/printers.conf*",
    "etc/davfs2/secrets",
    "etc/exim4/passwd.client",
    "etc/freeradius/**",
    "etc/kubernetes/**",
    "etc/mail/authinfo*",
    "etc/msmtprc",
    "etc/mysql/debian.cnf",
    "etc/nslcd.conf",
    "etc/polkit-1/localauthority/**",
    "etc/postfix/sasl/**",
    "etc/postfix/sasl_passwd*",
    "etc/raddb/**",
    "etc/rancher/**",
    "etc/rsyncd.secrets",
    "etc/samba/credentials*",
    "etc/samba/smbpasswd",
    "etc/ssmtp/**",
    "var/lib/containerd/**",
    "var/lib/containers/**",
    "var/lib/docker/**",
    "var/lib/gdm/**",
    "var/lib/gdm3/**",
    "var/lib/kubelet/**",
    "var/lib/libvirt/**",
    "var/lib/machines/**",
    "var/lib/mysql/**",
    "var/lib/newhelp/**",
    "var/lib/pgsql/**",
    "var/lib/postgresql/**",
    "var/lib/rancher/**",
    "var/lib/snapd/state.json*",
    // What was in memory, mail, what was printed, old versions of all this.
    "core",
    "core.*",
    "swap.img",
    "swap/**",
    "swapfile",
    "var/backups/**",
    "var/crash/**",
    "var/lib/apport/**",
    "var/lib/swap*",
    "var/lib/systemd/coredump/**",
    "var/mail/**",
    "var/spool/**",
    "var/swap*",
    ".snapshots/**",
    "home/.snapshots/**",
    "timeshift/**",
    "var/.snapshots/**",
    // Of the people.
    "~/.*_history",
    "~/.ICEauthority*",
    "~/.Xauthority*",
    "~/.aws/**",
    "~/.azure/**",
    "~/.boto",
    "~/.cargo/credentials*",
    "~/.claude.json*",
    "~/.claude/**",
    "~/.codex/**",
    "~/.composer/auth.json",
    "~/.config/1Password/**",
    "~/.config/Bitwarden/**",
    "~/.config/BraveSoftware/**",
    "~/.config/Code/**",
    "~/.config/Element/**",
    "~/.config/Signal/**",
    "~/.config/Slack/**",
    "~/.config/chromium/**",
    "~/.config/composer/auth.json",
    "~/.config/discord/**",
    "~/.config/evolution/**",
    "~/.config/filezilla/**",
    "~/.config/gcloud/**",
    "~/.config/gh/**",
    "~/.config/glab-cli/**",
    "~/.config/goa-1.0/**",
    "~/.config/google-chrome*/**",
    "~/.config/hub",
    "~/.config/microsoft-edge*/**",
    "~/.config/msmtp/**",
    "~/.config/newhelp/**",
    "~/.config/op/**",
    "~/.config/opera*/**",
    "~/.config/rclone/**",
    "~/.config/remmina/**",
    "~/.config/sops/**",
    "~/.config/vivaldi*/**",
    "~/.docker/**",
    "~/.electrum/**",
    "~/.fetchmailrc",
    "~/.filezilla/**",
    "~/.gem/credentials",
    "~/.git-credentials",
    "~/.gnupg/**",
    "~/.histfile",
    "~/.kube/**",
    "~/.librewolf/**",
    "~/.local/share/TelegramDesktop/**",
    "~/.local/share/evolution/**",
    "~/.local/share/fish/**",
    "~/.local/share/keyrings/**",
    "~/.local/share/kwalletd/**",
    "~/.local/share/remmina/**",
    "~/.m2/settings*.xml",
    "~/.mbsyncrc",
    "~/.mozilla/**",
    "~/.msmtprc",
    "~/.my.cnf",
    "~/.netrc",
    "~/.npmrc",
    "~/.offlineimaprc",
    "~/.password-store/**",
    "~/.pgpass",
    "~/.pki/**",
    "~/.purple/**",
    "~/.pypirc",
    "~/.s3cfg",
    "~/.smbcredentials*",
    "~/.snapshots/**",
    "~/.ssh/**",
    "~/.terraform.d/**",
    "~/.terraformrc",
    "~/.thunderbird/**",
    "~/.var/app/**",
    "~/.vault-token",
    "~/.viminfo",
    "~/.vnc/**",
    "~/snap/**",
];
/// Files only root can read that hold no secret and tell much. What other
/// such files hold is not known; see [`only_for_root`].
#[cfg(unix)]
const ROOTS_FACTS: &[&str] = &[
    "boot/efi/EFI/*/grub.cfg",
    "boot/grub/grub.cfg",
    "boot/grub2/grub.cfg",
    "etc/cups/cupsd.conf",
    "etc/firewalld/**",
    "etc/iptables/*",
    "etc/ssh/sshd_config",
    "etc/ssh/sshd_config.d/*",
    "etc/sudoers",
    "etc/sudoers.d/*",
    "etc/ufw/*",
];
/// Where files are not for everybody without being secrets: people's own
/// folders and disks, and logs.
#[cfg(unix)]
const PRIVATE_FOLDERS: &[&str] =
    &["home", "media", "mnt", "root", "run/media", "tmp", "var/home", "var/log", "var/tmp"];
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

/// Whether the name (or pattern) `p` can be one that `secret` stands for. If
/// both have a `*`, the one at the secret's end is left out: `*-release` could
/// be `shadow-release`, but there is none, and the files that a pattern finds
/// are looked at one by one.
fn fits(p: &str, secret: &str) -> bool {
    match secret.strip_suffix('*') {
        Some(name) if !name.is_empty() && p.contains('*') => overlap(p, name),
        _ => overlap(p, secret),
    }
}

/// Whether `parts` can be (or, if `above`, be above) a file that `pattern`
/// names.
fn names(parts: &[&str], pattern: &[&str], above: bool) -> bool {
    match (parts.split_first(), pattern.split_first()) {
        (_, Some((&"**", _))) => above || !parts.is_empty(),
        (None, None) => true,
        (None, Some(_)) => above,
        (Some((p, parts)), Some((q, pattern))) => fits(p, q) && names(parts, pattern, above),
        (Some(_), None) => false,
    }
}

/// Whether the file (or, if `above`, something below the folder) is a secret,
/// also if it is one in a copy of the system or of a home folder.
fn is_secret(parts: &[&str], above: bool) -> bool {
    let root = |p: &&str| matches!(*p, "etc" | "home" | "root" | "var");
    is_secret_at(parts, above) || (1..parts.len()).any(|i| root(&parts[i]) && is_secret_at(&parts[i..], above))
}

fn is_secret_at(parts: &[&str], above: bool) -> bool {
    let hit = |pattern: &str, home: &[&str]| {
        let rest = pattern.strip_prefix("~/").unwrap_or(pattern);
        names(parts, &home.iter().copied().chain(rest.split('/')).collect::<Vec<_>>(), above)
    };
    if let [.., ".ssh", name] = parts {
        if SSH_PUBLIC.contains(name) || name.ends_with(".pub") {
            return false;
        }
    }
    // Reading everything in these is useful, and few PCs have a secret there:
    // that is found on the disk.
    let rare = |s: &&&str| s.starts_with("var/log/") || s.starts_with("etc/apt/");
    let secrets = SECRETS.iter().filter(|s| !(above && rare(s)));
    secrets.into_iter().any(|s| match s.starts_with('~') {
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
    if parts.iter().any(|p| p.contains('*')) && !below_pattern_root(parts) {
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
    if matches!(parts[..], ["proc" | "sys" | "dev", ..]) {
        return Ok(()); // links there are the system's own
    }
    // What is there now. (A link can change until the script runs; this is no
    // more than care.)
    disk::found(path, &parts)?.iter().try_for_each(|file| disk::check(path, file))
}

/// Why reading every file below the folder at `path` may be more than
/// reading, if so. Links below it are not followed.
pub fn check_read_all(path: &str) -> Result<(), String> {
    check_read(path)?;
    let parts = parts(path)?;
    check_folder(path, &parts)?;
    disk::found(path, &parts)?.iter().try_for_each(|folder| {
        let real = disk::real(path, folder)?;
        let real: Vec<&str> = real.iter().map(|p| &**p).collect();
        check_folder(path, &real)?;
        disk::check_below(path, &real)
    })
}

/// Whether nothing below the folder at `parts` can be a device or a secret.
fn check_folder(path: &str, parts: &[&str]) -> Result<(), String> {
    if parts.is_empty() || matches!(parts[0], "dev" | "proc" | "sys" | "run") {
        return Err(format!("reading everything in {path} is not known to be read-only"));
    }
    if is_secret(parts, true) {
        return Err(format!("there are secrets in {path}, so reading everything in it needs approval"));
    }
    Ok(())
}

/// Why reading the file at `path`, or files in the folder there, may be more
/// than reading, if so. Unlike for [`check_read_all`] links in the folder are
/// followed, so no user may be able to make one there.
pub fn check_compared(path: &str) -> Result<(), String> {
    check_read(path)?;
    let parts = parts(path)?;
    for folder in disk::found(path, &parts)? {
        let real = disk::real(path, &folder)?;
        if disk::is_folder(&real) {
            check_read_all(path)?;
            let real: Vec<&str> = real.iter().map(|p| &**p).collect();
            if !below_pattern_root(&real) {
                return Err(format!("what is in the folder {path} may be links; name the files"));
            }
        }
    }
    Ok(())
}

/// Whether only root makes files in the folder of the file at `parts`.
fn below_pattern_root(parts: &[&str]) -> bool {
    let root = |r: &&str| r.split('/').zip(parts).all(|(r, p)| r == *p) && r.split('/').count() < parts.len();
    PATTERN_ROOTS.iter().any(root)
}

/// What the disk says about files that are to be read.
#[cfg(unix)]
mod disk {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{FileTypeExt, MetadataExt},
    };

    /// As many links as the kernel follows in one path.
    const MAX_LINKS: usize = 40;
    /// The most files that are looked at.
    const MAX_FILES: usize = 20_000;

    type Path = Vec<String>;

    fn at(parts: &[impl AsRef<str>]) -> String {
        parts.iter().fold(String::new(), |path, p| path + "/" + p.as_ref()) + if parts.is_empty() { "/" } else { "" }
    }

    /// The files that the pattern at `parts` finds, or the one file there,
    /// which need not exist.
    pub fn found(path: &str, parts: &[&str]) -> Result<Vec<Path>, String> {
        let mut found = vec![Path::new()];
        for part in parts {
            if !part.contains('*') {
                found.iter_mut().for_each(|f| f.push(part.to_string()));
                continue;
            }
            let mut below = Vec::new();
            for folder in found {
                for entry in fs::read_dir(at(&folder)).into_iter().flatten().flatten() {
                    let Ok(name) = entry.file_name().into_string() else {
                        return Err(format!("{path} finds a file with a name that is not understood"));
                    };
                    if overlap(part, &name) {
                        below.push([&folder[..], &[name]].concat());
                    }
                    if below.len() > MAX_FILES {
                        return Err(format!("{path} finds too many files to look at them"));
                    }
                }
            }
            found = below;
        }
        Ok(found)
    }

    /// Where the links in `file` lead, also if nothing is there. Those of the
    /// kernel in /proc and /sys are left as they are: /proc/self is another
    /// one for the script.
    pub fn real(path: &str, file: &[impl AsRef<str>]) -> Result<Path, String> {
        let (mut real, mut links) = (Path::new(), 0);
        let mut left: Path = file.iter().rev().map(|p| p.as_ref().to_string()).collect();
        while let Some(part) = left.pop() {
            match &*part {
                "" | "." => continue,
                ".." => {
                    real.pop();
                    continue;
                }
                _ => real.push(part),
            }
            if matches!(&*real[0], "proc" | "sys") {
                continue;
            }
            let Ok(target) = fs::read_link(at(&real)) else { continue };
            links += 1;
            let target = target.to_str().filter(|_| links <= MAX_LINKS);
            let target = target.ok_or_else(|| format!("it is not understood where {path} leads"))?;
            real.pop();
            if target.starts_with('/') {
                real.clear();
            }
            left.extend(target.split('/').rev().map(String::from));
        }
        Ok(real)
    }

    pub fn is_folder(real: &[String]) -> bool {
        fs::metadata(at(real)).is_ok_and(|m| m.is_dir())
    }

    /// Whether the file `file`, which is found with `path`, may be read; links
    /// are followed, which the user may have made.
    pub fn check(path: &str, file: &[impl AsRef<str>]) -> Result<(), String> {
        let real = real(path, file)?;
        let parts: Vec<&str> = real.iter().map(|p| &**p).collect();
        let to = at(&parts);
        let named = if to == path { to.clone() } else { format!("{path} ({to})") };
        // Again as from the root folder: /var/run is a link too.
        super::check_file(&named, &super::parts(&to)?)?;
        if matches!(parts[..], ["proc" | "sys", ..] | ["dev", "null"]) {
            return Ok(());
        }
        let Ok(m) = fs::symlink_metadata(&to) else { return Ok(()) }; // nothing there, or not yet
        let kind = m.file_type();
        if kind.is_fifo() || kind.is_socket() {
            return Err(format!("{named} is no file but a connection to a program"));
        }
        if kind.is_char_device() || kind.is_block_device() {
            return Err(format!("{named} is a device, not a file"));
        }
        if m.is_file() && only_for_root(&parts) {
            return Err(format!("{named} is not for every user to read and may hold secrets"));
        }
        Ok(())
    }

    /// Whether everything below the real folder `folder` may be read. What is
    /// for everybody by the rules of its place is only looked up by name.
    pub fn check_below(path: &str, folder: &[&str]) -> Result<(), String> {
        let logs = folder.starts_with(&["var", "log"]);
        if !logs && is_private_folder(folder) {
            return Ok(());
        }
        if !logs && only_for_root(folder) {
            return Err(format!("{path} is not for every user to read and may hold secrets"));
        }
        let mut left = vec![at(folder)];
        let mut count = 0;
        while let Some(folder) = left.pop() {
            for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
                count += 1;
                if count > MAX_FILES {
                    return Err(format!("there are too many files in {path} to look at them"));
                }
                let Ok(m) = entry.metadata() else { continue };
                let file = entry.path().to_string_lossy().into_owned();
                let parts: Vec<&str> = file.split('/').skip(1).collect();
                let closed = !logs && !for_everybody(&m) && !is_roots_fact(&parts);
                if !m.is_symlink() && (closed || m.is_file() && is_secret(&parts, false)) {
                    return Err(format!("{file} in {path} is not for every user to read and may hold secrets"));
                }
                if m.is_dir() {
                    left.push(file);
                }
            }
        }
        Ok(())
    }

    /// Whether every user may read this file, or go into this folder.
    fn for_everybody(m: &fs::Metadata) -> bool {
        m.mode() & if m.is_dir() { 0o001 } else { 0o004 } != 0
    }

    fn matches(parts: &[&str], pattern: &str) -> bool {
        names(parts, &pattern.split('/').collect::<Vec<_>>(), false)
    }

    fn is_roots_fact(parts: &[&str]) -> bool {
        ROOTS_FACTS.iter().any(|f| matches(parts, f))
    }

    fn is_private_folder(parts: &[&str]) -> bool {
        PRIVATE_FOLDERS.iter().any(|f| parts.starts_with(&f.split('/').collect::<Vec<_>>()))
    }

    /// Whether only root and the like can read the real file `parts`, in a
    /// place where that says that it may hold secrets.
    pub fn only_for_root(parts: &[&str]) -> bool {
        if is_private_folder(parts) || is_roots_fact(parts) || matches!(parts, ["proc" | "sys" | "dev", ..]) {
            return false;
        }
        if matches!(parts, ["run", rest @ ..] if RUN_FILES.iter().any(|f| run_file(f, rest))) {
            return false;
        }
        (1..=parts.len()).any(|n| fs::metadata(at(&parts[..n])).is_ok_and(|m| !for_everybody(&m)))
    }
}

/// The disk of another system says nothing about these paths.
#[cfg(not(unix))]
mod disk {
    pub fn found(_: &str, _: &[&str]) -> Result<Vec<Vec<String>>, String> {
        Ok(Vec::new())
    }

    pub fn real(_: &str, file: &[String]) -> Result<Vec<String>, String> {
        Ok(file.to_vec())
    }

    pub fn is_folder(_: &[String]) -> bool {
        false
    }

    pub fn check(_: &str, _: &[String]) -> Result<(), String> {
        Ok(())
    }

    pub fn check_below(_: &str, _: &[&str]) -> Result<(), String> {
        Ok(())
    }
}

/// Whether the file at the real path `path` holds secrets, or may: outside of
/// people's own folders, what is not for every user to read.
#[cfg(not(windows))]
pub fn is_secret_file(path: &str) -> bool {
    parts(path).is_ok_and(|parts| is_secret(&parts, false) || disk::only_for_root(&parts))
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
    const REMOTE: &[&str] = &["net", "afs"];
    let mut parts = Vec::new();
    // A pattern such as .* finds "..", too.
    let mut anywhere = false;
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            _ => {
                anywhere |= part.starts_with('.') && overlap(part, "..");
                parts.push(part);
            }
        }
    }
    let remote = |p: &&str| REMOTE.iter().any(|r| overlap(p, r));
    // To look for all that is in / (as `du /*` does) asks nobody.
    let first = parts.first().is_some_and(|p| REMOTE.contains(p) || parts.len() > 1 && remote(p));
    if first || anywhere && parts.iter().any(remote) {
        return Err(format!("looking at {path} is not known to be read-only: it may be on another computer"));
    }
    Ok(())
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

    #[test]
    fn secrets_and_what_only_looks_like_them() {
        let is = |p: &str, above| is_secret(&parts(p).unwrap(), above);
        for p in [
            "/etc/shadow",
            "/etc/shadow.bak",
            "/home/oma/.config/newhelp/supporter.key",
            "/root/.config/newhelp/supporter.json",
            "/var/home/oma/.config/newhelp/devices.json",
            "/home/oma/.config/google-chrome-beta/Default/Cookies",
            "/mnt/old/etc/ssh/ssh_host_rsa_key",
            "/srv/backup/home/oma/.ssh/id_rsa",
            "/etc/sha*",
        ] {
            assert!(is(p, false), "{p}");
        }
        for p in ["/etc/*-release", "/etc/passwd", "/etc/ssh/sshd_config", "/mnt/old/etc/fstab", "/home/oma/shadow"] {
            assert!(!is(p, false), "{p}");
        }
        for p in ["/etc", "/home", "/home/oma", "/home/oma/.config", "/mnt/old/etc", "/var/lib", "/var"] {
            assert!(is(p, true), "{p}");
        }
        for p in ["/var/log", "/etc/apt", "/etc/apt/sources.list.d", "/usr/share", "/home/oma/Documents", "/srv"] {
            assert!(!is(p, true), "{p}");
        }
    }

    /// What unprivileged users can prepare.
    #[cfg(unix)]
    #[test]
    fn links_and_pipes() {
        use std::{fs, os::unix::fs::symlink};
        let t = tempfile::tempdir().unwrap();
        let t = fs::canonicalize(t.path()).unwrap();
        let p = |name: &str| format!("{}/{name}", t.display());
        for d in ["a", "b", "ok"] {
            fs::create_dir(p(d)).unwrap();
        }
        fs::write(p("ok/x"), "x").unwrap();
        fs::write(p("b/x"), "x").unwrap();
        symlink("/etc/shadow", p("a/x")).unwrap();
        symlink("/etc", p("etc")).unwrap();
        symlink("ok/../ok", p("fine")).unwrap();
        // For the script /proc/self is another process, whose folder is /.
        symlink("/proc/self/cwd/etc/shadow", p("self")).unwrap();
        symlink("/proc/self/environ", p("environ")).unwrap();
        symlink("/proc/self/mounts", p("mtab")).unwrap();
        symlink("/dev/watchdog", p("watchdog")).unwrap();
        symlink("/dev/null", p("null")).unwrap();
        symlink("round", p("round")).unwrap();
        symlink("/nonexistent/x", p("nowhere")).unwrap();
        symlink("/etc/shadow/none", p("none")).unwrap();
        symlink("/net/evil/x", p("net")).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            p("pipe"),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o644),
            0,
        )
        .unwrap();

        for ok in ["ok/x", "fine/x", "mtab", "null", "nowhere", "missing", "none"] {
            assert_eq!(check_read(&p(ok)), Ok(()), "{ok}");
        }
        for (bad, why) in [
            ("a/x", "secrets"),
            ("etc/shadow", "secrets"),
            ("self", "read-only"),
            ("environ", "read-only"),
            ("watchdog", "read-only"),
            ("round", "leads"),
            ("net", "another computer"),
            ("pipe", "connection"),
        ] {
            let e = check_read(&p(bad)).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }

        // grep -r follows only the link it is given.
        for ok in ["ok", "fine", "a", "ok/x"] {
            assert_eq!(check_read_all(&p(ok)), Ok(()), "{ok}");
        }
        assert!(check_read_all(&p("etc")).unwrap_err().contains("secrets"));
        // diff follows those in the folder.
        assert_eq!(check_compared(&p("ok/x")), Ok(()));
        for bad in ["a", "b", "ok", "fine"] {
            assert!(check_compared(&p(bad)).unwrap_err().contains("name the files"), "{bad}");
        }
        assert!(check_compared(&p("etc")).unwrap_err().contains("secrets"));
        assert!(check_compared("/etc/ssh").unwrap_err().contains("secrets"));
        fs::remove_dir_all(&t).unwrap();
    }

    /// Files that are not for everybody, where such may hold secrets.
    #[cfg(unix)]
    #[test]
    fn files_only_for_root() {
        use std::{fs, os::unix::fs::PermissionsExt};
        // Only root can make something there.
        let Ok(t) = tempfile::tempdir_in("/usr/local/share") else { return };
        let p = |name: &str| format!("{}/{name}", t.path().display());
        let make = |name: &str, mode| {
            fs::write(p(name), "x").unwrap();
            fs::set_permissions(p(name), fs::Permissions::from_mode(mode)).unwrap();
        };
        let open = |dir: &str| fs::set_permissions(p(dir), fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir_all(p("open/closed")).unwrap();
        ["", "open", "open/closed"].iter().for_each(|d| open(d));
        make("open/a", 0o644);
        make("open/closed/b", 0o644);
        for ok in ["open/a", "open/*", "open/closed/b", "open/*/b"] {
            assert_eq!(check_read(&p(ok)), Ok(()), "{ok}");
        }
        assert_eq!(check_read_all(&p("open")), Ok(()));
        assert!(!is_secret_file(&p("open/a")));

        fs::set_permissions(p("open/closed"), fs::Permissions::from_mode(0o750)).unwrap();
        make("c.key", 0o640);
        for bad in ["open/closed/b", "open/*/b", "c.key", "c.*"] {
            assert!(check_read(&p(bad)).unwrap_err().contains("may hold secrets"), "{bad}");
        }
        assert_eq!(check_read(&p("open/*")), Ok(()));
        for bad in ["open", "open/closed", "op*", ""] {
            assert!(check_read_all(&p(bad)).unwrap_err().contains("may hold secrets"), "{bad}");
        }
        assert!(is_secret_file(&p("open/closed/b")) && is_secret_file(&p("c.key")));
    }
}
