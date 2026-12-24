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
    self, AnyElement, Element as _, ElementRef, IntoElement, Owner, StyleRefinement, Styled,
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
    keys: Rc<RefCell<Option<RowKeys>>>,
    pending: Rc<Cell<Option<(usize, ScrollStrategy)>>>,
    /// During long jumps bind the destination first. Only cells beyond
    /// that range subscribe to its end, when the overscan fills back in.
    priority: element::Signal<Option<(usize, usize)>>,
    geometry: Rc<Cell<Option<(WindowId, f32)>>>,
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
    #[cfg(debug_assertions)]
    pub(crate) fn scroll_pixels(&self, y: f32) {
        self.element.scroll_to(nsh_core::geometry::Point { x: px(0.), y: px(y) }, false);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn visible_range(&self) -> Option<(usize, usize)> {
        self.visible.get()
    }

    pub fn new() -> Self {
        Self {
            element: window::new_element_ref(),
            visible: Rc::default(),
            keys: Rc::default(),
            pending: Rc::default(),
            priority: app::app_signal(None),
            geometry: Rc::default(),
        }
    }

    pub fn scroll_to_item(&self, index: usize, strategy: ScrollStrategy) {
        if self.pending.get().is_none()
            && strategy != ScrollStrategy::Center
            && self.visible.get().is_some_and(|(first, last)| first < index && index < last)
        {
            return;
        }
        // A burst of key events can move the cursor back into view before
        // the previous request runs. Only the final destination still matters.
        if self.pending.replace(Some((index, strategy))).is_some() {
            return;
        }
        let handle = self.clone();
        app::spawn_local(async move {
            if let Some((index, strategy)) = handle.pending.take() {
                handle.scroll_now(index, strategy);
            }
        })
        .detach();
    }

    fn scroll_now(&self, index: usize, strategy: ScrollStrategy) {
        if self.keys.borrow().as_ref().is_none_or(|keys| index >= keys.len)
            || self.element.node().is_none()
        {
            return;
        }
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
        self.prioritize_destination(index, position);
        self.element.scroll_to_index(index as u32, Percentage(position), px(0.), false);
    }

    fn prioritize_destination(&self, index: usize, position: f32) {
        let Some((window, minimum)) = self.geometry.get() else { return };
        let priority = self.priority;
        let Some((first, last)) = self.visible.get() else { return };
        let Some((_, _, _, height, _)) = window::Window::new(window).window_bounds() else {
            return;
        };
        // Even with no headings, the viewport fits within the window.
        // Leave two extra rows at each edge for rounding and motion.
        let span = (height / minimum).ceil() as usize;
        let len = self.keys.borrow().as_ref().map_or(0, |keys| keys.len);
        if span == 0 || index.abs_diff(index.clamp(first, last)) <= span * 2 {
            priority.set(None);
            return;
        }
        let start =
            index.saturating_sub((span as f32 * position) as usize).min(len.saturating_sub(span));
        self.prioritize((start.saturating_sub(2), start + span + 2));
    }

    /// Select All changes every row's highlight and drag payload. Update
    /// the visible rows together and the buffer after the frame is shown.
    pub(crate) fn prioritize_visible(&self) {
        if let Some((first, last)) = self.visible.get() {
            self.prioritize((first.saturating_sub(2), last + 2));
        }
    }

    fn prioritize(&self, range: (usize, usize)) {
        let priority = self.priority;
        let active = priority.get_untracked().is_some();
        priority.set(Some(range));
        if !active {
            app::spawn_local(async move {
                while let Some(range) = priority.get_untracked() {
                    element::next_frame().await;
                    element::next_frame().await;
                    if priority.get_untracked() == Some(range) {
                        priority.set(None);
                    }
                }
            })
            .detach();
        }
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
    virtual_list_by_key(
        handle,
        keys.len(),
        move |i| keys[i],
        estimated,
        move |i, app, _| row(i, app),
    )
}

#[derive(Clone)]
struct RowKeys {
    len: usize,
    at: Rc<dyn Fn(usize) -> u64>,
}

impl RowKeys {
    fn get(&self, i: usize) -> u64 {
        if i < self.len { (self.at)(i) } else { i as u64 }
    }
}

/// NSH only asks for the keys of live cells and their surroundings.
pub fn virtual_list_by_key(
    handle: &ListHandle,
    len: usize,
    key_at: impl Fn(usize) -> u64 + 'static,
    estimated: f32,
    row: impl Fn(usize, &mut App, bool) -> AnyElement + 'static,
) -> VirtualList {
    VirtualList {
        window: window::drawing_window(),
        style: StyleRefinement::default(),
        handle: handle.clone(),
        keys: RowKeys { len, at: Rc::new(key_at) },
        estimated,
        row: Rc::new(row),
        independent: false,
    }
}

#[derive(Clone)]
pub struct VirtualList {
    window: WindowId,
    style: StyleRefinement,
    handle: ListHandle,
    keys: RowKeys,
    independent: bool,
    estimated: f32,
    row: Rc<dyn Fn(usize, &mut App, bool) -> AnyElement>,
}

impl VirtualList {
    /// A component that owns the list updates its cells independently.
    pub fn independent(mut self) -> Self {
        self.independent = true;
        self
    }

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
        let VirtualList { window, style, handle, keys, estimated, row, independent } = self;
        let version = window::version(window);
        // The pane the list is drawn in, when it is drawn in one.
        let pane = if independent { None } else { window::drawing_pane() };
        let rows = window::rows_signal(window);
        let count = keys.len;
        let visible = handle.visible.clone();
        let priority = handle.priority;
        handle.geometry.set(independent.then_some((window, estimated)));
        // The keys as they are now, for rows made by an earlier drawing.
        *handle.keys.borrow_mut() = Some(keys.clone());
        let current = handle.keys.clone();
        // Outside the run that draws the window: the cells belong to the list,
        // not to one drawing of it, and are not made again with the next.
        Owner::detached().run(move || {
            let mut native = list(count, move |at| {
                let row = row.clone();
                // A row asked for while the app is lent is drawn a turn later.
                let again = element::signal(0u32);
                // How often the row this cell shows has been touched: changes
                // for that row only.
                let current = current.clone();
                let touched = computed(move || {
                    let index = at.index();
                    let key =
                        current.borrow().as_ref().map_or(index as u64, |keys| keys.get(index));
                    // Two different keys can have the same stamp after a
                    // reorder. The new key's first change must still draw.
                    let defer = independent
                        && priority
                            .get_untracked()
                            .is_some_and(|(lo, hi)| index < lo || index > hi)
                        && priority.get().is_some();
                    (index, key, rows.with(|rows| rows.get(&key).copied().unwrap_or(0)), defer)
                });
                dynamic(move || {
                    if let Some(version) = version {
                        version.get();
                    }
                    if let Some(pane) = pane {
                        pane.get();
                    }
                    let (index, _, _, defer) = touched.get();
                    again.get();
                    untracked(|| draw_row(window, index, &row, again, defer))
                })
            })
            .key_at(move |index| keys.get(index))
            .estimated_item_size(px(estimated))
            .element_ref(&handle.element)
            .on_viewable_items_change(move |rows: &element::ViewableItems| {
                visible.set(rows.viewable);
                if let (Some((a, b)), Some((lo, hi))) = (rows.viewable, priority.get_untracked())
                    && (a < lo || b > hi)
                {
                    priority.set(None);
                }
            });
            *native.style() = style;
            native.into_element()
        })
    }
}

fn draw_row(
    window: WindowId,
    index: usize,
    row: &Rc<dyn Fn(usize, &mut App, bool) -> AnyElement>,
    again: element::Signal<u32>,
    defer: bool,
) -> AnyElement {
    let drawn: RefCell<Option<AnyElement>> = RefCell::new(None);
    let ran = with_app(|app| {
        *drawn.borrow_mut() = Some(window::drawing_in(window, || row(index, app, defer)));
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
