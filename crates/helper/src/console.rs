//! The helpee's console window, behind `--console`: it shows the code, asks
//! whether to allow the supporter and lists what happens, in German or
//! English. It has no screen view.

use anyhow::Context;
use async_trait::async_trait;
use chrono::Local;
use nh_core::{
    i18n::{t, tf},
    proto::Mode,
};
use nh_session::{activity_text, mode_text, text::supporter_name, ActivityKind, Reach, Ui};
use std::{
    fmt::Display,
    io::{self, BufRead, BufReader, Read, Write},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        Arc, Mutex, MutexGuard,
    },
};
use tokio::sync::oneshot;

/// The text under a code that says who can use it.
pub fn code_hint(reach: Reach) -> &'static str {
    match reach {
        Reach::Everywhere => "code_hint",
        Reach::LanNoRelay => "code_hint_lan_only",
        Reach::LanRelayDown => "code_hint_lan",
    }
}

/// Picks the text above each code.
#[derive(Debug, Default)]
pub struct CodeTitle(Option<(String, Reach, &'static str)>);

impl CodeTitle {
    /// Every code after the first follows a failed attempt, so it is
    /// introduced as a new one, except one that replaces a code for the local
    /// network because the relay answers again. A code shown again (it works
    /// somewhere else now) keeps its title.
    pub fn next(&mut self, code: &str, reach: Reach) -> &'static str {
        let title = match &self.0 {
            None => "code_title",
            Some((_, Reach::LanRelayDown, _)) if reach == Reach::Everywhere => "code_title",
            Some((old, _, title)) if old == code => title,
            Some(_) => "wrong_code",
        };
        self.0 = Some((code.into(), reach, title));
        title
    }
}

pub struct ConsoleUi {
    lang: String,
    input: Input,
    out: Mutex<Box<dyn Write + Send>>,
    title: Mutex<CodeTitle>,
    mode: Mutex<Mode>,
    ended: AtomicBool,
}

impl ConsoleUi {
    /// `flush` discards the keys typed so far, so an Enter pressed while the
    /// code was shown can't answer a question.
    pub fn new(
        lang: &str,
        input: impl Read + Send + 'static,
        flush: impl Fn() + Send + Sync + 'static,
        out: impl Write + Send + 'static,
    ) -> ConsoleUi {
        ConsoleUi {
            lang: lang.into(),
            input: Input {
                reader: Arc::new(Mutex::new(BufReader::new(Box::new(input)))),
                flush: Box::new(flush),
                pending: tokio::sync::Mutex::new(None),
                reads: AtomicU32::new(0),
            },
            out: Mutex::new(Box::new(out)),
            title: Mutex::default(),
            mode: Mutex::new(Mode::Supervised),
            ended: AtomicBool::new(false),
        }
    }

    fn print(&self, text: &str) {
        let mut out = lock(&self.out);
        // Nobody is left to tell if it fails.
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    }

    /// Prints `text` on a line of its own.
    pub fn line(&self, text: &str) {
        self.print(&format!("{text}\n"));
    }

    /// Prints the text for `key` on a line of its own.
    pub fn say(&self, key: &str, args: &[&dyn Display]) {
        self.line(&tf(&self.lang, key, args));
    }

    pub fn show_code(&self, code: &str, reach: Reach) {
        let title = t(&self.lang, lock(&self.title).next(code, reach));
        self.line(&format!("\n{title}\n\n    {code}\n\n{}", t(&self.lang, code_hint(reach))));
    }

    /// What an answer to the Allow question means: y or yes allows and n or no
    /// denies, in German also j or ja and nein. `None` is neither.
    fn answer(&self, line: &str) -> Option<bool> {
        let german = self.lang == "de";
        match line.trim().to_lowercase().as_str() {
            "y" | "yes" => Some(true),
            "n" | "no" => Some(false),
            "j" | "ja" if german => Some(true),
            "nein" if german => Some(false),
            _ => None,
        }
    }

    /// Whether the session's end has been shown.
    pub fn has_ended(&self) -> bool {
        self.ended.load(SeqCst)
    }

    /// Waits until the helpee presses Enter, so the last message can be read
    /// before the window closes.
    pub async fn wait_enter(&self) {
        self.line(&format!("\n{}", t(&self.lang, "press_enter")));
        self.input.start().await;
        let _ = self.input.read_line().await;
    }

    /// [`nh_session::Deps::wait_retry`]: says that several attempts failed and
    /// waits until the helpee presses Enter for a new code. An error at the end
    /// of input.
    pub async fn wait_retry(&self) -> anyhow::Result<()> {
        self.line(&format!("\n{}", t(&self.lang, "retry_wait")));
        self.input.start().await;
        self.input.read_line().await.context("no input")?;
        Ok(())
    }
}

#[async_trait]
impl Ui for ConsoleUi {
    /// Waits for a line typed after the question. An unclear answer (also an
    /// empty line) asks again; the end of the input denies.
    async fn ask_allow(&self, supporter: &str, mode: Mode) -> bool {
        /// Says so if the question is dropped, because the supporter left or
        /// the helper is closing, rather than leave it on the screen.
        struct Open<'a>(Option<&'a ConsoleUi>);
        impl Drop for Open<'_> {
            fn drop(&mut self) {
                if let Some(ui) = self.0 {
                    ui.line(&format!("\n{}", t(&ui.lang, "ended")));
                }
            }
        }
        *lock(&self.mode) = mode;
        let mut open = Open(Some(self));
        let mut fresh = self.input.start().await;
        let allow = loop {
            let question = tf(&self.lang, "allow_q", &[&supporter_name(supporter), &mode_text(&self.lang, mode)]);
            self.print(&format!("\n{question} "));
            let Ok(line) = self.input.read_line().await else { break false };
            if let (true, Some(allow)) = (std::mem::replace(&mut fresh, true), self.answer(&line)) {
                break allow;
            }
        };
        open.0 = None;
        allow
    }

    /// The end is shown by `ended`. There is no End session button here, so the
    /// connected line says to close the window.
    fn activity(&self, kind: ActivityKind, detail: &str) {
        let line = match kind {
            ActivityKind::Connected => tf(&self.lang, "connected_console", &[&supporter_name(detail)]),
            _ => match activity_text(&self.lang, *lock(&self.mode), kind, detail) {
                Some(line) => line,
                None => return,
            },
        };
        self.line(&format!("{}  {line}", Local::now().format("%H:%M")));
    }

    fn ended(&self, _reason: &str) {
        self.ended.store(true, SeqCst);
        self.line(&format!("\n{}", t(&self.lang, "ended")));
    }

    fn screen_view_on(&self) -> bool {
        false
    }

    async fn ask_screen_view(&self, _supporter: &str, _note: &str) -> bool {
        false
    }

    /// For the lines after it; the one saying so comes as an activity.
    fn mode_changed(&self, mode: Mode) {
        *lock(&self.mode) = mode;
    }
}

type Line = io::Result<String>;

/// Reads lines on threads of their own, one at a time. A read whose question
/// is dropped goes on, and the next question gets its line.
struct Input {
    reader: Arc<Mutex<BufReader<Box<dyn Read + Send>>>>,
    flush: Box<dyn Fn() + Send + Sync>,
    pending: tokio::sync::Mutex<Option<oneshot::Receiver<Line>>>,
    reads: AtomicU32,
}

impl Input {
    /// Discards what was typed so far. False if a read is still waiting from
    /// an earlier question: what its line begins with may have been typed
    /// before now.
    async fn start(&self) -> bool {
        (self.flush)();
        if self.pending.lock().await.is_some() {
            return false;
        }
        let mut reader = lock(&self.reader);
        let old = reader.buffer().len();
        reader.consume(old);
        true
    }

    /// The next line; an error at the end of the input, unless there is text
    /// before it.
    async fn read_line(&self) -> Line {
        let mut pending = self.pending.lock().await;
        if pending.is_none() {
            let (tx, rx) = oneshot::channel();
            let reader = self.reader.clone();
            let n = self.reads.fetch_add(1, SeqCst);
            std::thread::Builder::new().name(format!("input {n}")).spawn(move || {
                let mut line = Vec::new();
                let read = lock(&reader).read_until(b'\n', &mut line);
                let _ = tx.send(match read {
                    Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(_) => Ok(String::from_utf8_lossy(&line).into_owned()),
                    Err(e) => Err(e),
                });
            })?;
            *pending = Some(rx);
        }
        let line = match pending.as_mut() {
            Some(rx) => rx.await.unwrap_or_else(|_| Err(io::ErrorKind::UnexpectedEof.into())),
            None => Err(io::ErrorKind::UnexpectedEof.into()),
        };
        *pending = None;
        line
    }
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub use os::open;

/// The terminal this program was started in, also through sudo.
#[cfg(not(windows))]
mod os {
    use super::ConsoleUi;
    use rustix::termios::{tcflush, QueueSelector};
    use std::{fs::OpenOptions, io};

    /// The second value is what to keep while the console is used; there is
    /// nothing to restore here.
    pub fn open(lang: &str) -> io::Result<(ConsoleUi, ())> {
        let input = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
        let (keys, out) = (input.try_clone()?, input.try_clone()?);
        let flush = move || {
            let _ = tcflush(&keys, QueueSelector::IFlush);
        };
        Ok((ConsoleUi::new(lang, input, flush, out), ()))
    }
}

/// The console of this program without one.
#[cfg(windows)]
mod os {
    use super::ConsoleUi;
    use nh_platform::winutil::check;
    use std::{
        fs::{File, OpenOptions},
        io,
        os::windows::io::AsRawHandle,
    };
    use windows_sys::Win32::{
        Globalization::CP_UTF8,
        System::Console::{
            AllocConsole, AttachConsole, FlushConsoleInputBuffer, GetConsoleOutputCP, SetConsoleOutputCP,
            ATTACH_PARENT_PROCESS,
        },
    };

    /// Puts the console's code page back when dropped.
    pub struct CodePage(u32);

    impl Drop for CodePage {
        fn drop(&mut self) {
            // SAFETY: no pointers.
            unsafe { SetConsoleOutputCP(self.0) };
        }
    }

    /// Gives this GUI program a console, that of the program that started it
    /// if it has one, else a new one, and switches its output to UTF-8 so that
    /// umlauts print correctly.
    pub fn open(lang: &str) -> io::Result<(ConsoleUi, CodePage)> {
        // SAFETY: no pointers.
        unsafe {
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                AllocConsole(); // fails if there is one already, which will do
            }
        }
        let console = |name| OpenOptions::new().read(true).write(true).open(name);
        let (input, out): (File, File) = (console("CONIN$")?, console("CONOUT$")?);
        // SAFETY: no pointers.
        let old = CodePage(unsafe { GetConsoleOutputCP() });
        // SAFETY: as above.
        let _ = check(unsafe { SetConsoleOutputCP(CP_UTF8) });
        let keys = input.try_clone()?;
        // SAFETY: `keys` is an open console input.
        let flush = move || drop(check(unsafe { FlushConsoleInputBuffer(keys.as_raw_handle()) }));
        Ok((ConsoleUi::new(lang, input, flush, out), old))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, sync::mpsc, time::Duration};
    use ActivityKind::*;

    #[derive(Clone, Default)]
    struct Out(Arc<Mutex<Vec<u8>>>);

    impl Write for Out {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Out {
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut self.0.lock().unwrap())).unwrap()
        }
    }

    fn console(lang: &str, input: &str) -> (ConsoleUi, Out) {
        let out = Out::default();
        (ConsoleUi::new(lang, Cursor::new(input.to_string()), || (), out.clone()), out)
    }

    /// An input nobody types on until something is sent.
    struct Keyboard(mpsc::Receiver<&'static str>);

    impl Read for Keyboard {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            let Ok(s) = self.0.recv() else { return Ok(0) };
            b[..s.len()].copy_from_slice(s.as_bytes());
            Ok(s.len())
        }
    }

    /// An input that has stale keys until it is flushed.
    #[derive(Clone)]
    struct Stale(Arc<AtomicBool>, Cursor<&'static str>, Cursor<&'static str>);

    impl Read for Stale {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if self.0.load(SeqCst) {
                self.2.read(b)
            } else {
                self.1.read(b)
            }
        }
    }

    fn stale(lang: &str, old: &'static str, fresh: &'static str) -> (ConsoleUi, Arc<AtomicBool>, Out) {
        let (flushed, out) = (Arc::new(AtomicBool::new(false)), Out::default());
        let input = Stale(flushed.clone(), Cursor::new(old), Cursor::new(fresh));
        let flush = flushed.clone();
        (ConsoleUi::new(lang, input, move || flush.store(true, SeqCst), out.clone()), flushed, out)
    }

    #[tokio::test]
    async fn answers() {
        for (lang, input, want) in [
            ("de", "J\r\n", true),
            ("de", " JA \r\n", true),
            ("de", "y\n", true),
            ("de", "YES\n", true),
            ("de", "n\n", false),
            ("de", "Nein\n", false),
            ("de", "no\n", false),
            ("de", "", false),
            ("en", "Y\r\n", true),
            ("en", " Yes \n", true),
            ("en", "yes", true),
            ("en", "NO\n", false),
            ("en", "", false),
            // German answers mean nothing in English: asked again.
            ("en", "j\n", false),
            ("en", "j\ny\n", true),
            ("en", "nein\nyes\n", true),
        ] {
            assert_eq!(console(lang, input).0.ask_allow("Tom", Mode::Supervised).await, want, "{lang} {input:?}");
        }
        let (ui, out) = console("de", "\nvielleicht\n  \nja\n");
        assert!(ui.ask_allow("Tom", Mode::Auto).await);
        let out = out.take();
        assert_eq!(out.matches("Erlauben? [J/N]").count(), 4, "{out}");
        let want =
            "Tom möchte sich mit diesem PC verbinden (automatisch – Änderungen ohne Rückfrage). Erlauben? [J/N] ";
        assert!(out.starts_with(&format!("\n{want}")), "{out}");
    }

    #[tokio::test]
    async fn typed_before() {
        // Enter pressed while the code was shown, then "y" at the question.
        let (ui, _, _) = stale("en", "\n\nn\n", "y\n");
        assert!(ui.ask_allow("Tom", Mode::Supervised).await);
        let (ui, flushed, _) = stale("en", "\n", "");
        ui.wait_enter().await;
        assert!(flushed.load(SeqCst));
        let (ui, flushed, out) = stale("de", "\n", "\n");
        ui.wait_retry().await.unwrap();
        assert!(flushed.load(SeqCst));
        assert!(out.take().contains("Drücken Sie die Eingabetaste für einen neuen Code."));
        assert!(console("en", "").0.wait_retry().await.is_err());
    }

    #[tokio::test]
    async fn dropped_questions() {
        let (tx, rx) = mpsc::channel();
        let out = Out::default();
        let ui = ConsoleUi::new("en", Keyboard(rx), || (), out.clone());
        let asked = tokio::time::timeout(Duration::from_millis(50), ui.ask_allow("Tom", Mode::Supervised)).await;
        assert!(asked.is_err());
        assert!(out.take().ends_with("Session ended.\n"));
        // One Enter is enough, though the first read still waits.
        tx.send("\n").unwrap();
        ui.wait_enter().await;

        // A line begun before a question does not answer it.
        let (tx, rx) = mpsc::channel();
        let ui = ConsoleUi::new("en", Keyboard(rx), || (), Out::default());
        assert!(tokio::time::timeout(Duration::from_millis(50), ui.wait_retry()).await.is_err());
        for line in ["y\n", "n\n"] {
            tx.send(line).unwrap();
        }
        assert!(!ui.ask_allow("Tom", Mode::Supervised).await);
    }

    #[tokio::test]
    async fn codes() {
        let (ui, out) = console("de", "");
        ui.show_code("4829 1355", Reach::Everywhere);
        assert_eq!(out.take(), "\nIhr Code:\n\n    4829 1355\n\nLesen Sie diesen Code Ihrem Helfer vor.\n");
        ui.show_code("1234 5678", Reach::LanRelayDown);
        let second = out.take();
        assert!(second.contains("Der Code hat nicht funktioniert. Neuer Code:"), "{second}");
        assert!(second.contains("Keine Verbindung zum Server"), "{second}");

        use Reach::*;
        let titles = |codes: &[(&str, Reach)]| {
            let mut t = CodeTitle::default();
            codes.iter().map(|&(code, reach)| t.next(code, reach) == "wrong_code").collect::<Vec<_>>()
        };
        assert_eq!(titles(&[("1", Everywhere), ("2", Everywhere), ("3", LanRelayDown)]), [false, true, true]);
        // The relay goes and comes back: nothing has failed.
        assert_eq!(
            titles(&[("1", Everywhere), ("1", LanRelayDown), ("2", Everywhere), ("3", Everywhere)]),
            [false, false, false, true]
        );
        assert_eq!(titles(&[("1", LanNoRelay), ("2", LanNoRelay)]), [false, true]);
    }

    #[tokio::test]
    async fn activities() {
        let (ui, out) = console("de", "");
        ui.activity(Connected, "Tom");
        ui.activity(RanChange, "Restart-Service Spooler");
        ui.mode_changed(Mode::Auto);
        ui.activity(RanChange, "Get-Service");
        ui.activity(SystemInfo, "Geräte prüfen");
        ui.activity(Ended, "done");
        assert!(!ui.has_ended());
        ui.ended("done");
        assert!(ui.has_ended());
        let got = out.take();
        let how = if cfg!(windows) { "Schließen Sie dieses Fenster" } else { "Drücken Sie Strg+C" };
        for want in [
            &*format!("  Verbunden: Tom. {how}, um die Sitzung zu beenden.\n"),
            "  Geändert: Restart-Service Spooler\n",
            "  Ausgeführt: Get-Service\n",
            "  Systeminformationen gelesen: Geräte prüfen\n",
        ] {
            assert!(got.contains(want), "{got}");
        }
        assert_eq!(got.matches("Sitzung beendet.").count(), 1);
        assert!(!ui.screen_view_on() && !ui.ask_screen_view("Tom", "Bitte").await);

        let name = format!("Tom\x1b[2J\u{202e}{}", "x".repeat(200));
        ui.activity(Connected, &name);
        let got = out.take();
        assert!(!got.contains(['\x1b', '\u{202e}']) && !got.contains(&"x".repeat(78)), "{got}");
    }
}
