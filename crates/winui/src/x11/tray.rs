//! The window's icon in the desktop's tray and its menu.
//!
//! The tray takes icons over the session bus (StatusNotifierItem, its menu as
//! com.canonical.dbusmenu). Not every desktop has one: while nobody shows the icon, a
//! small button on the screen stands in for it.

use super::desktop::{run, session_bus, BUS_TIME};
use super::icon::{app_icon, AppIcon};
use super::menu::{self, PopupMenu};
use super::raster::{rect, Rect};
use super::window::{spawn_as_user, Window};
use crate::handle::{lock, Options, WindowHandle};
use crate::menu::{MenuItem, TrayIcon, MAX_MENU_ITEMS};
use futures_util::StreamExt;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Structure, Value};
use zbus::{fdo, interface, Connection, Proxy};

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// How long the tray may take to appear before the button stands in for it: at logon
/// the panel starts a little later than this program.
const CHIP_DELAY: Duration = Duration::from_secs(2);
/// How long [`Window::add_tray`] waits to know whether there is a tray.
const HOST_TIME: Duration = Duration::from_millis(500);
/// The button's height, its space beside the text and to the screen's edges, in DIPs.
const CHIP_HEIGHT: i32 = 42;
const CHIP_PAD: i32 = 50;
const CHIP_MARGIN: i32 = 16;
/// The program's name on the button.
const NAME: &str = "NewHelp";
/// Revisions of the menu count up to here, then from 0 again, so item IDs stay positive.
const REVISIONS: u32 = 1 << 24;

/// A window's tray icon.
#[derive(Default)]
pub(crate) struct Tray {
    on: Cell<bool>,
    /// The icon was added and not removed since.
    wanted: Cell<bool>,
    tip: RefCell<String>,
    icon: Cell<TrayIcon>,
    menu: RefCell<Vec<MenuItem>>,
    revision: Cell<u32>,
    /// The menu before this one, which may still be open, and its revision.
    old_menu: RefCell<(u32, Vec<MenuItem>)>,
    link: RefCell<Option<Link>>,
    /// A tray shows the icon.
    hosted: Cell<bool>,
    chip: RefCell<Option<Window>>,
    /// The timer that shows the button, 0 if there is none.
    chip_timer: Cell<usize>,
}

impl Tray {
    /// Drops the menu's callbacks; the window is gone.
    pub fn release(&self) {
        let old = (self.menu.take(), self.old_menu.take());
        drop(old);
    }
}

/// The way to the thread that has the icon on the bus. The thread ends when it is
/// dropped.
struct Link {
    look: Arc<Mutex<Look>>,
    changed: UnboundedSender<Change>,
}

/// What of the look changed.
enum Change {
    Icon,
    Tip,
    Menu,
}

/// How the icon and its menu look.
#[derive(Default)]
struct Look {
    icon: TrayIcon,
    tip: String,
    menu: Vec<Entry>,
    revision: u32,
}

/// An item of the menu.
#[derive(Clone, PartialEq, Eq)]
struct Entry {
    text: String,
    disabled: bool,
    checked: bool,
}

fn entries(items: &[MenuItem]) -> Vec<Entry> {
    let entry = |i: &MenuItem| Entry { text: i.text.clone(), disabled: i.disabled, checked: i.checked };
    items.iter().map(entry).collect()
}

/// The ID of item `i` of the menu in `revision`. 0 is the menu itself.
fn item_id(revision: u32, i: usize) -> i32 {
    (revision as i32) * MAX_MENU_ITEMS as i32 + i as i32 + 1
}

/// The revision and index of an item's ID.
fn item_of(id: i32) -> Option<(u32, usize)> {
    let n = usize::try_from(id.checked_sub(1)?).ok()?;
    Some(((n / MAX_MENU_ITEMS) as u32, n % MAX_MENU_ITEMS))
}

impl Window {
    /// Shows the window's icon in the desktop's tray with `tip` as its tooltip.
    /// Clicking the icon opens the tray menu if there is one
    /// ([`Window::set_tray_menu`]), else brings the window to the front. If the icon is
    /// already shown, only the tooltip changes. While the desktop has no tray
    /// ([`Window::tray_hosted`]), a small button above the other windows stands in for
    /// the icon and does the same; the icon moves to the tray when there is one. The
    /// error means that the desktop has no session bus: then only the button shows.
    pub fn add_tray(&self, tip: &str) -> io::Result<()> {
        let t = &self.0.tray;
        if self.is_destroyed() {
            return Err(io::Error::other("the window is gone"));
        }
        if t.on.get() {
            self.set_tray_tip(tip);
            return Ok(());
        }
        t.tip.replace(tip.into());
        t.wanted.set(true);
        self.update_chip();
        let (icon, tip) = (t.icon.get(), tip.into());
        let look = Look { icon, tip, menu: entries(&t.menu.borrow()), revision: t.revision.get() };
        let look = Arc::new(Mutex::new(look));
        let (changed, changes) = unbounded_channel();
        let (tell, told) = mpsc::channel();
        let (w, shared) = (self.handle().clone(), look.clone());
        spawn_as_user("tray", move || {
            let failed = tell.clone();
            run(async move {
                if let Err(e) = serve(w, shared, changes, tell).await {
                    let _ = failed.send(Err(io::Error::other(format!("no session bus for the tray icon: {e}"))));
                }
                Some(())
            });
        })?;
        let gone = |_| Err(io::Error::other("no session bus for the tray icon"));
        told.recv().unwrap_or_else(|_| gone(()))?;
        t.on.set(true);
        t.link.replace(Some(Link { look, changed }));
        if let Ok(Ok(hosted)) = told.recv_timeout(HOST_TIME) {
            self.set_hosted(hosted);
        }
        Ok(())
    }

    /// Whether the tray icon was added (and the desktop has a session bus for it).
    pub fn tray_on(&self) -> bool {
        self.0.tray.on.get()
    }

    /// Whether the desktop has a tray that shows the icon now. If not, the button
    /// described at [`Window::add_tray`] does.
    pub fn tray_hosted(&self) -> bool {
        self.0.tray.hosted.get()
    }

    /// The tray icon's tooltip (the last one set).
    pub fn tray_tip(&self) -> String {
        self.0.tray.tip.borrow().clone()
    }

    /// Changes the tray icon's tooltip; it does nothing if there is no tray icon.
    pub fn set_tray_tip(&self, tip: &str) {
        let t = &self.0.tray;
        if !t.wanted.get() || t.tip.replace(tip.into()) == tip {
            return;
        }
        self.change_look(Change::Tip, |l| l.tip = tip.into());
        self.update_chip();
    }

    /// Picks the tray icon, shown or not yet.
    pub fn set_tray_icon(&self, icon: TrayIcon) {
        if self.0.tray.icon.replace(icon) != icon {
            self.change_look(Change::Icon, |l| l.icon = icon);
            self.update_chip();
        }
    }

    /// The tray icon picked last.
    pub fn tray_icon(&self) -> TrayIcon {
        self.0.tray.icon.get()
    }

    pub(crate) fn tray_app_icon(&self) -> AppIcon {
        match self.tray_icon() {
            TrayIcon::Idle => AppIcon::App,
            TrayIcon::Connected => AppIcon::Connected,
        }
    }

    /// Removes the tray icon, if any. Destroying the window removes it too.
    pub fn remove_tray(&self) {
        let t = &self.0.tray;
        t.wanted.set(false);
        t.on.set(false);
        t.hosted.set(false);
        t.link.take();
        self.update_chip();
        let open = self.0.display.menu.borrow().as_ref().is_some_and(|m| m.belongs_to(self));
        if open {
            menu::close(&self.0.display);
        }
    }

    /// Sets the menu a left or right click on the tray icon opens (none: a click brings
    /// the window to the front). At most 64 items.
    pub fn set_tray_menu(&self, mut items: Vec<MenuItem>) {
        items.truncate(MAX_MENU_ITEMS);
        let t = &self.0.tray;
        let new = entries(&items);
        let same = new == entries(&t.menu.borrow());
        let old = t.menu.replace(items);
        if same {
            return drop(old); // the same items, so an open menu may stay
        }
        let revision = t.revision.get();
        t.revision.set((revision + 1) % REVISIONS);
        let older = t.old_menu.replace((revision, old));
        drop(older); // not while borrowed
        self.change_look(Change::Menu, |l| (l.menu, l.revision) = (new, t.revision.get()));
    }

    /// The tray menu's items.
    pub fn tray_menu(&self) -> Vec<MenuItem> {
        self.0.tray.menu.borrow().clone()
    }

    fn change_look(&self, what: Change, change: impl FnOnce(&mut Look)) {
        if let Some(link) = &*self.0.tray.link.borrow() {
            change(&mut lock(&link.look));
            let _ = link.changed.send(what); // the bus is gone
        }
    }

    /// The user chose an item in the tray's menu.
    fn tray_item_clicked(&self, id: i32) {
        let (t, Some((revision, i))) = (&self.0.tray, item_of(id)) else { return };
        let item = if revision == t.revision.get() {
            t.menu.borrow().get(i).cloned()
        } else {
            // The menu changed while it was open.
            let old = t.old_menu.borrow();
            old.1.get(i).filter(|_| old.0 == revision).cloned()
        };
        if let Some(item) = item {
            item.click();
        }
    }

    /// The user clicked the icon, not an item of a menu the tray shows itself.
    pub(crate) fn tray_clicked(&self, near: Rect) {
        let items = self.tray_menu();
        if items.is_empty() {
            self.restore();
        } else {
            PopupMenu::open(self, items, near);
        }
    }

    fn set_hosted(&self, hosted: bool) {
        if self.0.tray.on.get() {
            self.0.tray.hosted.set(hosted);
            self.update_chip();
        }
    }

    // --- the button that stands in for the tray ---

    /// Shows, changes or removes the button.
    fn update_chip(&self) {
        let t = &self.0.tray;
        if !t.wanted.get() || t.hosted.get() {
            let timer = t.chip_timer.take();
            if timer != 0 {
                self.kill_timer(timer);
            }
            if let Some(chip) = t.chip.take() {
                chip.destroy();
            }
            return;
        }
        let chip = t.chip.borrow().clone();
        if let Some(chip) = chip {
            chip.set_title(&self.tray_tip());
            chip.0.tray.icon.set(t.icon.get());
            chip.repaint_all();
        } else if t.chip_timer.get() == 0 {
            let (id, w) = (self.new_timer_id(), std::rc::Rc::downgrade(&self.0));
            t.chip_timer.set(id);
            self.set_timer(id, CHIP_DELAY, move || {
                if let Some(w) = w.upgrade().map(Window) {
                    w.kill_timer(id);
                    w.0.tray.chip_timer.set(0);
                    w.show_chip();
                }
            });
        }
    }

    fn show_chip(&self) {
        let options =
            Options { popup: true, top_most: true, hidden: true, ..Options::new(self.tray_tip(), 120, CHIP_HEIGHT) };
        let Ok(chip) = Window::new(options) else { return };
        chip.set_on_close(|| {}); // it goes with the tray icon
        chip.0.draggable.set(true);
        chip.0.tray.icon.set(self.tray_icon());
        let button = chip.button(0, 0, 120, CHIP_HEIGHT, NAME);
        button.0.app_icon.set(true);
        let width = button.text_width(NAME) + CHIP_PAD;
        chip.set_client_size(width, CHIP_HEIGHT);
        button.move_to(0, 0, width, CHIP_HEIGHT);
        let owner = std::rc::Rc::downgrade(&self.0);
        let me = chip.handle().clone();
        button.set_on_click(move || {
            if let Some(owner) = owner.upgrade() {
                Window(owner).tray_clicked(me.place().0);
            }
        });
        let (work, margin) = (self.0.display.primary_monitor().work, chip.px(CHIP_MARGIN));
        let (cx, cy) = chip.window_size_px();
        chip.move_to(work.right - cx - margin, work.bottom - cy - margin);
        chip.show();
        self.0.tray.chip.replace(Some(chip));
    }

    /// The button, for tests.
    #[cfg(test)]
    pub(crate) fn tray_chip(&self) -> Option<Window> {
        self.0.tray.chip.borrow().clone()
    }
}

// --- on the bus ---

/// Shows the icon on the bus until `changes` ends. It tells `tell` once the bus is
/// reached, then whether there is a tray; later the window learns when that changes.
async fn serve(
    w: WindowHandle,
    look: Arc<Mutex<Look>>,
    mut changes: UnboundedReceiver<Change>,
    tell: mpsc::Sender<io::Result<bool>>,
) -> zbus::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let bus = session_bus().await?;
    let name = format!("org.kde.StatusNotifierItem-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let item = Item { look: look.clone(), w: w.clone() };
    bus.object_server().at(ITEM_PATH, item).await?;
    bus.object_server().at(MENU_PATH, Menu { look, w: w.clone() }).await?;
    bus.request_name(name.as_str()).await?;
    let _ = tell.send(Ok(true));

    let watcher = zbus::proxy::Builder::<Proxy>::new(&bus)
        .destination(WATCHER)?
        .path(WATCHER_PATH)?
        .interface(WATCHER)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let mut owners = watcher.receive_owner_changed().await?;
    let mut come = watcher.receive_signal("StatusNotifierHostRegistered").await?;
    let mut gone = watcher.receive_signal("StatusNotifierHostUnregistered").await?;
    let mut hosted = is_hosted(&watcher, &name, true).await;
    let _ = tell.send(Ok(hosted));
    drop(tell);
    w.post(move |w| w.set_hosted(hosted)); // the first answer may have come too late
    let (item, menu) = (SignalEmitter::new(&bus, ITEM_PATH)?, SignalEmitter::new(&bus, MENU_PATH)?);
    loop {
        let now = tokio::select! {
            change = changes.recv() => {
                match change {
                    None => break,
                    Some(Change::Icon) => Item::new_icon(&item).await?,
                    Some(Change::Tip) => {
                        Item::new_title(&item).await?;
                        Item::new_tool_tip(&item).await?;
                    }
                    Some(Change::Menu) => {
                        let revision = {
                            let ifc = bus.object_server().interface::<_, Menu>(MENU_PATH).await?;
                            let ifc = ifc.get().await;
                            let revision = lock(&ifc.look).revision;
                            revision
                        };
                        Menu::layout_updated(&menu, revision, 0).await?;
                    }
                }
                continue;
            }
            owner = owners.next() => match owner {
                Some(owner) => owner.is_some() && is_hosted(&watcher, &name, true).await,
                None => break, // the bus is gone
            },
            Some(_) = come.next() => is_hosted(&watcher, &name, false).await,
            Some(_) = gone.next() => is_hosted(&watcher, &name, false).await,
        };
        if now != hosted {
            hosted = now;
            w.post(move |w| w.set_hosted(now));
        }
    }
    w.post(|w| w.set_hosted(false));
    let _ = in_time(bus.release_name(name.as_str())).await;
    Ok(())
}

/// The result of a request to the bus, `None` if it fails or takes too long.
async fn in_time<T>(f: impl Future<Output = zbus::Result<T>>) -> Option<T> {
    tokio::time::timeout(BUS_TIME, f).await.ok()?.ok()
}

/// Whether a tray shows the icon, after telling a new watcher of it.
async fn is_hosted(watcher: &Proxy<'_>, name: &str, register: bool) -> bool {
    // Asked first: a call would start a watcher that is not wanted.
    let bus: &Connection = watcher.connection();
    let owned = async {
        let there = fdo::DBusProxy::new(bus).await?.name_has_owner(WATCHER.try_into()?).await?;
        Ok(there)
    };
    if in_time(owned).await != Some(true) {
        return false;
    }
    if register && in_time(watcher.call_method("RegisterStatusNotifierItem", &(name,))).await.is_none() {
        return false;
    }
    // One that does not tell is taken at its word that it is a tray.
    in_time(watcher.get_property::<bool>("IsStatusNotifierHostRegistered")).await.unwrap_or(true)
}

/// A picture for the bus: width, height, and opacity, red, green and blue of each pixel.
type Pixmap = (i32, i32, Vec<u8>);

fn pixmaps(icon: AppIcon) -> Vec<Pixmap> {
    let argb = |rgba: &[u8]| rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
    app_icon(icon).iter().filter(|p| p.size <= 64).map(|p| (p.size, p.size, argb(&p.rgba))).collect()
}

struct Item {
    look: Arc<Mutex<Look>>,
    w: WindowHandle,
}

impl Item {
    /// The icon was clicked at a point of the screen.
    fn clicked(&self, x: i32, y: i32) {
        self.w.post(move |w| w.tray_clicked(rect(x, y, x.saturating_add(1), y.saturating_add(1))));
    }
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    fn activate(&self, x: i32, y: i32) {
        self.clicked(x, y);
    }

    fn context_menu(&self, x: i32, y: i32) {
        self.clicked(x, y);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "newhelp"
    }

    #[zbus(property)]
    fn title(&self) -> String {
        lock(&self.look).tip.clone()
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        pixmaps(match lock(&self.look).icon {
            TrayIcon::Idle => AppIcon::App,
            TrayIcon::Connected => AppIcon::Connected,
        })
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        (String::new(), Vec::new(), lock(&self.look).tip.clone(), String::new())
    }

    /// Whether a click opens the menu.
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        !lock(&self.look).menu.is_empty()
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

struct Menu {
    look: Arc<Mutex<Look>>,
    w: WindowHandle,
}

type Properties = HashMap<&'static str, Value<'static>>;
/// An item, its properties and the items below it.
type Layout = (i32, Properties, Vec<Value<'static>>);

impl Menu {
    /// The properties of an item, `None` if the menu no longer has it.
    fn properties(&self, id: i32) -> Option<Properties> {
        if id == 0 {
            return Some(HashMap::from([("children-display", "submenu".into())]));
        }
        let look = lock(&self.look);
        let (revision, i) = item_of(id)?;
        let e = look.menu.get(i).filter(|_| revision == look.revision)?;
        // A single _ would mark an access key.
        let mut p: Properties = HashMap::from([("label", e.text.replace('_', "__").into())]);
        if e.disabled {
            p.insert("enabled", false.into());
        }
        if e.checked {
            p.insert("toggle-type", "checkmark".into());
            p.insert("toggle-state", 1i32.into());
        }
        Some(p)
    }

    fn chosen(&self, id: i32, event: &str) {
        if event == "clicked" {
            self.w.post(move |w| w.tray_item_clicked(id));
        }
    }

    /// An ID of the menu now, or of the one before it (an open menu may still use it).
    fn knows(&self, id: i32) -> bool {
        id == 0 || self.properties(id).is_some()
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    fn get_layout(&self, parent: i32, depth: i32, _names: Vec<String>) -> fdo::Result<(u32, Layout)> {
        let unknown = || fdo::Error::InvalidArgs("there is no such item".into());
        let properties = self.properties(parent).ok_or_else(unknown)?;
        let (revision, n) = {
            let look = lock(&self.look);
            (look.revision, look.menu.len())
        };
        let mut children = Vec::new();
        if parent == 0 && depth != 0 {
            let ids = (0..n).map(|i| item_id(revision, i));
            let layouts = ids.filter_map(|id| Some((id, self.properties(id)?, Vec::<Value>::new())));
            children.extend(layouts.map(|l| Value::from(Structure::from(l))));
        }
        Ok((revision, (parent, properties, children)))
    }

    fn get_group_properties(&self, ids: Vec<i32>, _names: Vec<String>) -> Vec<(i32, Properties)> {
        let ids = if ids.is_empty() {
            let look = lock(&self.look);
            (0..look.menu.len()).map(|i| item_id(look.revision, i)).collect()
        } else {
            ids
        };
        ids.into_iter().take(2 * MAX_MENU_ITEMS).filter_map(|id| Some((id, self.properties(id)?))).collect()
    }

    fn get_property(&self, id: i32, name: &str) -> fdo::Result<OwnedValue> {
        let value = self.properties(id).and_then(|mut p| p.remove(name));
        let value = value.ok_or_else(|| fdo::Error::InvalidArgs("there is no such property".into()))?;
        value.try_into().map_err(|_| fdo::Error::Failed("no value".into()))
    }

    fn event(&self, id: i32, event: &str, _data: Value<'_>, _time: u32) {
        self.chosen(id, event);
    }

    fn event_group(&self, events: Vec<(i32, String, Value<'_>, u32)>) -> Vec<i32> {
        for (id, event, ..) in &events {
            self.chosen(*id, event);
        }
        events.iter().map(|e| e.0).filter(|id| !self.knows(*id)).collect()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), ids.into_iter().filter(|id| !self.knows(*id)).collect())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(emitter: &SignalEmitter<'_>, revision: u32, parent: i32) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn items_properties_updated(
        emitter: &SignalEmitter<'_>,
        updated: Vec<(i32, Properties)>,
        removed: Vec<(i32, Vec<String>)>,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids_tell_the_menu_they_are_of() {
        for (revision, i) in [(0, 0), (0, 63), (1, 0), (REVISIONS - 1, 63)] {
            assert_eq!(item_of(item_id(revision, i)), Some((revision, i)));
        }
        assert_eq!((item_of(0), item_of(-5), item_of(i32::MIN)), (None, None, None));
    }
}
