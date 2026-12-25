//! The scroll bar of a long list, and its wheel, which move it once a frame.
//!
//! NSH's own, themed in [`super::scrollbar`], scrolls with every report of the
//! pointer. A mouse sends 125 to 1,000 of those a second and the screen shows
//! 60 frames, and in a long list each of them lands on rows that have to be
//! made: most were made for nobody, and dragging took all of a processor's
//! core for as long as it went on. The thumb here follows every report, and
//! the list goes where the thumb is when a frame begins.
//!
//! The wheel comes here too, from the rows. NSH would slide the list on the
//! window's thread and ask this one for the rows that come into view, which are
//! a frame or two behind: a wheel spun or a touchpad flicked fast left half of
//! the list empty. Sent from here, the list and its rows are of one frame.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::PointerEvents;
use nsh_core::element::{AnyElement, ElementRef, Signal, untracked, view};
use nsh_core::geometry::{Bounds, DefiniteLength, Length, Point, Points, px};
use nsh_core::prelude::*;

use super::app;
use super::scrollbar::{FADES, SHORTEST, STAYS, ink, track_style};

/// Where the list is, as NSH last said it.
#[derive(Clone, Copy, PartialEq, Default)]
struct Extent {
    at: f32,
    viewport: f32,
    content: f32,
}

impl Extent {
    fn range(self) -> f32 {
        (self.content - self.viewport).max(0.)
    }

    /// By more than a rounding error.
    fn scrolls(self) -> bool {
        self.range() > 1.
    }

    /// The thumb's length on a rail this long.
    fn thumb(self, rail: f32) -> f32 {
        let shortest = SHORTEST.min(rail);
        (rail * self.viewport / self.content.max(1.)).clamp(shortest, rail)
    }

    /// Where on the rail the thumb of a list that is `at` starts.
    fn place(self, rail: f32) -> f32 {
        match self.scrolls() {
            true => (rail - self.thumb(rail)) * (self.at / self.range()).clamp(0., 1.),
            false => 0.,
        }
    }

    /// Where the list is when its thumb starts at `place`.
    fn offset(self, rail: f32, place: f32) -> f32 {
        let travel = rail - self.thumb(rail);
        if travel <= 0. { 0. } else { (place / travel).clamp(0., 1.) * self.range() }
    }

    /// Where a wheel turned by `delta` takes a list that is `from`.
    fn turned(self, from: f32, delta: f32) -> f32 {
        (from + delta).clamp(0., self.range())
    }
}

/// What NSH scrolls for one line of a mouse's wheel.
const LINE: f32 = 16.;

/// How long a glide takes to cover all but a third of what is left of it. A
/// notch of a wheel has come to rest in about 150 ms, as NSH's own does.
const GLIDE: f32 = 45.;

/// Where a list gliding from `at` to `to` is `ms` later.
fn glided(at: f32, to: f32, ms: f32) -> f32 {
    let left = (to - at) * (-ms / GLIDE).exp();
    if left.abs() < 0.5 { to } else { to - left }
}

/// Where the list is to go.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    /// In the next frame.
    Now(f32),
    /// Over the next few.
    Glide(f32),
}

impl Way {
    fn end(self) -> f32 {
        match self {
            Self::Now(at) | Self::Glide(at) => at,
        }
    }
}

/// A thumb being dragged: where it was taken hold of, and where it is.
#[derive(Clone, Copy, PartialEq)]
struct Drag {
    from: f32,
    at: f32,
}

/// Kept with the list's handle, so that a list made again in the middle of a
/// drag goes on with it.
#[derive(Clone)]
pub(super) struct ListBar {
    list: ElementRef,
    extent: Signal<Extent>,
    rail: Signal<f32>,
    drag: Signal<Option<Drag>>,
    over: Signal<bool>,
    /// Shown for having moved a moment ago.
    moved: Signal<bool>,
    /// Counts the reasons to stay: the wait that began at the last one hides it.
    stays: Rc<Cell<u32>>,
    /// Where the list is to go when the next frame begins.
    wanted: Rc<Cell<Option<Way>>>,
    /// Where it was last told to go, which it may not have said it is yet.
    sent: Rc<Cell<f32>>,
    moving: Rc<Cell<bool>>,
}

impl ListBar {
    pub(super) fn new(list: ElementRef) -> Self {
        Self {
            list,
            extent: app::app_signal(Extent::default()),
            rail: app::app_signal(0.),
            drag: app::app_signal(None),
            over: app::app_signal(false),
            moved: app::app_signal(false),
            stays: Rc::default(),
            wanted: Rc::default(),
            sent: Rc::default(),
            moving: Rc::default(),
        }
    }

    /// The list is somewhere else, or is longer or shorter.
    pub(super) fn follow(&self, at: f32, viewport: f32, content: f32) {
        let was = self.extent.get_untracked();
        let now = Extent { at, viewport, content };
        if was == now {
            return;
        }
        self.extent.set(now);
        if was.at != at && was != Extent::default() {
            self.stay();
        }
        // Rows found to be taller than they were taken for make the same place
        // on the rail another place in the list. The pointer has the thumb, so
        // it is the list that gives.
        if was.content != content
            && let Some(drag) = self.drag.get_untracked()
        {
            self.go(Way::Now(now.offset(self.rail.get_untracked(), drag.at)));
        }
    }

    /// Something else is about to move the list.
    pub(super) fn stop(&self) {
        self.wanted.set(None);
    }

    fn stay(&self) {
        if !self.moved.get_untracked() {
            self.moved.set(true);
        }
        let first = self.stays.get() == 0;
        self.stays.set(self.stays.get().wrapping_add(1).max(1));
        if !first {
            return;
        }
        let this = self.clone();
        app::spawn_local(async move {
            loop {
                let since = this.stays.get();
                smol::Timer::after(Duration::from_millis(STAYS as u64)).await;
                if this.stays.get() == since {
                    break;
                }
            }
            this.stays.set(0);
            this.moved.set(false);
        })
        .detach();
    }

    /// Sends the list there: at once, or when the frame it was last sent in is
    /// over, by when it may be wanted further on.
    fn go(&self, way: Way) {
        self.wanted.set(Some(way));
        if self.moving.replace(true) {
            return;
        }
        self.sent.set(self.extent.get_untracked().at);
        let this = self.clone();
        app::spawn_local(async move {
            let mut last = Instant::now() - Duration::from_millis(16);
            while let Some(way) = this.wanted.take() {
                let now = Instant::now();
                // After a frame that took long, on from where it was rather
                // than all of it at once.
                let ms = now.duration_since(last).as_secs_f32().min(0.05) * 1000.;
                last = now;
                let y = match way {
                    Way::Now(y) => y,
                    Way::Glide(to) => glided(this.sent.get(), to, ms),
                };
                if y != way.end() {
                    this.wanted.set(Some(way));
                }
                this.sent.set(y);
                this.list.scroll_to(Point { x: px(0.), y: px(y) }, false);
                nsh_core::element::next_frame().await;
            }
            this.moving.set(false);
        })
        .detach();
    }

    fn drag_to(&self, drag: Drag) {
        let (extent, rail) = (self.extent.get_untracked(), self.rail.get_untracked());
        let at = drag.at.clamp(0., (rail - extent.thumb(rail)).max(0.));
        self.drag.set(Some(Drag { at, ..drag }));
        self.go(Way::Now(extent.offset(rail, at)));
    }

    fn drag_by(&self, delta: Points) {
        if let Some(drag) = self.drag.get_untracked() {
            self.drag_to(Drag { at: drag.from + delta.0, ..drag });
        }
    }

    /// The wheel turned over a row or the bar, neither of which leaves it to
    /// NSH. A mouse's comes in notches, which glide; a touchpad's is as smooth
    /// as the fingers on it.
    pub(super) fn wheel(&self, e: &WheelEvent) {
        let delta = e.delta.points(px(LINE)).y.0;
        let extent = self.extent.get_untracked();
        if delta == 0. || !extent.scrolls() || self.drag.get_untracked().is_some() {
            return;
        }
        // From where it is headed, so that notches add up.
        let from = match (self.wanted.get(), self.moving.get()) {
            (Some(way), _) => way.end(),
            (None, true) => self.sent.get(),
            (None, false) => extent.at,
        };
        let to = extent.turned(from, delta);
        self.go(match e.delta {
            WheelDelta::Lines(_) => Way::Glide(to),
            WheelDelta::Points(_) => Way::Now(to),
        });
    }

    fn let_go(&self) {
        if self.drag.get_untracked().is_some() {
            self.drag.set(None);
            self.stay();
        }
    }

    /// The bar itself, to be placed over the list.
    pub(super) fn element(&self) -> AnyElement {
        let (extent, rail, drag) = (self.extent, self.rail, self.drag);
        let (over, moved) = (self.over, self.moved);
        let shown =
            move || extent.get().scrolls() && (drag.get().is_some() || over.get() || moved.get());
        let place = move || {
            drag.get().map_or_else(|| extent.get().place(rail.get()), |drag| drag.at)
        };

        // The two that take the pointer: the thumb, moved from where it is, and
        // the rail around it, where a press brings the thumb to the pointer.
        let (hold, by, end, stop) = (self.clone(), self.clone(), self.clone(), self.clone());
        let thumb = view()
            .flex_1()
            .claim_touches(TouchClaim::on_start().ask(|request: &ClaimRequest| request.claim()))
            .keep_touches(true)
            .on_responder_grant(move |_: &ResponderEvent| {
                let at = untracked(|| hold.extent.get().place(hold.rail.get()));
                hold.drag.set(Some(Drag { from: at, at }));
            })
            .on_responder_move(move |e: &ResponderEvent| by.drag_by(e.gesture.delta.y))
            .on_responder_release(move |_: &ResponderEvent| end.let_go())
            .on_responder_terminate(move |_: &ResponderEvent| stop.let_go())
            .app_class(Some("self-end w-1 rounded-full group-hover:w-2 active:w-2".into()))
            .bg(ink());
        let holder = view()
            .flex_shrink(0.)
            .flex_col()
            .h(move || Length::from(px(extent.get().thumb(rail.get()))))
            .translate_y(move || DefiniteLength::from(px(place())))
            .child(thumb);

        let (press, by, end, stop) = (self.clone(), self.clone(), self.clone(), self.clone());
        let (enter, leave, turn) = (self.clone(), self.clone(), self.clone());
        track_style(view().group().overflow_hidden().flex_col())
            .on_mouse_enter(move |_: &MouseEvent| {
                enter.over.set(true);
                enter.stay();
            })
            .on_mouse_leave(move |_: &MouseEvent| {
                leave.over.set(false);
                leave.stay();
            })
            .on_wheel(move |e: &WheelEvent| turn.wheel(e))
            .claim_touches(TouchClaim::on_start().ask(|request: &ClaimRequest| request.claim()))
            .keep_touches(true)
            .on_responder_grant(move |e: &ResponderEvent| {
                let half = press.extent.get_untracked().thumb(press.rail.get_untracked()) / 2.;
                let at = e.location.y.0 - half;
                press.drag_to(Drag { from: at, at });
            })
            .on_responder_move(move |e: &ResponderEvent| by.drag_by(e.gesture.delta.y))
            .on_responder_release(move |_: &ResponderEvent| end.let_go())
            .on_responder_terminate(move |_: &ResponderEvent| stop.let_go())
            .transition()
            .duration(move || if shown() { 0. } else { FADES as f32 })
            .opacity(move || if shown() { 1_f32 } else { 0. })
            .pointer_events(move || match extent.get().scrolls() {
                true => PointerEvents::Auto,
                false => PointerEvents::None,
            })
            .child(
                view()
                    .flex_1()
                    .flex_col()
                    .pointer_events(PointerEvents::BoxNone)
                    .on_layout(move |frame: &Bounds<Points>| rail.set(frame.size.height.0))
                    .child(holder),
            )
            .into_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Extent, glided};

    #[test]
    fn a_notch_glides_to_rest_and_never_past_it() {
        for (from, to) in [(100., 148.), (148., 100.), (0., 90_000.)] {
            let (mut at, mut frames) = (from, 0);
            while at != to {
                let next = glided(at, to, 16.7);
                assert!((to - next).abs() < (to - at).abs(), "{at} to {next}");
                (at, frames) = (next, frames + 1);
            }
            assert!(frames <= 36, "{from} to {to} took {frames} frames");
        }
        assert!(glided(100., 148., 16.7) > 110., "and it is under way in the first frame");
    }

    #[test]
    fn a_thumb_and_the_list_it_stands_for_agree_on_where_they_are() {
        let list = Extent { at: 0., viewport: 675., content: 3_800_000. };
        let rail = 671.;
        assert_eq!(list.thumb(rail), super::SHORTEST, "a long list's thumb is still one to catch");

        for at in [0., 12_345., 1_900_000., list.range()] {
            let place = Extent { at, ..list }.place(rail);
            assert!((list.offset(rail, place) - at).abs() < 1., "{at}");
        }
        assert_eq!(list.offset(rail, -5.), 0.);
        assert_eq!(list.offset(rail, 5_000.), list.range(), "and it stops at the end");
    }

    #[test]
    fn a_wheel_turned_on_the_bar_moves_the_list_and_stops_at_its_ends() {
        let list = Extent { at: 100., viewport: 675., content: 1_675. };
        assert_eq!(list.turned(100., 48.), 148.);
        assert_eq!(list.turned(148., 48.), 196., "from where it was sent, not where it is");
        assert_eq!(list.turned(20., -48.), 0.);
        assert_eq!(list.turned(990., 48.), 1_000.);
    }

    #[test]
    fn a_list_that_fits_has_nothing_to_drag() {
        let list = Extent { at: 0., viewport: 675., content: 300. };
        assert!(!list.scrolls());
        assert_eq!(list.offset(671., 400.), 0.);
        // Before anything has been laid out.
        assert_eq!(Extent::default().offset(0., 10.), 0.);
    }
}
