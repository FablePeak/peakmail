//! Windows: opening them, drawing them, focus and the keyboard.

use std::any::TypeId;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use nsh_core::desktop::{CloseReason, WindowAttributes};
use nsh_core::element::desktop::{WindowRef, current_window, open_window as open_native, window};
use nsh_core::element::{
    self, AnyElement, ElementRef, IntoElement, KeyOptions, Signal, dynamic, effect, untracked,
};
use nsh_core::keymap::When;
use nsh_core::platform::Appearance;

use super::app::{self, App, BackgroundExecutor, Context, Entity, root_owner, run_soon, spawn_local, with_app};
use super::{Action, FocusHandle, enter};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(pub u64);

/// What a view draws itself with.
pub trait Render: Sized + 'static {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement;
}

/// The handler an element gives an action.
pub(super) struct Entry {
    /// The fields it answers for, or none for the whole window.
    pub(super) fields: Rc<[u64]>,
    pub(super) action: TypeId,
    pub(super) call: Rc<dyn Fn(&dyn Action, &mut Window, &mut App)>,
}

type ShouldClose = Rc<dyn Fn(&mut Window, &mut App) -> bool>;
type Draw = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

pub(super) struct Slot {
    pub(super) version: Signal<u64>,
    /// The entity the window draws.
    pub(super) root: u64,
    pub(super) actions: Vec<Entry>,
    draw: Draw,
    should_close: Option<ShouldClose>,
    closed: Vec<Rc<dyn Fn(&mut App)>>,
}

/// The focus of one window: the handle with the keyboard and the signal the
/// key bindings follow.
struct Keyboard {
    native: WindowRef,
    focused: Option<FocusHandle>,
    changed: Signal<u64>,
    context: &'static str,
    title: String,
}

thread_local! {
    /// Each pane's redraw signal.
    static PANES: RefCell<HashMap<(u64, u32), Signal<u64>>> = RefCell::new(HashMap::new());
    /// The pane being drawn: its bit and its signal.
    static PANE: std::cell::Cell<Option<(u32, Signal<u64>)>> = const { std::cell::Cell::new(None) };
    /// Per window, how often each list row has been touched.
    static ROWS: RefCell<HashMap<u64, Signal<Rc<HashMap<u64, u64>>>>> = RefCell::new(HashMap::new());
    /// The pane each entity that said so is shown in.
    static ENTITY_PANES: RefCell<HashMap<u64, u32>> = RefCell::new(HashMap::new());
    /// The windows whose view is built once, from panes.
    static PANED: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
    static KEYBOARDS: RefCell<HashMap<u64, Keyboard>> = RefCell::new(HashMap::new());
    /// The window being drawn and the action handlers it has given so far.
    static DRAWING: RefCell<Option<(WindowId, Vec<Entry>)>> = const { RefCell::new(None) };
    /// Each window's redraw signal, readable while the app is lent.
    static VERSIONS: RefCell<HashMap<u64, Signal<u64>>> = RefCell::new(HashMap::new());
}

/// The signal that says window `id` is to be drawn again.
pub(super) fn version(id: WindowId) -> Option<Signal<u64>> {
    VERSIONS.with(|v| v.borrow().get(&id.0).copied())
}

/// Runs `f` as part of drawing window `id`: what it makes belongs to that
/// window.
pub(super) fn drawing_in<R>(id: WindowId, f: impl FnOnce() -> R) -> R {
    // The system draws the title bar; this has it match the theme. It is
        // nothing to do when it already does.
        element::set_color_scheme(if super::follows_system() {
            Appearance::System
        } else if super::field_colors().dark {
            Appearance::Dark
        } else {
            Appearance::Light
        });
        let outer = DRAWING.with(|d| d.replace(Some((id, Vec::new()))));
    let out = f();
    DRAWING.with(|d| d.replace(outer));
    out
}

pub(super) fn drawing_window() -> WindowId {
    DRAWING.with(|d| d.borrow().as_ref().map(|d| d.0).unwrap_or(WindowId(0)))
}

pub(super) fn record_action(entry: Entry) {
    DRAWING.with(|d| {
        if let Some(drawing) = d.borrow_mut().as_mut() {
            drawing.1.push(entry);
        }
    });
}

/// The signals of window `id`'s shown panes among `mask`.
pub(super) fn shown_panes(id: WindowId, mask: u32) -> Vec<Signal<u64>> {
    PANES.with(|p| {
        p.borrow()
            .iter()
            .filter(|((window, bit), _)| *window == id.0 && mask & bit != 0)
            .map(|(_, signal)| *signal)
            .collect()
    })
}

fn pane_signal(id: WindowId, bit: u32) -> Signal<u64> {
    PANES.with(|p| *p.borrow_mut().entry((id.0, bit)).or_insert_with(|| app::app_signal(0u64)))
}

/// The signal of the pane being drawn.
pub(super) fn drawing_pane() -> Option<Signal<u64>> {
    PANE.get().map(|(_, signal)| signal)
}

/// The part of a window being drawn, which what floats over it belongs to.
pub(super) fn drawing_part() -> enter::Part {
    (drawing_window().0, PANE.get().map_or(0, |(bit, _)| bit))
}

/// A small part of what is being drawn that is drawn again on its own, when a
/// signal `draw` read changes. It is not lent the app.
pub fn region(draw: impl Fn() -> Option<AnyElement> + 'static) -> AnyElement {
    let id = drawing_window();
    dynamic(move || drawing_in(id, &draw))
}

/// A part of a view that [`Context::notify_panes`] draws again without the
/// rest. `draw` reads the view as it is then, and may give any number of
/// elements.
pub fn pane<V: 'static>(
    view: &mut V,
    window: &mut Window,
    cx: &mut Context<V>,
    bit: u32,
    draw: fn(&mut V, &mut Window, &mut Context<V>) -> Vec<AnyElement>,
) -> AnyElement {
    let id = window.id();
    let signal = pane_signal(id, bit);
    let weak = cx.weak_entity();
    // Made now, while the view is at hand.
    let outer = PANE.replace(Some((bit, signal)));
    let first = RefCell::new(Some(draw(view, window, cx)));
    PANE.set(outer);
    enter::drawn((id.0, bit));
    dynamic(move || {
        signal.get();
        if let Some(first) = first.borrow_mut().take() {
            return first;
        }
        untracked(|| {
            with_app(|app| {
                let Some(entity) = weak.upgrade() else { return Vec::new() };
                // Panes give no action handlers: those are the root's.
                drawing_in(id, || {
                    let outer = PANE.replace(Some((bit, signal)));
                    let drawn =
                        entity.update(app, |view, cx| draw(view, &mut Window::new(id), cx));
                    PANE.set(outer);
                    enter::drawn((id.0, bit));
                    drawn
                })
            })
            .unwrap_or_default()
        })
    })
}

/// The stamp signal of window `id`'s list rows.
pub(super) fn rows_signal(id: WindowId) -> Signal<Rc<HashMap<u64, u64>>> {
    ROWS.with(|r| {
        *r.borrow_mut().entry(id.0).or_insert_with(|| app::app_signal(Rc::new(HashMap::new())))
    })
}

pub(super) fn stamp_rows(keys: &[u64]) {
    if keys.is_empty() {
        return;
    }
    let signals: Vec<_> = ROWS.with(|r| r.borrow().values().copied().collect());
    for signal in signals {
        if signal.try_get().is_some() {
            signal.update(|rows| {
                let rows = Rc::make_mut(rows);
                for key in keys {
                    *rows.entry(*key).or_default() += 1;
                }
            });
        }
    }
}

pub(super) fn set_entity_pane(entity: u64, bit: u32) {
    ENTITY_PANES.with(|e| e.borrow_mut().insert(entity, bit));
}

pub(super) fn entity_pane(entity: u64) -> Option<u32> {
    ENTITY_PANES.with(|e| e.borrow().get(&entity).copied())
}

pub(super) fn is_paned(id: WindowId) -> bool {
    PANED.with(|p| p.borrow().contains(&id.0))
}

/// How a window is to open.
pub struct WindowSpec {
    pub title: String,
    /// The key context everything in it is under.
    pub context: &'static str,
    pub size: (f32, f32),
    pub min_size: Option<(f32, f32)>,
    /// Where its top left corner was, last time.
    pub position: Option<(f32, f32)>,
    pub maximized: bool,
    /// How tall a title bar it draws itself, up to the window's top edge.
    /// Without one the system draws its own above the view.
    pub title_bar: Option<f32>,
    /// One size, with nothing to resize, minimize or maximize it for.
    pub fixed: bool,
}

/// A window as handed to a view: which one, and what can be asked of it.
#[derive(Debug, Clone, Copy)]
pub struct Window {
    id: WindowId,
}

impl Window {
    pub(super) fn new(id: WindowId) -> Self {
        Self { id }
    }

    pub fn id(&self) -> WindowId {
        self.id
    }

    /// Says that this window's view is made of panes. It is then built once
    /// and never again as a whole: what changes is drawn by the panes (a
    /// notify without a mask draws them all), so what it builds outside them
    /// must not depend on state that changes.
    pub fn draw_in_panes(&mut self) {
        PANED.with(|p| p.borrow_mut().insert(self.id.0));
    }

    /// The window whose view is being drawn.
    pub fn drawing() -> Self {
        Self::new(drawing_window())
    }

    fn native(&self) -> Option<WindowRef> {
        KEYBOARDS.with(|k| k.borrow().get(&self.id.0).map(|k| k.native.clone()))
    }

    /// Gives `handle` the keyboard, once what it is on has been drawn.
    pub fn focus(&mut self, handle: &FocusHandle) {
        set_focused(self.id, Some(handle.clone()));
        let (id, wanted, element) = (self.id, handle.id(), handle.element());
        // The element may only come with the draw this call is part of, or,
        // in a window still opening, a few frames after it.
        spawn_local(async move {
            for _ in 0..60 {
                // Asked for elsewhere since: that call has it.
                if focused(id).is_none_or(|f| f.id() != wanted) {
                    return;
                }
                if element.node().is_some() {
                    element.focus();
                    return;
                }
                BackgroundExecutor.timer(std::time::Duration::from_millis(16)).await;
            }
        })
        .detach();
    }

    pub fn is_focused(&self, handle: &FocusHandle) -> bool {
        focused(self.id).is_some_and(|f| f.id() == handle.id())
    }

    pub fn remove_window(&mut self) {
        let id = self.id;
        if let Some(native) = self.native() {
            spawn_local(async move {
                native.close();
                with_app(|app| forget(app, id));
            })
            .detach();
        }
    }

    pub fn minimize_window(&mut self) {
        if let Some(native) = self.native() {
            native.minimize();
        }
    }

    /// Maximizes the window, or puts a maximized one back.
    pub fn zoom_window(&mut self) {
        self.toggle_mode(nsh_core::desktop::WindowMode::Maximized);
    }

    pub fn toggle_fullscreen(&mut self) {
        self.toggle_mode(nsh_core::desktop::WindowMode::FullScreen);
    }

    fn toggle_mode(&self, mode: nsh_core::desktop::WindowMode) {
        let Some(native) = self.native() else { return };
        let now = untracked(|| native.state()).map(|s| s.mode);
        native.set_mode(if now == Some(mode) {
            nsh_core::desktop::WindowMode::Normal
        } else {
            mode
        });
    }

    pub fn activate_window(&mut self) {
        let id = self.id;
        spawn_local(async move {
            if let Some(native) = (Window { id }).native() {
                native.focus();
            }
        })
        .detach();
    }

    pub fn set_window_title(&mut self, title: &str) {
        let changed = KEYBOARDS.with(|k| {
            k.borrow_mut().get_mut(&self.id.0).is_some_and(|k| {
                let changed = k.title != title;
                if changed {
                    k.title = title.to_owned();
                }
                changed
            })
        });
        if changed && let Some(native) = self.native() {
            let mut attributes = WindowAttributes::default();
            attributes.title = Some(title.to_owned());
            native.set(attributes);
        }
    }

    /// Its frame on screen as `(x, y, width, height, maximized)`.
    /// How wide the window is. Unlike [`Self::window_bounds`], what is drawn
    /// from it is drawn again when it changes.
    pub fn width(&self) -> Option<f32> {
        Some(self.native()?.state()?.bounds.size.width.0)
    }

    pub fn window_bounds(&self) -> Option<(f32, f32, f32, f32, bool)> {
        let state = untracked(|| self.native().and_then(|n| n.state()))?;
        let b = state.bounds;
        Some((
            b.origin.x.0,
            b.origin.y.0,
            b.size.width.0,
            b.size.height.0,
            state.mode == nsh_core::desktop::WindowMode::Maximized,
        ))
    }

    /// Sees that a window that has just been opened stays where it was asked
    /// to be.
    ///
    /// A tiling window manager puts every new window in a place of its own.
    /// This window is put back, once: a manager that insists has the last
    /// word, because two programs moving one window by turns would leave it
    /// jumping. Nor is it taken out of the hand of somebody dragging it.
    pub fn settle_at(&self, place: Place) {
        let id = self.id;
        spawn_local(async move {
            let wait = |ms| BackgroundExecutor.timer(std::time::Duration::from_millis(ms));
            for _ in 0..25 {
                wait(80).await;
                let Some(now) = (Window { id }).place() else { continue };
                if !place.is_left(now) {
                    continue;
                }
                // A manager may move it in more than one go.
                wait(200).await;
                let window = Window { id };
                if mouse_down() || !window.place().is_some_and(|now| place.is_left(now)) {
                    return;
                }
                log::info!("the window was moved as it opened, and is put back");
                let mut placement = nsh_core::desktop::WindowPlacement::default();
                placement.bounds = nsh_core::geometry::Bounds {
                    origin: nsh_core::geometry::point(nsh_core::geometry::px(place.x), nsh_core::geometry::px(place.y)),
                    size: nsh_core::geometry::size(nsh_core::geometry::px(place.width), nsh_core::geometry::px(place.height)),
                };
                if place.maximized {
                    placement.mode = nsh_core::desktop::WindowMode::Maximized;
                }
                if let Some(native) = window.native() {
                    native.set_placement(placement);
                }
                return;
            }
        })
        .detach();
    }

    fn place(&self) -> Option<Place> {
        self.window_bounds()
            .map(|(x, y, width, height, maximized)| Place { x, y, width, height, maximized })
    }

    pub fn dispatch_action(&mut self, action: Box<dyn Action>, cx: &mut App) {
        let id = self.id;
        cx.defer(move |cx| super::keys::dispatch(cx, id, action.as_ref()));
    }

    /// Asks `f` before the window closes; `false` keeps it open.
    pub fn on_window_should_close(
        &mut self,
        cx: &mut App,
        f: impl Fn(&mut Window, &mut App) -> bool + 'static,
    ) {
        if let Some(slot) = cx.windows.get_mut(&self.id.0) {
            slot.should_close = Some(Rc::new(f));
        }
    }
}

pub(super) fn focused(window: WindowId) -> Option<FocusHandle> {
    KEYBOARDS.with(|k| k.borrow().get(&window.0).and_then(|k| k.focused.clone()))
}

pub(super) fn window_context(window: WindowId) -> &'static str {
    KEYBOARDS.with(|k| k.borrow().get(&window.0).map(|k| k.context).unwrap_or(""))
}

/// Binds window `id`'s keys again, if the keyboard is at `handle`.
pub(super) fn rebind_keys(id: WindowId, handle: &FocusHandle) {
    if focused(id).is_none_or(|f| f.id() != handle.id()) {
        return;
    }
    let Some(changed) = KEYBOARDS.with(|k| k.borrow().get(&id.0).map(|k| k.changed)) else {
        return;
    };
    // Not from inside the drawing that found it out.
    spawn_local(async move {
        if changed.try_get().is_some() {
            changed.update(|v| *v += 1);
        }
    })
    .detach();
}

/// Records where the keyboard is, and has the window's key bindings and view
/// follow.
pub(super) fn set_focused(window: WindowId, handle: Option<FocusHandle>) {
    let changed = KEYBOARDS.with(|k| {
        let mut k = k.borrow_mut();
        let k = k.get_mut(&window.0)?;
        let same = k.focused.as_ref().map(|f| f.id()) == handle.as_ref().map(|f| f.id());
        k.focused = handle;
        (!same).then_some(k.changed)
    });
    if let Some(changed) = changed {
        run_soon(move |app| {
            if let Some(slot) = app.windows.get(&window.0) {
                let versions = match is_paned(window) {
                    true => shown_panes(window, u32::MAX),
                    false => vec![slot.version],
                };
                app.defer(move |_| {
                    spawn_local(async move {
                        if changed.try_get().is_some() {
                            changed.update(|v| *v += 1);
                        }
                        for version in versions {
                            if version.try_get().is_some() {
                                version.update(|v| *v += 1);
                            }
                        }
                    })
                    .detach();
                });
            }
        });
    }
}

fn forget(app: &mut App, id: WindowId) {
    KEYBOARDS.with(|k| k.borrow_mut().remove(&id.0));
    VERSIONS.with(|v| v.borrow_mut().remove(&id.0));
    PANES.with(|p| p.borrow_mut().retain(|(window, _), _| *window != id.0));
    ROWS.with(|r| r.borrow_mut().remove(&id.0));
    PANED.with(|p| p.borrow_mut().remove(&id.0));
    enter::forget(id);
    if app.active == Some(id) {
        app.active = None;
    }
    if let Some(slot) = app.windows.remove(&id.0) {
        for f in slot.closed {
            f(app);
        }
    }
}

/// Brings forward the window everything in which is under `context`.
pub fn activate_context(context: &str) {
    let found = KEYBOARDS.with(|k| {
        k.borrow().iter().find(|(_, k)| k.context == context).map(|(id, _)| *id)
    });
    if let Some(id) = found {
        Window::new(WindowId(id)).activate_window();
    }
}

/// A handle on an open window and the view it draws.
pub struct WindowHandle<V> {
    id: WindowId,
    view: super::app::WeakEntity<V>,
}

impl<V> Clone for WindowHandle<V> {
    fn clone(&self) -> Self {
        Self { id: self.id, view: self.view.clone() }
    }
}

impl<V: 'static> WindowHandle<V> {
    pub fn window_id(&self) -> WindowId {
        self.id
    }

    /// The view, while the window is open.
    pub fn entity(&self, cx: &App) -> anyhow::Result<Entity<V>> {
        cx.windows
            .contains_key(&self.id.0)
            .then(|| self.view.upgrade())
            .flatten()
            .ok_or_else(|| anyhow::anyhow!("the window is closed"))
    }

    pub fn update<R>(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut V, &mut Window, &mut Context<V>) -> R,
    ) -> anyhow::Result<R> {
        let entity = self.entity(cx)?;
        let mut window = Window::new(self.id);
        Ok(entity.update(cx, |view, cx| f(view, &mut window, cx)))
    }
}

/// Opens a window drawing the view `build` makes.
pub fn open_window<V: Render>(
    cx: &mut App,
    spec: WindowSpec,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V,
) -> anyhow::Result<WindowHandle<V>> {
    cx.next_window += 1;
    let id = WindowId(cx.next_window);
    let version = app::app_signal(0u64);
    VERSIONS.with(|v| v.borrow_mut().insert(id.0, version));
    cx.windows.insert(
        id.0,
        Slot {
            version,
            root: 0,
            actions: Vec::new(),
            draw: Rc::new(|_, _| element::view().into_element()),
            should_close: None,
            closed: Vec::new(),
        },
    );
    let changed = app::app_signal(0u64);
    KEYBOARDS.with(|k| {
        k.borrow_mut().insert(
            id.0,
            Keyboard {
                native: root_owner().run(current_window),
                focused: None,
                changed,
                context: spec.context,
                title: spec.title.clone(),
            },
        )
    });

    let mut window_ = Window::new(id);
    let entity: Entity<V> = cx.new(|cx| build(&mut window_, cx));
    if let Some(slot) = cx.windows.get_mut(&id.0) {
        slot.root = entity.entity_id();
        let entity = entity.clone();
        slot.draw = Rc::new(move |window, app| {
            entity.update(app, |view, cx| view.render(window, cx).into_element())
        });
    }
    let view = entity.downgrade();

    // Outside this borrow of the app: the window may draw as it opens.
    spawn_local(async move { open(id, spec, changed) }).detach();
    Ok(WindowHandle { id, view })
}

fn open(id: WindowId, spec: WindowSpec, changed: Signal<u64>) {
    let mut attributes = WindowAttributes::default();
    attributes.min_size = spec.min_size.map(|(w, h)| {
        Some(nsh_core::geometry::size(nsh_core::geometry::px(w), nsh_core::geometry::px(h)))
    });
    if let Some(height) = spec.title_bar {
        let mut bar = nsh_core::desktop::TitleBarOptions::default();
        bar.style = nsh_core::desktop::TitleBarStyle::Hidden;
        bar.height = Some(nsh_core::geometry::px(height));
        attributes.title_bar = Some(bar);
    }
    attributes.close_on_press = Some(false);
    // A run of a wheel's notches is one motion, rather than one that starts
    // again with each. The long lists move themselves: see `list_bar`.
    attributes.smooth_wheel = Some(true);
    attributes.resizable = spec.fixed.then_some(false);
    attributes.minimizable = spec.fixed.then_some(false);
    attributes.maximizable = spec.fixed.then_some(false);
    let mut win = window()
        .id(format!("peakmail-{}", id.0))
        .title(spec.title.clone())
        .default_size(nsh_core::geometry::size(
            nsh_core::geometry::px(spec.size.0),
            nsh_core::geometry::px(spec.size.1),
        ))
        .attributes(attributes);
    if let Some((x, y)) = spec.position {
        win = win.default_position(nsh_core::desktop::WindowPosition::At(nsh_core::geometry::point(
            nsh_core::geometry::px(x),
            nsh_core::geometry::px(y),
        )));
    }
    if spec.maximized {
        win = win.default_mode(nsh_core::desktop::WindowMode::Maximized);
    }
    let win = win
        .on_open_change(move |_| run_soon(move |app| forget(app, id)))
        .content(move || content(id, changed));
    root_owner().run(|| {
        if open_native(win).is_none() {
            log::error!("could not open a window");
        }
    });
    // Its button on the taskbar carries the count from the start.
    #[cfg(windows)]
    crate::badge_windows::refresh();
}

/// What of a window's surroundings the app acts on: how wide it is, and
/// whether it is drawn dark.
#[derive(Clone, Copy, PartialEq)]
pub struct Surroundings {
    pub window: WindowId,
    pub width: f32,
    pub dark: bool,
}

type Watcher = Rc<dyn Fn(&mut App, Surroundings)>;

thread_local! {
    static WATCHERS: RefCell<Vec<Watcher>> = const { RefCell::new(Vec::new()) };
}

/// Where a window is, in points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Place {
    /// Whether a window that belongs here is somewhere else at `now`.
    ///
    /// By more than a few points: a display's scale rounds what it is given.
    /// One that has been maximized since is where somebody wanted it.
    fn is_left(&self, now: Place) -> bool {
        const ROUNDING: f32 = 12.;
        match (self.maximized, now.maximized) {
            (true, now) => !now,
            (false, true) => false,
            (false, false) => {
                [(self.x, now.x), (self.y, now.y), (self.width, now.width), (self.height, now.height)]
                    .iter()
                    .any(|(then, now)| (then - now).abs() > ROUNDING)
            }
        }
    }
}

#[cfg(windows)]
fn mouse_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    // SAFETY: only reads the state of a button.
    unsafe { GetAsyncKeyState(VK_LBUTTON.into()) < 0 }
}

#[cfg(not(windows))]
fn mouse_down() -> bool {
    false
}

/// Runs `f` whenever a window's width or its light or dark changes. Views are
/// drawn without watching what they read, so what follows either is told.
pub fn on_surroundings(f: impl Fn(&mut App, Surroundings) + 'static) {
    WATCHERS.with(|w| w.borrow_mut().push(Rc::new(f)));
}

/// The content of window `id`: its view, redrawn when it asks to be, and the
/// keys that apply where the keyboard is.
fn content(id: WindowId, changed: Signal<u64>) -> AnyElement {
    let native = current_window();
    KEYBOARDS.with(|k| {
        if let Some(k) = k.borrow_mut().get_mut(&id.0) {
            k.native = native.clone();
        }
    });
    native.on_focus_change(move |focused| {
        if focused {
            run_soon(move |app| {
                app.active = Some(id);
                super::events::window_activated(app, id);
            });
        }
    });
    native.on_close_press(move |_: CloseReason| {
        run_soon(move |app| close_requested(app, id));
    });
    run_soon(move |app| {
        app.active = Some(id);
        super::keys::watch_input_method();
    });

    let watched = native.clone();
    let last = std::cell::Cell::new(None);
    effect(move || {
        let width = watched.state().map_or(0., |state| state.bounds.size.width.0);
        let now = Surroundings { window: id, width, dark: element::dark() };
        if last.replace(Some(now)) != Some(now) {
            // Watchers can invalidate panes. Deliver the change after this
            // effect so it cannot re-enter the graph it is reading.
            spawn_local(async move {
                with_app(|app| {
                    for watcher in WATCHERS.with(|w| w.borrow().clone()) {
                        watcher(app, now);
                    }
                });
            }).detach();
        }
    });

    effect(move || {
        changed.get();
        let bindings = untracked(|| {
            with_app(|app| super::keys::active_bindings(app, id)).unwrap_or_default()
        });
        for binding in bindings {
            let keys = binding.keys;
            element::on_key_with(
                &binding.stroke,
                KeyOptions { when: When::Always, repeat: true, ..Default::default() },
                move |_| {
                    // Again, in case there was no window to see yet.
                    super::keys::watch_input_method();
                    if keys == "backspace" && super::keys::rewrote_a_letter() {
                        return;
                    }
                    super::keys::end_the_word(&keys);
                    let keys = keys.clone();
                    run_soon(move |app| super::keys::pressed(app, id, &keys));
                },
            );
        }
    });

    let version = untracked(|| with_app(|app| app.windows.get(&id.0).map(|s| s.version)).flatten());
    dynamic(move || {
        if let Some(version) = version {
            version.get();
        }
        untracked(|| draw(id))
    })
}

/// Whether any of the app's windows can be on the screen: open, and not
/// minimized. From any thread.
#[cfg(windows)]
pub fn any_showing() -> bool {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    };

    unsafe extern "system" fn look(window: HWND, found: LPARAM) -> i32 {
        // SAFETY: plain calls on a window the enumeration just named, and
        // `found` is the bool below, which outlives the enumeration.
        unsafe {
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            let showing =
                owner == GetCurrentProcessId() && IsWindowVisible(window) != 0 && IsIconic(window) == 0;
            if showing {
                *(found as *mut bool) = true;
            }
            i32::from(!showing)
        }
    }
    let mut found = false;
    // SAFETY: see above.
    unsafe {
        EnumWindows(Some(look), &raw mut found as LPARAM);
    }
    found
}

#[cfg(not(windows))]
pub fn any_showing() -> bool {
    true
}

/// Has the title bars of the app's windows painted again.
///
/// Windows 10 takes a change between a light and a dark caption but leaves
/// the bar as it was until the window next gains or loses the keyboard, so
/// each window is told that it just did.
#[cfg(windows)]
pub fn repaint_title_bars() {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
        SendNotifyMessageW, WM_NCACTIVATE,
    };

    unsafe extern "system" fn repaint(window: HWND, _: LPARAM) -> i32 {
        // SAFETY: plain calls on a window the enumeration just named. The
        // messages are posted rather than waited on: the windows belong to
        // another thread than this one.
        unsafe {
            let mut owner = 0;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == GetCurrentProcessId() && IsWindowVisible(window) != 0 {
                let active = GetForegroundWindow() == window;
                SendNotifyMessageW(window, WM_NCACTIVATE, usize::from(!active), 0);
                SendNotifyMessageW(window, WM_NCACTIVATE, usize::from(active), 0);
            }
        }
        1
    }
    // SAFETY: the callback keeps nothing it is given.
    unsafe {
        EnumWindows(Some(repaint), 0);
    }
}

#[cfg(not(windows))]
pub fn repaint_title_bars() {}

/// Closes a window as its close button does.
pub(super) fn close_requested(app: &mut App, id: WindowId) {
    let mut window = Window::new(id);
    let should = app.windows.get(&id.0).and_then(|s| s.should_close.clone());
    if should.is_none_or(|ask| ask(&mut window, app)) {
        window.remove_window();
    }
}

fn draw(id: WindowId) -> AnyElement {
    with_app(|app| {
        let Some(draw) = app.windows.get(&id.0).map(|s| s.draw.clone()) else {
            return element::view().into_element();
        };
        let outer = DRAWING.with(|d| d.replace(Some((id, Vec::new()))));
        let drawn = draw(&mut Window::new(id), app);
        let entries = DRAWING.with(|d| d.replace(outer)).map(|d| d.1).unwrap_or_default();
        app.set_entries(id, entries);
        enter::drawn((id.0, 0));
        drawn
    })
    .unwrap_or_else(|| element::view().into_element())
}

/// The element behind a focus handle.
pub(super) fn new_element_ref() -> ElementRef {
    root_owner().run(element::element_ref)
}

#[cfg(test)]
mod tests {
    use super::Place;

    #[test]
    fn a_window_has_left_its_place_when_something_moved_it() {
        let place = Place { x: 100., y: 50., width: 1280., height: 820., maximized: false };
        assert!(!place.is_left(place));
        assert!(!place.is_left(Place { x: 100.4, width: 1279.5, ..place }), "a scaled display rounds");
        assert!(place.is_left(Place { x: 0., y: 0., width: 960., height: 1040., ..place }), "tiled");
        assert!(!place.is_left(Place { x: 0., maximized: true, ..place }), "maximized since");

        let filling = Place { maximized: true, ..place };
        assert!(filling.is_left(place));
        assert!(!filling.is_left(Place { x: 0., ..filling }));
    }
}
