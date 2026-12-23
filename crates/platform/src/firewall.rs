//! Firewall rules that let other PCs in the local network reach NewHelp.
//! Changing them needs administrator rights.
//!
//! Windows asks the user (or silently blocks) the first time a program without
//! a rule listens. The rules there are for the program.
//!
//! On Linux there is something to do only if firewalld runs or ufw is active.
//! Their rules are for ports: the two UDP ports of the questions
//! ([`nh_core::lan::udp_ports`]) and the TCP ports a helped PC listens on
//! ([`nh_core::lan::TCP_PORTS`]). NewHelp itself answers its local network
//! only, whatever they let through.

#[cfg(any(windows, test))]
use std::path::Path;

#[cfg(windows)]
use crate::winutil;

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
pub use linux::{allow, one_time_rule, remove, remove_leftovers};

/// The rule for the installed program; `install` makes it, `uninstall` removes
/// it.
pub const RULE_INSTALLED: &str = "NewHelp (local network)";
/// What the rules of one-time helpers begin with, see [`one_time_rule`].
pub const RULE_ONE_TIME: &str = "NewHelp (one-time help)";

/// The rule for a one-time helper that is this process, for as long as it runs:
/// several can run at once. The name has the process ID and when the process
/// started, so [`remove_leftovers`] can tell whether it still runs.
#[cfg(windows)]
pub fn one_time_rule() -> String {
    let pid = std::process::id();
    rule_of(pid, winutil::process_started(pid).ok().flatten().unwrap_or(0))
}

/// Removes the rules of one-time helpers that have ended without doing it
/// themselves (the PC lost power, or someone ended the process).
#[cfg(windows)]
pub fn remove_leftovers() -> anyhow::Result<()> {
    let rules = match winutil::registry_strings(RULES_KEY) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        rules => rules?,
    };
    // A process that can't be asked may be a helper that runs.
    let runs = |pid, started| !matches!(winutil::process_started(pid), Ok(now) if now != Some(started));
    let mut result = Ok(());
    for rule in leftovers(&rules, runs) {
        result = result.and(remove(&rule));
    }
    result
}

fn rule_of(pid: u32, started: u64) -> String {
    format!("{RULE_ONE_TIME} {pid} {started:x}")
}

/// The names of the one-time rules among `rules`, as Windows keeps them, of
/// processes that don't run any more.
#[cfg(any(windows, test))]
fn leftovers(rules: &[String], runs: impl Fn(u32, u64) -> bool) -> Vec<String> {
    let runs = |owner: &str| {
        let (pid, started) = owner.trim().split_once(' ')?;
        Some(runs(pid.parse().ok()?, u64::from_str_radix(started, 16).ok()?))
    };
    let mut names: Vec<_> = rules
        .iter()
        .filter_map(|rule| rule.split('|').find_map(|field| field.strip_prefix("Name=")))
        .filter(|name| name.strip_prefix(RULE_ONE_TIME).is_some_and(|owner| !runs(owner).unwrap_or(false)))
        .map(String::from)
        .collect();
    names.sort();
    names.dedup(); // one for TCP, one for UDP
    names
}

/// Whether `rules`, as Windows keeps them, are what [`allow`] makes: for TCP
/// and for UDP a rule of that name, and none of that name that is different.
#[cfg(any(windows, test))]
fn allowed(rules: &[String], rule: &str, exe: &Path) -> bool {
    let (name, app) = (format!("Name={rule}"), format!("App={}", exe.display()));
    let ours: Vec<Vec<&str>> =
        rules.iter().map(|r| r.split('|').collect()).filter(|r: &Vec<_>| r.contains(&name.as_str())).collect();
    let good = |r: &Vec<&str>, protocol: &str| {
        // The first field is a version.
        r[1..].iter().all(|field| {
            ["", "Action=Allow", "Active=TRUE", "Dir=In", "RA4=LocalSubnet", "RA6=LocalSubnet", protocol]
                .contains(field)
                || *field == name
                || field.eq_ignore_ascii_case(&app)
        }) && ["Action=Allow", "Active=TRUE", "Dir=In", "RA4=LocalSubnet", protocol].iter().all(|f| r.contains(f))
            && r.iter().any(|f| f.eq_ignore_ascii_case(&app))
    };
    let has = |protocol| ours.iter().any(|r| good(r, protocol));
    has("Protocol=6") && has("Protocol=17") && ours.iter().all(|r| good(r, "Protocol=6") || good(r, "Protocol=17"))
}

/// Where Windows keeps the rules, as "v2.31|Action=Allow|…|Name=…|".
#[cfg(windows)]
const RULES_KEY: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

/// Lets the program `exe` be reached from the local network, over TCP and UDP
/// and whatever kind of network Windows takes it for. Replaces the rules named
/// `rule`, unless they are there as they should be: nobody is locked out for a
/// moment.
#[cfg(windows)]
pub fn allow(rule: &str, exe: &Path) -> anyhow::Result<()> {
    if winutil::registry_strings(RULES_KEY).is_ok_and(|rules| allowed(&rules, rule, exe)) {
        return Ok(());
    }
    let _ = remove(rule);
    for protocol in ["TCP", "UDP"] {
        netsh::run(&add_args(rule, exe, protocol)?)?;
    }
    Ok(())
}

/// Removes the rules named `rule`; none there is not an error.
#[cfg(windows)]
pub fn remove(rule: &str) -> anyhow::Result<()> {
    // Without starting another program at first: while Windows shuts down or
    // the user logs off, none starts any more.
    let _ = winutil::with_com(|| remove_all(rule));
    if !exists(rule) {
        return Ok(());
    }
    // netsh fails the same way for "no such rule" as for anything else, and
    // says why in the language of the PC only: see what is left.
    match netsh::run(&delete_args(rule)) {
        Err(e) if exists(rule) => Err(e),
        _ => Ok(()),
    }
}

/// Removes the rules named `rule` through the firewall's COM interface, which
/// takes one at a time. The thread must have COM set up.
#[cfg(windows)]
fn remove_all(rule: &str) -> anyhow::Result<()> {
    use windows::core::BSTR;
    use windows::Win32::NetworkManagement::WindowsFirewall::{INetFwPolicy2, NetFwPolicy2};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

    let mut left = 10; // two are ours
    while left > 0 && exists(rule) {
        left -= 1;
        // SAFETY: plain COM calls with a string that outlives them.
        unsafe {
            let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
            policy.Rules()?.Remove(&BSTR::from(rule))?;
        }
    }
    Ok(())
}

/// Whether Windows keeps a rule of that name; also true if that can't be told.
#[cfg(windows)]
fn exists(rule: &str) -> bool {
    let field = format!("|Name={rule}|");
    match winutil::registry_strings(RULES_KEY) {
        Ok(rules) => rules.iter().any(|r| r.contains(&field)),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

#[cfg(any(windows, test))]
fn delete_args(rule: &str) -> Vec<String> {
    ["advfirewall", "firewall", "delete", "rule", &format!("name={rule}")].map(String::from).to_vec()
}

#[cfg(any(windows, test))]
fn add_args(rule: &str, exe: &Path, protocol: &str) -> anyhow::Result<Vec<String>> {
    let exe = exe.to_str().ok_or_else(|| anyhow::anyhow!("firewall: {} can't be named in a rule", exe.display()))?;
    let mut args = ["advfirewall", "firewall", "add", "rule"].map(String::from).to_vec();
    args.extend([
        format!("name={rule}"),
        "dir=in".into(),
        "action=allow".into(),
        format!("program={exe}"),
        "enable=yes".into(),
        "profile=any".into(),
        format!("protocol={protocol}"),
        "remoteip=localsubnet".into(),
    ]);
    Ok(args)
}

#[cfg(windows)]
mod netsh {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    use crate::winutil;

    /// How long one change may take.
    const TIMEOUT: Duration = Duration::from_secs(30);

    /// Runs System32\netsh.exe without a window.
    pub fn run(args: &[String]) -> anyhow::Result<()> {
        let sys = winutil::system_directory()?;
        let mut child = Command::new(sys.join("netsh.exe"))
            .args(args)
            .current_dir(&sys)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("firewall: start netsh")?;
        let mut stdout = child.stdout.take().context("firewall: no output")?;
        let output = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = stdout.read_to_end(&mut b);
            b
        });
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!("firewall: netsh did not end within {TIMEOUT:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        if !status.success() {
            // The text is in the PC's console code page: its ASCII part will do.
            let text = output.join().unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            bail!("firewall: netsh: {status}: {}", text.split_whitespace().take(40).collect::<Vec<_>>().join(" "));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftover_rules() {
        let (here, reused, ended) = (rule_of(42, 0x1dc_ffff_0000), rule_of(43, 7), rule_of(44, 8));
        let rule = |name: &str| format!(r"v2.31|Action=Allow|Active=TRUE|Dir=In|Protocol=6|App=C:\x.exe|Name={name}|");
        let rules: Vec<_> = [&here, &reused, &reused, &ended, RULE_INSTALLED, RULE_ONE_TIME, "NewHelp", "x"]
            .iter()
            .map(|name| rule(name))
            .chain(["".into()])
            .collect();
        let runs = |pid, started| (pid, started) == (42, 0x1dc_ffff_0000) || (pid, started) == (43, 9);
        assert_eq!(leftovers(&rules, runs), [RULE_ONE_TIME.to_string(), reused, ended]);
    }

    #[cfg(windows)]
    #[test]
    fn this_process_has_a_rule_of_its_own() {
        let rules = [format!("|Name={}|", one_time_rule())];
        let runs = |pid, started| winutil::process_started(pid).unwrap() == Some(started);
        assert!(leftovers(&rules, runs).is_empty(), "{rules:?}");
        assert_eq!(winutil::process_started(u32::MAX - 3).unwrap(), None);
        // Nothing here has rules, but it must find that out.
        remove(&one_time_rule()).unwrap();
        remove_leftovers().unwrap();
    }

    #[test]
    fn rules_that_are_there_stay() {
        let exe = Path::new(r"C:\Program Files\NewHelp\helper.exe");
        let rule = |protocol: u8, more: &str| {
            format!(
                r"v2.33|Action=Allow|Active=TRUE|Dir=In|Protocol={protocol}|RA4=LocalSubnet|RA6=LocalSubnet|App=C:\Program Files\newhelp\helper.exe|Name={RULE_INSTALLED}|{more}"
            )
        };
        let is = |rules: &[String]| allowed(rules, RULE_INSTALLED, exe);
        let both = [rule(6, ""), rule(17, ""), "v2.31|Action=Block|Name=Other|".into()];
        assert!(is(&both));
        assert!(!is(&both[..1]) && !is(&[]), "one is missing");
        assert!(!allowed(&both, RULE_INSTALLED, Path::new(r"C:\x.exe")), "another program");
        for (from, to) in [("Active=TRUE", "Active=FALSE"), ("=Allow", "=Block"), ("|RA4=LocalSubnet", "|RA4=10.0.0.1")]
        {
            assert!(!is(&[both[0].replace(from, to), both[1].clone()]), "{to}");
            assert!(!is(&[&both[..], &[both[0].replace(from, to)]].concat()), "a third with {to}");
        }
        assert!(!is(&[rule(6, "LPort=80|"), rule(17, "")]), "only one port");
        assert!(!is(&[both[0].replace("RA4=LocalSubnet|RA6=LocalSubnet|", ""), both[1].clone()]), "for everybody");
    }

    #[test]
    fn netsh_arguments() {
        assert_eq!(
            delete_args(RULE_ONE_TIME).join(" "),
            "advfirewall firewall delete rule name=NewHelp (one-time help)"
        );
        assert_eq!(
            add_args(RULE_INSTALLED, Path::new(r"C:\Program Files\NewHelp\helper.exe"), "UDP").unwrap(),
            [
                "advfirewall",
                "firewall",
                "add",
                "rule",
                "name=NewHelp (local network)",
                "dir=in",
                "action=allow",
                r"program=C:\Program Files\NewHelp\helper.exe",
                "enable=yes",
                "profile=any",
                "protocol=UDP",
                "remoteip=localsubnet",
            ]
        );
    }
}
