//! What a window tells whoever asked: that it came to the front.

use std::cell::RefCell;
use std::rc::Rc;

use super::{App, WindowId};

type Activated = Rc<dyn Fn(&mut App)>;

thread_local! {
    static ACTIVATED: RefCell<Vec<(WindowId, Activated)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` each time window `id` comes to the front.
pub fn on_window_activated(id: WindowId, f: impl Fn(&mut App) + 'static) {
    ACTIVATED.with(|a| a.borrow_mut().push((id, Rc::new(f))));
}

pub(super) fn window_activated(app: &mut App, id: WindowId) {
    let calls: Vec<Activated> = ACTIVATED.with(|a| {
        a.borrow().iter().filter(|(w, _)| *w == id).map(|(_, f)| f.clone()).collect()
    });
    for call in calls {
        call(app);
    }
}
