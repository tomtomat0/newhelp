//! Windows Firewall rules that let other PCs in the local network reach
//! NewHelp. Without one Windows asks the user (or silently blocks) the first
//! time the program listens. Changing rules needs administrator rights.

use std::path::Path;

/// The rule for the installed program; `install` makes it, `uninstall` removes
/// it.
pub const RULE_INSTALLED: &str = "NewHelp (local network)";
/// The rule for a one-time helper, for as long as it runs.
pub const RULE_ONE_TIME: &str = "NewHelp (one-time help)";

/// Lets the program `exe` be reached from the local network, over TCP and UDP
/// and whatever kind of network Windows takes it for. Replaces the rules named
/// `rule`.
#[cfg(windows)]
pub fn allow(rule: &str, exe: &Path) -> anyhow::Result<()> {
    let _ = netsh::run(&delete_args(rule)); // fails if there is none
    for protocol in ["TCP", "UDP"] {
        netsh::run(&add_args(rule, exe, protocol)?)?;
    }
    Ok(())
}

/// Removes the rules named `rule`; none there is not an error.
#[cfg(windows)]
pub fn remove(rule: &str) -> anyhow::Result<()> {
    // netsh fails the same way for "no such rule" as for anything else, and
    // says why in the language of the PC only: see what is left.
    match netsh::run(&delete_args(rule)) {
        Err(e) if netsh::exists(rule) => Err(e),
        _ => Ok(()),
    }
}

/// There is a firewall to change on Windows only.
#[cfg(not(windows))]
pub fn allow(_rule: &str, _exe: &Path) -> anyhow::Result<()> {
    anyhow::bail!("firewall: Windows only")
}

/// There is a firewall to change on Windows only.
#[cfg(not(windows))]
pub fn remove(_rule: &str) -> anyhow::Result<()> {
    anyhow::bail!("firewall: Windows only")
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

    /// Where Windows keeps the rules, as "v2.31|Action=Allow|…|Name=…|".
    const RULES_KEY: &str = r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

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

    /// Whether Windows keeps a rule of that name.
    pub fn exists(rule: &str) -> bool {
        let field = format!("|Name={rule}|");
        winutil::registry_strings(RULES_KEY).is_ok_and(|rules| rules.iter().any(|r| r.contains(&field)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
