//! The virtual list: only the rows near the viewport exist, whatever the
//! number of them.
//!
//! A cell is made once and reused. When it comes to show another row, or the
//! window draws again, only what reads that changes; NSH matches the new row
//! against what the cell already holds, so a row is rebuilt in place rather
//! than made again.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use nsh_core::element::ListLayout as _;
use nsh_core::element::{
    self, AnyElement, Element as _, ElementRef, IntoElement, Owner, Styled, StyleRefinement,
    computed, dynamic, list, untracked,
};
use nsh_core::geometry::{Percentage, px};

use super::app::{self, App, with_app};
use super::window::{self, WindowId};

/// Where a list is, to move it from outside.
#[derive(Clone)]
pub struct ListHandle {
    element: ElementRef,
    /// The first and last row on screen.
    visible: Rc<Cell<Option<(usize, usize)>>>,
    keys: Rc<RefCell<Rc<Vec<u64>>>>,
}

/// Where [`ListHandle::scroll_to_item`] puts the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollStrategy {
    /// On screen, moving the list no further than it takes: nothing happens
    /// for a row already there.
    Top,
    /// In the middle.
    Center,
    /// As [`Self::Top`], for a row reached going down.
    Bottom,
}

impl Default for ListHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl ListHandle {
    pub fn new() -> Self {
        Self {
            element: window::new_element_ref(),
            visible: Rc::default(),
            keys: Rc::default(),
        }
    }

    pub fn scroll_to_item(&self, index: usize, strategy: ScrollStrategy) {
        let position = match (strategy, self.visible.get()) {
            (ScrollStrategy::Center, _) => 0.5,
            (ScrollStrategy::Top | ScrollStrategy::Bottom, Some((first, last))) => {
                if index > first && index < last {
                    return;
                }
                if index <= first { 0. } else { 1. }
            }
            (ScrollStrategy::Top, None) => 0.,
            (ScrollStrategy::Bottom, None) => 1.,
        };
        let element = self.element;
        // Next turn: a list that is being drawn for the first time, or with
        // new rows, has them by then.
        app::spawn_local(async move {
            if element.node().is_some() {
                element.scroll_to_index(index as u32, Percentage(position), px(0.), false);
            }
        })
        .detach();
    }
}

/// A list of `keys.len()` rows. `keys` are the rows' identities, so that rows
/// keep their cells when others come and go; `estimated` is a row's height.
///
/// `row` is kept from the first time the list is made and asked again for
/// whatever a cell shows, so it has to read the current data itself rather
/// than hold a copy of it.
pub fn virtual_list(
    handle: &ListHandle,
    keys: Rc<Vec<u64>>,
    estimated: f32,
    row: impl Fn(usize, &mut App) -> AnyElement + 'static,
) -> VirtualList {
    VirtualList {
        style: StyleRefinement::default(),
        handle: handle.clone(),
        keys,
        estimated,
        row: Rc::new(row),
    }
}

pub struct VirtualList {
    style: StyleRefinement,
    handle: ListHandle,
    keys: Rc<Vec<u64>>,
    estimated: f32,
    row: Rc<dyn Fn(usize, &mut App) -> AnyElement>,
}

impl VirtualList {
    /// As `flex_grow_1`, for calls that give no factor.
    pub fn flex_grow(self) -> Self {
        Styled::flex_grow(self, 1.)
    }
}

impl Styled for VirtualList {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl IntoElement for VirtualList {
    fn into_element(self) -> AnyElement {
        let VirtualList { style, handle, keys, estimated, row } = self;
        let window = window::drawing_window();
        let version = window::version(window);
        // The pane the list is drawn in, when it is drawn in one.
        let pane = window::drawing_pane();
        let rows = window::rows_signal(window);
        let count = keys.len();
        let visible = handle.visible.clone();
        // The keys as they are now, for rows made by an earlier drawing.
        *handle.keys.borrow_mut() = keys.clone();
        let current = handle.keys.clone();
        // Outside the run that draws the window: the cells belong to the list,
        // not to one drawing of it, and are not made again with the next.
        Owner::detached().run(move || {
            let mut native = list(count, move |at| {
                let row = row.clone();
                // A row asked for while the app is lent is drawn a turn later.
                let again = app::app_signal(0u32);
                // How often the row this cell shows has been touched: changes
                // for that row only.
                let current = current.clone();
                let touched = computed(move || {
                    let index = at.index();
                    let key = current.borrow().get(index).copied().unwrap_or(index as u64);
                    rows.with(|rows| rows.get(&key).copied().unwrap_or(0))
                });
                dynamic(move || {
                    if let Some(version) = version {
                        version.get();
                    }
                    if let Some(pane) = pane {
                        pane.get();
                    }
                    touched.get();
                    again.get();
                    let index = at.index();
                    untracked(|| draw_row(window, index, &row, again))
                })
            })
            .key_at(move |index| keys.get(index).copied().unwrap_or(index as u64))
            .estimated_item_size(px(estimated))
            .element_ref(&handle.element)
            .on_viewable_items_change(move |rows: &element::ViewableItems| {
                visible.set(rows.viewable);
            });
            *native.style() = style;
            native.into_element()
        })
    }
}

fn draw_row(
    window: WindowId,
    index: usize,
    row: &Rc<dyn Fn(usize, &mut App) -> AnyElement>,
    again: element::Signal<u32>,
) -> AnyElement {
    let drawn: RefCell<Option<AnyElement>> = RefCell::new(None);
    let ran = with_app(|app| {
        *drawn.borrow_mut() = Some(window::drawing_in(window, || row(index, app)));
    });
    if ran.is_none() {
        app::spawn_local(async move {
            if again.try_get().is_some() {
                again.update(|n| *n += 1);
            }
        })
        .detach();
    }
    drawn.into_inner().unwrap_or_else(|| element::view().into_element())
}
