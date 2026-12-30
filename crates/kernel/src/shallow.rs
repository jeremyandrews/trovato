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
//! and that reach far themselves: each is a short function around its own
//! body, `<name>_boxed`. One call costs one allocation, so a loop over many items
//! calls the `_boxed` one and its batch is boxed once.
//!
//! A method of an `#[async_trait]` impl has it worst. Its lifetimes carry bounds,
//! so rustc keeps no answer from outside the method and walks all that `self`
//! holds again, for the item service that is every service there is. Where that
//! costs a second, the impl has the method in the form the macro would give it,
//! with no `async` block of its own: it hands on the [`Shallow`] of a plain
//! function.

use std::future::Future;
use std::pin::Pin;

/// A boxed future known to be `Send` from its type alone.
pub type Shallow<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Box `future`, so that its callers' futures are not checked through it.
pub fn shallow<'a, T>(future: impl Future<Output = T> + Send + 'a) -> Shallow<'a, T> {
    Box::pin(future)
}
