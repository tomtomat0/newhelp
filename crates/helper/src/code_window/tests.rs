//! The window, hidden, answered by clicks on its controls.

use super::*;
use crate::ui::testing::{wait_for, Running, SOON};
use nh_core::relay_client::RelayError;
use nh_winui::{overlaps, testing::set_dpi};
use std::{future::Future, time::Instant};
use tokio::{runtime::Runtime, task::JoinHandle};
use ActivityKind::*;

struct Test {
    ui: Running<CodeWindow>,
    rt: Runtime,
}

fn open(lang: &'static str, delay: Duration) -> Test {
    let ui = Running::start(CodeWindow::destroy, move || CodeWindow::open_with(lang, false, None, true, delay, delay));
    Test { ui, rt: Runtime::new().unwrap() }
}

impl Test {
    /// Runs `f` on the window's thread, after everything posted.
    fn on<R: Send + 'static>(&self, f: impl FnOnce(&View) -> R + Send + 'static) -> R {
        self.ui.ui.call(|v| f(v)).expect("the window is gone")
    }

    #[track_caller]
    fn wait(&self, what: &str, f: fn(&View) -> bool) {
        wait_for(what, || self.on(f));
    }

    /// Asks a question and waits until it is shown.
    #[track_caller]
    fn ask<F: Future<Output: Send> + Send + 'static>(&self, f: impl FnOnce(CodeWindow) -> F) -> JoinHandle<F::Output> {
        let asked = self.rt.spawn(f(self.ui.clone()));
        self.wait("the question", View::asking);
        asked
    }

    fn ask_allow(&self, name: &str, mode: Mode) -> JoinHandle<bool> {
        let name = name.to_string();
        self.ask(|ui| async move { ui.ask_allow(&name, mode).await })
    }

    fn ask_screen(&self, note: &'static str) -> JoinHandle<bool> {
        self.ask(move |ui| async move { ui.ask_screen_view("Tom", note).await })
    }

    fn ask_permanent(&self, q: Pairing) -> JoinHandle<Answer> {
        self.ask(|ui| async move { ui.ask_permanent(q).await })
    }

    #[track_caller]
    fn answer<T>(&self, asked: JoinHandle<T>) -> T {
        self.rt.block_on(async { tokio::time::timeout(SOON, asked).await }).expect("no answer").unwrap()
    }

    fn layout_problems(&self) -> Vec<String> {
        self.on(|v| overlaps(&v.w))
    }
}

impl View {
    fn asking(&self) -> bool {
        self.asker.current().is_some() && self.allow.is_visible() && self.deny.is_visible()
    }

    fn nothing_asked(&self) -> bool {
        self.permanent_parts()
            .into_iter()
            .chain([&self.prompt, &self.perm_screen, &self.allow, &self.deny])
            .all(|c| !c.is_visible())
    }

    fn lines(&self) -> Vec<String> {
        self.list.lines()
    }
}

fn pairing(supporter: &str, note: &str, replaces: &str) -> Pairing {
    Pairing {
        supporter: supporter.into(),
        verified: true,
        pc_name: "Müller office".into(),
        note: note.into(),
        replaces: replaces.into(),
    }
}

#[test]
fn allow() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("en", Duration::ZERO);
    assert_eq!(t.on(|v| v.end.kind()), ButtonKind::Secondary);
    for allow in [true, false] {
        let asked = t.ask_allow("Tom", Mode::Supervised);
        t.on(move |v| {
            assert_eq!(v.prompt.text(), "Tom wants to connect to this PC (changes need approval). Allow?");
            assert_eq!((v.allow.text(), v.deny.text()), ("Allow".into(), "Deny".into()));
            // Enter answers nothing.
            assert_eq!((v.allow.kind(), v.deny.kind()), (ButtonKind::Secondary, ButtonKind::Secondary));
            assert!(!v.w.has_default());
            if allow {
                v.allow.click()
            } else {
                v.deny.click()
            }
        });
        assert_eq!(t.answer(asked), allow);
        assert!(t.on(View::nothing_asked));
    }
}

/// Allow stays disabled for a while, so that a click meant for something else
/// can't consent; Deny works at once.
#[test]
fn allow_waits() {
    if !nh_winui::testing::screen() {
        return;
    }
    assert_eq!((ALLOW_DELAY, PERMANENT_ALLOW_DELAY), (Duration::from_secs(1), Duration::from_secs(2)));
    let delay = Duration::from_millis(300);
    let t = open("en", delay);
    for ask in [
        |t: &Test| t.ask_allow("Tom", Mode::Supervised),
        |t: &Test| t.ask_screen(""),
        |t: &Test| t.ask(|ui| async move { ui.ask_permanent(pairing("Tom", "", "")).await.allow }),
    ] {
        let opened = Instant::now();
        let asked = ask(&t);
        t.on(|v| {
            assert!(!v.allow.is_enabled() && v.deny.is_enabled());
            v.allow.click(); // too early
        });
        std::thread::sleep(Duration::from_millis(50));
        assert!(!asked.is_finished());
        t.wait("Allow", |v| v.allow.is_enabled());
        assert!(opened.elapsed() >= delay);
        t.on(|v| v.allow.click());
        assert!(t.answer(asked));
    }
}

#[test]
fn closing() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("de", Duration::ZERO);
    t.ui.activity(Connected, "Tom");
    let asked = t.ask_allow("Tom", Mode::Auto);
    t.on(|v| v.end.click());
    t.on(|v| {
        assert_eq!(v.status.text(), "Sitzung wird beendet…");
        assert!(v.status.is_visible() && !v.end.is_enabled());
    });
    assert!(t.ui.done().is_cancelled());
    asked.abort(); // the session ends
    t.wait("the question to close", View::nothing_asked);
    t.on(|v| v.allow.click()); // answers nothing
    t.ui.destroy();
    t.rt.block_on(async {
        t.ui.ui.destroyed().cancelled().await;
        assert!(!t.ui.ask_allow("Tom", Mode::Supervised).await);
        assert_eq!(t.ui.ask_permanent(pairing("Tom", "", "")).await, Answer::default());
        assert!(t.ui.wait_retry().await.is_err());
    });
}

#[test]
fn screen_view() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("en", Duration::ZERO);
    t.on(|v| {
        assert!(!v.screen.is_enabled() && !v.screen.is_checked());
        assert_eq!(v.screen.text(), "Allow screen view");
    });
    t.ui.activity(Connected, "Tom");
    for on in [true, false] {
        t.on(|v| v.screen.click());
        assert_eq!(t.ui.screen_view_on(), on);
    }

    // Asked by the supporter, Allow switches it on.
    let asked = t.ask_screen("Den Fehler ansehen");
    t.on(|v| {
        assert_eq!(v.prompt.text(), "Tom asks to see your screen: Den Fehler ansehen. Allow?");
        v.allow.click();
    });
    assert!(t.answer(asked) && t.ui.screen_view_on());
    t.on(|v| {
        assert!(v.screen.is_checked());
        v.screen.click();
    });
    assert!(!t.ui.screen_view_on());

    let asked = t.ask_screen("");
    t.on(|v| {
        assert_eq!(v.prompt.text(), "Tom asks to see your screen. Allow?");
        let order: Vec<_> = v.w.tab_order().into_iter().filter(|s| !s.is_empty()).collect();
        assert_eq!(order, ["Allow", "Deny", "Allow screen view", "End session"]);
        assert_eq!(v.end.kind(), ButtonKind::Danger);
        v.deny.click();
    });
    assert!(!t.answer(asked) && !t.ui.screen_view_on());

    // Ticking the box meanwhile is an answer too.
    let asked = t.ask_screen("");
    t.on(|v| v.screen.click());
    assert!(t.answer(asked) && t.on(View::nothing_asked));

    t.ui.ended("done");
    t.on(|v| assert!(!v.screen.is_enabled() && !v.screen.is_checked()));
    assert!(!t.ui.screen_view_on());
}

#[test]
fn activity_in_german() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("de", Duration::ZERO);
    let asked = t.ask_allow("Tom", Mode::Auto);
    t.on(|v| {
        let want = "Tom möchte sich mit diesem PC verbinden (automatisch – Änderungen ohne Rückfrage). Erlauben?";
        assert_eq!(v.prompt.text(), want);
        assert_eq!((v.allow.text(), v.deny.text()), ("Erlauben".into(), "Ablehnen".into()));
        assert!(!v.pill.is_visible());
        v.allow.click();
    });
    t.answer(asked);
    t.ui.activity(Connected, "Tom");
    t.ui.activity(RanChange, "Get-Service");
    t.ui.activity(ReadFile, r"C:\a.txt");
    t.ui.activity(Screenshot, "");
    t.on(|v| {
        assert_eq!((v.pill.text(), v.pill.is_visible()), ("Verbunden: Tom".into(), true));
        assert_eq!(v.mode_text.text(), "Änderungen ohne Rückfrage");
        assert_eq!((v.end.text(), v.end.kind()), ("Sitzung beenden".into(), ButtonKind::Danger));
        assert_eq!(v.screen.text(), "Bildschirmansicht erlauben");
        assert_eq!(v.list_title.text(), "Aktivität");
        assert_eq!(v.status.text(), "Verbunden: Tom. Klicken Sie auf „Sitzung beenden“, um die Sitzung zu beenden.");
        let want = [
            "Verbunden: Tom. Klicken Sie auf „Sitzung beenden“, um die Sitzung zu beenden.",
            "Ausgeführt: Get-Service",
            r"Datei gelesen: C:\a.txt",
            "Bildschirmfoto aufgenommen",
        ];
        let lines = v.lines();
        assert_eq!(lines.iter().map(|l| &l[7..]).collect::<Vec<_>>(), want);
        let stamp: Vec<bool> = lines[0][..7].chars().map(|c| c.is_ascii_digit()).collect();
        assert_eq!(stamp, [true, true, false, true, true, false, false]);
    });

    // The supporter switches to asking first.
    t.ui.activity(Stopped, "");
    t.ui.activity(ModeSupervised, "");
    t.ui.mode_changed(Mode::Supervised);
    t.on(|v| {
        assert_eq!(v.pill.text(), "Verbunden: Tom");
        assert_eq!(v.mode_text.text(), "Änderungen nur mit Freigabe");
        let lines = v.lines();
        assert!(lines[4].ends_with("  Vom Helfer gestoppt"), "{lines:?}");
        assert!(lines[5].ends_with("  Änderungen brauchen jetzt die Freigabe des Helfers"), "{lines:?}");
    });
    t.ui.activity(Ended, "done");
    t.ui.ended("done");
    t.ui.mode_changed(Mode::Auto);
    t.on(|v| {
        assert!(!v.pill.is_visible());
        assert_eq!(v.status.text(), "Sitzung beendet.");
        assert!(v.lines()[6].ends_with("  Sitzung beendet."));
        assert_eq!(v.end.kind(), ButtonKind::Secondary);
    });
}

#[test]
fn supporter_text_is_made_printable() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("en", Duration::ZERO);
    let name = format!("Tom\x1b[2J\u{202e}\r\n{}", "x".repeat(200));
    let asked = t.ask_allow(&name, Mode::Supervised);
    t.on(|v| v.allow.click());
    t.answer(asked);
    t.ui.activity(Connected, &name);
    t.ui.activity(RanReadOnly, "a\x1b[31mb\u{202e}c");
    let texts =
        t.on(|v| [v.lines(), [&v.prompt, &v.pill, &v.mode_text, &v.status].map(Control::text).to_vec()].concat());
    for s in texts {
        assert!(!s.contains(['\x1b', '\u{202e}', '\r', '\n']) && !s.contains(&"x".repeat(78)), "{s:?}");
    }
}

#[test]
fn codes() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("en", Duration::ZERO);
    t.ui.status("connecting");
    let shown = |code: &str, reach| {
        t.ui.show_code(code, reach);
        t.on(|v| {
            assert!(v.code.is_visible() && !v.new_code.is_visible() && !v.status.is_visible());
            (v.code_title.text(), v.code.text(), v.hint.text())
        })
    };
    let texts = |title: &str, code: &str, hint| (title.to_string(), code.to_string(), t_en(hint));
    const NEW: &str = "That code didn't work. New code:";
    assert_eq!(shown("48210937", Reach::Everywhere), texts("Your code:", "4821 0937", "code_hint"));
    assert_eq!(shown("2345 6789", Reach::Everywhere), texts(NEW, "2345 6789", "code_hint"));
    assert_eq!(shown("2345 6789", Reach::LanRelayDown), texts(NEW, "2345 6789", "code_hint_lan"));
    assert_eq!(shown("11112222", Reach::Everywhere), texts("Your code:", "1111 2222", "code_hint"));
    assert_eq!(shown("33334444", Reach::LanNoRelay), texts(NEW, "3333 4444", "code_hint_lan_only"));

    let retry = |t: &Test| {
        let ui = t.ui.clone();
        let waiting = t.rt.spawn(async move { ui.wait_retry().await });
        t.wait("New code", |v| v.new_code.is_visible());
        waiting
    };
    let waiting = retry(&t);
    t.on(|v| {
        assert!(!v.code.is_visible());
        assert_eq!(v.hint.text(), "Several connection attempts failed. Click \"New code\".");
        assert_eq!(v.new_code.text(), "New code");
        v.new_code.click();
        assert_eq!(v.hint.text(), t_en("connecting"));
    });
    t.answer(waiting).unwrap();
    retry(&t).abort();
    t.wait("New code to go", |v| !v.new_code.is_visible());
}

fn t_en(key: &'static str) -> String {
    t("en", key).into()
}

#[test]
fn finished() {
    if !nh_winui::testing::screen() {
        return;
    }
    let busy = |supporter: &str| Err(ClientError::Serve(ServeError::PcBusy { supporter: supporter.into() }));
    let down = || Err(ClientError::RelayUnreachable(RelayError::Conn("refused".into())));
    for (lang, result, want) in [
        ("en", Err(ClientError::Serve(ServeError::Denied)), "You did not allow the connection."),
        ("en", Ok(()), "Session ended."),
        ("en", down(), "NewHelp could not reach its server. Please check the internet connection and try again."),
        ("de", down(), "NewHelp konnte seinen Server nicht erreichen. Bitte prüfen Sie die Internetverbindung und versuchen Sie es erneut."),
        ("en", Err(ClientError::NoConnection), t("en", "lan_failed")),
        ("de", Err(ClientError::Lan(io::Error::other("in use"))), t("de", "lan_failed")),
        ("en", Err(ClientError::Serve(ServeError::Protocol("x".into()))), "Something went wrong. Please close NewHelp and start it again."),
        ("de", Err(ClientError::Serve(ServeError::SessionLock(anyhow::anyhow!("disk")))), t("de", "error_generic")),
        ("en", busy("An\u{202e}na\r\n"), "Anna is connected right now. Close NewHelp and start it again when that session has ended."),
        ("de", busy(""), "Ihr Helfer ist gerade verbunden. Schließen Sie NewHelp und starten Sie es neu, wenn diese Sitzung beendet ist."),
    ] {
        let window = open(lang, Duration::ZERO);
        window.ui.show_code("1234 5678", Reach::Everywhere);
        window.ui.finished(result);
        window.on(move |v| {
            assert_eq!(v.status.text(), want);
            assert_eq!(v.end.text(), t(lang, "btn_close"));
            assert!(!v.code.is_visible() && !v.pill.is_visible());
        });
        assert!(!window.ui.done().is_cancelled());
        window.on(|v| v.end.click());
        assert!(window.ui.done().is_cancelled());
    }
}

/// What permanent access means is shown; the box starts unticked each time
/// and counts only with Allow.
#[test]
fn permanent() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("en", Duration::ZERO);
    t.ui.activity(Connected, "Tom");
    for (tick, allow) in [(false, true), (true, true), (true, false)] {
        let asked = t.ask_permanent(pairing("Tom", "", ""));
        t.on(move |v| {
            assert_eq!(v.perm_question.text(), "Let Tom connect to this PC later, even when you're not here?");
            let icon = if cfg!(windows) { "an icon in the taskbar" } else { "a NewHelp icon on the screen" };
            assert_eq!(v.perm_body.text(), format!("Tom will be able to fix problems on this PC without you, also with changes made without asking first. You'll see {icon} while this is on, and a summary of what was done. You can turn it off at any time."));
            assert_eq!(v.perm_honest.text(), "Screen view only governs screenshots: with administrator rights, Tom can do anything on this PC. Only allow this for someone you trust.");
            assert_eq!(v.perm_screen.text(), "Also allow screen view when I'm not there");
            assert!(!v.perm_note.is_visible() && !v.perm_replaces.is_visible() && !v.prompt.is_visible());
            assert!(!v.perm_screen.is_checked() && v.perm_screen.is_enabled());
            if tick {
                v.perm_screen.click();
            }
            if allow { v.allow.click() } else { v.deny.click() }
        });
        assert_eq!(t.answer(asked), Answer { allow, screen_away: tick && allow });
        assert!(t.on(View::nothing_asked) && !t.ui.screen_view_on());
    }
    // The supporter leaves.
    let asked = t.ask_permanent(pairing("Tom", "", ""));
    asked.abort();
    t.wait("the question to close", View::nothing_asked);

    let asked = t.ask_permanent(pairing("Tom", "for the printer", "Anna"));
    t.on(|v| {
        assert!(v.perm_note.is_visible() && v.perm_replaces.is_visible());
        assert_eq!(v.perm_note.text(), "Note from Tom: for the printer");
        assert_eq!(v.perm_replaces.text(), "This replaces access for Anna.");
        v.deny.click();
    });
    t.answer(asked);

    // Nobody vouches for this name.
    let asked = t.ask_permanent(Pairing { verified: false, ..pairing("Tom", "", "") });
    t.on(|v| {
        let label = Supporter { name: "Tom".into(), verified: false }.label("en");
        assert_ne!(label, "Tom");
        assert_eq!(v.perm_question.text(), tf("en", "perm_q", &[&label]));
        assert!(v.perm_body.text().starts_with("Tom will be able"));
        v.deny.click();
    });
    t.answer(asked);
}

#[test]
fn permanent_in_german() {
    if !nh_winui::testing::screen() {
        return;
    }
    let t = open("de", Duration::ZERO);
    t.ui.activity(Connected, "Tom");
    let long = "Wolfgang ".repeat(9);
    let asked = t.ask_permanent(pairing(&long, &"Drucker ".repeat(10), &long));
    t.on(|v| {
        assert!(v.perm_question.text().ends_with(" sich später mit diesem PC verbinden, auch wenn Sie nicht da sind?"));
        assert_eq!(v.perm_screen.text(), "Bildschirmansicht auch erlauben, wenn ich nicht da bin");
        let mut bottom = 0;
        for c in v.permanent_parts() {
            let (_, y, _, h) = c.rect();
            assert!(h >= c.text_height() && y >= bottom, "{:?}", c.text());
            bottom = y + h;
        }
        // What is below waits until this is answered.
        for c in [&v.status, &v.screen, &v.list_title, &v.list] {
            assert!(!c.is_visible());
        }
        assert!(v.perm_screen.id() < v.allow.id() && v.allow.id() < v.deny.id(), "the Tab order");
    });
    // Another question replaces it, which is a No.
    let allow = t.ask_allow("Tom", Mode::Supervised);
    assert_eq!(t.answer(asked), Answer::default());
    t.wait("the Allow question", |v| v.prompt.is_visible());
    t.on(|v| {
        assert!(!v.perm_question.is_visible() && !v.perm_screen.is_visible());
        for c in [&v.status, &v.screen, &v.list_title, &v.list] {
            assert!(c.is_visible());
        }
        v.deny.click();
    });
    assert!(!t.answer(allow));
}

/// In every state, in German, at 100 % and 200 %, with the longest name and
/// note the window shows, no control covers another, is cut or leaves the
/// window, even on a screen about 520 DIPs high at 200 %.
#[test]
fn layout() {
    if !nh_winui::testing::screen() {
        return;
    }
    let long: String = "Wolfgang ".repeat(14).chars().take(80).collect();
    let note: String = "Drucker einrichten ".repeat(22).chars().take(80).collect();
    /// The tight form is at most 500 DIPs high.
    fn tight(v: &View) {
        v.laying.set(true);
        v.place(true);
        v.laying.set(false);
        assert_eq!(overlaps(&v.w), [""; 0], "tight");
        assert!(v.need.get() <= 500, "the tight form wants {} DIPs", v.need.get());
    }
    for dpi in [96, 192] {
        set_dpi(dpi);
        for lang in ["de", "en"] {
            let t = open(lang, Duration::ZERO);
            for reach in [Reach::Everywhere, Reach::LanRelayDown, Reach::LanNoRelay] {
                t.ui.show_code("48210937", reach);
                t.ui.status("ready");
                assert_eq!(t.layout_problems(), [""; 0], "{reach:?} at {dpi}");
                assert!(t.on(|v| v.hint.rect().3 >= v.hint.text_height()));
            }
        }
        let t = open("de", Duration::ZERO);
        t.ui.activity(Connected, &long);
        for _ in 0..8 {
            t.ui.activity(ReadFile, r"C:\Users\Wolfgang\Documents\a-long-file-name.txt");
        }
        assert_eq!(t.layout_problems(), [""; 0], "connected at {dpi}");

        let (name, text) = (long.clone(), note.clone());
        let asked = t.ask(|ui| async move { ui.ask_screen_view(&name, &text).await });
        assert_eq!(t.layout_problems(), [""; 0], "question at {dpi}");
        t.on(|v| {
            let (_, y, _, h) = v.prompt.rect();
            assert!(h >= v.prompt.text_height() && v.allow.rect().1 >= y + h);
            tight(v);
            v.deny.click();
        });
        t.answer(asked);

        let asked = t.ask_permanent(pairing(&long, &note, &long));
        assert_eq!(t.layout_problems(), [""; 0], "permanent at {dpi}");
        t.on(|v| {
            tight(v);
            v.deny.click();
        });
        t.answer(asked);
        drop(t);
        set_dpi(0);
    }
}

#[test]
fn position() {
    if !nh_winui::testing::screen() {
        return;
    }
    let at = Some(At { x: 120, y: 80 });
    let ui = Running::start(CodeWindow::destroy, move || {
        CodeWindow::open_with("en", true, at, true, Duration::ZERO, Duration::ZERO)
    });
    assert_eq!(ui.ui.position(), (120, 80));
}
