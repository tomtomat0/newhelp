//! The service at systemd.

use super::{on_bus, session_of_cgroup};
use crate::pipe_names::PipeError;
use anyhow::anyhow;
use std::{fs, path::Path};
use zbus::{zvariant::OwnedValue, Connection};

/// The service's unit.
const UNIT: &str = "newhelp.service";
/// Where the installer puts it.
const UNIT_FILE: &str = "/etc/systemd/system/newhelp.service";

/// The process ID of the running NewHelp service, for
/// [`dial_pipe`](super::dial_pipe). Any user may ask. It fails with
/// [`PipeError::NoService`] if there is no such service, and with another error
/// if it is not running.
pub fn service_pid() -> Result<u32, PipeError> {
    match on_bus(|| async { unit(&Connection::system().await?, UNIT).await }) {
        Ok((state, _)) if state != "loaded" => Err(PipeError::NoService),
        Ok((_, 0)) => Err(anyhow!("{UNIT} is not running").into()),
        Ok((_, pid)) => Ok(pid),
        // Without systemd there is no permanent access.
        Err(_) if !Path::new(UNIT_FILE).exists() => Err(PipeError::NoService),
        Err(e) => Err(e.context(format!("status of {UNIT}")).into()),
    }
}

/// Whether `unit` is loaded, and its main process (0: none).
pub(super) async fn unit(bus: &Connection, unit: &str) -> anyhow::Result<(String, u32)> {
    // In object names, everything but letters and digits is written as _hex.
    let escaped: String = unit
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("_{b:02x}") })
        .collect();
    let path = format!("/org/freedesktop/systemd1/unit/{escaped}");
    let get = async |iface: &str, name: &str| -> zbus::Result<OwnedValue> {
        let (to, props) = (Some("org.freedesktop.systemd1"), Some("org.freedesktop.DBus.Properties"));
        bus.call_method(to, path.as_str(), props, "Get", &(iface, name)).await?.body().deserialize()
    };
    let state = String::try_from(get("org.freedesktop.systemd1.Unit", "LoadState").await?)?;
    let pid = match &*state {
        "loaded" => u32::try_from(get("org.freedesktop.systemd1.Service", "MainPID").await?)?,
        _ => 0,
    };
    Ok((state, pid))
}

/// Whether this process was started by systemd as the NewHelp service.
pub fn is_service() -> bool {
    let cgroup = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    rustix::process::geteuid().is_root()
        && rustix::process::getppid().is_some_and(|p| p.is_init())
        && in_unit(&cgroup, UNIT)
}

/// Whether /proc/PID/cgroup says that a process is one of `unit`'s.
pub(super) fn in_unit(cgroup: &str, unit: &str) -> bool {
    cgroup.lines().any(|l| l.rsplit('/').next() == Some(unit))
}

/// The session this process runs in, 0 if it is in none. The part, which the
/// service starts, is told by its environment. A program that the user's
/// desktop has started may belong to all of their sessions: that is one which
/// the service serves for them.
pub fn own_session() -> std::io::Result<u32> {
    let cgroup = fs::read_to_string("/proc/self/cgroup").unwrap_or_default();
    let named = || std::env::var("XDG_SESSION_ID").ok().filter(|id| !id.is_empty());
    if let Some(id) = session_of_cgroup(&cgroup).or_else(named) {
        return Ok(super::logind::session_number(&id));
    }
    let uid = rustix::process::getuid().as_raw();
    Ok(super::socket::session_of_user(Path::new(super::socket::DIR), uid).unwrap_or(0))
}
