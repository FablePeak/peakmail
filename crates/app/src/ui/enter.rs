//! How what floats over a window comes in and goes: a menu, a sheet, a toast.
//!
//! A view is drawn again whenever anything in it changes, so "it is in this
//! drawing" says nothing about whether it has just opened. What was on the
//! screen after the last drawing of the same part does, and that is what is
//! kept here. The motion plays once, when something opens, and drawing it
//! again while it is open leaves it where it is.
//!
//! NSH lands every motion at its end at once where the system is set to show
//! fewer animations.

use std::cell::RefCell;
use std::collections::HashMap;

use nsh_core::animation::{Easing, Keyframe, KeyframeTiming, MotionChannel, MotionSpec};
use nsh_core::element::{self, Motion};
use nsh_core::{LayoutAnimation, LayoutCurve, LayoutTransition};

use super::app::root_owner;
use super::window::WindowId;

/// What comes in, which decides how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Enter {
    /// The dimming behind a sheet: fades.
    Scrim,
    /// A menu or a list of suggestions: drops the last few points into place.
    Menu,
    /// A sheet in the middle of the window: rises and grows to its size.
    Sheet,
    /// A passing word at the bottom: rises.
    Toast,
}

/// Fast at first and slow to stop, as things that arrive are.
const ARRIVE: Easing = Easing::Bezier(0.16, 1., 0.3, 1.);

/// How long what closes takes to fade, in milliseconds. Shorter than any way
/// in: nobody waits to see a menu go.
const LEAVE_MS: f32 = 90.;

impl Enter {
    /// How long it takes, in milliseconds.
    fn duration(self) -> f32 {
        match self {
            Enter::Scrim => 140.,
            Enter::Menu => 160.,
            Enter::Sheet => 220.,
            Enter::Toast => 240.,
        }
    }

    fn spec(self) -> MotionSpec {
        let from_to = |from: f32, to: f32| [Keyframe::new(from), Keyframe::new(to)];
        let spec = MotionSpec::new(KeyframeTiming::new(self.duration()).easing(ARRIVE))
            .track(MotionChannel::Opacity, from_to(0., 1.));
        match self {
            Enter::Scrim => spec,
            Enter::Menu => spec.track(MotionChannel::TranslateY, from_to(-6., 0.)),
            Enter::Sheet => spec
                .track(MotionChannel::TranslateY, from_to(10., 0.))
                .track(MotionChannel::Scale, from_to(0.97, 1.)),
            Enter::Toast => spec.track(MotionChannel::TranslateY, from_to(14., 0.)),
        }
    }
}

/// The part of a window that is drawn as one: the window, and the pane's bit
/// or 0 for a window drawn whole.
pub(super) type Part = (u64, u32);

/// Whether something was on the screen, from one drawing to the next.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Presence {
    open: bool,
    drawn: bool,
}

impl Presence {
    /// It is in the drawing being made. `true` when it has just opened.
    fn draw(&mut self) -> bool {
        let opens = !self.open && !self.drawn;
        self.drawn = true;
        opens
    }

    /// The drawing is done. `true` when it was on the screen and is not now.
    fn settle(&mut self) -> bool {
        let closed = self.open && !self.drawn;
        self.open = self.drawn;
        self.drawn = false;
        closed
    }
}

type Shown = HashMap<(Part, &'static str, Enter), (Motion, Presence)>;

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::new(HashMap::new());
    /// Motions of windows that have closed, for the next ones: one lives as
    /// long as the app does.
    static SPARE: RefCell<Vec<Motion>> = const { RefCell::new(Vec::new()) };
}

/// The motion of `name`, which `part` is drawing now, started if it has only
/// just opened.
pub(super) fn motion(part: Part, name: &'static str, enter: Enter) -> Motion {
    let (motion, opens) = SHOWN.with(|shown| {
        let mut shown = shown.borrow_mut();
        let (motion, presence) = shown.entry((part, name, enter)).or_insert_with(|| {
            let spare = SPARE.with(|s| s.borrow_mut().pop());
            (spare.unwrap_or_else(|| root_owner().run(element::motion)), Presence::default())
        });
        (*motion, presence.draw())
    });
    if opens {
        root_owner().run(|| motion.entering(enter.spec()));
    }
    motion
}

/// `part` has been drawn: what is no longer in it has closed, and fades.
pub(super) fn drawn(part: Part) {
    let closed = SHOWN.with(|shown| {
        let mut closed = false;
        for ((of, ..), (_, presence)) in shown.borrow_mut().iter_mut() {
            if *of == part {
                closed |= presence.settle();
            }
        }
        closed
    });
    if closed {
        element::animate_layout(LayoutAnimation {
            delete: Some(LayoutTransition::new(LayoutCurve::EaseOut, LEAVE_MS)),
            ..LayoutAnimation::default()
        });
    }
}

pub(super) fn forget(id: WindowId) {
    SHOWN.with(|shown| {
        shown.borrow_mut().retain(|((window, _), ..), (motion, _)| {
            if *window == id.0 {
                SPARE.with(|s| s.borrow_mut().push(*motion));
            }
            *window != id.0
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_menu_comes_in_once_however_often_it_is_drawn() {
        let mut menu = Presence::default();
        assert!(menu.draw(), "it opens");
        assert!(!menu.settle());
        assert!(!menu.draw(), "drawn again while open");
        assert!(!menu.settle());
    }

    #[test]
    fn a_menu_that_closed_comes_in_again() {
        let mut menu = Presence::default();
        menu.draw();
        menu.settle();
        assert!(menu.settle(), "a drawing without it is it closing");
        assert!(!menu.settle(), "and it closes once");
        assert!(menu.draw());
    }

    #[test]
    fn every_way_in_ends_at_rest() {
        for enter in [Enter::Scrim, Enter::Menu, Enter::Sheet, Enter::Toast] {
            for (channel, frames) in enter.spec().tracks {
                let rest = if channel == MotionChannel::TranslateY { 0. } else { 1. };
                assert_eq!(frames.last().map(|f| f.value), Some(rest), "{enter:?} {channel:?}");
            }
            assert!(enter.duration() > LEAVE_MS, "{enter:?}");
        }
    }
}
