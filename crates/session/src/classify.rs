//! Deciding whether a script only reads, without running it: a PowerShell
//! script with PowerShell's own parser and an allowlist (classify.ps1), a bash
//! script with a parser and an allowlist of its own ([`bash`]).

use crate::exec::{ps_command, ExecError, ExecResult, Program};
use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine};
use nh_core::CancellationToken;
use serde::Deserialize;
use std::{ffi::OsString, path::PathBuf, time::Duration};

pub(crate) mod bash;

pub use bash::BashClassifier;

/// Classifies the scripts of this PC, which are in [`nh_core::proto::Shell::HERE`].
#[cfg(windows)]
pub type ScriptClassifier = PowerShellClassifier;
/// Classifies the scripts of this PC, which are in [`nh_core::proto::Shell::HERE`].
#[cfg(not(windows))]
pub type ScriptClassifier = BashClassifier;

/// Whether a script may run without the human's approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    ReadOnly,
    /// It may change the computer, for this reason.
    Changes(String),
}

/// Decides whether a script only reads.
#[async_trait]
pub trait Classifier: Send + Sync {
    async fn read_only(&self, cancel: &CancellationToken, script: &str) -> anyhow::Result<Verdict>;
}

/// Decides whether a script only reads; see its comments.
const CLASSIFY_SCRIPT: &str = include_str!("classify.ps1");

/// Bounds one classification.
const CLASSIFY_TIMEOUT: Duration = Duration::from_secs(15);

/// Reads two base64 lines from stdin, classify.ps1 and the script to classify,
/// and runs the first with the second as -Script. Both go through stdin so
/// neither is limited by the command line's length.
const BOOTSTRAP: &str = "$i=[Console]::In.ReadToEnd().Split(\"`n\");\
    $d={param($b)[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b.Trim()))};\
    & ([ScriptBlock]::Create((& $d $i[0]))) -Script (& $d $i[1])";

/// Parses scripts with Windows PowerShell's parser, without running them, and
/// accepts only an allowlist of read-only commands and constructs.
pub struct PowerShellClassifier {
    timeout: Duration,
    /// Another PowerShell and its module folders, for tests.
    exe: Option<(PathBuf, OsString)>,
}

impl Default for PowerShellClassifier {
    fn default() -> Self {
        PowerShellClassifier { timeout: CLASSIFY_TIMEOUT, exe: None }
    }
}

impl PowerShellClassifier {
    pub fn new() -> PowerShellClassifier {
        PowerShellClassifier::default()
    }

    /// Runs `script` as the classifier runs its bootstrap: with PowerShell's
    /// modules loaded only from the system folders, which only administrators
    /// can change. The helper runs elevated, and a module the user could plant
    /// (in Documents, or a folder in the user's PSModulePath) would run with
    /// its rights as soon as the classifier uses a command. So the
    /// environment's PSModulePath is replaced, and the command sets it again
    /// first thing, before any command can load a module: Windows PowerShell
    /// may add the user's Documents folder at start-up.
    async fn run(&self, cancel: &CancellationToken, script: &str, stdin: Vec<u8>) -> Result<ExecResult, ExecError> {
        let (exe, modules) = match &self.exe {
            Some((exe, modules)) => (Some(exe.clone()), modules.clone()),
            None => (None, system_module_path().map_err(|e| ExecError::Io("find the module folders", e))?),
        };
        let command =
            format!("$env:PSModulePath='{}';{}", modules.to_string_lossy().replace('\'', "''"), ps_command(script));
        let mut p = Program::powershell(exe, command, stdin)?;
        p.env.push(("PSModulePath", modules));
        p.run(cancel, self.timeout, 1 << 16).await
    }
}

#[async_trait]
impl Classifier for PowerShellClassifier {
    async fn read_only(&self, cancel: &CancellationToken, script: &str) -> anyhow::Result<Verdict> {
        let stdin = format!("{}\n{}\n", STANDARD.encode(CLASSIFY_SCRIPT), STANDARD.encode(script));
        let res = self.run(cancel, BOOTSTRAP, stdin.into_bytes()).await.context("classify")?;
        verdict(&res, self.timeout)
    }
}

/// What a run of classify.ps1 says; anything but a clear answer is an error.
fn verdict(res: &ExecResult, timeout: Duration) -> anyhow::Result<Verdict> {
    #[derive(Deserialize)]
    struct Answer {
        readonly: bool,
        reason: Option<String>,
    }
    if res.timed_out {
        bail!("classify: no answer within {timeout:?}");
    }
    if res.exit_code != 0 {
        bail!("classify: PowerShell exited with {}: {}", res.exit_code, res.stderr.trim());
    }
    let a: Answer = serde_json::from_str(res.stdout.trim())
        .map_err(|_| anyhow!("classify: unexpected output: {}", format!("{} {}", res.stdout, res.stderr).trim()))?;
    Ok(if a.readonly { Verdict::ReadOnly } else { Verdict::Changes(a.reason.unwrap_or_default()) })
}

/// The PSModulePath of the classifier's PowerShell: its own modules in the
/// system directory and the ones installed for every user in Program Files.
#[cfg(windows)]
fn system_module_path() -> std::io::Result<OsString> {
    let mut p = crate::host::system_directory()?.join(r"WindowsPowerShell\v1.0\Modules").into_os_string();
    p.push(";");
    p.push(crate::host::program_files()?.join(r"WindowsPowerShell\Modules"));
    Ok(p)
}

#[cfg(not(windows))]
fn system_module_path() -> std::io::Result<OsString> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "scripts are checked on Windows only"))
}

#[cfg(test)]
mod cases;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{powershell, TestPowerShell};
    use std::sync::Arc;

    impl PowerShellClassifier {
        fn test(p: &TestPowerShell) -> PowerShellClassifier {
            let exe = p.exe.clone().map(|e| (e, p.modules.clone()));
            PowerShellClassifier { timeout: Duration::from_secs(60), exe }
        }
    }

    #[test]
    fn verdicts() {
        let limit = Duration::from_secs(15);
        let of = |stdout: &str, stderr: &str, exit_code, timed_out| {
            let res =
                ExecResult { stdout: stdout.into(), stderr: stderr.into(), exit_code, timed_out, ..Default::default() };
            verdict(&res, limit).map_err(|e| e.to_string())
        };
        assert_eq!(of(" {\"readonly\":true}\r\n", "", 0, false), Ok(Verdict::ReadOnly));
        assert_eq!(of(r#"{"readonly":false,"reason":"x"}"#, "", 0, false), Ok(Verdict::Changes("x".into())));
        assert_eq!(of(r#"{"readonly":false,"reason":null}"#, "", 0, false), Ok(Verdict::Changes(String::new())));
        // Never read-only when in doubt, whatever was printed.
        let yes = r#"{"readonly":true}"#;
        assert_eq!(of(yes, "", -1, true).unwrap_err(), "classify: no answer within 15s");
        assert_eq!(of(yes, "boom\n", 1, false).unwrap_err(), "classify: PowerShell exited with 1: boom");
        assert_eq!(of("", "what", 0, false).unwrap_err(), "classify: unexpected output: what");
        for bad in ["true", "{}", r#"{"readonly":1}"#, r#"{"readonly":true}{"readonly":true}"#] {
            assert!(of(bad, "", 0, false).is_err(), "{bad}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn modules_from_system_folders_only() {
        let p = system_module_path().unwrap().into_string().unwrap().to_lowercase();
        let (sys, programs) = p.split_once(';').unwrap();
        assert!(
            sys.ends_with(r"\system32\windowspowershell\v1.0\modules")
                && programs.ends_with(r"program files\windowspowershell\modules"),
            "{p}"
        );
    }

    /// Whether the answer differs because a pwsh on another system lacks a
    /// command (whose first argument then has no name) or a parameter (which
    /// then can't be abbreviated).
    fn needs_windows(script: &str, got: &anyhow::Result<Verdict>) -> bool {
        matches!(got, Ok(Verdict::Changes(r)) if r.ends_with(" -0 is not read-only"))
            || [" -Sh", " -Cn ", " -Comp ", " -Cim "].iter().any(|p| script.contains(p))
    }

    /// The real classify.ps1 with a real PowerShell, if there is one.
    #[tokio::test(flavor = "multi_thread")]
    async fn scripts() {
        let Some(p) = powershell().await else { return };
        let c = Arc::new(PowerShellClassifier::test(&p));
        let cases =
            cases::READ_ONLY.iter().map(|s| (*s, None)).chain(cases::CHANGES.iter().map(|(s, r)| (*s, Some(*r))));
        let slots = Arc::new(tokio::sync::Semaphore::new(4));
        let runs = cases.map(|(script, want)| {
            let (c, slots) = (c.clone(), slots.clone());
            tokio::spawn(async move {
                let _slot = slots.acquire().await;
                let got = c.read_only(&CancellationToken::new(), script).await;
                let ok = match (&got, want) {
                    (Ok(Verdict::ReadOnly), None) => true,
                    (Ok(Verdict::Changes(r)), Some(want)) => {
                        !r.is_empty() && r.to_lowercase().contains(&want.to_lowercase())
                    }
                    _ => false,
                };
                let ok = ok || cfg!(not(windows)) && needs_windows(script, &got);
                (!ok).then(|| format!("{script}\n    {got:?}, want {want:?}"))
            })
        });
        let wrong: Vec<_> = futures_util::future::join_all(runs).await.into_iter().filter_map(|r| r.unwrap()).collect();
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[tokio::test]
    async fn with_powershell() {
        let Some(p) = powershell().await else { return };
        let mut c = PowerShellClassifier::test(&p);
        let go = CancellationToken::new();
        // The script is not run.
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let v = c.read_only(&go, &format!("New-Item -ItemType File -Path '{}'", marker.display())).await.unwrap();
        assert!(matches!(v, Verdict::Changes(r) if r == "New-Item is not read-only") && !marker.exists());
        // PSModulePath is the one given (at its start Windows PowerShell adds
        // the folder in Program Files, which only administrators can change).
        let res = c.run(&go, "[Console]::Out.Write($env:PSModulePath)", vec![]).await.unwrap();
        let got = res.stdout.to_lowercase();
        let added = got.strip_prefix(&p.modules.to_string_lossy().to_lowercase()).unwrap_or_else(|| panic!("{got}"));
        assert!(["", r";c:\program files\windowspowershell\modules"].contains(&added), "{got}");

        c.timeout = Duration::from_millis(1);
        assert!(c.read_only(&go, "Get-Date").await.unwrap_err().to_string().contains("no answer"));
        go.cancel();
        assert!(c.read_only(&go, "Get-Date").await.is_err());
    }
}
