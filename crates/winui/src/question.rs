//! Allow/Deny questions in a window.

use crate::{Control, Ui, Window};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;
use tokio::sync::oneshot;

/// How long Allow stays disabled once a question opens, so a click meant for something
/// else (the user was about to click where the button appears) cannot consent.
pub const ALLOW_DELAY: Duration = Duration::from_secs(1);

/// What an [`Asker`] calls on the window's thread. `T` is what the window needs to show
/// and answer a question.
#[allow(clippy::type_complexity)]
pub struct AskerHooks<T> {
    /// Shows a question's own text and controls.
    pub show: Box<dyn Fn(&T)>,
    /// Hides them.
    pub hide: Box<dyn Fn(&T)>,
    /// Runs when the user answers, before the question closes (it may still read its
    /// controls).
    pub on_answer: Box<dyn Fn(&T, bool)>,
    /// Runs after a question opens or closes, to lay the window out again.
    pub changed: Box<dyn Fn()>,
}

impl<T> Default for AskerHooks<T> {
    /// Hooks that do nothing.
    fn default() -> Self {
        AskerHooks {
            show: Box::new(|_| {}),
            hide: Box::new(|_| {}),
            on_answer: Box::new(|_, _| {}),
            changed: Box::new(|| {}),
        }
    }
}

struct Question<T> {
    id: u64,
    info: Rc<T>,
    answer: oneshot::Sender<bool>,
}

struct Inner<T> {
    w: Window,
    allow: Control,
    deny: Control,
    focus: Option<Control>,
    hooks: RefCell<Rc<AskerHooks<T>>>,
    open: RefCell<Option<Question<T>>>,
    last_id: Cell<u64>,
}

/// Shows Allow/Deny questions in a window, one at a time: a new question answers the
/// open one Deny. Allow stays disabled for a delay after a question opens, and the
/// window is brought to the user's attention. It belongs to the window's thread; other
/// threads ask through its [`AskerHandle`].
pub struct Asker<T: 'static> {
    inner: Rc<Inner<T>>,
    handle: AskerHandle<T>,
}

impl<T: 'static> Clone for Asker<T> {
    fn clone(&self) -> Self {
        Asker { inner: self.inner.clone(), handle: self.handle.clone() }
    }
}

impl<T: 'static> Asker<T> {
    /// An asker over the window's `allow` and `deny` buttons, which it shows while a
    /// question is open and whose clicks it handles. Neither should be the default
    /// button, so Enter answers nothing. `focus` gets the keyboard focus when a question
    /// opens, so a key pressed meanwhile can't answer it. On Linux, where the window may
    /// take the keyboard from a program the user types in, the Space bar also clicks
    /// `allow` only after a second without other keys.
    pub fn new(w: &Window, allow: &Control, deny: &Control, focus: Option<&Control>) -> Asker<T> {
        let inner = Rc::new(Inner {
            w: w.clone(),
            allow: allow.clone(),
            deny: deny.clone(),
            focus: focus.cloned(),
            hooks: RefCell::default(),
            open: RefCell::new(None),
            last_id: Cell::new(0),
        });
        for (button, yes) in [(allow, true), (deny, false)] {
            let inner = inner.clone();
            button.set_on_click(move || inner.answer(yes));
            button.show(false);
        }
        // The question may come while the user types somewhere else.
        #[cfg(not(windows))]
        allow.set_careful(true);
        w.on_destroy({
            let inner = inner.clone();
            // The hooks usually refer back to what owns the asker, and whoever waits
            // for an answer gets none.
            move || {
                let old = (inner.hooks.take(), inner.open.take());
                drop(old);
            }
        });
        let handle = AskerHandle(w.bind(inner.clone()));
        Asker { inner, handle }
    }

    /// Sets the hooks.
    pub fn set_hooks(&self, hooks: AskerHooks<T>) {
        let old = self.inner.hooks.replace(Rc::new(hooks));
        drop(old); // not while borrowed
    }

    /// The handle other threads ask through.
    pub fn handle(&self) -> &AskerHandle<T> {
        &self.handle
    }

    /// The open question.
    pub fn current(&self) -> Option<Rc<T>> {
        self.inner.open.borrow().as_ref().map(|q| q.info.clone())
    }

    /// Opens a question, answering an open one Deny, with Allow disabled for `delay`, and
    /// flashes the window. Dropping the answer closes the question.
    pub fn open(&self, info: T, delay: Duration) -> Answer
    where
        T: Send,
    {
        let (id, answer) = self.inner.open(info, delay);
        let ui = self.handle.0.clone();
        Answer { answer, close: Some(Box::new(move || ui.post(move |a| drop(a.close(Some(id)))))) }
    }

    /// Answers the open question (as Allow or Deny would).
    pub fn answer(&self, yes: bool) {
        self.inner.answer(yes);
    }

    /// Closes the open question, if any, answering it Deny.
    pub fn cancel(&self) {
        if let Some(answer) = self.inner.close(None) {
            let _ = answer.send(false);
        }
    }
}

impl<T: 'static> Inner<T> {
    /// The hooks, not borrowed while they run.
    fn hooks(&self) -> Rc<AskerHooks<T>> {
        self.hooks.borrow().clone()
    }

    fn is_open(&self, id: u64) -> bool {
        self.open.borrow().as_ref().is_some_and(|q| q.id == id)
    }

    fn open(self: &Rc<Self>, info: T, delay: Duration) -> (u64, oneshot::Receiver<bool>) {
        if let Some(answer) = self.close(None) {
            let _ = answer.send(false);
        }
        let id = self.last_id.get() + 1;
        self.last_id.set(id);
        let (answer, rx) = oneshot::channel();
        let info = Rc::new(info);
        self.open.replace(Some(Question { id, info: info.clone(), answer }));
        (self.hooks().show)(&info);
        if let Some(c) = &self.focus {
            c.focus();
        }
        self.allow.enable(delay.is_zero());
        if !delay.is_zero() {
            let a = self.clone();
            self.w.after(delay, move || {
                if a.is_open(id) {
                    a.allow.enable(true);
                }
            });
        }
        self.allow.show(true);
        self.deny.show(true);
        (self.hooks().changed)();
        self.w.flash();
        (id, rx)
    }

    /// Hides question `id` (or any) if it is open, and returns where its answer goes.
    fn close(&self, id: Option<u64>) -> Option<oneshot::Sender<bool>> {
        if id.is_some_and(|id| !self.is_open(id)) {
            return None;
        }
        let q = self.open.take()?;
        let hooks = self.hooks();
        (hooks.hide)(&q.info);
        self.allow.show(false);
        self.deny.show(false);
        (hooks.changed)();
        Some(q.answer)
    }

    fn answer(&self, yes: bool) {
        let Some((id, info)) = self.open.borrow().as_ref().map(|q| (q.id, q.info.clone())) else { return };
        (self.hooks().on_answer)(&info, yes);
        if let Some(answer) = self.close(Some(id)) {
            let _ = answer.send(yes);
        }
    }
}

/// The answer to a question that [`Asker::open`] opened. Dropping it closes the question.
pub struct Answer {
    answer: oneshot::Receiver<bool>,
    close: Option<Box<dyn FnOnce() + Send>>,
}

impl Answer {
    /// Waits for the answer: false for Deny, also if another question took this one's
    /// place or the window is gone.
    pub async fn wait(mut self) -> bool {
        let yes = (&mut self.answer).await.unwrap_or(false);
        self.close = None; // closed already
        yes
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        if let Some(close) = self.close.take() {
            close();
        }
    }
}

/// Asks through an [`Asker`] from any thread or async task.
pub struct AskerHandle<T: 'static>(Ui<Inner<T>>);

impl<T: 'static> Clone for AskerHandle<T> {
    fn clone(&self) -> Self {
        AskerHandle(self.0.clone())
    }
}

impl<T: Send + 'static> AskerHandle<T> {
    /// Opens a question (as [`Asker::open`]) and waits for the answer. If the future is
    /// dropped, the question closes. False if the window is gone.
    pub async fn ask(&self, info: T, delay: Duration) -> bool {
        let ui = self.0.clone();
        let opened = self.0.call_async(move |a| {
            let (id, answer) = a.open(info, delay);
            Answer { answer, close: Some(Box::new(move || ui.post(move |a| drop(a.close(Some(id)))))) }
        });
        match opened.await {
            Some(answer) => answer.wait().await,
            None => false,
        }
    }
}
