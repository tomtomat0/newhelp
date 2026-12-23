//! The overview of the PC for a system_info request (sysinfo.ps1, sysinfo.sh).

use crate::{
    exec::{ExecResult, Executor},
    session::SystemInfoFn,
};
use anyhow::bail;
use nh_core::{proto::Shell, CancellationToken};
use serde_json::value::RawValue;
use std::{sync::Arc, time::Duration};

/// Prints one JSON object describing this PC; see its comments.
#[cfg(windows)]
const SYSINFO_SCRIPT: &str = include_str!("sysinfo.ps1");
/// Prints one JSON object describing this PC; see its comments.
#[cfg(not(windows))]
const SYSINFO_SCRIPT: &str = include_str!("sysinfo.sh");

/// Bounds one run of the script.
const SYSINFO_TIMEOUT: Duration = Duration::from_secs(60);

/// How many characters of the script's output go into an error.
const MAX_ERR: usize = 500;

/// A [`crate::Deps::system_info`] that runs the system information script with
/// `exec`. The script only reads, so it does not go through the classifier.
pub fn system_info(exec: Arc<dyn Executor>) -> SystemInfoFn {
    Arc::new(move |cancel| {
        let exec = exec.clone();
        Box::pin(async move { read(&*exec, &cancel).await })
    })
}

async fn read(exec: &dyn Executor, cancel: &CancellationToken) -> anyhow::Result<Box<RawValue>> {
    let res = exec.run(cancel, SYSINFO_SCRIPT, SYSINFO_TIMEOUT).await?;
    if res.timed_out {
        bail!("no answer within {SYSINFO_TIMEOUT:?}{}", detail(&res));
    }
    if res.exit_code != 0 {
        bail!("{} exited with {}{}", Shell::HERE.name(), res.exit_code, detail(&res));
    }
    let out = res.stdout.trim_start_matches('\u{feff}').trim();
    match serde_json::from_str::<Box<RawValue>>(out) {
        Ok(v) if v.get().starts_with('{') => Ok(v),
        _ => bail!("unexpected output{}", detail(&res)),
    }
}

/// ": " and the first [`MAX_ERR`] characters of stderr, or of stdout when
/// stderr is empty; empty if both are.
fn detail(res: &ExecResult) -> String {
    let text = [res.stderr.trim(), res.stdout.trim()].into_iter().find(|t| !t.is_empty());
    text.map_or(String::new(), |t| format!(": {}", t.chars().take(MAX_ERR).collect::<String>()))
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::BashExecutor;
    use serde_json::Value;

    #[tokio::test]
    async fn this_pc() {
        let info = system_info(Arc::new(BashExecutor::new(0)));
        let info: Value = serde_json::from_str(info(CancellationToken::new()).await.unwrap().get()).unwrap();
        for section in ["os", "computer", "cpu", "memory", "audio"] {
            assert!(info[section].is_object(), "{section}: {info}");
        }
        for section in ["disks", "gpus", "network", "problem_devices"] {
            assert!(info[section].is_array(), "{section}: {info}");
        }
        assert!(info["os"]["caption"].is_string() && info["cpu"]["logical"].as_u64() > Some(0), "{info}");
        assert!(info["memory"]["total_gb"].as_f64() > info["memory"]["free_gb"].as_f64(), "{info}");
        assert!(info["disks"][0]["size_gb"].is_number() && info["pending_reboot"].is_boolean(), "{info}");
        assert_eq!(info["errors"], serde_json::json!([]), "{info}");
    }

    /// Whatever a value contains, the output is JSON with that value.
    #[tokio::test]
    async fn any_value() {
        let functions = SYSINFO_SCRIPT.split("# --- Sections ---").next().unwrap();
        let control: String = (1..32u8).map(char::from).collect();
        let strings = [
            "",
            "a\"b\\c",
            "\\",
            "\\n&\\&",
            "ü €😀",
            "$(id) `id` ${x}",
            " a  b ",
            "-n",
            "%s",
            "*",
            "\u{7f}\u{85}x",
            &control,
        ];
        for s in strings {
            let quoted = format!("'{}'", s.replace('\'', "'\\''"));
            let script = format!("{functions}\nlist {quoted} x {quoted}\necho\nqn {quoted}");
            let r = BashExecutor::new(0).run(&CancellationToken::new(), &script, SYSINFO_TIMEOUT).await.unwrap();
            let (all, one) = r.stdout.split_once('\n').unwrap();
            assert_eq!(serde_json::from_str::<Vec<String>>(all).unwrap(), [s, "x", s]);
            let one: Option<String> = serde_json::from_str(one).unwrap();
            assert_eq!(one.unwrap_or_default(), s);
        }
        let script = functions.to_string()
            + "for x in 0 -5 007 1.5 '' x 99999999999999999999 '1]'; do n \"$x\"; echo; done
               gb 0; echo; gb 1073741824; echo; gb 1600000000; echo; gb -1; echo; gb 08; echo; iso 0; iso x; iso 86400";
        let r = BashExecutor::new(0).run(&CancellationToken::new(), &script, SYSINFO_TIMEOUT).await.unwrap();
        let want = "0 -5 null null null null null null 0.0 1.0 1.5 null null 1970-01-02T";
        assert!(r.stdout.split('\n').collect::<Vec<_>>().join(" ").starts_with(want), "{r:?}");
    }
}
