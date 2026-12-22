//! Pictures of every state of the windows, to look at.

use crate::{
    code_window::{CodeWindow, PERMANENT_ALLOW_DELAY},
    setup_window::{Act, SetupWindow},
    ui::testing::{wait_for, Running},
};
use nh_core::i18n::{t, tf};
use nh_platform::install::Question;
use nh_session::{ActivityKind::*, Reach, Ui};
use nh_winui::{rgb, testing, Palette, StepState, WindowHandle};
use std::{fs, path::PathBuf, sync::Arc, thread::sleep, time::Duration};
use tokio::runtime::Runtime;

/// Writes `$NH_SHOTS_DIR/helper-<state>-<palette>-<dpi>.png` for each state of
/// the windows in German, in light, dark and high contrast at 100 % and 200 %.
///
/// With `NH_SHOTS_MARKERS` set it writes no pictures but files with the ending
/// `.want`, and waits until each is deleted: Wine can't draw a window's
/// controls into a picture, so a script takes it from the screen.
#[test]
#[ignore = "for looking at; run it alone with NH_SHOTS_DIR set"]
fn shots() {
    let dir = PathBuf::from(std::env::var_os("NH_SHOTS_DIR").expect("NH_SHOTS_DIR is not set"));
    fs::create_dir_all(&dir).unwrap();
    let markers = std::env::var_os("NH_SHOTS_MARKERS").is_some();
    let only = std::env::var("NH_SHOTS_ONLY").unwrap_or_default();
    nh_winui::init_dpi();
    let rt = Runtime::new().unwrap();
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
            let shoot = |state: &str, w: &WindowHandle| {
                let name = format!("helper-{state}-{palette}-{dpi}");
                w.call(|w| w.show());
                sleep(Duration::from_millis(100));
                if markers {
                    let marker = dir.join(format!("{name}.want"));
                    fs::write(&marker, "").unwrap();
                    while marker.exists() {
                        sleep(Duration::from_millis(20));
                    }
                } else {
                    nh_winui::capture(w, &dir.join(format!("{name}.png"))).unwrap();
                }
            };
            let wanted = |state: &str| format!("helper-{state}-{palette}-{dpi}").contains(&only);
            let code = |state: &str, setup: &dyn Fn(&CodeWindow)| {
                if !wanted(state) {
                    return;
                }
                // Allow stays in its disabled look.
                let ui = Running::start(CodeWindow::destroy, || {
                    CodeWindow::open_for_shots("de", 1800 * PERMANENT_ALLOW_DELAY)
                });
                setup(&ui);
                shoot(state, ui.handle());
            };
            for (state, reach) in
                [("code", Reach::Everywhere), ("code-lan", Reach::LanRelayDown), ("code-lan-only", Reach::LanNoRelay)]
            {
                code(state, &|ui| {
                    ui.show_code("48210937", reach);
                    ui.status("connecting");
                });
            }
            let connected = |ui: &CodeWindow| {
                ui.activity(Connected, "Tom");
                ui.activity(RanReadOnly, "Druckerwarteschlange prüfen");
                ui.activity(ReadFile, "Logdatei des Druckers lesen");
                ui.activity(SystemInfo, "Datenträger prüfen");
            };
            code("connected", &connected);
            code("question", &|ui| {
                connected(ui);
                let asking = ui.clone();
                rt.spawn(async move { asking.ask_screen_view("Tom", "Ich möchte die Fehlermeldung sehen").await });
                wait_for("the question", || ui.is_asking());
            });
            code("permanent", &|ui| {
                ui.activity(Connected, "Tom");
                let q = Question {
                    supporter: "Tom".into(),
                    verified: true,
                    pc_name: String::new(),
                    note: "damit ich die Sicherungen weiter betreuen kann".into(),
                    replaces: String::new(),
                };
                let asking = ui.clone();
                rt.spawn(async move { asking.ask_permanent(q).await });
                wait_for("the question", || ui.is_asking());
            });

            let s = Running::start(SetupWindow::destroy, || SetupWindow::open("de", "1.4.0", None, "NewHelp"));
            let act = || Arc::new(|| ()) as Act;
            let text = |key| t("de", key).to_string();
            let page = |state: &str, show: &dyn Fn()| {
                if wanted(state) {
                    show();
                    shoot(state, s.handle());
                }
            };
            page("setup-start", &|| s.show_start(act(), Some(act())));
            page("setup-install", &|| s.show_install_confirm(r"C:\Program Files\NewHelp", act(), act()));
            page("setup-progress", &|| {
                s.show_progress(
                    &text("inst_running"),
                    &["inst_step_copy", "inst_step_shortcut", "inst_step_entry"].map(text),
                );
                // No step runs: the spinner would make each picture another.
                s.set_step(0, StepState::Done);
                s.set_step(1, StepState::Done);
            });
            page("setup-done", &|| {
                s.show_done(&text("inst_done_title"), &text("installed"), Some((text("open_app"), act())))
            });
            page("setup-failed", &|| {
                s.show_failed(&text("inst_failed_title"), &tf("de", "install_failed", &[&"Zugriff verweigert"]), act());
            });
            page("setup-uninstall", &|| s.show_uninstall_confirm(act(), act()));
        }
    }
    testing::set_palette(None);
    testing::set_dpi(0);
}
