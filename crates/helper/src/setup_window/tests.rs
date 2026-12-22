//! The pages of the hidden window.

use super::*;
use crate::ui::testing::{wait_for, Running};
use nh_winui::{overlaps, testing::set_dpi};
use std::{sync::mpsc, time::Duration};
use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, IDCANCEL, IDOK, WM_CLOSE, WM_COMMAND};

fn open(lang: &'static str, at: Option<At>) -> Running<SetupWindow> {
    Running::start(SetupWindow::destroy, move || SetupWindow::open_with(lang, "1.2.3", at, "X", true))
}

impl SetupWindow {
    fn on<R: Send + 'static>(&self, f: impl FnOnce(&View) -> R + Send + 'static) -> R {
        self.ui.call(|v| f(v)).expect("the window is gone")
    }

    fn send(&self, message: u32, wparam: i32) {
        self.on(move |v| {
            // SAFETY: the window's own thread, and no pointers.
            unsafe { SendMessageW(v.w.handle().hwnd(), message, wparam as usize, 0) };
        });
    }

    /// Enter on a page without a default button.
    fn enter(&self) {
        self.send(WM_COMMAND, IDOK);
    }

    fn esc(&self) {
        self.send(WM_COMMAND, IDCANCEL);
    }

    fn close_box(&self) {
        self.send(WM_CLOSE, 0);
    }

    fn gone(&self) -> bool {
        self.ui.is_destroyed()
    }

    fn caption(&self) -> String {
        use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
        self.on(|v| {
            let mut buf = [0; 100];
            // SAFETY: the buffer has the size passed.
            let n = unsafe { GetWindowTextW(v.w.handle().hwnd(), buf.as_mut_ptr(), buf.len() as i32) };
            String::from_utf16_lossy(&buf[..n as usize])
        })
    }
}

/// Names the callbacks it makes in the channel.
struct Calls(mpsc::Sender<&'static str>, mpsc::Receiver<&'static str>);

impl Calls {
    fn new() -> Calls {
        let (tx, rx) = mpsc::channel();
        Calls(tx, rx)
    }
    fn act(&self, name: &'static str) -> Act {
        let tx = self.0.clone();
        Arc::new(move || {
            let _ = tx.send(name);
        })
    }
    fn take(&self) -> Vec<&'static str> {
        self.1.try_iter().collect()
    }
}

fn texts(lang: &str, keys: &[&'static str]) -> Vec<String> {
    keys.iter().map(|key| t(lang, key).into()).collect()
}

fn no_act() -> Act {
    Arc::new(|| ())
}

#[test]
fn start_page() {
    for lang in ["en", "de"] {
        let (s, calls) = (open(lang, None), Calls::new());
        s.show_start(calls.act("help"), Some(calls.act("install")));
        let order = s.on(|v| {
            assert_eq!((v.choices[0].glyph(), v.choices[1].glyph()), ("?".into(), "↓".into()));
            assert_eq!((v.title.text(), v.footer.is_visible()), ("NewHelp".into(), true));
            assert!(!v.w.has_default());
            assert_eq!(v.w.client_size(), (440, 380));
            v.w.tab_order()
        });
        assert_eq!(order, texts(lang, &["start_help", "start_install"]));
        assert_eq!((s.page(), s.caption()), (Page::Start, "NewHelp".into()));
        assert_eq!(s.on(|v| v.footer.text()), tf(lang, "version", &[&"1.2.3"]));
        assert_eq!(s.on(|v| v.text.text()), t(lang, "start_sub"));
        s.enter();
        assert_eq!(calls.take(), [""; 0]);
        s.press_choice(0);
        s.press_choice(1);
        s.on(|_| ());
        assert_eq!(calls.take(), ["help", "install"]);
        s.show_start(calls.act("help"), None);
        assert_eq!((s.on(|v| v.w.tab_order()), s.choices()), (texts(lang, &["start_help"]), 1));
        s.close_box();
        wait_for("the window to go", || s.gone());
    }
}

#[test]
fn confirm_pages() {
    const DIR: &str = r"C:\Program Files\NewHelp";
    for lang in ["en", "de"] {
        let (s, calls) = (open(lang, None), Calls::new());
        for (install, title, text, button, kind) in [
            (true, "inst_title", "inst_text", "inst_button", ButtonKind::Primary),
            (false, "uninst_title", "uninst_text", "uninst_button", ButtonKind::Danger),
        ] {
            match install {
                true => s.show_install_confirm(DIR, calls.act("do"), calls.act("cancel")),
                false => s.show_uninstall_confirm(calls.act("do"), calls.act("cancel")),
            }
            s.on(move |v| {
                assert_eq!((v.title.text(), v.text.text()), (t(lang, title).into(), t(lang, text).into()));
                assert_eq!((v.buttons[1].kind(), v.buttons[1].has_shield()), (kind, true));
                assert_eq!((v.buttons[0].kind(), v.buttons[0].has_shield()), (ButtonKind::Secondary, false));
                assert_eq!(v.location.is_visible(), install);
                if install {
                    assert_eq!(v.location.text(), tf(lang, "inst_location", &[&DIR]));
                }
                assert!(!v.w.has_default());
            });
            assert_eq!(s.on(|v| v.w.tab_order()), texts(lang, &["cancel", button]));
            assert_eq!(s.caption(), t(lang, title));
            s.press_button(1);
            s.on(|_| ());
            s.esc();
            s.close_box();
            assert_eq!(calls.take(), ["do", "cancel", "cancel"]);
        }
    }
}

#[test]
fn progress_page() {
    let s = open("en", None);
    s.set_step(0, StepState::Done); // no steps yet
    let steps = ["a", "b", "c"].map(String::from);
    s.show_progress("Installing...", &steps);
    s.set_step(0, StepState::Done);
    s.set_step(1, StepState::Failed);
    s.set_step(7, StepState::Done); // not there
    let states = |s: &SetupWindow| {
        s.on(|v| {
            let steps = v.steps.borrow();
            let steps = steps.as_ref().unwrap();
            (0..steps.len()).map(|i| steps.state(i)).collect::<Vec<_>>()
        })
    };
    assert_eq!(states(&s), [StepState::Done, StepState::Failed, StepState::Todo]);
    assert!(s.on(|v| v.w.tab_order().is_empty() && !v.w.has_default()));
    s.close_box();
    s.esc();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!((s.gone(), s.page(), s.caption()), (false, Page::Progress, "X".into()));
    s.show_progress("Again", &steps[..2]);
    assert_eq!(states(&s), [StepState::Todo; 2]);
    s.show_done("d", "t", None);
    assert_eq!(s.caption(), "X");
    s.close_box();
    wait_for("the window to go", || s.gone());
}

#[test]
fn last_pages() {
    for lang in ["en", "de"] {
        let (s, calls) = (open(lang, None), Calls::new());
        let kinds = |s: &SetupWindow| s.on(|v| [v.buttons[0].kind(), v.buttons[1].kind()]);
        s.show_done("T", "body", Some(("Open".into(), calls.act("open"))));
        assert_eq!(kinds(&s), [ButtonKind::Secondary, ButtonKind::Primary]);
        assert_eq!(s.on(|v| v.w.tab_order()), [t(lang, "close"), "Open"]);
        s.on(|v| assert!(v.buttons[1].is_default() && !v.title.is_danger()));
        s.press_button(1);
        s.on(|_| ());
        assert_eq!(calls.take(), ["open"]);

        s.show_failed("Failed", "why", calls.act("retry"));
        assert_eq!(kinds(&s), [ButtonKind::Secondary, ButtonKind::Primary]);
        assert_eq!(s.on(|v| v.w.tab_order()), texts(lang, &["close", "try_again"]));
        s.on(|v| assert!(v.buttons[1].is_default() && v.title.is_danger()));
        s.press_button(1);
        s.on(|_| ());
        assert_eq!((calls.take(), s.caption()), (vec!["retry"], "X".into()));

        // Alone, Close is the main button.
        s.show_done("T", "body", None);
        s.on(|v| {
            assert!(v.buttons[1].kind() == ButtonKind::Primary && v.buttons[1].is_default() && !v.title.is_danger())
        });
        assert_eq!(s.on(|v| v.w.tab_order()), texts(lang, &["close"]));
        s.show_start(no_act(), None);
        assert!(!s.on(|v| v.w.has_default()));
        s.show_done("T", "body", None);
        s.press_button(0);
        wait_for("the window to go", || s.gone());
    }
}

/// No page's controls cover each other, in German with the longest texts and a
/// notice, which goes with its page.
#[test]
fn layout() {
    let long = "Es ist ein Fehler aufgetreten, bitte versuchen Sie es erneut. ".repeat(10);
    for dpi in [96, 192] {
        set_dpi(dpi);
        let s = open("de", None);
        let show: [&dyn Fn(); 6] = [
            &|| s.show_start(no_act(), Some(no_act())),
            &|| s.show_install_confirm(r"C:\Program Files\NewHelp", no_act(), no_act()),
            &|| s.show_uninstall_confirm(no_act(), no_act()),
            &|| s.show_progress("Installing...", &["Copy", "Add", "Register", "Four"].map(String::from)),
            &|| s.show_done("Done", &long, Some(("Open NewHelp".into(), no_act()))),
            &|| s.show_failed("Failed", &long, no_act()),
        ];
        for show in show {
            show();
            s.on(|v| assert!(!v.notice.is_visible() && v.notice.text().is_empty()));
            s.show_notice("Notice");
            s.on(move |v| {
                assert!(v.notice.is_visible() && v.notice.text() == "Notice");
                assert_eq!(overlaps(&v.w), [""; 0], "{:?} at {dpi}", v.spec().page);
            });
        }
        drop(s);
        set_dpi(0);
    }
}

#[test]
fn position() {
    let at = At { x: 300, y: 200 };
    assert_eq!(open("en", Some(at)).position(), at);
    assert_ne!(open("en", None).position(), At { x: 0, y: 0 });
}
