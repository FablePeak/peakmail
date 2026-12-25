//! The elements views are written with: a `div` and its few relations, built
//! up by method calls and handed to NSH as its own views when they are done.

use std::any::Any;
use std::rc::Rc;


use nsh_core::element::{
    self, AnyElement, Element as _, ElementRef, Interactive as _, IntoElement, ParentElement as _,
    PressEvent, SharedString, Styled, StyleRefinement,
};
use nsh_core::geometry::{Points, px};

use super::enter::Enter;
use super::window::{self, Entry, WindowId};
use super::{Action, App, FocusHandle, Window, app};

/// Decides while an element is being built.
pub trait FluentBuilder: Sized {
    fn when(self, condition: bool, then: impl FnOnce(Self) -> Self) -> Self {
        if condition { then(self) } else { self }
    }

    fn when_some<T>(self, option: Option<T>, then: impl FnOnce(Self, T) -> Self) -> Self {
        match option {
            Some(value) => then(self, value),
            None => self,
        }
    }

    fn map<U>(self, f: impl FnOnce(Self) -> U) -> U {
        f(self)
    }
}

impl FluentBuilder for Div {}
impl FluentBuilder for Svg {}

/// An element with its type erased.
pub trait IntoAny: IntoElement + Sized {
    fn into_any_element(self) -> AnyElement {
        self.into_element()
    }
}

impl<T: IntoElement> IntoAny for T {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    /// Command on a Mac, the Windows key elsewhere.
    pub platform: bool,
}

impl Modifiers {
    /// The modifier that extends a choice: Command on a Mac, Control elsewhere.
    pub fn secondary(&self) -> bool {
        if cfg!(target_os = "macos") { self.platform } else { self.control }
    }
}

impl From<nsh_core::keymap::Modifiers> for Modifiers {
    fn from(m: nsh_core::keymap::Modifiers) -> Self {
        Self { shift: m.shift, control: m.ctrl, alt: m.alt, platform: m.cmd }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Where a pointer was, in the window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Position {
    pub x: Points,
    pub y: Points,
}


#[derive(Debug, Clone, Copy)]
pub struct ClickEvent {
    pub position: Position,
    /// How far into the element, from its left. `None` for a press that was
    /// not made with a pointer.
    pub across: Option<f32>,
    pub modifiers: Modifiers,
}

impl ClickEvent {
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    pub fn position(&self) -> Position {
        self.position
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MouseDownEvent {
    pub button: MouseButton,
    pub position: Position,
    /// 2 for the second press of a double click. 0 where there was none.
    pub click_count: u32,
}

pub type MouseUpEvent = MouseDownEvent;
pub type MouseMoveEvent = MouseDownEvent;

type Handler<E> = Rc<dyn Fn(&E, &mut Window, &mut App)>;

enum Listen {
    Press(Handler<ClickEvent>),
    Down(Option<MouseButton>, Handler<MouseDownEvent>),
    Up(Option<MouseButton>, Handler<MouseUpEvent>),
    Move(Handler<MouseMoveEvent>),
    /// The pointer came over it, or left.
    Hover(Rc<dyn Fn(bool)>),
    /// The same, saying where, and lent the app.
    HoverAt(Handler<Option<Position>>),
    Drag(nsh_core::drag::DragValue),
    Drop(Rc<dyn Fn(&nsh_core::drag::DragValue, &mut Window, &mut App) -> bool>),
    /// Files from the desktop were let go here.
    Files(Rc<dyn Fn(&[std::path::PathBuf], &mut Window, &mut App)>),
    /// Something of one kind came over, or left.
    Over(Rc<dyn Fn(&nsh_core::drag::DragValue) -> bool>, Handler<bool>),
}

#[derive(Clone, Copy, PartialEq)]
enum Scrolls {
    No,
    Down,
    Across,
}

/// How long a colour takes to follow the pointer, in milliseconds.
const HOVER_MS: f32 = 90.;

/// A box of other elements.
pub struct Div {
    style: StyleRefinement,
    hover: Option<StyleRefinement>,
    pressed: Option<StyleRefinement>,
    /// The name it comes in and goes under, and how; see [`Div::enters`].
    enters: Option<(&'static str, Enter)>,
    /// Its colours change at once; see [`Div::still`].
    still: bool,
    /// Moves the window when dragged; see [`Div::drags_window`].
    drags_window: bool,
    children: Vec<Child>,
    /// The most lines its own words take.
    clamp: Option<u32>,
    preview: Option<AnyElement>,
    listen: Vec<Listen>,
    key: Option<SharedString>,
    test_id: Option<String>,
    element: Option<ElementRef>,
    focus: Option<FocusHandle>,
    context: Option<&'static str>,
    /// The fields the actions given from here on answer for; see [`Div::form`].
    fields: Rc<[u64]>,
    tooltip: Option<SharedString>,
    scrolls: Scrolls,
    selectable: bool,
}

pub fn div() -> Div {
    Div {
        style: StyleRefinement::default(),
        hover: None,
        pressed: None,
        enters: None,
        still: false,
        drags_window: false,
        children: Vec::new(),
        clamp: None,
        preview: None,
        listen: Vec::new(),
        key: None,
        test_id: None,
        element: None,
        focus: None,
        context: None,
        fields: Rc::new([]),
        tooltip: None,
        scrolls: Scrolls::No,
        selectable: false,
    }
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

/// Something that goes in a box: an element, or words.
pub enum Child {
    Element(AnyElement),
    Text(SharedString),
}

/// What [`Div::child`] takes.
pub trait ViewChild {
    fn into_child(self) -> Child;
}

macro_rules! words {
    ($($kind:ty),*) => {$(
        impl ViewChild for $kind {
            fn into_child(self) -> Child {
                Child::Text(self.into())
            }
        }
    )*};
}

macro_rules! elements {
    ($($kind:ty),*) => {$(
        impl ViewChild for $kind {
            fn into_child(self) -> Child {
                Child::Element(self.into_element())
            }
        }
    )*};
}

words!(&'static str, String, SharedString);
elements!(AnyElement, Div, Svg, Img, super::VirtualList, element::Text, element::View);

impl<T: Embed> ViewChild for super::Entity<T> {
    fn into_child(self) -> Child {
        Child::Element(self.into_element())
    }
}

/// What names an element among its siblings from one draw to the next.
pub struct ElementId(SharedString);

impl From<usize> for ElementId {
    fn from(n: usize) -> Self {
        Self(n.to_string().into())
    }
}
impl From<u64> for ElementId {
    fn from(n: u64) -> Self {
        Self(n.to_string().into())
    }
}
impl From<i64> for ElementId {
    fn from(n: i64) -> Self {
        Self(n.to_string().into())
    }
}
impl From<u32> for ElementId {
    fn from(n: u32) -> Self {
        Self(n.to_string().into())
    }
}
impl From<i32> for ElementId {
    fn from(n: i32) -> Self {
        Self(n.to_string().into())
    }
}
impl From<&str> for ElementId {
    fn from(s: &str) -> Self {
        Self(s.to_owned().into())
    }
}
impl From<String> for ElementId {
    fn from(s: String) -> Self {
        Self(s.into())
    }
}
impl From<SharedString> for ElementId {
    fn from(s: SharedString) -> Self {
        Self(s)
    }
}
impl<A: std::fmt::Display, B: std::fmt::Display> From<(A, B)> for ElementId {
    fn from((a, b): (A, B)) -> Self {
        Self(format!("{a}-{b}").into())
    }
}

impl Div {
    pub fn flex_shrink(self) -> Self {
        Styled::flex_shrink(self, 1.)
    }

    pub fn child(mut self, child: impl ViewChild) -> Self {
        self.children.push(child.into_child());
        self
    }

    /// Keeps the box's own words to `lines` lines, the last cut with an
    /// ellipsis. NSH clamps a text, not the box around it, so this is given
    /// to the words put straight into the box.
    pub fn line_clamp(mut self, lines: u32) -> Self {
        self.clamp = Some(lines);
        self
    }

    /// One line, cut with an ellipsis.
    pub fn truncate(mut self) -> Self {
        self.clamp = Some(1);
        self.overflow_hidden()
    }

    /// NSH cuts a clamped text with an ellipsis already.
    pub fn text_ellipsis(self) -> Self {
        self
    }

    pub fn children<E: ViewChild>(mut self, children: impl IntoIterator<Item = E>) -> Self {
        self.children.extend(children.into_iter().map(ViewChild::into_child));
        self
    }

    /// Expose the current index without changing the recycling slot's key.
    pub(crate) fn row_test_id(mut self, index: usize) -> Self {
        self.test_id = Some(index.to_string());
        self
    }

    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        let id = id.into().0;
        self.test_id = Some(id.to_string());
        self.key = Some(id);
        self
    }

    pub fn hover(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        self.hover = Some(f(StyleRefinement::default()));
        self
    }

    /// What it looks like while the button is down on it.
    pub fn pressed(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        self.pressed = Some(f(StyleRefinement::default()));
        self
    }

    /// Has it move in when it opens and fade when it closes. `name` tells it
    /// from what else floats over the same window.
    pub fn enters(mut self, name: &'static str, how: Enter) -> Self {
        self.enters = Some((name, how));
        self
    }

    /// Changes its colours at once rather than fading them. For the rows of a
    /// list that scrolls: a row there is given another message as it comes
    /// into view, and would fade from the look of the one it had.
    /// Dragging it moves the window, as a title bar does. What can be pressed
    /// inside it still can.
    pub fn drags_window(mut self) -> Self {
        self.drags_window = true;
        self
    }

    pub fn still(mut self) -> Self {
        self.still = true;
        self
    }

    pub fn key_context(mut self, context: &'static str) -> Self {
        self.context = Some(context);
        self
    }

    /// Gives the text fields of a form keys of their own: `context` applies
    /// while the keyboard is in one of them, and the actions given to this
    /// element after it answer for those fields only.
    pub fn form(mut self, context: &'static str, fields: impl IntoIterator<Item = FocusHandle>) -> Self {
        let id = window::drawing_window();
        self.fields = fields
            .into_iter()
            .map(|field| {
                if field.set_context(context) {
                    window::rebind_keys(id, &field);
                }
                field.id()
            })
            .collect();
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }

    pub fn overflow_y_scroll(mut self) -> Self {
        self.scrolls = Scrolls::Down;
        self
    }

    pub fn overflow_x_scroll(mut self) -> Self {
        self.scrolls = Scrolls::Across;
        self
    }

    /// Lets the text inside be selected and copied, from one line into the
    /// next.
    pub fn selectable(mut self) -> Self {
        self.selectable = true;
        self
    }

    /// Keeps a press on it from reaching what is behind: a card over a scrim
    /// that closes on a press. NSH gives a press to the innermost view that
    /// takes one, so it takes presses and does nothing with them.
    pub fn occlude(mut self) -> Self {
        if !self.listen.iter().any(|l| matches!(l, Listen::Press(_))) {
            self.listen.push(Listen::Press(Rc::new(|_, _, _| {})));
        }
        self
    }

    /// Lets a press beside what is in it through to what it lies over: a strip
    /// that is only there to centre a note would take the presses along it.
    pub fn lets_through(mut self) -> Self {
        self.style = self.style.pointer_events(nsh_core::PointerEvents::BoxNone);
        self
    }

    /// Lets every press on it through, on what is in it as well: it is only
    /// there to be seen.
    pub fn only_shown(mut self) -> Self {
        self.style = self.style.pointer_events(nsh_core::PointerEvents::None);
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.listen.push(Listen::Press(Rc::new(f)));
        self
    }

    pub fn on_mouse_down(
        mut self,
        button: MouseButton,
        f: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.listen.push(Listen::Down(Some(button), Rc::new(f)));
        self
    }

    pub fn on_mouse_up(
        mut self,
        button: MouseButton,
        f: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.listen.push(Listen::Up(Some(button), Rc::new(f)));
        self
    }

    pub fn on_mouse_move(
        mut self,
        f: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.listen.push(Listen::Move(Rc::new(f)));
        self
    }

    /// Calls `f` with `true` when the pointer comes over it and `false` when
    /// it leaves. It runs as it happens and is not lent the app, so that
    /// moving down a list costs a signal and no more.
    pub fn on_hover(mut self, f: impl Fn(bool) + 'static) -> Self {
        self.listen.push(Listen::Hover(Rc::new(f)));
        self
    }

    /// Calls `f` with where the pointer is when it comes over it, and with
    /// nothing when it leaves.
    pub fn on_hover_at(
        mut self,
        f: impl Fn(&Option<Position>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.listen.push(Listen::HoverAt(Rc::new(f)));
        self
    }

    /// Gives the window this handler for action `A` while the element is in it.
    pub fn on_action<A: Action>(
        self,
        f: impl Fn(&A, &mut Window, &mut App) + 'static,
    ) -> Self {
        window::record_action(Entry {
            fields: self.fields.clone(),
            action: std::any::TypeId::of::<A>(),
            call: Rc::new(move |action, window, app| {
                if let Some(action) = action.as_any().downcast_ref::<A>() {
                    f(action, window, app);
                }
            }),
        });
        self
    }

    /// Lets the element be dragged, carrying `value`.
    /// What follows the pointer while it is dragged.
    pub fn drag_preview(mut self, preview: impl ViewChild) -> Self {
        self.preview = Some(match preview.into_child() {
            Child::Element(element) => element,
            Child::Text(words) => words.into_element(),
        });
        self
    }

    pub fn on_drag<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.listen.push(Listen::Drag(nsh_core::drag::DragValue::new(value)));
        self
    }

    /// Calls `f` with `true` when a dragged `T` comes over the element and
    /// `false` when it leaves or is let go.
    pub fn on_drag_hover<T: Any>(mut self, f: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.listen.push(Listen::Over(
            Rc::new(|value| value.downcast_ref::<T>().is_some()),
            Rc::new(f),
        ));
        self
    }

    /// Files dragged in from the desktop and let go on the element.
    pub fn on_file_drop(
        mut self,
        f: impl Fn(&[std::path::PathBuf], &mut Window, &mut App) + 'static,
    ) -> Self {
        self.listen.push(Listen::Files(Rc::new(f)));
        self
    }

    pub fn on_drop<T: Any>(mut self, f: impl Fn(&T, &mut Window, &mut App) + 'static) -> Self {
        self.listen.push(Listen::Drop(Rc::new(move |value, window, app| {
            match value.downcast_ref::<T>() {
                Some(value) => {
                    f(value, window, app);
                    true
                }
                None => false,
            }
        })));
        self
    }
}

/// Wires `listen` onto a native element.
fn wire<E>(mut native: E, listen: Vec<Listen>, id: WindowId) -> E
where
    E: element::Interactive,
{
    let at = |p: nsh_core::geometry::Point<Points>| Position { x: p.x, y: p.y };
    let button = |b: Option<nsh_core::MouseButton>| match b {
        Some(nsh_core::MouseButton::Right) => MouseButton::Right,
        Some(nsh_core::MouseButton::Middle) => MouseButton::Middle,
        _ => MouseButton::Left,
    };
    let mut downs = Vec::new();
    let mut ups = Vec::new();
    for listen in listen {
        match listen {
            Listen::Press(f) => {
                native = native.on_press(move |e: &PressEvent| {
                    let click = ClickEvent {
                        position: at(e.page_position),
                        across: (e.clicks > 0).then_some(e.position.x.0),
                        modifiers: e.modifiers.into(),
                    };
                    let f = f.clone();
                    app::run_soon(move |app| f(&click, &mut Window::new(id), app));
                });
            }
            Listen::Down(want, f) => downs.push((want, f)),
            Listen::Up(want, f) => ups.push((want, f)),
            Listen::Move(f) => {
                native = native.on_mouse_move(move |e: &element::MouseEvent| {
                    let event = MouseDownEvent {
                        button: button(e.button),
                        position: at(e.page_position),
                        click_count: 0,
                    };
                    let f = f.clone();
                    app::run_soon(move |app| f(&event, &mut Window::new(id), app));
                });
            }
            Listen::Hover(f) => {
                let left = f.clone();
                native = native
                    .on_mouse_enter(move |_: &element::MouseEvent| f(true))
                    .on_mouse_leave(move |_: &element::MouseEvent| left(false));
            }
            Listen::HoverAt(f) => {
                let left = f.clone();
                native = native
                    .on_mouse_enter(move |e: &element::MouseEvent| {
                        let (f, at) = (f.clone(), at(e.page_position));
                        app::run_soon(move |app| f(&Some(at), &mut Window::new(id), app));
                    })
                    .on_mouse_leave(move |_: &element::MouseEvent| {
                        let f = left.clone();
                        app::run_soon(move |app| f(&None, &mut Window::new(id), app));
                    });
            }
            Listen::Drag(value) => native = native.drag_value(value),
            Listen::Over(wanted, f) => {
                let entered = f.clone();
                native = native
                    .on_drag_enter(move |e: &element::DragEvent| {
                        if wanted(&e.value) {
                            let f = entered.clone();
                            app::run_soon(move |app| f(&true, &mut Window::new(id), app));
                        }
                    })
                    .on_drag_leave(move |_: &element::DragEvent| {
                        let f = f.clone();
                        app::run_soon(move |app| f(&false, &mut Window::new(id), app));
                    });
            }
            Listen::Files(f) => {
                native = native.on_file_drop(move |e: &element::FileDropEvent| {
                    let paths: Vec<std::path::PathBuf> = e
                        .uris
                        .iter()
                        .filter_map(|uri| nsh_core::access::file_url_path(uri))
                        .collect();
                    let f = f.clone();
                    app::run_soon(move |app| f(&paths, &mut Window::new(id), app));
                });
            }
            Listen::Drop(f) => {
                native = native.on_drop(move |e: &element::DragEvent| {
                    let value = e.value.clone();
                    let f = f.clone();
                    app::run_soon(move |app| {
                        f(&value, &mut Window::new(id), app);
                    });
                });
            }
        }
    }
    if !downs.is_empty() {
        // NSH tells the two buttons apart by the event: a press going down
        // for the left one, a request for a context menu for the right.
        let deliver = move |downs: &[(Option<MouseButton>, Handler<MouseDownEvent>)],
                            event: MouseDownEvent| {
            let downs: Vec<_> = downs
                .iter()
                .filter(|(want, _)| want.is_none_or(|w| w == event.button))
                .map(|(_, f)| f.clone())
                .collect();
            app::run_soon(move |app| {
                for f in &downs {
                    f(&event, &mut Window::new(id), app);
                }
            });
        };
        if downs.iter().any(|(want, _)| *want != Some(MouseButton::Right)) {
            let downs = downs.clone();
            native = native.on_press_down(move |e: &PressEvent| {
                deliver(
                    &downs,
                    MouseDownEvent {
                        button: MouseButton::Left,
                        position: at(e.page_position),
                        click_count: e.clicks,
                    },
                );
            });
        }
        if downs.iter().any(|(want, _)| *want != Some(MouseButton::Left)) {
            native = native.on_context_menu(move |e: &element::ContextMenuEvent| {
                deliver(
                    &downs,
                    MouseDownEvent {
                        button: MouseButton::Right,
                        position: at(e.page_position),
                        click_count: 1,
                    },
                );
            });
        }
    }
    if !ups.is_empty() {
        native = native.on_mouse_up(move |e: &element::MouseEvent| {
            let pressed = button(e.button);
            let event = MouseDownEvent {
                button: pressed,
                position: at(e.page_position),
                click_count: 0,
            };
            let ups = ups.clone();
            app::run_soon(move |app| {
                for (want, f) in &ups {
                    if want.is_none_or(|w| w == pressed) {
                        f(&event, &mut Window::new(id), app);
                    }
                }
            });
        });
    }
    native
}

/// What a tooltip is drawn as: a dark label, on either theme.
pub fn tooltip_box(words: SharedString) -> AnyElement {
    element::view()
        .max_w(px(360.))
        .px(px(8.))
        .py(px(4.))
        .rounded(px(6.))
        .bg(nsh_core::color::rgb(0x2b2b2b))
        .text_color(nsh_core::color::rgb(0xffffff))
        .text_size(px(12.))
        .child(element::text(words))
        .into_element()
}

impl IntoElement for Div {
    fn into_element(mut self) -> AnyElement {
        let id = window::drawing_window();
        if let Some(focus) = &self.focus {
            if let Some(context) = self.context
                && focus.set_context(context)
            {
                // Its keys were bound before the view said what they are.
                window::rebind_keys(id, focus);
            }
            self.element = Some(focus.element());
        }
        let hover = self.hover.take();
        let pressed = self.pressed.take();
        let mut style = self.style;
        if !self.still && (hover.is_some() || pressed.is_some()) {
            style = style.transition().duration(HOVER_MS).ease_out();
        }
        let motion = self.enters.map(|(name, how)| super::enter::motion(window::drawing_part(), name, how));
        let tooltip = self.tooltip;
        let key = self.key;
        let test_id = self.test_id;
        let element_ref = self.element;
        let selectable = self.selectable;
        let focus = self.focus;
        let mut listen = self.listen;
        if let Some(focus) = &focus {
            // A press puts the keyboard here too.
            let focus = focus.clone();
            listen.push(Listen::Down(
                Some(MouseButton::Left),
                Rc::new(move |_, window, _| window.focus(&focus)),
            ));
        }
        // Something that only takes presses is left to the pointer. NSH would
        // otherwise make it a stop of the keyboard, so that pressing a row
        // took the keys off its list, and the press was lost in what that
        // drew again.
        let pointer_only = focus.is_none()
            && listen.iter().any(|l| matches!(l, Listen::Press(_) | Listen::Down(..)));
        let clamp = self.clamp;
        let preview = self.preview;
        let children: Vec<AnyElement> = self
            .children
            .into_iter()
            .map(|child| match child {
                Child::Element(element) => element,
                Child::Text(words) => match clamp {
                    Some(lines) => element::text(words)
                        .number_of_lines(lines)
                        .text_overflow(nsh_core::EllipsizeMode::Tail)
                        .into_element(),
                    None => words.into_element(),
                },
            })
            .collect();

        macro_rules! finish {
            ($native:expr) => {{
                let mut native = $native;
                *native.style() = style;
                if let Some(hover) = hover {
                    native = native.hover(move |_| hover);
                }
                if let Some(pressed) = pressed {
                    native = native.active(move |_| pressed);
                }
                if let Some(motion) = &motion {
                    native = native.bind_motion(motion);
                }
                if let Some(key) = key {
                    native = native.key(key);
                }
                if let Some(test_id) = test_id {
                    native = native.test_id(&test_id);
                }
                if let Some(r) = element_ref {
                    native = native.element_ref(&r);
                }
                if let Some(tooltip) = tooltip {
                    native = native.tooltip(tooltip_box(tooltip));
                }
                if !listen.is_empty() {
                    native = app::hearing(|| wire(native, listen, id));
                }
                if pointer_only {
                    native = native.focusable(false);
                }
                if let Some(preview) = preview {
                    native = native.drag_preview(preview);
                }
                if self.drags_window {
                    native = native.window_drag(true);
                }
                if selectable {
                    native = native.selectable(true);
                }
                if let Some(focus) = focus {
                    let lost = focus.clone();
                    native = app::hearing(|| {
                        native
                            .focusable(true)
                            .on_focus(move || window::set_focused(id, Some(focus.clone())))
                            .on_blur(move || super::blurred(id, &lost))
                    });
                }
                native.children(children).into_element()
            }};
        }

        match self.scrolls {
            Scrolls::No => finish!(element::view()),
            Scrolls::Down => finish!(element::scroll()),
            Scrolls::Across => finish!(element::scroll().horizontal()),
        }
    }
}


/// Words in a box of a size known beforehand: `lines` lines of the window's
/// height of a line, the last cut with an ellipsis.
///
/// NSH measures the words of every other box, and lays out what is around it
/// again, whenever they change. A list's rows change theirs each time it
/// scrolls, so what is in them is given its size.
pub fn boxed_words(words: impl Into<SharedString>, width: Points, lines: u32) -> element::Text {
    let words: SharedString = words.into();
    element::text(words)
        .number_of_lines(lines)
        .text_overflow(nsh_core::EllipsizeMode::Tail)
        .w(width)
        .h(px(crate::settings::LINE * lines as f32))
        .flex_shrink(0.)
}

/// A drawing from the app's own artwork, in the text's colour.
pub struct Svg {
    style: StyleRefinement,
    path: &'static str,
}

pub fn svg() -> Svg {
    Svg { style: StyleRefinement::default(), path: "" }
}

impl Styled for Svg {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Svg {
    pub fn path(mut self, path: &'static str) -> Self {
        self.path = path;
        self
    }
}

impl IntoElement for Svg {
    fn into_element(self) -> AnyElement {
        let mut native = element::svg(element::ImageSrc::svg_markup(crate::icons::markup(self.path)));
        *native.style() = self.style;
        native.into_element()
    }
}

/// An entity that can be put straight into another view.
pub trait Embed: 'static {
    fn embed(&self) -> AnyElement;
}

impl<T: Embed> IntoElement for super::Entity<T> {
    fn into_element(self) -> AnyElement {
        self.borrow().embed()
    }
}

/// The picture types a paste or an attachment can carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Tiff,
    Svg,
}

impl ImageFormat {
    pub fn of(mime: &str) -> Option<Self> {
        Some(match mime.to_ascii_lowercase().as_str() {
            "image/png" => Self::Png,
            "image/jpeg" | "image/jpg" => Self::Jpeg,
            "image/gif" => Self::Gif,
            "image/webp" => Self::Webp,
            "image/bmp" => Self::Bmp,
            "image/tiff" => Self::Tiff,
            "image/svg+xml" => Self::Svg,
            _ => return None,
        })
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Bmp => "image/bmp",
            Self::Tiff => "image/tiff",
            Self::Svg => "image/svg+xml",
        }
    }
}

/// A picture as a file: its bytes, not yet decoded.
#[derive(Debug, Clone)]
pub struct Image {
    pub format: ImageFormat,
    pub bytes: Vec<u8>,
}

impl Image {
    pub fn from_bytes(format: ImageFormat, bytes: Vec<u8>) -> Self {
        Self { format, bytes }
    }
}

/// A picture to draw. Only what an image element is given is kept: the bytes
/// it was made from would be the same picture in memory a second time.
#[derive(Debug, Clone)]
pub struct Picture {
    source: element::ImageSrc,
    held: usize,
    size: Option<(f32, f32)>,
    dark_on_clear: bool,
}

impl Picture {
    /// Best made off the thread that draws: it reads all of `bytes`.
    pub fn new(format: ImageFormat, bytes: &[u8]) -> Self {
        let uri = data_uri(format.mime_type(), bytes);
        Self { held: uri.len(), source: element::ImageSrc::from(uri), size: None, dark_on_clear: false }
    }

    /// Notes how many pixels wide and high it is.
    pub fn sized(mut self, size: Option<(u32, u32)>) -> Self {
        self.size = size.map(|(w, h)| (w as f32, h as f32));
        self
    }

    pub fn size(&self) -> Option<(f32, f32)> {
        self.size
    }

    /// Notes that what is drawn in it is dark, and there is nothing behind it.
    pub fn dark_on_clear(mut self, dark: bool) -> Self {
        self.dark_on_clear = dark;
        self
    }

    pub fn is_dark_on_clear(&self) -> bool {
        self.dark_on_clear
    }

    /// The picture as something an image element draws.
    pub fn source(&self) -> element::ImageSrc {
        self.source.clone()
    }

    /// What it takes up in memory.
    pub fn held(&self) -> usize {
        self.held
    }
}

/// `bytes` as a `data:` address, which is how a picture held in memory is
/// handed to an image element.
pub fn data_uri(mime: &str, bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = format!("data:{mime};base64,");
    out.reserve(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// An image element.
pub struct Img {
    style: StyleRefinement,
    source: element::ImageSrc,
}

pub fn img(source: element::ImageSrc) -> Img {
    Img { style: StyleRefinement::default(), source }
}

impl Styled for Img {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl FluentBuilder for Img {}

impl IntoElement for Img {
    fn into_element(self) -> AnyElement {
        // The whole picture, never cropped to fill its box.
        let mut native = element::image(self.source).object_fit(nsh_core::ResizeMode::Contain);
        *native.style() = self.style;
        native.into_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_picture_is_encoded_as_base64() {
        let uri = |bytes: &[u8]| super::data_uri("image/png", bytes);
        assert_eq!(uri(b""), "data:image/png;base64,");
        assert_eq!(uri(b"f"), "data:image/png;base64,Zg==");
        assert_eq!(uri(b"fo"), "data:image/png;base64,Zm8=");
        assert_eq!(uri(b"foobar"), "data:image/png;base64,Zm9vYmFy");
    }
}
