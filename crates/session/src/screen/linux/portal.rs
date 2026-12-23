//! What the desktop tells on D-Bus: a picture of the screen from
//! xdg-desktop-portal, which every Wayland desktop has, and whether the screen
//! is locked.

use super::no_desktop;
use anyhow::{bail, Context};
use futures_util::StreamExt;
use image::{ImageReader, Limits, RgbImage};
use rustix::fs::{Mode, OFlags};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    future::Future,
    io::{Cursor, Read},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::time::timeout;
use zbus::{
    zvariant::{OwnedObjectPath, OwnedValue, Value},
    Connection, MatchRule, MessageStream, Proxy,
};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const REQUEST: &str = "org.freedesktop.portal.Request";

/// How long the bus itself may take.
const BUS_LIMIT: Duration = Duration::from_secs(5);
/// How long asking whether the screen is locked may take.
const LOCK_LIMIT: Duration = Duration::from_secs(2);
/// The largest file, and picture, that is read.
const MAX_FILE: u64 = 256 << 20;
const MAX_PICTURE_SIDE: u32 = 32_768;
/// How old the picture's file may be to be taken for one made just now.
const NEW: Duration = Duration::from_secs(300);

/// Runs `f`, which needs a runtime, on this thread.
fn block_on<T>(f: impl Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let r = rt.block_on(f);
    rt.shutdown_background();
    r
}

/// Has the desktop make a picture, waiting at most `limit` for the user's
/// answer if it asks.
pub fn capture(limit: Duration) -> anyhow::Result<RgbImage> {
    if is_locked() {
        bail!(no_desktop("the screen is locked"));
    }
    let file = block_on(async {
        let bus = match timeout(BUS_LIMIT, Connection::session()).await {
            Ok(Ok(bus)) => bus,
            Ok(Err(e)) => bail!(no_desktop(format!("the desktop could not be reached ({e})"))),
            Err(_) => bail!(no_desktop("the desktop does not answer")),
        };
        screenshot(&bus, limit).await
    })?;
    read_picture(&file)
}

/// Asks the portal for a picture and returns its file.
async fn screenshot(bus: &Connection, limit: Duration) -> anyhow::Result<PathBuf> {
    // The answer is a signal of an object whose name is known before, so that
    // it cannot come before it is waited for.
    let token = format!("newhelp{}", rand::random::<u64>());
    let own = bus.unique_name().context("the desktop's bus gave no name")?;
    let own = own.trim_start_matches(':').replace('.', "_");
    let expected = format!("{PORTAL_PATH}/request/{own}/{token}");
    let rule = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(PORTAL)?.interface(REQUEST)?;
    let mut answers = MessageStream::for_match_rule(rule.member("Response")?.build(), bus, Some(16)).await?;

    let options =
        HashMap::from([("handle_token", Value::from(token)), ("interactive", false.into()), ("modal", false.into())]);
    let waited = timeout(limit, async {
        let screenshot = Some("org.freedesktop.portal.Screenshot");
        // The first argument is this program's window: there is none.
        let request = bus.call_method(Some(PORTAL), PORTAL_PATH, screenshot, "Screenshot", &("", options)).await;
        let request = request.map_err(|e| {
            no_desktop(format!("this desktop gives no pictures of the screen (xdg-desktop-portal: {e})"))
        })?;
        // Old portals choose another name.
        let request: OwnedObjectPath = request.body().deserialize()?;
        while let Some(answer) = answers.next().await {
            let answer = answer?;
            let path = answer.header().path().map(|p| p.to_string()).unwrap_or_default();
            if path == expected || path == request.as_str() {
                return Ok(answer.body().deserialize::<(u32, HashMap<String, OwnedValue>)>()?);
            }
        }
        Err(no_desktop("the desktop went away"))
    });
    let (code, results) = match waited.await {
        Ok(r) => r?,
        Err(_) => {
            // The question, if there is one, goes away.
            let close = bus.call_method(Some(PORTAL), &*expected, Some(REQUEST), "Close", &());
            let _ = timeout(LOCK_LIMIT, close).await;
            bail!(no_desktop("nobody at the PC allowed the picture in time"));
        }
    };
    match code {
        0 => {}
        1 => bail!(no_desktop("the user at the PC did not allow the picture")),
        _ => bail!(no_desktop("the desktop gave no picture; it may be locked")),
    }
    let uri = results.get("uri").and_then(|u| u.downcast_ref::<&str>().ok()).context("the desktop named no picture")?;
    file_of(uri).with_context(|| format!("the desktop named a strange picture ({uri:?})"))
}

/// The path in a file:// address.
fn file_of(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    let path: Vec<u8> = percent_encoding::percent_decode_str(path).collect();
    (path.starts_with(b"/") && !path.contains(&0)).then(|| OsString::from_vec(path).into())
}

/// Reads the picture and deletes the file, which the desktop puts among the
/// user's own pictures.
fn read_picture(path: &Path) -> anyhow::Result<RgbImage> {
    // Without waiting, should it be no file.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::NOCTTY | OFlags::CLOEXEC;
    let file = rustix::fs::open(path, flags, Mode::empty()).context("the picture could not be opened")?;
    let file = File::from(file);
    let info = file.metadata()?;
    if !info.is_file() || info.len() > MAX_FILE {
        bail!("the picture is no plain file");
    }
    let mut data = Vec::new();
    file.take(MAX_FILE).read_to_end(&mut data)?;
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PICTURE_SIDE);
    limits.max_image_height = Some(MAX_PICTURE_SIDE);
    limits.max_alloc = Some(2 << 30);
    reader.limits(limits);
    let picture = reader.decode().context("the picture could not be read")?;
    // Only one that was made for this.
    if info.modified().is_ok_and(|t| t.elapsed().unwrap_or_default() < NEW) {
        let _ = std::fs::remove_file(path);
    }
    Ok(picture.into_rgb8())
}

/// Whether the user's screen is known to be locked: logind knows, if the
/// desktop tells it, or the desktop's screen saver.
pub fn is_locked() -> bool {
    let locked = block_on(async {
        let saver = async { saver_is_active(&Connection::session().await?).await };
        let (session, saver) = tokio::join!(timeout(LOCK_LIMIT, session_is_locked()), timeout(LOCK_LIMIT, saver));
        Ok(matches!(session, Ok(Ok(true))) || matches!(saver, Ok(Ok(true))))
    });
    locked.unwrap_or(false)
}

async fn session_is_locked() -> zbus::Result<bool> {
    const LOGIN: &str = "org.freedesktop.login1";
    let bus = Connection::system().await?;
    let manager = Proxy::new(&bus, LOGIN, "/org/freedesktop/login1", "org.freedesktop.login1.Manager").await?;
    let session: OwnedObjectPath = match std::env::var("XDG_SESSION_ID") {
        Ok(id) if !id.is_empty() => manager.call("GetSession", &(id,)).await?,
        _ => {
            // The one the user sees.
            let user: OwnedObjectPath = manager.call("GetUser", &(rustix::process::getuid().as_raw(),)).await?;
            let user = Proxy::new(&bus, LOGIN, user, "org.freedesktop.login1.User").await?;
            user.get_property::<(String, OwnedObjectPath)>("Display").await?.1
        }
    };
    Proxy::new(&bus, LOGIN, session, "org.freedesktop.login1.Session").await?.get_property("LockedHint").await
}

async fn saver_is_active(bus: &Connection) -> zbus::Result<bool> {
    let dbus = zbus::fdo::DBusProxy::new(bus).await?;
    for name in ["freedesktop", "gnome", "cinnamon", "mate", "xfce"] {
        let (name, path) = (format!("org.{name}.ScreenSaver"), format!("/org/{name}/ScreenSaver"));
        // Only one that runs: it is not to be started for this.
        if dbus.name_has_owner(name.as_str().try_into()?).await? {
            let answer = bus.call_method(Some(&*name), &*path, Some(&*name), "GetActive", &()).await;
            if answer.is_ok_and(|a| a.body().deserialize().unwrap_or(false)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::{super::super::NoDesktop, *};
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        sync::{
            atomic::{AtomicBool, Ordering::SeqCst},
            Arc,
        },
    };

    /// A D-Bus of its own, or `None` where there is no dbus-daemon.
    struct Bus(Child, String);

    impl Bus {
        fn start() -> Option<Bus> {
            let mut c = Command::new("dbus-daemon");
            c.args(["--session", "--nofork", "--nopidfile", "--print-address"]).stdout(Stdio::piped());
            let Ok(mut child) = c.spawn() else {
                eprintln!("skipped: no dbus-daemon here");
                return None;
            };
            let mut address = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Some(Bus(child, address.trim().into()))
        }

        async fn connect(&self) -> Connection {
            zbus::connection::Builder::address(&*self.1).unwrap().build().await.unwrap()
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// What the fake desktop does when asked for a picture.
    #[derive(Clone)]
    enum Answer {
        Picture(String),
        Code(u32),
        /// Under a name of its own, as old portals do.
        OldName(String),
        Never,
    }

    struct Portal {
        answer: Answer,
        closed: Arc<AtomicBool>,
    }

    struct Request(Arc<AtomicBool>);

    #[zbus::interface(name = "org.freedesktop.portal.Request")]
    impl Request {
        fn close(&self) {
            self.0.store(true, SeqCst);
        }
    }

    #[zbus::interface(name = "org.freedesktop.portal.Screenshot")]
    impl Portal {
        async fn screenshot(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] bus: &Connection,
            parent: String,
            options: HashMap<String, OwnedValue>,
        ) -> OwnedObjectPath {
            assert!(parent.is_empty() && options["interactive"].downcast_ref() == Ok(false));
            let sender = header.sender().unwrap().trim_start_matches(':').replace('.', "_");
            let token: &str = options["handle_token"].downcast_ref().unwrap();
            let mut path = format!("{PORTAL_PATH}/request/{sender}/{token}");
            if matches!(self.answer, Answer::OldName(_)) {
                path = format!("{PORTAL_PATH}/request/old");
            }
            bus.object_server().at(&*path, Request(self.closed.clone())).await.unwrap();
            // Before the method's own answer, which a desktop may do.
            let send = |path: String, code: u32, uri: Option<String>| async move {
                let results: HashMap<&str, Value> = uri.into_iter().map(|u| ("uri", u.into())).collect();
                bus.emit_signal(None::<&str>, path, REQUEST, "Response", &(code, results)).await.unwrap();
            };
            // Another program's answer is not taken for this one's.
            send(format!("{PORTAL_PATH}/request/1_9/other"), 0, Some("file:///other".into())).await;
            match &self.answer {
                Answer::Picture(uri) | Answer::OldName(uri) => send(path.clone(), 0, Some(uri.clone())).await,
                Answer::Code(code) => send(path.clone(), *code, None).await,
                Answer::Never => {}
            }
            OwnedObjectPath::try_from(path).unwrap()
        }
    }

    #[tokio::test]
    async fn pictures_from_the_desktop() {
        let Some(bus) = Bus::start() else { return };
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Bild schirm ä.png");
        let uri = format!("file://{}/Bild%20schirm%20%C3%A4.png", dir.path().display());
        let picture = RgbImage::from_fn(70, 40, |x, y| image::Rgb([x as u8, y as u8, 200]));
        let client = bus.connect().await;
        let short = Duration::from_millis(700);

        let e = screenshot(&client, short).await.unwrap_err();
        assert!(e.is::<NoDesktop>() && e.to_string().contains("gives no pictures"), "{e:#}");

        for (answer, want) in [
            (Answer::Picture(uri.clone()), Ok(())),
            (Answer::OldName(uri.clone()), Ok(())),
            (Answer::Code(1), Err("did not allow")),
            (Answer::Code(2), Err("may be locked")),
            (Answer::Code(0), Err("named no picture")),
            (Answer::Picture("http://example.org/x.png".into()), Err("strange picture")),
            (Answer::Never, Err("in time")),
        ] {
            picture.save(&file).unwrap();
            let closed = Arc::new(AtomicBool::new(false));
            let portal = bus.connect().await;
            let portal_object = Portal { answer: answer.clone(), closed: closed.clone() };
            portal.object_server().at(PORTAL_PATH, portal_object).await.unwrap();
            portal.request_name(PORTAL).await.unwrap();
            match (screenshot(&client, short).await, want) {
                (Ok(got), Ok(())) => {
                    assert_eq!(got, file);
                    assert_eq!(read_picture(&got).unwrap(), picture);
                    assert!(!file.exists(), "the file is left among the user's pictures");
                }
                (Err(e), Err(want)) => assert!(e.to_string().contains(want), "{e:#}"),
                (got, want) => panic!("{got:?}, not {want:?}"),
            }
            assert_eq!(closed.load(SeqCst), matches!(answer, Answer::Never));
            portal.close().await.unwrap();
        }
    }

    struct Saver(bool);

    #[zbus::interface(name = "org.gnome.ScreenSaver")]
    impl Saver {
        fn get_active(&self) -> bool {
            self.0
        }
    }

    #[tokio::test]
    async fn screen_savers() {
        let Some(bus) = Bus::start() else { return };
        let client = bus.connect().await;
        assert!(!saver_is_active(&client).await.unwrap());
        for active in [false, true] {
            let saver = bus.connect().await;
            saver.object_server().at("/org/gnome/ScreenSaver", Saver(active)).await.unwrap();
            saver.request_name("org.gnome.ScreenSaver").await.unwrap();
            assert_eq!(saver_is_active(&client).await.unwrap(), active);
            saver.close().await.unwrap();
        }
    }

    #[test]
    fn addresses() {
        for (uri, want) in [
            ("file:///a/b%20c", Some("/a/b c")),
            ("file://localhost/a", Some("/a")),
            ("file:///a%00b", None),
            ("file://other/a", None),
            ("/a", None),
            ("", None),
        ] {
            assert_eq!(file_of(uri), want.map(PathBuf::from), "{uri}");
        }
    }

    /// What is no new plain file with a picture is neither read nor deleted.
    #[test]
    fn strange_files() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name| dir.path().join(name);
        std::fs::write(at("text"), "no picture").unwrap();
        RgbImage::new(3, 3).save(at("old.png")).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        File::options().write(true).open(at("old.png")).unwrap().set_modified(old).unwrap();
        std::os::unix::fs::symlink(at("old.png"), at("link.png")).unwrap();
        assert!(Command::new("mkfifo").arg(at("fifo")).status().unwrap().success());
        for name in ["text", "link.png", "fifo", "missing", "."] {
            assert!(read_picture(&at(name)).is_err(), "{name}");
        }
        assert!(read_picture(&at("old.png")).is_ok());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
    }
}
