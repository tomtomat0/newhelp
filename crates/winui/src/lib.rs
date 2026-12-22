//! A small layer over the Win32 user interface: top-level windows with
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
//! # #[cfg(windows)] fn demo() -> std::io::Result<()> {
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
//! The windows exist only on Windows; elsewhere the crate has just the colours
//! and the look of the controls.

#![cfg_attr(not(windows), allow(dead_code))]

mod button;
mod surface;
mod theme;

#[cfg(windows)]
mod win;

pub use button::ButtonKind;
pub use surface::{CardKind, StepState};
pub use theme::{rgb, Palette, TextStyle};
#[cfg(windows)]
pub use win::*;
