//! A small layer over the desktop's user interface: top-level windows with
//! labels, buttons, check boxes, list boxes, text boxes, cards, a status pill
//! and a checklist, laid out in device-independent pixels (DIPs, pixels at
//! 100 % scaling), a tray icon, dialogs, and Allow/Deny questions. It draws in
//! a light, dark or high-contrast palette and follows changes of the theme and
//! the scaling.
//!
//! # Threads
//!
//! A [`Window`], its [`Control`]s and everything else on it belong to the
//! thread that made the window (they are not `Send`). Other threads and async
//! tasks reach it through a [`WindowHandle`], which posts closures to the
//! window's thread. Since closures sent there cannot carry the window's
//! controls, a window keeps its owner's state ([`Window::bind`]) and the
//! typed handle [`Ui`] gives posted closures a reference to it:
//!
//! ```no_run
//! # fn demo() -> std::io::Result<()> {
//! use nh_winui::{Control, Options, Window};
//! use std::rc::Rc;
//! struct Hello { label: Control }
//! let (ui, thread) = Window::start(Options::new("Hello", 300, 200), |w| {
//!     let label = w.label(20, 20, 260, 20, "…");
//!     let close = w.button(20, 60, 100, 40, "Close");
//!     close.set_on_click({ let w = w.clone(); move || w.destroy() });
//!     Rc::new(Hello { label })
//! })?;
//! ui.post(|hello| hello.label.set_text("Hello"));
//! ui.wait_destroyed();
//! # drop(thread); Ok(()) }
//! ```
//!
//! Callbacks may do anything: open a dialog (which runs a nested message loop),
//! move or replace controls, set other callbacks, or destroy their own window.
//!
//! # Backends
//!
//! Win32 on Windows; on Linux the X11 protocol (which Wayland desktops speak
//! through XWayland) with the crate's own drawing, and the tray icon over D-Bus.
//! There, [`has_display`] tells whether there is a screen to show windows on,
//! [`has_font`] whether there is a font to write with, and [`set_display_user`]
//! whose screen it is when the program runs as root.

mod button;
mod dialog;
mod handle;
mod menu;
mod metrics;
mod question;
mod steps;
mod surface;
mod theme;

#[cfg(windows)]
mod win;
#[cfg(not(windows))]
mod x11;

#[cfg(windows)]
use win as imp;
#[cfg(not(windows))]
use x11 as imp;

pub use button::ButtonKind;
pub use dialog::{ask_yes_no, dialog, message, set_language, DialogButton, DialogIcon, DialogSpec};
pub use handle::{Options, Ui, WindowHandle};
pub use imp::*;
pub use menu::{MenuItem, TrayIcon};
pub use metrics::overlaps;
pub use question::{Answer, Asker, AskerHandle, AskerHooks, ALLOW_DELAY};
pub use steps::Steps;
pub use surface::{CardKind, StepState};
pub use theme::{rgb, Palette, TextStyle};
