//! Handlers for actions no view in front of the user takes: the app's own.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::{Action, App};

type Handler = Rc<dyn Fn(&dyn Action, &mut App)>;

thread_local! {
    static HANDLERS: RefCell<HashMap<TypeId, Handler>> = RefCell::new(HashMap::new());
}

/// Handles action `A` wherever it was sent from.
pub fn on_action<A: Action>(f: impl Fn(&A, &mut App) + 'static) {
    HANDLERS.with(|h| {
        h.borrow_mut().insert(
            TypeId::of::<A>(),
            Rc::new(move |action, app| {
                if let Some(action) = action.as_any().downcast_ref::<A>() {
                    f(action, app);
                }
            }),
        )
    });
}

pub(super) fn run(app: &mut App, action: &dyn Action) {
    let kind = Any::type_id(action.as_any());
    if let Some(handler) = HANDLERS.with(|h| h.borrow().get(&kind).cloned()) {
        handler(action, app);
    }
}
