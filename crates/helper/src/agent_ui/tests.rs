//! The windows, hidden, and the dialogs, answered through the toolkit's hook.

use super::*;
use chrono::{Local, TimeZone};
use nh_winui::{
    testing::{self, User},
    MenuItem, Palette, TrayIcon,
};
use std::sync::mpsc;

const SOON: Duration = Duration::from_secs(10);
const YES: i32 = 6;

/// What the client did.
struct FakeActions(mpsc::Sender<String>);

impl Actions for FakeActions {
    fn end_session(&self, turn_off: bool) {
        let _ = self.0.send(if turn_off { "end and turn off" } else { "end" }.into());
    }
    fn turn_off(&self) {
        let _ = self.0.send("turn off".into());
    }
    fn screen_view(&self, on: bool) {
        let _ = self.0.send(format!("screen {on}"));
    }
}

/// Hidden windows whose dialogs come to `dialogs`. One at a time: the dialog
/// hook is the process's.
struct Part {
    ui: PartUi,
    calls: mpsc::Receiver<String>,
    dialogs: mpsc::Receiver<(DialogSpec, testing::PressDialog)>,
    rt: tokio::runtime::Runtime,
    _one: MutexGuard<'static, ()>,
}

fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn hook_dialogs() -> mpsc::Receiver<(DialogSpec, testing::PressDialog)> {
    let (tx, dialogs) = mpsc::channel();
    testing::set_dialog_test_hook(Some(Arc::new(move |spec, press| drop(tx.send((spec, press))))));
    dialogs
}

fn part(lang: &str, allow_delay: Duration) -> Part {
    let one = one_at_a_time();
    let dialogs = hook_dialogs();
    let (tx, calls) = mpsc::channel();
    let ui = PartUi::start_with(lang, Arc::new(FakeActions(tx)), true, allow_delay).unwrap();
    Part { ui, calls, dialogs, rt: tokio::runtime::Runtime::new().unwrap(), _one: one }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.ui.off();
        let w = self.windows();
        w.tray.wait_destroyed();
        w.banner.wait_destroyed();
        w.activity.wait_destroyed();
        testing::set_dialog_test_hook(None);
        testing::set_dpi(0);
    }
}

impl Part {
    fn windows(&self) -> &Windows {
        self.ui.0.windows.get().unwrap()
    }

    fn dialog(&self) -> (DialogSpec, testing::PressDialog) {
        self.dialogs.recv_timeout(SOON).expect("no dialog")
    }

    fn call(&self) -> String {
        self.calls.recv_timeout(SOON).expect("nothing done")
    }

    fn no_call(&self) {
        assert_eq!(self.calls.recv_timeout(Duration::from_millis(150)), Err(mpsc::RecvTimeoutError::Timeout));
    }

    fn connect(&self, st: Status) {
        self.ui.set_status(Status { connected: true, ..st });
        wait(&self.windows().banner, |b| b.shown.get());
    }

    fn menu(&self) -> String {
        let text = |i: &MenuItem| format!("{}{}", i.text, if i.checked { " [x]" } else { "" });
        on(&self.windows().tray, move |t| t.w.tray_menu().iter().map(text).collect::<Vec<_>>().join("|"))
    }

    /// Chooses a menu item, without waiting: a dialog may block the tray's
    /// thread.
    fn choose(&self, text: &'static str) {
        self.windows().tray.post(move |t| {
            let item = t.w.tray_menu().into_iter().find(|i| i.text == text);
            item.unwrap_or_else(|| panic!("no menu item {text}")).click();
        });
    }

    fn wait_end_closed(&self) {
        for _ in 0..1000 {
            if self.ui.0.state().end.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the End confirmation is still open");
    }

    fn summary(&self, s: Summary) -> (tokio::task::JoinHandle<bool>, Ui<SummaryWindow>) {
        let ui = self.ui.clone();
        let asked = self.rt.spawn(async move { ui.show_summary(&s).await });
        for _ in 0..1000 {
            if let Some(w) = self.ui.0.state().summaries.values().next() {
                return (asked, w.clone());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no summary window");
    }
}

fn on<T, R: Send + 'static>(ui: &Ui<T>, f: impl FnOnce(&T) -> R + Send + 'static) -> R {
    ui.call(|t| f(t)).expect("the window is gone")
}

fn wait<T>(ui: &Ui<T>, f: impl Fn(&T) -> bool + Send + Copy + 'static) {
    for _ in 0..1000 {
        if on(ui, f) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("it did not happen");
}

fn tom() -> Status {
    Status { supporter: "Tom".into(), mode: Some(Mode::Supervised), ..Status::default() }
}

fn summary(supporter: &str, lines: Vec<String>) -> Summary {
    let start = Local.with_ymd_and_hms(2026, 11, 26, 9, 5, 0).unwrap().to_utc();
    Summary { id: "1".into(), start, end: start + chrono::Duration::minutes(40), supporter: supporter.into(), lines }
}

#[test]
fn tray_and_banner_follow_the_status() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::ZERO);
    let w = p.windows();
    p.ui.set_status(Status { supporter: "Tom\x1b[2J".into(), ..tom() });
    wait(&w.tray, |t| t.w.tray_tip() == "NewHelp: Tom[2J can connect to this PC.");
    assert_eq!(p.menu(), "Show activity|Turn off permanent access");
    assert_eq!(on(&w.tray, |t| t.w.tray_icon()), TrayIcon::Idle);
    assert!(!on(&w.banner, |b| b.shown.get()));

    p.connect(Status { screen_on: true, ..tom() });
    on(&w.banner, |b| {
        assert_eq!((b.pill.text().as_str(), b.mode.text().as_str()), ("Tom is connected", "changes need approval"));
        assert_eq!((b.screen.text().as_str(), b.screen.is_checked()), ("Allow screen view", true));
        assert_eq!((b.end.text().as_str(), b.end.kind()), ("End session", ButtonKind::Danger));
    });
    assert_eq!(on(&w.tray, |t| t.w.tray_tip()), "NewHelp: Tom is connected");
    assert_eq!(p.menu(), "Show activity|Allow screen view [x]|Turn off permanent access|End session");
    assert_eq!(on(&w.tray, |t| t.w.tray_icon()), TrayIcon::Connected);

    // The service has not switched it off, so the box shows it on again.
    on(&w.banner, |b| b.screen.click());
    assert_eq!(p.call(), "screen false");
    p.choose("Allow screen view");
    assert_eq!(p.call(), "screen false");
    assert!(!on(&w.banner, |b| b.screen.is_checked()));
    wait(&w.banner, |b| b.screen.is_checked());

    p.ui.set_status(Status { connected: true, mode: Some(Mode::Auto), ..tom() });
    wait(&w.banner, |b| b.mode.text() == "changes without asking" && !b.screen.is_checked());
    // Alt+F4 does not close it.
    testing::act(&w.banner, User::Close);
    assert!(on(&w.banner, |b| b.shown.get()));
    p.ui.set_status(tom());
    wait(&w.banner, |b| !b.shown.get());
}

#[test]
fn german() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("de", Duration::ZERO);
    let w = p.windows();
    p.ui.set_status(tom());
    wait(&w.tray, |t| t.w.tray_tip() == "NewHelp: Tom kann sich mit diesem PC verbinden.");
    p.connect(tom());
    assert_eq!(
        p.menu(),
        "Aktivität anzeigen|Bildschirmansicht erlauben|Dauerhaften Zugang ausschalten|Sitzung beenden"
    );
    on(&w.banner, |b| {
        assert_eq!(
            (b.pill.text().as_str(), b.mode.text().as_str()),
            ("Tom ist verbunden", "Änderungen nur mit Freigabe")
        );
        assert_eq!(b.end.text(), "Sitzung beenden");
        // The banner grows, so the text is not cut.
        for c in [&b.pill, &b.mode] {
            assert!(c.is_visible() && c.text_width(&c.text()) <= c.rect().2, "{}", c.text());
        }
        assert!(b.w.client_size().0 >= banner::WIDTH);
    });
}

/// With a long name, at 100 % and 200 %.
#[test]
fn nothing_overlaps() {
    if !nh_winui::testing::screen() {
        return;
    }
    let long = "Wolfgang ".repeat(14)[..120].to_string();
    for dpi in [96, 192] {
        let mut p = part("de", Duration::ZERO);
        testing::set_dpi(dpi);
        // Windows made before keep their scaling.
        let (tx, calls) = mpsc::channel();
        p.ui.off();
        p.ui = PartUi::start_with("de", Arc::new(FakeActions(tx)), true, Duration::ZERO).unwrap();
        p.calls = calls;
        for name in ["Tom", &long] {
            for mode in [Mode::Supervised, Mode::Auto] {
                p.connect(Status { supporter: name.into(), mode: Some(mode), screen_on: true, ..tom() });
                let problems = on(&p.windows().banner, |b| nh_winui::overlaps(&b.w));
                assert_eq!(problems, [""; 0], "{dpi} DPI, {name}, {mode:?}");
            }
        }
        let lines = (0..30).map(|i| format!("09:{i:02}  Geprüft: Datenträger {i} prüfen")).collect();
        let (_asked, w) = p.summary(summary(&long, lines));
        on(&w, move |w| {
            assert_eq!(nh_winui::overlaps(&w.w), [""; 0], "{dpi} DPI");
            assert_eq!((w.ok.kind(), w.lines.lines().len()), (ButtonKind::Primary, 30));
        });
        let ui = p.ui.clone();
        let _asked = p.rt.spawn(async move { ui.ask_screen(&"Wolfgang ".repeat(14), &"weil ".repeat(20)).await });
        wait(&p.windows().activity, |a| a.asker.current().is_some());
        let problems = on(&p.windows().activity, |a| nh_winui::overlaps(&a.w));
        assert_eq!(problems, [""; 0], "{dpi} DPI");
    }
}

/// The End confirmation: three buttons, Esc is Cancel, one at a time, and the
/// session ending closes it without acting.
#[test]
fn end_confirmation() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::ZERO);
    let click_end = || on(&p.windows().banner, |b| b.end.click());
    click_end(); // not connected: nothing to end
    p.connect(tom());

    click_end();
    let (spec, press) = p.dialog();
    assert_eq!(spec.heading, "End the session with Tom?");
    let buttons: Vec<_> = spec.buttons.iter().map(|b| (b.text.as_str(), b.kind, b.result)).collect();
    let want = [
        ("Cancel", ButtonKind::Secondary, END_CANCEL),
        ("End and turn off permanent access", ButtonKind::Danger, END_TURN_OFF),
        ("End session", ButtonKind::Primary, END_ONLY),
    ];
    assert_eq!(buttons, want);
    assert!(spec.cancel_result == END_CANCEL && spec.top_most);
    click_end(); // opens nothing more
    press.press(spec.cancel_result);
    p.wait_end_closed();
    p.no_call();

    p.choose("End session");
    p.dialog().1.press(END_ONLY);
    assert_eq!(p.call(), "end");
    p.wait_end_closed();
    click_end();
    p.dialog().1.press(END_TURN_OFF);
    assert_eq!(p.call(), "end and turn off");
    p.wait_end_closed();

    click_end();
    let (spec, _press) = p.dialog();
    p.ui.set_status(tom());
    p.wait_end_closed();
    assert!(spec.close.unwrap().is_cancelled());
    p.no_call();
}

#[test]
fn questions() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::ZERO);
    let a = &p.windows().activity;
    for yes in [true, false] {
        let ui = p.ui.clone();
        let asked = p.rt.spawn(async move { ui.ask_allow("Tom", Mode::Auto).await });
        wait(a, |a| a.prompt.is_visible() && a.allow.is_visible() && a.deny.is_visible());
        on(a, move |a| {
            assert_eq!(a.prompt.text(), "Tom wants to connect to this PC (automatic – changes without asking). Allow?");
            assert!(a.shown.get() && !a.w.has_default());
            let order = a.w.tab_order();
            assert_eq!(order[..2], ["Allow", "Deny"], "{order:?}");
            if yes { &a.allow } else { &a.deny }.click();
            assert!(!a.prompt.is_visible() && !a.allow.is_visible());
        });
        assert_eq!(p.rt.block_on(asked).unwrap(), yes);
    }

    // Ticking the box while the supporter asks answers the question.
    p.connect(tom());
    let ask_screen = |note: &'static str| {
        let ui = p.ui.clone();
        let asked = p.rt.spawn(async move { ui.ask_screen("Tom", note).await });
        wait(a, |a| a.asker.current().is_some());
        asked
    };
    let asked = ask_screen("to see the error\x1b");
    assert_eq!(on(a, |a| a.prompt.text()), "Tom asks to see your screen: to see the error. Allow?");
    p.choose("Allow screen view");
    assert!(p.rt.block_on(asked).unwrap());
    p.no_call();

    // The session ending, closing the window and dropping the question deny.
    let asked = ask_screen(" ");
    assert_eq!(on(a, |a| a.prompt.text()), "Tom asks to see your screen. Allow?");
    p.ui.set_status(tom());
    assert!(!p.rt.block_on(asked).unwrap());
    let asked = ask_screen("");
    testing::act(a, User::Close);
    assert!(!p.rt.block_on(asked).unwrap());
    assert!(!on(a, |a| a.shown.get()));
    ask_screen("").abort();
    wait(a, |a| a.asker.current().is_none() && !a.prompt.is_visible());
}

#[test]
fn allow_is_disabled_at_first() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::from_secs(3600));
    let ui = p.ui.clone();
    let _asked = p.rt.spawn(async move { ui.ask_allow("", Mode::Supervised).await });
    let a = &p.windows().activity;
    wait(a, |a| a.asker.current().is_some());
    assert!(!on(a, |a| a.allow.is_enabled()));
    assert!(on(a, |a| a.prompt.text()).starts_with("Your supporter wants to connect"));
}

#[test]
fn summary_of_a_missed_session() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::ZERO);
    let lines =
        vec!["09:05  Session started with Tom (changes need approval).".into(), "09:10  Checked: disk\x1b".into()];
    let sum = summary("Tom", lines);
    let (asked, w) = p.summary(sum.clone());
    on(&w, |w| {
        assert_eq!(w.head.text(), "Tom was connected to this PC from 26 Nov 2026, 09:05 to 09:45. This was done:");
        assert_eq!(
            w.lines.lines(),
            ["09:05  Session started with Tom (changes need approval).", "09:10  Checked: disk"]
        );
        assert_eq!((w.ok.text().as_str(), w.ok.is_default()), ("OK", true));
        assert_eq!(w.turn_off.text(), "Turn off permanent access");
        w.ok.click();
    });
    assert!(!p.rt.block_on(asked).unwrap());

    // Turn off asks first: No keeps the window.
    let (asked, w) = p.summary(sum.clone());
    w.post(|w| w.turn_off.click());
    let (spec, press) = p.dialog();
    assert!(spec.text.starts_with("Turn off permanent access for Tom?"));
    press.press(spec.cancel_result);
    wait(&w, |_| true);
    assert!(!asked.is_finished());
    w.post(|w| w.turn_off.click());
    p.dialog().1.press(YES);
    assert!(p.rt.block_on(asked).unwrap());

    // Dropping it closes the window; so does turning off.
    let (asked, w) = p.summary(sum.clone());
    asked.abort();
    w.wait_destroyed();
    assert!(p.ui.0.state().summaries.is_empty());
    let (asked, w) = p.summary(sum.clone());
    p.ui.off();
    w.wait_destroyed();
    assert!(!p.rt.block_on(asked).unwrap());
    assert!(!p.rt.block_on(p.ui.show_summary(&sum)));
}

#[test]
fn times_in_the_summary() {
    if !nh_winui::testing::screen() {
        return;
    }
    let at = |d, h| Local.with_ymd_and_hms(2026, 3, d, h, 7, 0).unwrap().to_utc();
    assert_eq!(summary::when("en", at(5, 9), None), "5 Mar 2026, 09:07");
    assert_eq!(summary::when("de", at(5, 9), None), "05.03.2026, 09:07");
    assert_eq!(summary::when("de", at(5, 10), Some(at(5, 9))), "10:07");
    assert_eq!(summary::when("de", at(6, 1), Some(at(5, 9))), "06.03.2026, 01:07");
}

/// The menu asks before it turns off, and the result is told.
#[test]
fn turning_off() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::ZERO);
    p.ui.set_status(tom());
    for yes in [false, true] {
        p.choose("Turn off permanent access");
        let (spec, press) = p.dialog();
        assert_eq!(
            spec.text,
            "Turn off permanent access for Tom? Tom will no longer be able to connect to this PC without you."
        );
        press.press(if yes { YES } else { spec.cancel_result });
        match yes {
            true => assert_eq!(p.call(), "turn off"),
            false => p.no_call(),
        }
    }
    let told = |want| {
        let (spec, press) = p.dialog();
        assert_eq!(spec.text, want);
        press.press(spec.cancel_result);
    };
    p.ui.turned_off(Ok(()));
    told("Permanent access is off.");
    p.ui.turned_off(Err(LinkError::Remote("no".into())));
    told("Permanent access could not be turned off. Try again in a minute.");
    p.ui.turned_off(Err(LinkError::Closed));
    told("NewHelp is not responding. Try again in a minute.");
    p.ui.request_failed(typ::END_SESSION, LinkError::Failed("timed out".into()));
    told("The session could not be ended: NewHelp is not responding. Try again in a minute.");
    p.ui.request_failed(typ::SCREEN_TOGGLE, LinkError::Failed("timed out".into()));
    told("Screen view could not be switched: NewHelp is not responding. Try again in a minute.");
    p.ui.wait();
}

#[test]
fn activity_and_off() {
    if !nh_winui::testing::screen() {
        return;
    }
    let p = part("en", Duration::ZERO);
    let w = p.windows();
    p.ui.add_activity("10:00  Checked: disk\x1b");
    p.ui.add_activity(&"ä".repeat(400));
    let lines = on(&w.activity, |a| a.list.lines());
    assert_eq!(lines, ["10:00  Checked: disk".to_string(), "ä".repeat(300) + "…"]);
    p.ui.set_status(tom());
    wait(&w.tray, |t| !t.w.tray_menu().is_empty());
    p.choose("Show activity");
    wait(&w.activity, |a| a.shown.get());
    p.ui.off();
    for w in [&*w.tray, &*w.banner, &*w.activity] {
        w.wait_destroyed();
    }
    p.ui.set_status(tom()); // nothing happens
}

#[test]
fn fallback_tray() {
    if !nh_winui::testing::screen() {
        return;
    }
    let _one = one_at_a_time();
    let dialogs = hook_dialogs();
    for (lang, tip, menu, info) in [
        (
            "en",
            "NewHelp: permanent access may be on; the connection to the service failed.",
            ["What does this mean?", "Turn off permanent access"],
            "your supporter may be able to connect",
        ),
        (
            "de",
            "NewHelp: Der dauerhafte Zugang ist vielleicht an; die Verbindung zum Dienst ist fehlgeschlagen.",
            ["Was bedeutet das?", "Dauerhaften Zugang ausschalten"],
            "Ihr Helfer kann sich dann möglicherweise",
        ),
    ] {
        let (tx, turned_off) = mpsc::channel();
        let f = FallbackUi::start(lang, "REASON", move || tx.send(()).unwrap()).unwrap();
        wait(f.tray(), |t| !t.w.tray_tip().is_empty());
        assert_eq!(on(f.tray(), |t| t.w.tray_tip()), tip);
        let texts = on(f.tray(), |t| t.w.tray_menu().into_iter().map(|i| i.text).collect::<Vec<_>>());
        assert_eq!(texts, menu);
        for i in 0..2 {
            f.tray().post(move |t| t.w.tray_menu()[i].click());
        }
        turned_off.recv_timeout(SOON).unwrap();
        let (spec, press) = dialogs.recv_timeout(SOON).unwrap();
        assert!(spec.text.contains("(REASON)") && spec.text.contains(info), "{}", spec.text);
        press.press(spec.cancel_result);
        f.wait();
        f.close();
        f.tray().wait_destroyed();
    }
    testing::set_dialog_test_hook(None);
}

/// Writes pictures of the windows (the banner, the activity window with a
/// question, the End confirmation and the summary) in light, dark and high
/// contrast at 100 % and 200 % to `$NH_SHOTS_DIR/part-<state>-<palette>-<dpi>.png`.
#[test]
#[ignore = "for looking at; run it alone with NH_SHOTS_DIR set"]
fn shots() {
    use nh_winui::rgb;
    let dir = std::path::PathBuf::from(std::env::var_os("NH_SHOTS_DIR").expect("NH_SHOTS_DIR is not set"));
    std::fs::create_dir_all(&dir).unwrap();
    let _one = one_at_a_time();
    let rt = tokio::runtime::Runtime::new().unwrap();
    nh_winui::init_dpi();
    // Stands in for a high-contrast theme: its colours by GetSysColor index.
    let high_contrast = Palette::high_contrast(|i| match i {
        8 => rgb(255, 255, 255),
        13 => rgb(0x1A, 0xEB, 0xFF),
        17 => rgb(0x3F, 0xF2, 0x3F),
        _ => 0,
    });
    for (palette, colors) in [("light", Palette::light()), ("dark", Palette::dark()), ("hc", high_contrast)] {
        for dpi in [96, 192] {
            testing::set_palette(Some(colors));
            testing::set_dpi(dpi);
            let dir = dir.clone();
            let shoot = move |state: &str, w: &WindowHandle| {
                std::thread::sleep(Duration::from_millis(100));
                nh_winui::capture(w, &dir.join(format!("part-{state}-{palette}-{dpi}.png"))).unwrap();
            };
            // Allow stays in its disabled look.
            let start = || {
                let actions = Arc::new(FakeActions(mpsc::channel().0));
                PartUi::start_with("de", actions, false, Duration::from_secs(3600)).unwrap()
            };
            let connected = Status { connected: true, screen_on: true, ..tom() };

            let ui = start();
            ui.set_status(connected.clone());
            let w = ui.0.windows.get().unwrap();
            wait(&w.banner, |b| b.shown.get());
            shoot("banner", &w.banner);
            let (tx, done) = mpsc::channel();
            let end = shoot.clone();
            testing::set_dialog_shot_hook(Some(Arc::new(move |w, press| {
                end("end", &w);
                press.press(END_CANCEL);
                let _ = tx.send(());
            })));
            ui.0.open_end();
            done.recv_timeout(SOON).unwrap();
            testing::set_dialog_shot_hook(None);
            ui.off();

            let ui = start();
            for line in [
                "14:03  Geprüft: Druckerwarteschlange prüfen",
                "14:08  Datei gelesen: Logdatei des Druckers lesen",
                "14:11  Geändert: Windows-Update neu gestartet, danach den Drucker-Treiber neu installiert und die Warteschlange geleert",
                "14:15  Geprüft: Datenträger prüfen",
            ] {
                ui.add_activity(line);
            }
            let asking = ui.clone();
            rt.spawn(async move { asking.ask_screen("Tom", "Ich möchte die Fehlermeldung sehen").await });
            let w = &ui.0.windows.get().unwrap().activity;
            wait(w, |a| a.asker.current().is_some());
            shoot("activity", w);
            ui.off();

            let ui = start();
            let start = Local.with_ymd_and_hms(2026, 11, 26, 14, 2, 0).unwrap().to_utc();
            let lines = [
                "14:03  Geprüft: Datenträger prüfen",
                "14:05  Datei gelesen: Logdatei des Druckers lesen",
                "14:11  Geändert: Windows-Update neu gestartet",
                "14:14  Geprüft: Druckerwarteschlange prüfen",
                "14:17  Geändert: Druckerdienst neu gestartet, danach den Treiber neu installiert und die Warteschlange geleert",
            ];
            let end = start + chrono::Duration::minutes(18);
            let s = Summary { start, end, ..summary("Tom", lines.map(String::from).to_vec()) };
            let showing = ui.clone();
            rt.spawn(async move { showing.show_summary(&s).await });
            let w = loop {
                if let Some(w) = ui.0.state().summaries.values().next().cloned() {
                    break w;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            shoot("summary", &w);
            ui.off();
        }
    }
    testing::set_palette(None);
    testing::set_dpi(0);
}
