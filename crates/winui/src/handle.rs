//! How a window is described and reached from other threads: the queue of
//! closures posted to it, its owner's state, and timers. The backend's
//! [`Native`] is the part that knows the window system.

use crate::imp::Native;
use crate::Window;
use nh_core::CancellationToken;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Wake, Waker};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// The value in `m`, also after a panic of another thread.
pub(crate) fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Describes a new window.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub title: String,
    /// The size of the client area in DIPs. It is smaller when the screen's work
    /// area is, so lay out from [`Window::client_size`].
    pub width: i32,
    pub height: i32,
    /// Keeps the window above other windows.
    pub top_most: bool,
    /// Makes Esc act like the close box.
    pub esc_closes: bool,
    /// Keeps the window hidden when [`Window::run`] starts.
    pub hidden: bool,
    /// Makes a window without title bar, close box or taskbar button, with a
    /// thin border: a banner. Alt+F4 still closes it.
    pub popup: bool,
    /// Leaves out the minimize box (a dialog).
    pub no_minimize: bool,
    /// The window opens by itself, while the user may be typing in another program.
    /// On Linux it then comes up in front without taking the keyboard from that
    /// program ([`Window::flash`] does not, either), and the Space bar clicks a button
    /// only after a second without other keys. It changes nothing on Windows, which
    /// itself keeps a program in the background from taking the keyboard.
    pub quiet: bool,
}

impl Options {
    pub fn new(title: impl Into<String>, width: i32, height: i32) -> Options {
        Options { title: title.into(), width, height, ..Options::default() }
    }
}

type Job = Box<dyn FnOnce(&Window) + Send>;

#[derive(Default)]
pub(crate) struct Queue {
    jobs: VecDeque<Job>,
    destroyed: bool,
}

pub(crate) struct Shared {
    pub native: Native,
    queue: Mutex<Queue>,
    destroyed: CancellationToken,
    gone: Condvar, // with queue: destroyed was set
}

/// Reaches a [`Window`] from any thread or async task.
#[derive(Clone)]
pub struct WindowHandle(pub(crate) Arc<Shared>);

impl WindowHandle {
    pub(crate) fn new(native: Native) -> WindowHandle {
        let shared =
            Shared { native, queue: Mutex::default(), destroyed: CancellationToken::new(), gone: Condvar::new() };
        WindowHandle(Arc::new(shared))
    }

    /// Runs `f` on the window's thread. Closures posted from one thread run in
    /// order. Once the window is destroyed this does nothing, and closures still
    /// waiting then are dropped.
    pub fn post(&self, f: impl FnOnce(&Window) + Send + 'static) {
        {
            let mut q = lock(&self.0.queue);
            if q.destroyed {
                drop(q); // f may run code when dropped
                return;
            }
            q.jobs.push_back(Box::new(f));
        }
        self.0.native.wake();
    }

    /// Runs `f` on the window's thread and waits for its result; `None` means the
    /// window is gone and `f` did not finish. On the window's thread it runs `f`
    /// at once. Don't call it from async code: see [`WindowHandle::call_async`].
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&Window) -> R + Send + 'static) -> Option<R> {
        if self.on_window_thread() {
            return self.0.native.window().map(|w| f(&w));
        }
        let (tx, rx) = mpsc::channel();
        self.post(move |w| {
            let _ = tx.send(f(w));
        });
        // If f is dropped without running, so is its sender.
        rx.recv().ok()
    }

    /// Runs `f` on the window's thread and waits for its result; `None` means the
    /// window is gone and `f` did not finish. If the future is dropped, `f` still
    /// runs.
    pub async fn call_async<R: Send + 'static>(&self, f: impl FnOnce(&Window) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = oneshot::channel();
        self.post(move |w| {
            let _ = tx.send(f(w));
        });
        rx.await.ok()
    }

    /// Closes the window for good; [`Window::run`] then returns. It may be called
    /// more than once.
    pub fn destroy(&self) {
        if !self.on_window_thread() {
            return self.post(|w| w.destroy());
        }
        if !self.is_destroyed() {
            self.0.native.destroy();
        }
    }

    pub fn is_destroyed(&self) -> bool {
        lock(&self.0.queue).destroyed
    }

    /// A token that is cancelled once the window is destroyed.
    pub fn destroyed(&self) -> &CancellationToken {
        &self.0.destroyed
    }

    /// Blocks until the window is destroyed. Don't call it on its thread.
    pub fn wait_destroyed(&self) {
        let mut q = lock(&self.0.queue);
        while !q.destroyed {
            q = self.0.gone.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(crate) fn on_window_thread(&self) -> bool {
        self.0.native.on_thread()
    }

    /// Stops [`WindowHandle::post`] and returns the closures that did not run.
    #[must_use = "dropping them runs code"]
    pub(crate) fn close_queue(&self) -> impl Sized {
        let mut q = lock(&self.0.queue);
        q.destroyed = true;
        std::mem::take(&mut q.jobs)
    }

    /// Tells whoever waits that the window is gone.
    pub(crate) fn announce_gone(&self) {
        self.0.destroyed.cancel();
        self.0.gone.notify_all();
    }
}

/// Reaches the state a window's owner keeps on it ([`Window::bind`]) from any
/// thread or async task: a [`WindowHandle`] (to which it dereferences) whose
/// closures get the state.
pub struct Ui<T: 'static> {
    handle: WindowHandle,
    slot: usize,
    state: PhantomData<fn(&T)>,
}

/// What a person does to a window without the mouse. For tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum User {
    /// The Enter key.
    Enter,
    Esc,
    /// The close box, or Alt+F4.
    Close,
}

impl<T> Clone for Ui<T> {
    fn clone(&self) -> Self {
        Ui { handle: self.handle.clone(), slot: self.slot, state: PhantomData }
    }
}

impl<T> std::ops::Deref for Ui<T> {
    type Target = WindowHandle;
    fn deref(&self) -> &WindowHandle {
        &self.handle
    }
}

impl<T: 'static> Ui<T> {
    /// Runs `f` with the state on the window's thread, as [`WindowHandle::post`].
    pub fn post(&self, f: impl FnOnce(&Rc<T>) + Send + 'static) {
        let slot = self.slot;
        self.handle.post(move |w| {
            if let Some(state) = w.state::<T>(slot) {
                f(&state);
            }
        });
    }

    /// Runs `f` with the state on the window's thread and waits for its result, as
    /// [`WindowHandle::call`].
    pub fn call<R: Send + 'static>(&self, f: impl FnOnce(&Rc<T>) -> R + Send + 'static) -> Option<R> {
        let slot = self.slot;
        self.handle.call(move |w| w.state::<T>(slot).map(|s| f(&s))).flatten()
    }

    /// Runs `f` with the state on the window's thread and waits for its result, as
    /// [`WindowHandle::call_async`].
    pub async fn call_async<R: Send + 'static>(&self, f: impl FnOnce(&Rc<T>) -> R + Send + 'static) -> Option<R> {
        let slot = self.slot;
        self.handle.call_async(move |w| w.state::<T>(slot).map(|s| f(&s))).await.flatten()
    }
}

/// What [`Window::bind`] keeps.
pub(crate) type States = RefCell<Vec<Rc<dyn Any>>>;

impl Window {
    /// Makes a window on a thread of its own: it creates the window, calls
    /// `setup` there to add the controls and callbacks, binds the state `setup`
    /// returns and runs the message loop. It returns once `setup` has run, with
    /// the handle to the state and the thread, which ends once the window is
    /// destroyed.
    pub fn start<T: 'static>(
        o: Options,
        setup: impl FnOnce(&Window) -> Rc<T> + Send + 'static,
    ) -> io::Result<(Ui<T>, std::thread::JoinHandle<()>)> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("window".into()).spawn(move || {
            let w = match Window::new(o) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let ui = w.bind(setup(&w));
            let _ = tx.send(Ok(ui));
            w.run();
        })?;
        let ui = rx.recv().map_err(|_| io::Error::other("the window's thread ended"))??;
        Ok((ui, thread))
    }

    /// Keeps `state` with the window until it is destroyed and returns a handle
    /// that gives closures from other threads access to it.
    pub fn bind<T: 'static>(&self, state: Rc<T>) -> Ui<T> {
        let mut states = self.0.states.borrow_mut();
        states.push(state);
        Ui { handle: self.handle().clone(), slot: states.len() - 1, state: PhantomData }
    }

    fn state<T: 'static>(&self, slot: usize) -> Option<Rc<T>> {
        let state = self.0.states.borrow().get(slot)?.clone();
        state.downcast().ok()
    }

    /// Closes the window for good; `run` then returns.
    pub fn destroy(&self) {
        self.handle().destroy();
    }

    pub fn is_destroyed(&self) -> bool {
        self.handle().is_destroyed()
    }

    /// Runs the closures posted so far. They are taken one by one, so when one
    /// runs a nested message loop (a dialog) the ones after it run there.
    pub(crate) fn run_queue(&self) {
        let queue = &self.handle().0.queue;
        let mut n = lock(queue).jobs.len();
        while n > 0 {
            let Some(f) = lock(queue).jobs.pop_front() else { return };
            f(self);
            n -= 1;
        }
    }

    /// Runs `f` once on this thread after `delay` (never before it). It is
    /// dropped if the window is destroyed first.
    pub fn after(&self, delay: Duration, f: impl FnOnce() + 'static) {
        let Some(due) = Instant::now().checked_add(delay) else { return };
        let f = Cell::new(Some(f));
        let (w, id) = (Rc::downgrade(&self.0), self.new_timer_id());
        self.set_timer(id, delay, move || {
            let Some(w) = w.upgrade().map(Window) else { return };
            let left = due.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                w.arm_timer(id, left);
                return;
            }
            w.kill_timer(id);
            if let Some(f) = f.take() {
                f();
            }
        });
    }

    /// Runs `f` once on this thread when `token` is cancelled (at once, from the
    /// message loop, if it is already). It is dropped if the window is destroyed
    /// first.
    pub fn on_cancelled(&self, token: &CancellationToken, f: impl FnOnce() + 'static) {
        struct Watch {
            cancelled: RefCell<Pin<Box<dyn Future<Output = ()>>>>,
            waker: RefCell<Option<Waker>>,
            f: Cell<Option<Box<dyn FnOnce()>>>,
        }
        impl Watch {
            fn check(&self) {
                let Some(waker) = self.waker.borrow().clone() else { return };
                let done = self.cancelled.borrow_mut().as_mut().poll(&mut Context::from_waker(&waker)).is_ready();
                if done {
                    self.waker.take();
                    if let Some(f) = self.f.take() {
                        f();
                    }
                }
            }
        }
        /// Has the watch look again on the window's thread.
        struct Notify(Ui<Watch>);
        impl Wake for Notify {
            fn wake(self: Arc<Self>) {
                self.0.post(|w| w.check());
            }
        }
        let watch = Rc::new(Watch {
            cancelled: RefCell::new(Box::pin(token.clone().cancelled_owned())),
            waker: RefCell::default(),
            f: Cell::new(Some(Box::new(f))),
        });
        let notify = Arc::new(Notify(self.bind(watch.clone())));
        watch.waker.replace(Some(notify.clone().into()));
        notify.wake();
    }
}
