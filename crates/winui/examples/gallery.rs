//! Shows every control, or a dialog, to look at:
//! `gallery [light|dark|hc] [DPI] [controls|dialog] [PNG]`. With a PNG file it writes a
//! picture there and ends.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn main() -> std::io::Result<()> {
    use nh_winui::{testing, ButtonKind, CardKind, DialogButton, DialogIcon, DialogSpec, Options, Palette};
    use nh_winui::{StepState, TextStyle, Window};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map_or("", |s| s.as_str());
    nh_winui::init_dpi();
    testing::set_palette(match arg(0) {
        "light" => Some(Palette::light()),
        "dark" => Some(Palette::dark()),
        "hc" => Some(Palette::high_contrast(|i| match i {
            8 | 14 | 18 => 0x00FF_FFFF, // window text, highlight text, button text
            13 => 0x00FF_FF00,          // highlight
            17 => 0x003F_F23F,          // grey text
            26 => 0x0000_FFFF,          // links
            _ => 0,
        })),
        _ => None,
    });
    testing::set_dpi(arg(1).parse().unwrap_or(0));
    let png = args.get(3).map(PathBuf::from);

    if arg(2) == "dialog" {
        let spec = DialogSpec {
            title: "Dialog".into(),
            heading: "End the session?".into(),
            text: "The helper will be disconnected. You can start again whenever you like, with a new code.".into(),
            icon: DialogIcon::Warning,
            buttons: vec![
                DialogButton::new("Cancel", ButtonKind::Secondary, 1),
                DialogButton::new("End the session", ButtonKind::Danger, 2),
            ],
            cancel_result: 1,
            ..DialogSpec::default()
        };
        if let Some(png) = png {
            testing::set_dialog_shot_hook(Some(Arc::new(move |w, press| {
                std::thread::sleep(Duration::from_millis(500));
                nh_winui::capture(&w, &png).expect("a picture");
                press.press(1);
            })));
        }
        nh_winui::dialog(None, spec);
        return Ok(());
    }

    let w = Window::new(Options::new("Gallery", 620, 700))?;
    w.move_to(20, 20);
    let styles = [
        (TextStyle::Title, "Title"),
        (TextStyle::Heading, "Heading"),
        (TextStyle::Body, "Body text Größe"),
        (TextStyle::Small, "Small text"),
        (TextStyle::Code, "123 456"),
        (TextStyle::Mono, "mono 0O1l"),
    ];
    let mut y = 10;
    for (style, text) in styles {
        let label = w.label(20, y, 180, 34, text);
        label.set_style(style);
        y += if style == TextStyle::Code { 50 } else { 34 };
        if style == TextStyle::Code {
            label.move_to(20, y - 50, 180, 48);
        }
    }
    w.label(20, 226, 180, 20, "muted").set_muted(true);
    w.label(20, 246, 180, 20, "danger").set_danger(true);
    let cut = w.label(20, 266, 180, 20, "a single line that is too long for its label");
    cut.set_single_line(true);

    w.card(210, 10, 190, 60, CardKind::Surface);
    w.label(222, 22, 160, 36, "on a card, in two lines of text");
    w.card(210, 80, 190, 60, CardKind::Accent);
    w.pill(222, 98, 120, 24, "Connected");
    w.card(210, 150, 190, 60, CardKind::Outline);
    w.check_box(222, 160, 160, 24, "Check &me").set_checked(true);
    w.check_box(222, 184, 160, 24, "Not me");

    let steps = w.steps(420, 10, 180, &["Done", "Running", "Failed", "To do"]);
    steps.set(0, StepState::Done);
    steps.set(1, StepState::Running);
    steps.set(2, StepState::Failed);
    w.check_box(420, 150, 180, 40, "A disabled check box whose label wraps").enable(false);

    let kinds = [ButtonKind::Secondary, ButtonKind::Primary, ButtonKind::Danger];
    for (i, kind) in kinds.into_iter().enumerate() {
        let x = 210 + 130 * i as i32;
        let b = w.button(x, 220, 126, 40, &format!("{kind:?}"));
        b.set_kind(kind);
        let b = w.button(x, 262, 126, 34, "Disabled");
        b.set_kind(kind);
        b.enable(false);
    }
    let choice = w.button(14, 300, 292, 70, "Get help now");
    choice.set_kind(ButtonKind::Choice);
    choice.set_description("Your helper connects once.");
    let choice = w.button(312, 300, 292, 70, "Permanent access");
    choice.set_kind(ButtonKind::Choice);
    choice.set_glyph("?");
    choice.set_description("A longer description that needs more than a single line of text to be read.");
    let shield = w.button(17, 376, 200, 40, "Install");
    shield.set_kind(ButtonKind::Primary);
    shield.set_shield(true);

    let list = w.list_box(20, 430, 580, 120);
    list.add_line("14:03  Connected");
    list.add_line("14:04:05  A line with seconds");
    list.add_line(&format!("14:05  {}", "A long line that has to wrap. ".repeat(5)));
    list.add_line("No time");
    list.select(Some(1));

    let text = w.text_box(20, 566, 280, 60, true, true);
    text.set_text("read-only text\nsecond line");
    w.card(311, 565, 290, 62, CardKind::Surface);
    let flat = w.wrap_text_box(320, 570, 272, 52, true);
    flat.set_font_face("Consolas", 10, false);
    flat.set_text("a flat box on a card whose long line wraps at the edge");
    flat.flatten(false);
    w.text_box(20, 640, 280, 24, false, false).set_text("one line");
    if let Some(png) = png {
        let me = w.handle().clone();
        w.after(Duration::from_millis(500), move || {
            nh_winui::capture(&me, &png).expect("a picture");
            me.destroy();
        });
    }
    w.run();
    Ok(())
}
