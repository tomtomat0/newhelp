//! The windows the human supporter answers and watches in: the mode question,
//! the approval of a change, the confirmation of permanent access, and the
//! live feed. Every question fails closed: an error, a closed window or a
//! dropped future is never a yes.

mod approval_dialog;
mod feed_window;

pub use approval_dialog::approve;
pub use feed_window::run_feed_window;

use crate::approval::{permanent_text, PermanentRequest};
use nh_core::{proto::Mode, CancellationToken};
use nh_winui::{ButtonKind, DialogButton, DialogIcon, DialogSpec};

const YES: i32 = 1;
const NO: i32 = 2;

/// Room around a button for its focus ring, in DIPs: a button's control is this
/// much larger than the button on each side.
const RING: i32 = 3;

/// Prepares the process for windows (sharp at every display scaling, English
/// texts). Call it before the first window, first thing in `main`.
pub fn init() {
    nh_winui::init_dpi();
    nh_winui::set_language("en");
}

/// Whether windows can be shown: on Linux there may be no desktop.
pub fn available() -> bool {
    #[cfg(windows)]
    return true;
    #[cfg(not(windows))]
    nh_winui::has_display()
}

/// Asks whether the session starts in Supervised mode, the default and what
/// closing the window means, or in Auto. Dropping the future closes the
/// window.
pub async fn choose_mode() -> anyhow::Result<Mode> {
    let text = "Start this session in Supervised mode?\n\nYes = Supervised (recommended), No = Auto";
    Ok(if ask(text.into(), YES).await? { Mode::Supervised } else { Mode::Auto })
}

/// Asks whether to set up permanent access; closing the window means no.
/// Dropping the future closes the window.
pub async fn confirm_permanent(r: &PermanentRequest) -> anyhow::Result<bool> {
    ask(permanent_text(r), NO).await
}

/// Asks a question above all other windows. `closed` is the answer of the
/// close box and Esc, and the one if no window can be made. Neither button is
/// the default, so Enter answers nothing.
async fn ask(text: String, closed: i32) -> anyhow::Result<bool> {
    let close = CancellationToken::new();
    let _close_if_dropped = close.clone().drop_guard();
    let spec = DialogSpec {
        title: "NewHelp".into(),
        text,
        icon: DialogIcon::Question,
        buttons: vec![
            DialogButton::new("No", ButtonKind::Secondary, NO),
            DialogButton::new("Yes", ButtonKind::Primary, YES),
        ],
        cancel_result: closed,
        top_most: true,
        close: Some(close),
        ..DialogSpec::default()
    };
    Ok(tokio::task::spawn_blocking(move || nh_winui::dialog(None, spec)).await? == YES)
}

#[cfg(test)]
mod tests;
