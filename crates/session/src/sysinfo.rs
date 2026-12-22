//! The overview of the PC for a system_info request (sysinfo.ps1).

use crate::{
    exec::{ExecResult, Executor},
    session::SystemInfoFn,
};
use anyhow::bail;
use nh_core::CancellationToken;
use serde_json::value::RawValue;
use std::{sync::Arc, time::Duration};

/// Prints one JSON object describing this PC; see its comments.
const SYSINFO_SCRIPT: &str = include_str!("sysinfo.ps1");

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
        bail!("PowerShell exited with {}{}", res.exit_code, detail(&res));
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
