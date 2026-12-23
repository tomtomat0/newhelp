//! firewalld and ufw. Neither can say whom an open port is for, and several
//! programs of NewHelp want the same ports: the installed one for good, and
//! any number of one-time helpers while they run. So
//!
//! - with firewalld the installed program's ports are in the permanent
//!   configuration (and the running one), a one-time helper's in the running
//!   one alone, where the next start of the PC or of firewalld forgets them;
//! - ufw keeps every rule for good, and says in its comment whose it is: the
//!   installed program's before a one-time helper's;
//! - a one-time helper has a file named after its process in [`HOLDERS`] while
//!   it wants the ports. The last one closes them, unless the installed
//!   program has them open too; one that ended without that is found by its
//!   file or its comment.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use nh_core::lan;
use rustix::fs::{flock, FlockOperation, OFlags};

use super::{rule_of, RULE_INSTALLED, RULE_ONE_TIME};
use crate::device::{linux, trusted_owners, Trusted};
use crate::linuxutil::{process_started, Tools};

/// The one-time helpers that want the ports open. It is gone after a restart,
/// as are firewalld's rules that are not permanent.
const HOLDERS: &str = "/run/newhelp-firewall";
const LOCK_NAME: &str = "lock";

/// How long one change may take.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The rule for a one-time helper that is this process, for as long as it runs:
/// several can run at once. The name has the process ID and when the process
/// started, so [`remove_leftovers`] can tell whether it still runs.
pub fn one_time_rule() -> String {
    let pid = std::process::id();
    rule_of(pid, process_started(pid).ok().flatten().unwrap_or(0))
}

/// Lets NewHelp be reached from the local network, if there is a firewall in
/// the way, in every zone of firewalld that a network of this PC is in. What is
/// open already stays as it is. `rule` says for whom: [`RULE_INSTALLED`] or
/// [`one_time_rule`]. The program does not matter here.
pub fn allow(rule: &str, _exe: &Path) -> Result<()> {
    SYSTEM.allow(rule)
}

/// Takes `rule` back; none there is not an error. What another NewHelp program
/// needs stays open.
pub fn remove(rule: &str) -> Result<()> {
    SYSTEM.remove(rule)
}

/// Removes the rules of one-time helpers that have ended without doing it
/// themselves (the PC lost power, or someone ended the process).
pub fn remove_leftovers() -> Result<()> {
    SYSTEM.remove_leftovers()
}

static SYSTEM: LazyLock<Firewall> = LazyLock::new(|| Firewall {
    tools: Tools::new(),
    holders: HOLDERS.into(),
    trusted: trusted_owners(),
    runs: |pid, started| !matches!(process_started(pid), Ok(now) if now != Some(started)),
});

struct Firewall {
    tools: Tools,
    holders: PathBuf,
    trusted: Trusted,
    /// Whether the process with that ID and start time runs (one that can't be
    /// asked may).
    runs: fn(u32, u64) -> bool,
}

/// The process in the name of a one-time rule.
fn owner(rule: &str) -> Option<(u32, u64)> {
    let (pid, started) = rule.strip_prefix(RULE_ONE_TIME)?.trim().split_once(' ')?;
    Some((pid.parse().ok()?, u64::from_str_radix(started, 16).ok()?))
}

/// The ports as "first-last/protocol", with `between` for the dash.
fn ports(between: &str) -> [String; 2] {
    let udp = lan::udp_ports();
    let udp = (udp[0].min(udp[1]), udp[0].max(udp[1]));
    let tcp = (*lan::TCP_PORTS.start(), *lan::TCP_PORTS.end());
    [(udp, "udp"), (tcp, "tcp")].map(|((first, last), protocol)| format!("{first}{between}{last}/{protocol}"))
}

/// All of `results` that are errors as one.
fn all(results: impl IntoIterator<Item = Result<()>>) -> Result<()> {
    let errors: Vec<_> = results.into_iter().filter_map(|r| Some(format!("{:#}", r.err()?))).collect();
    if errors.is_empty() {
        Ok(())
    } else {
        bail!("{}", errors.join("; "))
    }
}

impl Firewall {
    fn allow(&self, rule: &str) -> Result<()> {
        let (firewalld, ufw) = (self.firewalld_runs(), self.ufw_active()?);
        if !firewalld && !ufw {
            return Ok(());
        }
        let holders = self.lock()?;
        if let Some(owner) = owner(rule) {
            holders.add(owner)?;
        }
        all([
            if firewalld { self.firewalld_open(rule == RULE_INSTALLED) } else { Ok(()) },
            if ufw { self.ufw_open(rule) } else { Ok(()) },
        ])
    }

    fn remove(&self, rule: &str) -> Result<()> {
        if !self.has_any() {
            return Ok(());
        }
        let holders = self.lock()?;
        if let Some(owner) = owner(rule) {
            holders.remove(owner);
        }
        let others = holders.running(self.runs);
        let permanent = if rule == RULE_INSTALLED { self.firewalld_close(true) } else { Ok(()) };
        let now = if others.is_empty() { self.firewalld_close(false) } else { Ok(()) };
        all([permanent, now, self.ufw_close(&others, |comment| comment == rule)])
    }

    fn remove_leftovers(&self) -> Result<()> {
        if !self.has_any() {
            return Ok(());
        }
        let holders = self.lock()?;
        let ended: Vec<_> = holders.all().into_iter().filter(|(pid, started)| !(self.runs)(*pid, *started)).collect();
        ended.iter().for_each(|owner| holders.remove(*owner));
        let others = holders.running(self.runs);
        all([
            if !ended.is_empty() && others.is_empty() { self.firewalld_close(false) } else { Ok(()) },
            self.ufw_close(&others, |comment| {
                comment.starts_with(RULE_ONE_TIME) && !owner(comment).is_some_and(|(pid, at)| (self.runs)(pid, at))
            }),
        ])
    }

    /// Whether this PC has one of the firewalls at all.
    fn has_any(&self) -> bool {
        ["firewall-cmd", "ufw"].iter().any(|name| self.tools.find(name).is_some())
    }

    /// Opens [`HOLDERS`]; nobody else changes the rules until it is dropped.
    fn lock(&self) -> Result<Holders> {
        let locked = || {
            let dir = linux::open_trusted_dir(&self.holders, true, &*self.trusted)?;
            let file = linux::open_rel(&dir, LOCK_NAME, OFlags::RDWR | OFlags::CREATE)?;
            flock(&file, FlockOperation::LockExclusive).map_err(io::Error::from)?;
            anyhow::Ok(Holders { dir: self.holders.clone(), _lock: file.into() })
        };
        locked().context("firewall")
    }

    // ------------------------------------------------------------- firewalld

    fn firewalld_runs(&self) -> bool {
        self.tools.find("firewall-cmd").is_some()
            && self.tools.run("firewall-cmd", &["--state"], TIMEOUT).is_ok_and(|out| out.status.success())
    }

    fn firewall_cmd(&self, args: &[String]) -> Result<String> {
        self.tools.run_ok("firewall-cmd", args, TIMEOUT).context("firewall")
    }

    fn firewalld_open(&self, permanent: bool) -> Result<()> {
        let default = self.firewall_cmd(&["--get-default-zone".into()])?;
        let active = self.firewall_cmd(&["--get-active-zones".into()])?;
        all(lan_zones(&default, &active).into_iter().flat_map(|zone| {
            let mut args = vec![format!("--zone={zone}")];
            args.extend(ports("-").map(|p| format!("--add-port={p}")));
            // Open already is only a warning.
            let now = self.firewall_cmd(&args);
            args.insert(0, "--permanent".into());
            let stays = if permanent { self.firewall_cmd(&args) } else { Ok(String::new()) };
            [now, stays].map(|r| r.map(drop))
        }))
    }

    /// Closes the ports in the permanent configuration, or in the running one
    /// where they are not permanently open.
    fn firewalld_close(&self, permanent: bool) -> Result<()> {
        if self.tools.find("firewall-cmd").is_none() {
            return Ok(());
        }
        let runs = self.firewalld_runs();
        if !runs && !permanent {
            return Ok(());
        }
        // Without the service its files are changed by another tool.
        let change = |args: Vec<String>, permanent: bool| {
            if !runs {
                return self.tools.run_ok("firewall-offline-cmd", &args, TIMEOUT).context("firewall");
            }
            let mut args = args;
            if permanent {
                args.insert(0, "--permanent".into());
            }
            self.firewall_cmd(&args)
        };
        let ours = ports("-");
        let list = |permanent| change(vec!["--list-all-zones".into()], permanent);
        let open = zones_with(&list(permanent)?, &ours);
        let keep = if permanent || open.is_empty() { vec![] } else { zones_with(&list(true)?, &ours) };
        all(open.iter().filter(|zone| !keep.contains(zone)).map(|zone| {
            let mut args = vec![format!("--zone={zone}")];
            args.extend(ours.iter().map(|p| format!("--remove-port={p}")));
            change(args, permanent).map(drop)
        }))
    }

    // ------------------------------------------------------------------- ufw

    fn ufw(&self, args: &[&str]) -> Result<String> {
        self.tools.run_ok("ufw", args, TIMEOUT).context("firewall")
    }

    fn ufw_active(&self) -> Result<bool> {
        if self.tools.find("ufw").is_none() {
            return Ok(false);
        }
        Ok(self.ufw(&["status"])?.lines().next().is_some_and(|line| line.trim() == "Status: active"))
    }

    fn ufw_open(&self, rule: &str) -> Result<()> {
        let added = self.ufw(&["show", "added"])?;
        all(ports(":").iter().map(|port| {
            match ufw_comment(&added, port) {
                // The user's own, or another program of NewHelp has it; the
                // installed one takes it over from a one-time helper.
                Some(comment) if rule != RULE_INSTALLED || !comment.starts_with(RULE_ONE_TIME) => Ok(()),
                _ => self.ufw(&["allow", port, "comment", rule]).map(drop),
            }
        }))
    }

    /// Removes the rules whose comment is `ours`, or hands them to one of the
    /// running one-time helpers `others`.
    fn ufw_close(&self, others: &[(u32, u64)], ours: impl Fn(&str) -> bool) -> Result<()> {
        if self.tools.find("ufw").is_none() {
            return Ok(());
        }
        let added = self.ufw(&["show", "added"])?;
        all(ports(":").iter().filter(|port| ufw_comment(&added, port).is_some_and(&ours)).map(|port| {
            match others.first() {
                Some((pid, started)) => self.ufw(&["allow", port, "comment", &rule_of(*pid, *started)]),
                None => self.ufw(&["delete", "allow", port]),
            }
            .map(drop)
        }))
    }
}

/// The zones that networks of this PC can be in: the default one and those in
/// use, from firewall-cmd's answers. Not those of virtual machines and
/// containers.
fn lan_zones(default: &str, active: &str) -> Vec<String> {
    // "public (default)", with its interfaces indented in the next lines.
    let active = active.lines().filter(|line| !line.starts_with(char::is_whitespace));
    let mut zones: Vec<String> = Vec::new();
    for zone in std::iter::once(default).chain(active).filter_map(|line| line.split_whitespace().next()) {
        let inside = zone.starts_with("docker") || zone.starts_with("libvirt");
        if !inside && !zones.iter().any(|z| z == zone) {
            zones.push(zone.into());
        }
    }
    zones
}

/// The zones in the answer to --list-all-zones that have all of `ports` open.
fn zones_with(all: &str, ports: &[String]) -> Vec<String> {
    let mut zones = Vec::new();
    let mut zone = "";
    for line in all.lines() {
        if !line.starts_with(char::is_whitespace) {
            zone = line.split_whitespace().next().unwrap_or_default();
        } else if let Some(open) = line.trim().strip_prefix("ports:") {
            let open: Vec<_> = open.split_whitespace().filter_map(port_range).collect();
            let is_open = |port: &String| {
                port_range(port).is_some_and(|(first, last, protocol)| {
                    (first..=last).all(|p| open.iter().any(|(a, b, pr)| *pr == protocol && (*a..=*b).contains(&p)))
                })
            };
            if !zone.is_empty() && ports.iter().all(is_open) {
                zones.push(zone.to_string());
            }
        }
    }
    zones
}

/// "47823-47838/tcp" or "80/tcp".
fn port_range(s: &str) -> Option<(u16, u16, &str)> {
    let (ports, protocol) = s.split_once('/')?;
    let (first, last) = ports.split_once('-').unwrap_or((ports, ports));
    Some((first.parse().ok()?, last.parse().ok()?, protocol))
}

/// The comment ("" if it has none) of the rule that lets everybody in at
/// `port`, in the answer to "ufw show added".
fn ufw_comment<'a>(added: &'a str, port: &str) -> Option<&'a str> {
    added.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("ufw allow ")?.strip_prefix(port)?;
        if rest.is_empty() {
            return Some("");
        }
        rest.strip_prefix(" comment '")?.strip_suffix('\'')
    })
}

/// The folder [`HOLDERS`], locked.
struct Holders {
    dir: PathBuf,
    _lock: File,
}

impl Holders {
    fn file(&self, (pid, started): (u32, u64)) -> PathBuf {
        self.dir.join(format!("{pid}-{started:x}"))
    }

    fn add(&self, owner: (u32, u64)) -> Result<()> {
        File::create(self.file(owner)).map(drop).context("firewall")
    }

    fn remove(&self, owner: (u32, u64)) {
        let _ = fs::remove_file(self.file(owner));
    }

    fn all(&self) -> Vec<(u32, u64)> {
        let names =
            fs::read_dir(&self.dir).into_iter().flatten().filter_map(|e| e.ok()?.file_name().into_string().ok());
        names
            .filter_map(|name| {
                let (pid, started) = name.split_once('-')?;
                Some((pid.parse().ok()?, u64::from_str_radix(started, 16).ok()?))
            })
            .collect()
    }

    fn running(&self, runs: fn(u32, u64) -> bool) -> Vec<(u32, u64)> {
        self.all().into_iter().filter(|(pid, started)| runs(*pid, *started)).collect()
    }
}

#[cfg(test)]
#[path = "linux_tests.rs"]
mod tests;
