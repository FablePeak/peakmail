//! What the views are written against: a small layer over Longbridge's Native
//! Shell (`nsh`) that gives PeakMail's state objects, elements, actions and
//! windows the shapes the app's code is built around.
//!
//! See [`app`] for how state becomes something NSH can draw.

mod app;
mod element;
mod enter;
mod events;
mod field;
mod focus;
mod global_actions;
mod keys;
mod list;
mod list_bar;
mod scrollbar;
mod window;

pub use app::{
    App, AppContext, AsyncApp, ClipboardItem, Context, Entity, EventEmitter,
    Subscription, Task, WeakEntity, app_signal, hearing, spawn_local,
};
pub use element::*;
pub use enter::Enter;
pub use events::on_window_activated;
pub use field::*;
pub use focus::{FocusHandle, Focusable};
pub use global_actions::on_action;
pub use keys::{Action, KeyBinding};
pub use list::{ListHandle, ScrollStrategy, VirtualList, virtual_list, virtual_list_by_key};
pub use scrollbar::set_scrollbar_color;
pub use window::{
    Place, Render, Window, WindowHandle, WindowId, WindowSpec, activate_context, open_window, pane, region,
    Surroundings, any_showing, on_surroundings, repaint_title_bars,
};

pub use nsh_core::color::{Hsla, Rgba, rgb, rgba, transparent_black};
pub use nsh_core::BoxShadow;
pub use nsh_core::element::ImageSrc;
pub use nsh_core::element::{
    AnyElement, FontWeight, SharedString, StyleRefinement,
};
pub use nsh_core::geometry::{Points as Pixels, px, relative};

/// The parts of the main window that are drawn on their own: what
/// [`Context::notify_panes`] takes.
pub mod panes {
    /// The title row, with the search field.
    pub const TOP: u32 = 1;
    pub const RAIL: u32 = 1 << 1;
    pub const COMMAND: u32 = 1 << 2;
    pub const SIDEBAR: u32 = 1 << 3;
    pub const LIST: u32 = 1 << 4;
    pub const READER: u32 = 1 << 5;
    pub const STATUS: u32 = 1 << 6;
    /// What floats over the panes: the toast, the palette, menus, prompts.
    pub const OVERLAY: u32 = 1 << 7;
    pub const ALL: u32 = u32::MAX;
}

/// A value the whole app has one of, kept by [`App::set_global`].
// Nothing asks for one by this bound; it says what a type is kept as.
#[allow(dead_code)]
pub trait Global: 'static {}

/// An element with a name: [`Div::id`] gives the same type back.
pub type Stateful<T> = T;

/// Starts NSH's side of things; called once, from the root component.
pub fn install() {
    app::install();
}

/// Lends the app to `f` and then draws what asked to be drawn.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    app::with_app(f)
}

/// The traits views are written with.
pub mod prelude {
    pub use super::{AppContext as _, FluentBuilder as _, IntoAny as _};
    pub use nsh_core::element::{Interactive as _, IntoElement, Styled as _};
}
