//! `get` and `post` as in [`axum::routing`], for every handler type at once.
//!
//! axum makes a handler a service through several generic layers, and compiles
//! all of them again for each handler's own type. These two erase the type
//! first, so the layers are compiled once: with about 550 routes that is time
//! the whole build waits for (docs/testing-ci.md, "What the kernel library
//! costs to compile"). They serve requests as axum's do, through one more
//! pointer and one small allocation. A method chained on the result (`get(a).post(b)`) is axum's own, and
//! works as always.

use std::sync::Arc;

use axum::extract::Request;
use axum::handler::Handler;
use axum::response::Response;
use axum::routing::MethodRouter;

use crate::shallow::{Shallow, shallow};

/// What an erased handler answers with.
type Answer = Shallow<'static, Response>;

/// A handler whose type no longer names the function behind it.
struct Erased<S>(Arc<dyn Fn(Request, S) -> Answer + Send + Sync>);

impl<S> Clone for Erased<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Marks [`Erased`]'s implementation apart from axum's, which are for functions.
pub struct ByErasure;

impl<S: Send + Sync + 'static> Handler<ByErasure, S> for Erased<S> {
    type Future = Answer;

    fn call(self, request: Request, state: S) -> Answer {
        (self.0)(request, state)
    }
}

fn erase<H, T, S>(handler: H) -> Erased<S>
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    // Boxed whatever it is, for a handler with a future type of its own. That of
    // a function is a box already, so this one holds a pointer.
    Erased(Arc::new(move |request, state| {
        shallow(handler.clone().call(request, state))
    }))
}

/// [`axum::routing::get`].
pub fn get<H, T, S>(handler: H) -> MethodRouter<S>
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    axum::routing::get(erase(handler))
}

/// [`axum::routing::post`].
pub fn post<H, T, S>(handler: H) -> MethodRouter<S>
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    axum::routing::post(erase(handler))
}

/// What [`get`] and [`post`] do to their handler, for one that is chained:
/// `get(list).post(save.erased())`. The chained methods are axum's own, and
/// compile their layers for each handler's type unless it is erased first.
pub trait Erase<T, S>: Handler<T, S> {
    /// This handler with its type erased.
    fn erased(self) -> impl Handler<ByErasure, S>;
}

impl<H, T, S> Erase<T, S> for H
where
    H: Handler<T, S>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    fn erased(self) -> impl Handler<ByErasure, S> {
        erase(self)
    }
}
