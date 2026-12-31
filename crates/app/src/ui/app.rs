//! The state side of the UI: the app, its entities and their contexts, over
//! Native Shell.
//!
//! NSH runs a component once and then only its bindings. PeakMail's state is the
//! other way round — a handful of large objects that change in many places at
//! once and are drawn again when they say so. This module is the small bridge:
//! an [`Entity`] is a value that can ask to be drawn again, and a window draws
//! its root entity inside one `dynamic`, which NSH reconciles against what is
//! already on screen, so only what changed reaches the native views.
//!
//! Everything here lives on NSH's engine thread. The [`App`] is kept in a
//! thread-local and lent to one caller at a time ([`with_app`]); what a caller
//! asks for while it holds the app — a redraw, an event, an observer — is
//! queued and delivered when it gives the app back.

use std::any::{Any, TypeId};
use std::cell::{Cell, Ref, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;

use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::rc::{Rc, Weak};

use nsh_core::element::{Owner, Signal, signal};

use super::window::Entry;
use super::{Action, FocusHandle, KeyBinding, Window, WindowId, panes};

/// A spawned piece of work. Dropping it cancels it; [`Task::detach`] lets it
/// run to its end.
pub type Task<T> = smol::Task<T>;

type Callback = Rc<dyn Fn(&mut App)>;

/// Something to do once the current caller has finished with the app.
enum Effect {
    Notify { entity: u64, root: bool, panes: u32 },
    /// Rows of a list whose own state changed.
    Rows(Vec<u64>),
    Emit { entity: u64, event: Box<dyn Any> },
    Global(TypeId),
    Refresh,
    Defer(Box<dyn FnOnce(&mut App)>),
}

struct Subscriber {
    entity: u64,
    event: TypeId,
    alive: Weak<Cell<bool>>,
    call: Rc<dyn Fn(&dyn Any, &mut App)>,
}

struct Observer {
    alive: Weak<Cell<bool>>,
    call: Callback,
}

/// Keeps a subscription or an observer alive; dropping it ends it.
pub struct Subscription(Rc<Cell<bool>>);

impl Subscription {
    /// Lets it live as long as what it watches.
    pub fn detach(self) {
        std::mem::forget(self);
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub struct App {
    globals: HashMap<TypeId, Box<dyn Any>>,
    pub(super) windows: BTreeMap<u64, super::window::Slot>,
    pub(super) next_window: u64,
    pub(super) keymap: Vec<KeyBinding>,
    /// Bumped when the key table changes, so windows bind again.
    pub(super) active: Option<WindowId>,
    effects: VecDeque<Effect>,
    subscribers: Vec<Subscriber>,
    observers: HashMap<u64, Vec<Observer>>,
    global_observers: HashMap<TypeId, Vec<Observer>>,
    pub(super) quit_handlers: Vec<Callback>,
}

thread_local! {
    static APP: RefCell<Option<Box<App>>> = const { RefCell::new(None) };
    static ROOT: Cell<Option<Owner>> = const { Cell::new(None) };
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static PUMP: RefCell<Option<smol::channel::Sender<Woken>>> = const { RefCell::new(None) };
}

/// A task on its way to the UI thread.
///
/// Not dropped if it never gets there, which is when the app is quitting: it
/// may only be dropped by the thread that made it, and is wherever its waker
/// was, whose thread panicked. The program is about to end, and it with it.
type Woken = std::mem::ManuallyDrop<async_task::Runnable>;

pub(super) fn next_id() -> u64 {
    NEXT_ID.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    })
}

/// The owner signals that outlive any one view are made under.
pub(super) fn root_owner() -> Owner {
    ROOT.with(|root| match root.get() {
        Some(owner) => owner,
        None => {
            let owner = Owner::detached();
            root.set(Some(owner));
            owner
        }
    })
}

/// Makes an element whose listeners go on hearing until it is off the screen.
///
/// NSH ties a listener to the drawing that made it, and stops it the moment
/// the next drawing starts, while the element on the screen changes only at
/// the end of the turn. What happens in between is dropped without a word: of
/// a word typed at once, as input methods such as UniKey send it, the app
/// heard the first letter, and saved and sent only that. Made here, a listener
/// belongs to no drawing. It goes with its element.
pub fn hearing<R>(make: impl FnOnce() -> R) -> R {
    root_owner().run(make)
}

/// A signal that lives as long as the app does.
pub fn app_signal<T: PartialEq + 'static>(value: T) -> Signal<T> {
    root_owner().run(|| signal(value))
}

/// Makes the app, on the engine thread, before the first window. The pump it
/// starts is what runs every [`spawn_local`] future: a waker on any thread
/// sends the task here, and NSH's engine thread polls it.
pub(super) fn install() {
    let (tx, rx) = smol::channel::unbounded::<Woken>();
    PUMP.with(|pump| *pump.borrow_mut() = Some(tx));
    root_owner().run(|| {
        drop(nsh_core::element::spawn(async move {
            while let Ok(runnable) = rx.recv().await {
                Woken::into_inner(runnable).run();
            }
        }));
    });

    APP.with(|app| {
        *app.borrow_mut() = Some(Box::new(App {
            globals: HashMap::new(),
            windows: BTreeMap::new(),
            next_window: 0,
            keymap: Vec::new(),
            active: None,
            effects: VecDeque::new(),
            subscribers: Vec::new(),
            observers: HashMap::new(),
            global_observers: HashMap::new(),
            quit_handlers: Vec::new(),
        }))
    });
}

/// Runs a future on the UI thread.
pub fn spawn_local<R: 'static>(future: impl Future<Output = R> + 'static) -> Task<R> {
    let sender = PUMP.with(|pump| pump.borrow().clone()).expect("the UI is running");
    // Boxed, or the code that runs a task is built again for each of the
    // hundred places that start one. The same goes for those in the background.
    let future: Pin<Box<dyn Future<Output = R>>> = Box::pin(future);
    let (runnable, task) = async_task::spawn_local(future, move |runnable| {
        // Only fails once the app is going away.
        let _ = sender.try_send(Woken::new(runnable));
    });
    runnable.schedule();
    task
}

/// Lends the app to `f`, then delivers what it queued and draws again what
/// asked to be. `None` when there is no app, or it is already lent: a callback
/// NSH made from inside another one, which the caller puts off instead.
pub(super) fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    /// Gives the app back however `f` ends. NSH carries on after a callback
    /// panics, and without the app every later one would do nothing: windows
    /// that look alive and save nothing.
    struct Lent(Option<Box<App>>);
    impl Drop for Lent {
        fn drop(&mut self) {
            if let Some(app) = self.0.take() {
                APP.with(|slot| *slot.borrow_mut() = Some(app));
            }
        }
    }
    let mut lent = Lent(Some(APP.with(|slot| slot.borrow_mut().take())?));
    let app = lent.0.as_mut().expect("just put there");
    let out = f(app);
    // Binding a recycled cell normally reads state without emitting any
    // effects. Don't walk the windows and pane registry for every such row.
    if app.effects.is_empty() {
        return Some(out);
    }
    let redraw = app.flush();
    let mut versions = Vec::new();
    for (id, slot) in &app.windows {
        let mask = match redraw.all {
            true => panes::ALL,
            false => redraw.windows.get(id).copied().unwrap_or(0),
        };
        let id = WindowId(*id);
        if super::window::is_paned(id) {
            versions.extend(super::window::shown_panes(id, mask | redraw.panes));
        } else if mask != 0 {
            versions.push(slot.version);
        }
    }
    drop(lent);
    if !versions.is_empty() || !redraw.rows.is_empty() {
        nsh_core::element::batch(|| {
            for version in versions {
                if version.try_get().is_some() {
                    version.update(|v| *v += 1);
                }
            }
            super::window::stamp_rows(&redraw.rows);
        });
    }
    Some(out)
}

/// What one hand-back of the app has to draw again.
#[derive(Default)]
struct Redraw {
    all: bool,
    /// Per window, the panes to draw; [`panes::ALL`] is the whole window.
    windows: HashMap<u64, u32>,
    rows: Vec<u64>,
    /// Panes changed by an entity drawn inside one of them.
    panes: u32,
}

thread_local! {
    /// What waits for the app, in the order it was asked for.
    static WAITING: RefCell<VecDeque<Box<dyn FnOnce(&mut App)>>> = const { RefCell::new(VecDeque::new()) };
}

/// [`with_app`] now, or on the next turn when the app is lent.
///
/// In order: something put off is never overtaken by what came after it. Two
/// keys pressed in quick succession are two events, and the second one's text
/// has to win.
pub(super) fn run_soon(f: impl FnOnce(&mut App) + 'static) {
    WAITING.with(|w| w.borrow_mut().push_back(Box::new(f)));
    if APP.with(|slot| slot.borrow().is_some()) {
        run_waiting();
    } else {
        spawn_local(async { run_waiting() }).detach();
    }
}

fn run_waiting() {
    while APP.with(|slot| slot.borrow().is_some()) {
        let Some(f) = WAITING.with(|w| w.borrow_mut().pop_front()) else { break };
        with_app(f);
    }
}

impl App {
    /// Delivers queued effects, and says what has to be drawn again.
    fn flush(&mut self) -> Redraw {
        let mut redraw = Redraw::default();
        let mut observed = HashSet::new();
        // Bounded, so two observers notifying each other cannot hang the app.
        for _ in 0..10_000 {
            let Some(effect) = self.effects.pop_front() else { break };
            match effect {
                Effect::Notify { entity, root, panes } => {
                    let mut found = false;
                    if root {
                        for (id, slot) in &self.windows {
                            if slot.root == entity {
                                *redraw.windows.entry(*id).or_default() |= panes;
                                found = true;
                            }
                        }
                    }
                    // An entity drawn inside another's view says which pane
                    // shows it; without that, there is no record of what
                    // does, and every window is drawn.
                    if !found {
                        match super::window::entity_pane(entity) {
                            Some(bit) => redraw.panes |= bit,
                            None => redraw.all = true,
                        }
                    }
                    if observed.insert(entity) {
                        let calls: Vec<Callback> = match self.observers.get_mut(&entity) {
                            Some(list) => {
                                list.retain(|o| o.alive.upgrade().is_some_and(|a| a.get()));
                                list.iter().map(|o| o.call.clone()).collect()
                            }
                            None => Vec::new(),
                        };
                        for call in calls {
                            call(self);
                        }
                    }
                }
                Effect::Emit { entity, event } => {
                    self.subscribers.retain(|s| s.alive.upgrade().is_some_and(|a| a.get()));
                    let kind = event.as_ref().type_id();
                    let calls: Vec<_> = self
                        .subscribers
                        .iter()
                        .filter(|s| s.entity == entity && s.event == kind)
                        .map(|s| s.call.clone())
                        .collect();
                    for call in calls {
                        call(event.as_ref(), self);
                    }
                }
                Effect::Global(kind) => {
                    redraw.all = true;
                    let calls: Vec<Callback> = match self.global_observers.get_mut(&kind) {
                        Some(list) => {
                            list.retain(|o| o.alive.upgrade().is_some_and(|a| a.get()));
                            list.iter().map(|o| o.call.clone()).collect()
                        }
                        None => Vec::new(),
                    };
                    for call in calls {
                        call(self);
                    }
                }
                Effect::Refresh => redraw.all = true,
                Effect::Rows(keys) => redraw.rows.extend(keys),
                Effect::Defer(f) => f(self),
            }
        }
        redraw
    }

    pub(super) fn notify(&mut self, entity: u64, root: bool, panes: u32) {
        self.effects.push_back(Effect::Notify { entity, root, panes });
    }

    /// Draws every window again.
    pub fn refresh_windows(&mut self) {
        self.effects.push_back(Effect::Refresh);
    }

    /// Runs `f` once the current caller is done with the app.
    pub fn defer(&mut self, f: impl FnOnce(&mut App) + 'static) {
        self.effects.push_back(Effect::Defer(Box::new(f)));
    }

    pub fn new<T: 'static>(&mut self, build: impl FnOnce(&mut Context<T>) -> T) -> Entity<T> {
        let entity = Entity(Rc::new(Cell_ { id: next_id(), state: RefCell::new(None) }));
        let value = build(&mut Context { app: self, this: entity.downgrade() });
        *entity.0.state.borrow_mut() = Some(value);
        entity
    }

    // Globals: one value per type, the whole app's.

    pub fn set_global<G: 'static>(&mut self, value: G) {
        self.globals.insert(TypeId::of::<G>(), Box::new(value));
        self.effects.push_back(Effect::Global(TypeId::of::<G>()));
    }

    pub fn has_global<G: 'static>(&self) -> bool {
        self.globals.contains_key(&TypeId::of::<G>())
    }

    pub fn try_global<G: 'static>(&self) -> Option<&G> {
        self.globals.get(&TypeId::of::<G>()).and_then(|g| g.downcast_ref())
    }

    pub fn global<G: 'static>(&self) -> &G {
        self.try_global().expect("the global is set")
    }

    pub fn global_mut<G: 'static>(&mut self) -> &mut G {
        self.effects.push_back(Effect::Global(TypeId::of::<G>()));
        self.globals
            .get_mut(&TypeId::of::<G>())
            .and_then(|g| g.downcast_mut())
            .expect("the global is set")
    }

    pub fn update_global<G: 'static, R>(&mut self, f: impl FnOnce(&mut G, &mut App) -> R) -> R {
        let mut value = self.globals.remove(&TypeId::of::<G>()).expect("the global is set");
        let out = f(value.downcast_mut().expect("globals are keyed by type"), self);
        self.globals.insert(TypeId::of::<G>(), value);
        self.effects.push_back(Effect::Global(TypeId::of::<G>()));
        out
    }

    pub fn remove_global<G: 'static>(&mut self) -> Option<G> {
        let value = self.globals.remove(&TypeId::of::<G>())?;
        self.effects.push_back(Effect::Global(TypeId::of::<G>()));
        value.downcast().ok().map(|b| *b)
    }

    pub fn observe_global<G: 'static>(&mut self, f: impl Fn(&mut App) + 'static) -> Subscription {
        let alive = Rc::new(Cell::new(true));
        self.global_observers
            .entry(TypeId::of::<G>())
            .or_default()
            .push(Observer { alive: Rc::downgrade(&alive), call: Rc::new(f) });
        Subscription(alive)
    }

    pub fn observe<T: 'static>(
        &mut self,
        entity: &Entity<T>,
        f: impl Fn(Entity<T>, &mut App) + 'static,
    ) -> Subscription {
        let alive = Rc::new(Cell::new(true));
        let weak = entity.downgrade();
        self.observers.entry(entity.0.id).or_default().push(Observer {
            alive: Rc::downgrade(&alive),
            call: Rc::new(move |app| {
                if let Some(entity) = weak.upgrade() {
                    f(entity, app);
                }
            }),
        });
        Subscription(alive)
    }

    pub fn subscribe<T: EventEmitter<E> + 'static, E: 'static>(
        &mut self,
        entity: &Entity<T>,
        f: impl Fn(Entity<T>, &E, &mut App) + 'static,
    ) -> Subscription {
        let alive = Rc::new(Cell::new(true));
        let weak = entity.downgrade();
        self.subscribers.push(Subscriber {
            entity: entity.0.id,
            event: TypeId::of::<E>(),
            alive: Rc::downgrade(&alive),
            call: Rc::new(move |event, app| {
                if let (Some(entity), Some(event)) = (weak.upgrade(), event.downcast_ref()) {
                    f(entity, event, app);
                }
            }),
        });
        Subscription(alive)
    }

    pub fn spawn<R: 'static>(
        &mut self,
        f: impl AsyncFnOnce(&mut AsyncApp) -> R + 'static,
    ) -> Task<R> {
        spawn_local(async move { f(&mut AsyncApp {}).await })
    }

    pub fn background_executor(&self) -> BackgroundExecutor {
        BackgroundExecutor
    }

    pub fn focus_handle(&mut self) -> FocusHandle {
        FocusHandle::new()
    }

    pub fn bind_keys(&mut self, bindings: impl IntoIterator<Item = KeyBinding>) {
        self.keymap.extend(bindings);
    }

    /// Stops an event from reaching anything behind what handled it. NSH
    /// gives a press to the innermost view that listens and to no other, so
    /// there is nothing left to stop.
    pub fn stop_propagation(&mut self) {}

    /// Lets an action go on to other handlers. An action has one handler here.
    pub fn propagate(&mut self) {}

    pub fn quit(&mut self) {
        for handler in self.quit_handlers.clone() {
            handler(self);
        }
        nsh_core::element::desktop::quit();
    }

    pub fn write_to_clipboard(&mut self, item: ClipboardItem) {
        let _ = nsh_core::element::set_clipboard_text(item.0);
    }

    /// Opens a web or mail address with whatever the system uses for it.
    pub fn open_url(&mut self, url: &str) {
        crate::links::open(url);
    }

    /// Shows a file in the system's file manager.
    pub fn reveal_path(&mut self, path: &std::path::Path) {
        let _ = nsh_core::element::reveal_path(path.to_path_buf());
    }

    pub fn dispatch_action(&mut self, action: &dyn Action) {
        let Some(window) = self.active.or_else(|| self.windows.keys().next().map(|id| WindowId(*id)))
        else {
            return;
        };
        super::keys::dispatch(self, window, action);
    }

    pub fn active_window(&self) -> Option<Window> {
        self.active.filter(|w| self.windows.contains_key(&w.0)).map(Window::new)
    }

    /// Records the handler a view being drawn gives an action.
    pub(super) fn set_entries(&mut self, window: WindowId, entries: Vec<Entry>) {
        if let Some(slot) = self.windows.get_mut(&window.0) {
            slot.actions = entries;
        }
    }
}

/// Text on the way to the clipboard.
pub struct ClipboardItem(String);

impl ClipboardItem {
    pub fn new_string(text: String) -> Self {
        Self(text)
    }
}

/// Runs work off the UI thread.
#[derive(Clone, Copy)]
pub struct BackgroundExecutor;

impl BackgroundExecutor {
    /// On the blocking pool: what this app does in the background is mostly
    /// synchronous database and network calls inside an async block.
    pub fn spawn<R: Send + 'static>(
        &self,
        future: impl Future<Output = R> + Send + 'static,
    ) -> Task<R> {
        let future: Pin<Box<dyn Future<Output = R> + Send>> = Box::pin(future);
        smol::unblock(move || smol::block_on(future))
    }

    pub async fn timer(&self, duration: std::time::Duration) {
        smol::Timer::after(duration).await;
    }
}

/// What a task spawned from the UI reaches the app through.
pub struct AsyncApp {}

impl AsyncApp {
    pub fn update<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> anyhow::Result<R> {
        with_app(f).ok_or_else(|| anyhow::anyhow!("the app is gone"))
    }

    pub fn background_executor(&self) -> BackgroundExecutor {
        BackgroundExecutor
    }

    pub fn read_global<G: 'static, R>(
        &mut self,
        f: impl FnOnce(&G, &App) -> R,
    ) -> anyhow::Result<R> {
        self.update(|app| f(app.global::<G>(), app))
    }

    /// As [`App::update_global`], from a task.
    pub fn update_global<G: 'static, R>(
        &mut self,
        f: impl FnOnce(&mut G, &mut App) -> R,
    ) -> anyhow::Result<R> {
        self.update(|app| app.update_global(f))
    }
}

/// Anything an entity can be updated through.
pub trait AppContext {
    fn with<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R;
}

impl AppContext for App {
    fn with<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R {
        f(self)
    }
}

impl<T> AppContext for Context<'_, T> {
    fn with<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R {
        f(self.app)
    }
}

impl AppContext for AsyncApp {
    fn with<R>(&mut self, f: impl FnOnce(&mut App) -> R) -> R {
        with_app(f).expect("an async task runs while nothing else holds the app")
    }
}

struct Cell_<T> {
    id: u64,
    /// `None` only while it is being built.
    state: RefCell<Option<T>>,
}

/// A piece of state that can be drawn, watched and updated.
pub struct Entity<T>(Rc<Cell_<T>>);

impl<T> Clone for Entity<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: 'static> Entity<T> {
    pub fn entity_id(&self) -> u64 {
        self.0.id
    }

    pub fn downgrade(&self) -> WeakEntity<T> {
        WeakEntity(Rc::downgrade(&self.0), self.0.id)
    }

    pub fn read<'a>(&'a self, _: &App) -> Ref<'a, T> {
        self.borrow()
    }

    /// The state, where no [`App`] is at hand: while a view is being drawn.
    pub fn borrow(&self) -> Ref<'_, T> {
        Ref::map(self.0.state.borrow(), |state| state.as_ref().expect("built"))
    }

    pub fn update<C: AppContext, R>(
        &self,
        cx: &mut C,
        f: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> R {
        cx.with(|app| {
            let mut state = self.0.state.borrow_mut();
            let value = state.as_mut().expect("built");
            f(value, &mut Context { app, this: self.downgrade() })
        })
    }
}

pub struct WeakEntity<T>(Weak<Cell_<T>>, u64);

impl<T> Clone for WeakEntity<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone(), self.1)
    }
}

impl<T: 'static> WeakEntity<T> {
    pub fn upgrade(&self) -> Option<Entity<T>> {
        self.0.upgrade().map(Entity)
    }

    pub fn update<C: AppContext, R>(
        &self,
        cx: &mut C,
        f: impl FnOnce(&mut T, &mut Context<T>) -> R,
    ) -> anyhow::Result<R> {
        match self.upgrade() {
            Some(entity) => Ok(entity.update(cx, f)),
            None => Err(anyhow::anyhow!("the entity is gone")),
        }
    }
}

/// An entity that sends events of type `E`.
pub trait EventEmitter<E: 'static> {}

/// The app, seen from one entity.
pub struct Context<'a, T> {
    pub(super) app: &'a mut App,
    pub(super) this: WeakEntity<T>,
}

impl<T> Deref for Context<'_, T> {
    type Target = App;
    fn deref(&self) -> &App {
        self.app
    }
}

impl<T> DerefMut for Context<'_, T> {
    fn deref_mut(&mut self) -> &mut App {
        self.app
    }
}

impl<T: 'static> Context<'_, T> {
    pub fn notify(&mut self) {
        let id = self.this.1;
        self.app.notify(id, true, panes::ALL);
    }

    /// As [`Self::notify`], for a change only those parts of the view show
    /// (see [`panes`]).
    pub fn notify_panes(&mut self, panes: u32) {
        let id = self.this.1;
        self.app.notify(id, true, panes);
    }

    /// Draws again the list rows with these keys, and no other.
    pub fn touch_rows(&mut self, keys: impl IntoIterator<Item = u64>) {
        self.app.effects.push_back(Effect::Rows(keys.into_iter().collect()));
    }

    /// Has a change to this entity draw only the pane it is shown in. For
    /// one whose parents learn of changes through its events.
    pub fn shown_in_pane(&mut self, bit: u32) {
        super::window::set_entity_pane(self.this.1, bit);
    }

    pub fn entity(&self) -> Entity<T> {
        self.this.upgrade().expect("an entity is alive while it is updated")
    }

    pub fn weak_entity(&self) -> WeakEntity<T> {
        self.this.clone()
    }

    pub fn emit<E: 'static>(&mut self, event: E)
    where
        T: EventEmitter<E>,
    {
        let entity = self.this.1;
        self.app.effects.push_back(Effect::Emit { entity, event: Box::new(event) });
    }

    /// A handler for an event of a view, run on this entity.
    pub fn listener<E: ?Sized + 'static>(
        &self,
        f: impl Fn(&mut T, &E, &mut Window, &mut Context<T>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        let this = self.this.clone();
        move |event, window, app| {
            let _ = this.update(app, |value, cx| f(value, event, window, cx));
        }
    }

    pub fn spawn<R: 'static>(
        &mut self,
        f: impl AsyncFnOnce(WeakEntity<T>, &mut AsyncApp) -> R + 'static,
    ) -> Task<R> {
        let this = self.this.clone();
        spawn_local(async move { f(this, &mut AsyncApp {}).await })
    }

    pub fn subscribe<U: EventEmitter<E> + 'static, E: 'static>(
        &mut self,
        entity: &Entity<U>,
        f: impl Fn(&mut T, Entity<U>, &E, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.this.clone();
        self.app.subscribe(entity, move |emitter, event, app| {
            let _ = this.update(app, |value, cx| f(value, emitter, event, cx));
        })
    }

    pub fn observe<U: 'static>(
        &mut self,
        entity: &Entity<U>,
        f: impl Fn(&mut T, Entity<U>, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.this.clone();
        self.app.observe(entity, move |watched, app| {
            let _ = this.update(app, |value, cx| f(value, watched, cx));
        })
    }

    pub fn observe_global<G: 'static>(
        &mut self,
        f: impl Fn(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        let this = self.this.clone();
        self.app.observe_global::<G>(move |app| {
            let _ = this.update(app, |value, cx| f(value, cx));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a background thread finishes while the app quits wakes a task that
    /// nobody will run any more.
    #[test]
    fn a_task_woken_after_the_app_is_gone_is_left_alone() {
        let (tx, rx) = smol::channel::unbounded::<Woken>();
        PUMP.with(|pump| *pump.borrow_mut() = Some(tx));
        let (answer, wait) = smol::channel::bounded::<()>(1);
        spawn_local(async move { wait.recv().await.ok() }).detach();
        // Once, up to where it waits.
        Woken::into_inner(rx.try_recv().unwrap()).run();

        drop(rx);
        PUMP.with(|pump| pump.borrow_mut().take());
        let woken = std::thread::spawn(move || answer.try_send(()).ok()).join();
        assert!(woken.is_ok(), "the thread that woke it carries on");
    }
}
