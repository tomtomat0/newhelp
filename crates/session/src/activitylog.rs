//! The helpee's plain-language activity log on disk: the lines the window
//! shows, each with the date and time, in activity.log. It is for the helpee
//! (or someone they trust) to read later what was done on the PC.

use chrono::{DateTime, Local};
use nh_core::i18n::tf;
use nh_platform::device;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

/// How large activity.log may grow before it is moved to activity.log.1
/// (replacing an older one) and started afresh.
const MAX_LOG: u64 = 1 << 20;
/// How large it may grow when it cannot be moved: nothing more is written to
/// it after that.
const LIMIT_LOG: u64 = 2 << 20;
/// How many lines wait for the writer; more are dropped.
const QUEUE: usize = 256;

const LOG_NAME: &str = "activity.log";
const OLD_LOG_NAME: &str = "activity.log.1";
const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// What is logged where, and the checks; tests change it.
struct Config {
    dir: PathBuf,
    /// The language of the line about dropped lines.
    lang: String,
    /// Rotate at `max`; stop writing at `limit` if rotating fails.
    max: AtomicU64,
    limit: AtomicU64,
    now: fn() -> DateTime<Local>,
    /// The folder's owner and access, and a new activity.log's owner (none if
    /// "": tests can't set it).
    #[cfg_attr(not(windows), allow(dead_code))]
    sddl: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    file_sddl: String,
    #[cfg_attr(not(windows), allow(dead_code))]
    trusted: device::Trusted,
    /// The user the folder and activity.log must belong to.
    #[cfg(not(windows))]
    owner: u32,
    /// Runs in the writer before each item.
    hook: Option<Box<dyn Fn() + Send + Sync>>,
}

/// What the writer and the log share.
struct Shared {
    config: Config,
    /// close() has been called: add() does nothing.
    closed: AtomicBool,
    /// The folder or a file was unsafe: nothing more is logged.
    off: AtomicBool,
    /// Lines dropped because the queue was full, not yet noted.
    dropped: AtomicU64,
}

enum Item {
    Line(String),
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
    Stop(mpsc::Sender<()>),
}

/// The activity log in a folder.
///
/// Writing it never fails or holds up a session: [`ActivityLog::add`] only
/// queues the line for a writer thread that does all file work, and drops it
/// if the queue is full; errors are dropped.
///
/// The helper runs elevated and the folder is in %ProgramData%, which users
/// can write to, so it is careful not to be redirected: it makes the folder
/// with [`device::DATA_DIR_SDDL`], and if the folder is already there it must
/// be a real folder owned by Administrators or SYSTEM (its access is then
/// reset). It then keeps the folder open for the whole run, so it cannot be
/// renamed, deleted or replaced, and opens and renames the log files relative
/// to that handle. activity.log and activity.log.1 must not be links, and
/// activity.log must be owned by Administrators or SYSTEM. Otherwise nothing
/// is logged for the rest of the run.
///
/// On Linux the folder and the files are root's in the same way; everybody
/// may read them.
pub struct ActivityLog {
    shared: Arc<Shared>,
    tx: SyncSender<Item>,
    /// The writer's end, until the first line starts it.
    rx: std::sync::Mutex<Option<Receiver<Item>>>,
}

impl ActivityLog {
    /// The log in `dir` (see [`device::data_dir`]), which is made, inside its
    /// existing parent, when the first line is written. `lang` ("de" or "en")
    /// is the language of the line saying that lines were dropped.
    pub fn new(dir: impl Into<PathBuf>, lang: &str) -> ActivityLog {
        ActivityLog::with(Config {
            dir: dir.into(),
            lang: lang.into(),
            max: MAX_LOG.into(),
            limit: LIMIT_LOG.into(),
            now: Local::now,
            sddl: device::DATA_DIR_SDDL.into(),
            file_sddl: device::OWNER_SDDL.into(),
            trusted: device::trusted_owners(),
            #[cfg(not(windows))]
            owner: 0,
            hook: None,
        })
    }

    fn with(config: Config) -> ActivityLog {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let shared = Shared { config, closed: false.into(), off: false.into(), dropped: 0.into() };
        ActivityLog { shared: Arc::new(shared), tx, rx: Some(rx).into() }
    }

    /// Queues `line`, after the date and time, for activity.log and returns at
    /// once; a line that finds the queue full is dropped (and counted).
    pub fn add(&self, line: &str) {
        if self.shared.off.load(SeqCst) || self.shared.closed.load(SeqCst) {
            return;
        }
        self.start();
        if let Err(TrySendError::Full(_)) = self.tx.try_send(Item::Line(self.shared.stamp(line))) {
            self.shared.dropped.fetch_add(1, SeqCst);
        }
    }

    /// Starts the writer if it is not running yet.
    fn start(&self) {
        if let Some(rx) = self.rx.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let shared = self.shared.clone();
            // Without a thread there is no log, as with any other error.
            let _ =
                thread::Builder::new().name("activity log".into()).spawn(move || Writer { shared, dir: None }.run(rx));
        }
    }

    /// Writes the lines queued so far, waiting at most `limit`, then stops the
    /// writer, which lets go of the folder. `add` does nothing afterwards. If
    /// the writer is stuck (on a file another process holds), this returns
    /// after `limit` without it: the process is about to exit and Windows
    /// closes the handles.
    pub fn close(&self, limit: Duration) {
        if self.shared.closed.swap(true, SeqCst) {
            return;
        }
        if self.rx.lock().unwrap_or_else(|e| e.into_inner()).take().is_some() {
            return; // never started: nothing to write
        }
        let deadline = Instant::now() + limit;
        let (done_tx, done) = mpsc::channel();
        let mut item = Item::Stop(done_tx);
        while let Err(TrySendError::Full(i)) = self.tx.try_send(item) {
            if Instant::now() >= deadline {
                return; // the queue is full and does not move
            }
            item = i;
            thread::sleep(Duration::from_millis(5));
        }
        let _: Result<(), RecvTimeoutError> = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }

    /// Waits until the lines queued so far are written.
    #[cfg(test)]
    fn flush(&self) {
        self.start();
        let (tx, done) = mpsc::channel();
        self.tx.send(Item::Flush(tx)).unwrap();
        done.recv().unwrap();
    }
}

impl Shared {
    fn stamp(&self, line: &str) -> String {
        format!("{}  {line}{LINE_END}", (self.config.now)().format("%Y-%m-%d %H:%M:%S"))
    }
}

/// Why a line could not be written.
enum LogError {
    /// The log folder or a log file is not what the helper made: a link
    /// (junction, symbolic link, hard link), or owned by someone other than
    /// Administrators or SYSTEM. The log is then off for the run.
    Unsafe,
    /// Anything else: only this line is lost.
    Io,
}

impl From<std::io::Error> for LogError {
    fn from(_: std::io::Error) -> Self {
        LogError::Io
    }
}

/// The writer thread.
struct Writer {
    shared: Arc<Shared>,
    /// The folder, once it has been checked, held open.
    dir: Option<os::Dir>,
}

impl Writer {
    /// Writes the queued lines until the log is closed or dropped. Once the
    /// queue is empty (and before a flush is answered), it notes how many
    /// lines were dropped since the last such note.
    fn run(mut self, rx: Receiver<Item>) {
        while let Ok(first) = rx.recv() {
            let mut item = Ok(first);
            loop {
                if let Some(hook) = self.shared.config.hook.as_ref().filter(|_| item.is_ok()) {
                    hook();
                }
                match item {
                    Ok(Item::Line(text)) => self.write_line(&text),
                    #[cfg(test)]
                    Ok(Item::Flush(done)) => {
                        self.note_dropped();
                        let _ = done.send(());
                    }
                    Ok(Item::Stop(done)) => {
                        self.note_dropped();
                        self.dir = None;
                        let _ = done.send(());
                        return;
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => {
                        self.note_dropped();
                        break;
                    }
                }
                item = rx.try_recv();
            }
        }
    }

    /// Writes `text` unless the log is off; an unsafe folder or file turns it
    /// off.
    fn write_line(&mut self, text: &str) {
        if self.shared.off.load(SeqCst) {
            return;
        }
        if let Err(LogError::Unsafe) = self.write(text) {
            self.shared.off.store(true, SeqCst);
            self.dir = None;
        }
    }

    /// Writes a line saying how many lines were dropped since the last such
    /// line, if any were.
    fn note_dropped(&mut self) {
        let n = self.shared.dropped.swap(0, SeqCst);
        if n > 0 {
            let line = self.shared.stamp(&tf(&self.shared.config.lang, "log_dropped", &[&n]));
            self.write_line(&line);
        }
    }

    /// Appends `text` to activity.log, moving it to activity.log.1 first if it
    /// would grow past its cap.
    fn write(&mut self, text: &str) -> Result<(), LogError> {
        let config = &self.shared.config;
        let dir = match &mut self.dir {
            Some(dir) => dir,
            none => none.insert(os::Dir::open(config)?),
        };
        let (mut f, size) = dir.open_log(config)?;
        let grown = size + text.len() as u64;
        if size > 0 && grown > config.max.load(SeqCst) {
            dir.check_not_link(OLD_LOG_NAME)?;
            let renamed = dir.rename(&f, OLD_LOG_NAME);
            drop(f);
            if renamed.is_err() && grown > config.limit.load(SeqCst) {
                return Err(LogError::Io);
            }
            f = dir.open_log(config)?.0;
        }
        Ok(std::io::Write::write_all(&mut f, text.as_bytes())?)
    }
}

#[cfg(windows)]
mod os {
    use super::{Config, LogError, LOG_NAME};
    use nh_platform::{
        device::{self, win},
        winutil::SecurityDescriptor,
    };
    use std::{fs::File, io, os::windows::io::OwnedHandle};
    use windows_sys::{
        Wdk::Storage::FileSystem::{FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF},
        Win32::{
            Foundation::{STATUS_FILE_IS_A_DIRECTORY, STATUS_OBJECT_NAME_NOT_FOUND},
            Storage::FileSystem::{
                DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
                READ_CONTROL,
            },
        },
    };

    impl From<device::Error> for LogError {
        fn from(e: device::Error) -> Self {
            match e {
                device::Error::Unsafe(_) => LogError::Unsafe,
                _ => LogError::Io,
            }
        }
    }

    /// The log's folder, held open without following links.
    pub struct Dir(OwnedHandle);

    impl Dir {
        pub fn open(c: &Config) -> Result<Dir, LogError> {
            Ok(Dir(win::open_trusted_dir(&c.dir, &c.sddl, true, &*c.trusted)?))
        }

        /// Opens activity.log to append to it, making it if it is not there,
        /// and returns its size. It must be a plain file with one name and a
        /// trusted owner.
        pub fn open_log(&self, c: &Config) -> Result<(File, u64), LogError> {
            // A new activity.log is owned by Administrators (an owner only:
            // its access is inherited from the folder), whatever the "default
            // owner" policy would give it: the check below requires that.
            let sd = match &*c.file_sddl {
                "" => None,
                sddl => Some(SecurityDescriptor::parse(sddl)?),
            };
            let access = FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | DELETE;
            let h = win::open_rel(
                &self.0,
                LOG_NAME,
                access,
                FILE_SHARE_READ,
                FILE_OPEN_IF,
                FILE_NON_DIRECTORY_FILE,
                sd.as_ref(),
            );
            let h = h.map_err(|e| if e.0 == STATUS_FILE_IS_A_DIRECTORY { LogError::Unsafe } else { LogError::Io })?;
            let info = win::check_plain_file(&h, LOG_NAME, &*c.trusted)?;
            Ok((h.into(), u64::from(info.nFileSizeHigh) << 32 | u64::from(info.nFileSizeLow)))
        }

        /// Fails if `name` is there and a junction or symbolic link.
        pub fn check_not_link(&self, name: &str) -> Result<(), LogError> {
            use std::os::windows::fs::MetadataExt;
            let h = match win::open_rel(&self.0, name, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_OPEN, 0, None) {
                Err(e) if e.0 == STATUS_OBJECT_NAME_NOT_FOUND => return Ok(()),
                r => r.map_err(io::Error::from)?,
            };
            if File::from(h).metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(LogError::Unsafe);
            }
            Ok(())
        }

        /// Renames the open activity.log, replacing a file of that name.
        pub fn rename(&self, f: &File, name: &str) -> io::Result<()> {
            win::rename_into(f, &self.0, name)
        }
    }
}

#[cfg(not(windows))]
#[path = "activitylog/linux.rs"]
mod os;

#[cfg(test)]
impl ActivityLog {
    /// A log whose writer waits until the other half is dropped.
    pub fn stuck() -> (ActivityLog, mpsc::Sender<()>) {
        let (release, wait) = mpsc::channel::<()>();
        let log = tests::log_in(&tempfile::tempdir().unwrap(), |c| c.hook = Some(tests::wait_for(wait)));
        (log, release)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::{fs, path::Path};

    /// A log in `base`/NewHelp whose clock stands still. On Windows the user
    /// running the tests, who may have no administrator rights, is trusted
    /// and has access to the folder.
    pub fn log_in(base: &tempfile::TempDir, edit: impl FnOnce(&mut Config)) -> ActivityLog {
        #[cfg(windows)]
        let user = crate::host::user_sid();
        #[cfg(not(windows))]
        let user = String::new();
        let mut c = Config {
            dir: base.path().join("NewHelp"),
            lang: "de".into(),
            max: MAX_LOG.into(),
            limit: LIMIT_LOG.into(),
            now: || Local.with_ymd_and_hms(2026, 11, 25, 9, 30, 5).unwrap(),
            sddl: format!("{}(A;OICI;FA;;;{user})", device::DATA_DIR_DACL),
            file_sddl: String::new(),
            trusted: Arc::new(move |sid| sid == user || device::trusted_sid(sid)),
            #[cfg(not(windows))]
            owner: rustix::process::geteuid().as_raw(),
            hook: None,
        };
        edit(&mut c);
        ActivityLog::with(c)
    }

    /// A hook that waits until `wait`'s sender is dropped.
    pub fn wait_for(wait: mpsc::Receiver<()>) -> Box<dyn Fn() + Send + Sync> {
        let wait = std::sync::Mutex::new(wait);
        Box::new(move || {
            let _ = wait.lock().unwrap().recv();
        })
    }

    impl ActivityLog {
        fn lines(&self, lines: &[&str]) {
            lines.iter().for_each(|l| self.add(l));
            self.flush();
        }

        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.shared.config.dir.join(name)).unwrap_or_default()
        }

        fn is_off(&self) -> bool {
            self.shared.off.load(SeqCst)
        }
    }

    const CLOSE: Duration = Duration::from_secs(5);

    #[test]
    fn production_values() {
        let c = &ActivityLog::new("x", "en").shared.config;
        assert_eq!((&*c.sddl, &*c.file_sddl), (device::DATA_DIR_SDDL, device::OWNER_SDDL));
        assert_eq!((c.max.load(SeqCst), c.limit.load(SeqCst)), (1 << 20, 2 << 20));
        #[cfg(windows)]
        assert!((c.trusted)(device::SID_SYSTEM) && !(c.trusted)("S-1-1-0"));
        #[cfg(not(windows))]
        assert_eq!(c.owner, 0);
    }

    #[test]
    fn lines_and_rotation() {
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |_| ());
        l.lines(&["Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).", "Geprüft: Drucker"]);
        let want = "2026-11-25 09:30:05  Sitzung mit Tom begonnen (automatisch – Änderungen ohne Rückfrage).\n\
                    2026-11-25 09:30:05  Geprüft: Drucker\n"
            .replace('\n', LINE_END);
        assert_eq!(l.read(LOG_NAME), want);
        // The next line does not fit: the old file moves, replacing an older one.
        l.shared.config.max.store(want.len() as u64 + 10, SeqCst);
        l.lines(&[r"Datei gelesen: C:\x"]);
        assert_eq!(l.read(OLD_LOG_NAME), want);
        assert_eq!(l.read(LOG_NAME), format!("2026-11-25 09:30:05  Datei gelesen: C:\\x{LINE_END}"));
        assert!(!Path::new(OLD_LOG_NAME).exists()); // not in the current folder
        l.shared.config.max.store(50, SeqCst);
        l.lines(&["xxxxxxxxxxxxxxxxxxxx"]);
        assert!(l.read(OLD_LOG_NAME).contains("Datei gelesen") && !l.read(OLD_LOG_NAME).contains("Drucker"));
        l.close(CLOSE);
    }

    /// When the log cannot be moved it grows to its limit and no further.
    #[test]
    fn rotation_fails() {
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |c| (c.max, c.limit) = (10.into(), 120.into()));
        l.lines(&["first"]);
        fs::create_dir(l.shared.config.dir.join(OLD_LOG_NAME)).unwrap(); // a folder can't be replaced
        l.lines(&["0123456789"; 10]);
        let n = l.read(LOG_NAME).len();
        assert!((80..=120).contains(&n) && !l.is_off(), "{n}");
        l.close(CLOSE);
    }

    /// Makes `link` a link to the folder `target`; false if that can't be done here.
    fn link_folder(link: &Path, target: &Path) -> bool {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        let _ = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).args([link, target]).output();
        let made = fs::symlink_metadata(link).is_ok_and(|m| m.is_symlink());
        if !made {
            eprintln!("skipped: no junctions here");
        }
        made
    }

    /// Nothing is written through a link; the log is off for the run.
    #[test]
    fn links_are_not_followed() {
        let target = tempfile::tempdir().unwrap();
        let empty = || fs::read_dir(target.path()).unwrap().count() == 0;

        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |_| ());
        if !link_folder(&l.shared.config.dir, target.path()) {
            return;
        }
        l.lines(&["line", "line"]);
        assert!(l.is_off() && empty());

        for name in [LOG_NAME, OLD_LOG_NAME] {
            let base = tempfile::tempdir().unwrap();
            let l = log_in(&base, |_| ());
            l.lines(&["first"]);
            let link = l.shared.config.dir.join(name);
            let _ = fs::remove_file(&link);
            assert!(link_folder(&link, target.path()));
            l.shared.config.max.store(10, SeqCst); // the next line rotates
            l.lines(&["line"]);
            assert!(l.is_off() && empty(), "{name}");
            assert!(name == LOG_NAME || l.read(LOG_NAME).contains("first"));
            l.close(CLOSE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn hard_link_and_foreign_folder() {
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |_| ());
        l.lines(&["first"]);
        let (log, other) = (l.shared.config.dir.join(LOG_NAME), base.path().join("system.ini"));
        fs::write(&other, "keep").unwrap();
        fs::remove_file(&log).unwrap();
        fs::hard_link(&other, &log).unwrap();
        l.lines(&["line"]);
        assert!(l.is_off() && fs::read_to_string(&other).unwrap() == "keep");
        l.close(CLOSE);

        // An existing folder of someone who is not trusted.
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |c| c.trusted = Arc::new(|_| false));
        fs::create_dir(&l.shared.config.dir).unwrap();
        l.lines(&["line"]);
        assert!(l.is_off() && fs::read_dir(&l.shared.config.dir).unwrap().count() == 0);
        // One of someone who is.
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |_| ());
        fs::create_dir(&l.shared.config.dir).unwrap();
        l.lines(&["line"]);
        assert!(!l.is_off() && l.read(LOG_NAME).contains("line"));
        l.close(CLOSE);
    }

    #[cfg(not(windows))]
    #[test]
    fn whose_files() {
        use std::os::unix::fs::{lchown, MetadataExt, PermissionsExt};
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().mode() & 0o7777;
        let setup = |edit: &dyn Fn(&Path)| {
            let base = tempfile::tempdir().unwrap();
            let l = log_in(&base, |_| ());
            fs::create_dir(&l.shared.config.dir).unwrap();
            edit(&l.shared.config.dir);
            l.lines(&["line"]);
            (l, base)
        };
        // Too much access is taken away.
        let (l, _base) = setup(&|dir| {
            fs::write(dir.join(LOG_NAME), "old\n").unwrap();
            fs::set_permissions(dir.join(LOG_NAME), fs::Permissions::from_mode(0o666)).unwrap();
            fs::set_permissions(dir, fs::Permissions::from_mode(0o777)).unwrap();
        });
        let dir = &l.shared.config.dir;
        assert!(!l.is_off() && l.read(LOG_NAME).starts_with("old\n2026") && l.read(LOG_NAME).ends_with("line\n"));
        assert_eq!((mode(dir), mode(&dir.join(LOG_NAME))), (0o755, 0o644));

        // A second name, a pipe, a folder.
        let (l, base) = setup(&|dir| {
            fs::write(dir.with_file_name("other"), "keep").unwrap();
            fs::hard_link(dir.with_file_name("other"), dir.join(LOG_NAME)).unwrap();
        });
        assert!(l.is_off() && fs::read(base.path().join("other")).unwrap() == b"keep");
        let fifo = |dir: &Path| {
            assert!(std::process::Command::new("mkfifo").arg(dir.join(LOG_NAME)).status().unwrap().success());
        };
        assert!(setup(&fifo).0.is_off());
        assert!(setup(&|dir| fs::create_dir(dir.join(LOG_NAME)).unwrap()).0.is_off());

        if !rustix::process::geteuid().is_root() {
            eprintln!("skipped: not root");
            return;
        }
        // Another user's folder or file.
        let (l, _base) = setup(&|dir| lchown(dir, Some(1234), None).unwrap());
        assert!(l.is_off() && fs::read_dir(&l.shared.config.dir).unwrap().count() == 0);
        let (l, _base) = setup(&|dir| {
            fs::write(dir.join(LOG_NAME), "").unwrap();
            lchown(dir.join(LOG_NAME), Some(1234), None).unwrap();
        });
        assert!(l.is_off() && l.read(LOG_NAME).is_empty());
    }

    /// The folder is held: it cannot be renamed away and replaced meanwhile.
    #[cfg(windows)]
    #[test]
    fn folder_is_held() {
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |_| ());
        l.lines(&["first"]);
        let (dir, moved) = (&l.shared.config.dir, base.path().join("moved"));
        assert!(fs::rename(dir, &moved).is_err());
        assert!(fs::remove_dir(dir).is_err());
        l.lines(&["second"]);
        assert!(l.read(LOG_NAME).contains("first") && l.read(LOG_NAME).contains("second"));
        l.close(CLOSE);
        fs::rename(dir, &moved).unwrap();
    }

    #[test]
    fn closing() {
        let base = tempfile::tempdir().unwrap();
        let l = log_in(&base, |_| ());
        (0..20).for_each(|i| l.add(&format!("line {i}")));
        l.close(CLOSE);
        let all = l.read(LOG_NAME);
        assert!(all.lines().count() == 20 && all.contains("line 19"), "{all:?}");
        l.add("after");
        l.close(CLOSE);
        assert_eq!(l.read(LOG_NAME), all);

        let start = Instant::now();
        let never = ActivityLog::new(base.path().join("never"), "en");
        never.close(CLOSE);
        never.add("x");
        assert!(start.elapsed() < CLOSE / 2 && !base.path().join("never").exists());

        // A stuck writer is not waited for longer than asked, whether the
        // queue is full or not.
        for lines in [1, QUEUE + 1] {
            let (l, _release) = ActivityLog::stuck();
            (0..lines).for_each(|_| l.add("line"));
            let start = Instant::now();
            l.close(Duration::from_millis(200));
            assert!((200..2000).contains(&start.elapsed().as_millis()));
        }
    }

    /// Adding never waits: lines beyond the queue are dropped, and a line says
    /// how many once there is room again.
    #[test]
    fn dropped_lines_are_noted() {
        let base = tempfile::tempdir().unwrap();
        let (release, wait) = mpsc::channel::<()>();
        let l = log_in(&base, |c| c.hook = Some(wait_for(wait)));
        (0..QUEUE + 50).for_each(|_| l.add("line"));
        let n = l.shared.dropped.load(SeqCst);
        assert!(n == 49 || n == 50, "{n}");
        drop(release);
        l.flush();
        let (log, note) = (l.read(LOG_NAME), format!("({n} Zeilen wurden nicht aufgezeichnet){LINE_END}"));
        assert!(log.ends_with(&note) && log.matches(&note).count() == 1, "{log}");
        assert_eq!(l.shared.dropped.load(SeqCst), 0);
        l.close(CLOSE);
    }
}
