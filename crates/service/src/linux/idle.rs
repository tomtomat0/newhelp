//! How long the client has not touched the PC.

use super::{logind::idle_hint, on_bus};
use anyhow::Result;
use std::time::Duration;
use x11rb::{connection::Connection as _, protocol::screensaver::ConnectionExt};
use zbus::Connection;

/// How long the client has not touched this session's keyboard or mouse,
/// `None` if that is not known. It blocks for a moment.
///
/// An X server knows it. Wayland tells nobody; GNOME's desktop says it on the
/// session bus, and others at least tell logind once they consider the client
/// away.
pub fn idle() -> Option<Duration> {
    let var = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let wayland = var("WAYLAND_DISPLAY").is_some() || var("XDG_SESSION_TYPE").as_deref() == Some("wayland");
    if !wayland {
        return x11_idle().ok();
    }
    on_bus(gnome_idle).ok().or_else(|| {
        let id = var("XDG_SESSION_ID")?;
        on_bus(|| async move { idle_hint(&id).await }).ok()?
    })
}

fn x11_idle() -> Result<Duration> {
    let (x, screen) = x11rb::connect(None)?;
    let root = x.setup().roots.get(screen).ok_or_else(|| anyhow::anyhow!("no screen"))?.root;
    let info = x.screensaver_query_info(root)?.reply()?;
    Ok(Duration::from_millis(info.ms_since_user_input.into()))
}

async fn gnome_idle() -> Result<Duration> {
    let bus = Connection::session().await?;
    let monitor = "org.gnome.Mutter.IdleMonitor";
    let reply = bus.call_method(Some(monitor), "/org/gnome/Mutter/IdleMonitor/Core", Some(monitor), "GetIdletime", &());
    Ok(Duration::from_millis(reply.await?.body().deserialize()?))
}
