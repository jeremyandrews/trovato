//! Boxed futures, where the call tree below them is deep and many callers
//! share it.
//!
//! This is about what the kernel costs to compile, not about how it runs. The
//! future of an `async fn` contains the futures it awaits, and theirs, down to
//! the database driver. Every place that needs it to be `Send` (each route,
//! each spawned task, each boxed trait method) makes rustc walk that whole tree
//! again, on one core. With about 550 routes that walk was more than half of
//! the time the kernel library took before anything built on it could start,
//! and it grew with the number of routes times the depth of the tree
//! (docs/testing-ci.md, "What the kernel library costs to compile").
//!
//! A `dyn Future + Send` states the answer in its type, so the walk ends there.
//! The functions that go through [`shallow`] are the ones that many routes reach
//! and that reach far themselves: each is a short `async fn` that awaits its
//! own body, `<name>_boxed`. One call costs one allocation.

use std::future::Future;
use std::pin::Pin;

/// A boxed future known to be `Send` from its type alone.
pub type Shallow<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Box `future`, so that its callers' futures are not checked through it.
pub fn shallow<'a, T>(future: impl Future<Output = T> + Send + 'a) -> Shallow<'a, T> {
    Box::pin(future)
}
