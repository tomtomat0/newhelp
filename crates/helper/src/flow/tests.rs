//! The flows in a hidden window, with a stand-in for the administrator
//! prompt.

use super::*;
use crate::{
    setup_window::Page,
    ui::testing::{wait_for, Running},
};
use nh_core::i18n;
use std::{sync::atomic::AtomicUsize, time::Duration};
use Elevation::*;

fn open() -> Running<SetupWindow> {
    Running::start(SetupWindow::destroy, || SetupWindow::open_with("en", "1.0.0", None, "NewHelp", true))
}

#[track_caller]
fn wait_page(s: &SetupWindow, page: Page) {
    wait_for(&format!("{page:?}"), || s.page() == page);
}

#[track_caller]
fn wait_gone(s: &SetupWindow) {
    wait_for("the window to go", || s.handle().is_destroyed());
}

/// Records what it is started with and answers with `next`.
#[derive(Clone)]
struct Prompt {
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    next: Arc<Mutex<Option<Elevation>>>,
}

impl Prompt {
    fn new(next: Option<Elevation>) -> Prompt {
        Prompt { calls: Arc::default(), next: Arc::new(Mutex::new(next)) }
    }

    fn elevator(&self, s: &SetupWindow) -> Arc<Elevator> {
        let p = self.clone();
        Elevator::new(
            s.clone(),
            "en",
            Arc::new(move |args| {
                p.calls.lock().unwrap().push(args.to_vec());
                p.next.lock().unwrap().ok_or_else(|| io::Error::other("boom"))
            }),
        )
    }

    fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

fn start(s: &SetupWindow, prompt: &Prompt, installed: bool, install_here: Option<Act>) -> Arc<StartFlow> {
    let flow = Arc::new(StartFlow {
        elevator: prompt.elevator(s),
        args: vec!["--relay".into(), "ws://x".into()],
        relay: "ws://x".into(),
        lan: false,
        builtin: "wss://builtin",
        program_dir: r"C:\Program Files\NewHelp".into(),
        installed,
        install_here,
        help_at: Mutex::default(),
    });
    flow.start();
    wait_page(s, Page::Start);
    flow
}

/// The start screen stays and says why; the next click asks again.
#[test]
fn prompt_declined() {
    if !nh_winui::testing::screen() {
        return;
    }
    let (s, prompt) = (open(), Prompt::new(Some(Declined)));
    let flow = start(&s, &prompt, false, None);
    let click = |n: usize, want: &str| {
        wait_for("no prompt", || !flow.elevator.busy.load(SeqCst));
        s.show_notice("");
        s.press_choice(0);
        wait_for("the notice", || s.notice() == want);
        assert_eq!((prompt.count(), s.page()), (n, Page::Start));
    };
    let declined = i18n::t("en", "admin_needed");
    click(1, declined);
    click(2, declined);
    *prompt.next.lock().unwrap() = None;
    let why = if cfg!(windows) { i18n::t("en", "error_generic") } else { "Something went wrong: boom" };
    click(3, why);
    let args = prompt.calls.lock().unwrap()[0].clone();
    assert_eq!(args[..4], ["--relay", "ws://x", "--started", "--at"]);

    *prompt.next.lock().unwrap() = Some(Started);
    wait_for("no prompt", || !flow.elevator.busy.load(SeqCst));
    s.press_choice(0);
    wait_gone(&s);
}

#[test]
fn install_asks_first() {
    if !nh_winui::testing::screen() {
        return;
    }
    let (s, prompt) = (open(), Prompt::new(Some(Declined)));
    start(&s, &prompt, false, None);
    s.press_choice(1);
    wait_page(&s, Page::InstallConfirm);
    s.press_button(0); // Cancel
    wait_page(&s, Page::Start);
    assert_eq!(prompt.count(), 0);
    s.press_choice(1);
    wait_page(&s, Page::InstallConfirm);
    s.press_button(1);
    wait_for("the notice", || s.notice() == i18n::t("en", "admin_needed"));
    assert_eq!(s.page(), Page::InstallConfirm);
    let args = prompt.calls.lock().unwrap()[0].clone();
    assert_eq!(args[..2], ["install", "--wizard"]);
    assert_eq!(args[args.len() - 3..], ["--relay", "ws://x", "--no-lan"]);
    drop(s);

    let s = open();
    start(&s, &prompt, true, None);
    assert_eq!(s.choices(), 1, "the installed program has nothing to install");
}

/// With administrator rights already, nothing is started again.
#[test]
fn started_with_rights() {
    if !nh_winui::testing::screen() {
        return;
    }
    let prompt = Prompt::new(Some(Started));
    let s = open();
    let flow = start(&s, &prompt, false, Some(Arc::new(|| panic!("Install ran on Help"))));
    let at = s.position();
    s.press_choice(0);
    wait_gone(&s);
    assert_eq!(*flow.help_at.lock().unwrap(), Some(at));
    drop(s);

    let s = open();
    let wizard = Wizard::install(s.clone(), "en", |_| Ok(()), || ());
    let flow = start(&s, &prompt, false, Some(Arc::new(move || wizard.start())));
    s.press_choice(1);
    wait_page(&s, Page::InstallConfirm);
    s.press_button(1);
    wait_page(&s, Page::Done);
    assert_eq!((prompt.count(), *flow.help_at.lock().unwrap()), (0, None));
}

/// Try again runs a failed installation again; Open, even clicked twice,
/// starts the program once and closes the window.
#[test]
fn install_wizard() {
    if !nh_winui::testing::screen() {
        return;
    }
    let s = open();
    let (runs, opened) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (run, open) = (runs.clone(), opened.clone());
    let wizard = Wizard::install(
        s.clone(),
        "en",
        move |progress| {
            progress(InstallStep::Copy);
            if run.fetch_add(1, SeqCst) == 0 {
                anyhow::bail!("disk full");
            }
            progress(InstallStep::Shortcut);
            progress(InstallStep::Entry);
            Ok(())
        },
        move || {
            open.fetch_add(1, SeqCst);
            thread::sleep(Duration::from_millis(50));
        },
    );
    wizard.start();
    wait_page(&s, Page::Failed);
    assert!(!wizard.ok());
    s.press_button(1);
    wait_page(&s, Page::Done);
    assert!(wizard.ok() && runs.load(SeqCst) == 2);
    s.press_button(1);
    s.press_button(1);
    wait_gone(&s);
    assert_eq!(opened.load(SeqCst), 1);
}

#[test]
fn uninstall_asks_first() {
    if !nh_winui::testing::screen() {
        return;
    }
    let (s, prompt) = (open(), Prompt::new(Some(Declined)));
    confirm_uninstall(&prompt.elevator(&s));
    wait_page(&s, Page::UninstallConfirm);
    s.press_button(1);
    wait_for("the notice", || s.notice() == i18n::t("en", "admin_needed"));
    assert_eq!(prompt.calls.lock().unwrap()[0][..2], ["uninstall", "--wizard"]);
    s.press_button(0);
    wait_gone(&s);
}

/// The last step starts once, after the window has closed, and only if the
/// removal worked.
#[test]
fn last_step_after_closing() {
    if !nh_winui::testing::screen() {
        return;
    }
    for (removed, finished, code, failures) in [(true, true, 0, 0), (false, true, 1, 0), (true, false, 1, 1)] {
        let s = open();
        let wizard = Wizard::uninstall(s.clone(), "en", r"C:\ProgramData\NewHelp", move |progress| {
            progress(UninstallStep::Service);
            anyhow::ensure!(removed, "access denied");
            for step in [UninstallStep::Access, UninstallStep::Shortcuts, UninstallStep::Entry] {
                progress(step);
            }
            Ok(())
        });
        assert!(wizard.steps.len() == 4 && wizard.primary.is_none());
        wizard.start();
        wait_page(&s, if removed { Page::Done } else { Page::Failed });
        let (runs, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let closed = || {
            thread::sleep(Duration::from_millis(100));
            assert_eq!(runs.load(SeqCst), 0, "the page is still open");
            s.destroy();
            wait_gone(&s);
        };
        let finish = || {
            runs.fetch_add(1, SeqCst);
            anyhow::ensure!(finished, "no copy");
            Ok(())
        };
        let got = finish_after_close(&wizard, closed, finish, |_| {
            failed.fetch_add(1, SeqCst);
        });
        assert_eq!((got, runs.into_inner(), failed.into_inner()), (code, removed as usize, failures));
    }
}
