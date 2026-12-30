//! Compiled patterns kept in the process, keyed by the text they were written
//! as (BG15 part 15).
//!
//! What a pattern compiles to depends on its text alone, so a [`PatternStore`]
//! is never cleared by a write, and two sites with the same pattern share one.
//! It remembers a refusal as it does a success: a stored pattern that does not
//! compile is not tried again on every use.
//!
//! A store is bounded by weight, in whatever unit its owner counts. When it is
//! full, entries leave one at a time, picked at random: a set a little larger
//! than the bound keeps most of its hits, where dropping the oldest would
//! compile all of it again on every pass. Each use has a store and a bound of
//! its own: the path patterns of tiles ([`crate::models::tile_conditions`]) and
//! the patterns of fields ([`crate::content::constraints`]).

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use rand::Rng;

/// What a pattern compiled to, or why it did not.
pub type Outcome<T, E> = Result<Arc<T>, E>;

/// A bounded store of compiled patterns. See the [module docs](self).
pub struct PatternStore<T, E> {
    bound: usize,
    weigh: fn(&str) -> usize,
    kept: RwLock<Kept<T, E>>,
}

struct Kept<T, E> {
    /// Each kept text's place in `entries`.
    places: HashMap<Arc<str>, usize>,
    entries: Vec<Entry<T, E>>,
    weight: usize,
}

struct Entry<T, E> {
    text: Arc<str>,
    weight: usize,
    outcome: Outcome<T, E>,
}

impl<T, E: Clone> PatternStore<T, E> {
    /// A store whose entries together weigh at most `bound`, each as `weigh`
    /// says of its text.
    pub fn new(bound: usize, weigh: fn(&str) -> usize) -> Self {
        Self {
            bound,
            weigh,
            kept: RwLock::new(Kept {
                places: HashMap::new(),
                entries: Vec::new(),
                weight: 0,
            }),
        }
    }

    /// What `text` compiled to, when it is kept.
    pub fn get(&self, text: &str) -> Option<Outcome<T, E>> {
        let kept = self.kept.read();
        let place = *kept.places.get(text)?;
        Some(kept.entries[place].outcome.clone())
    }

    /// What `text` compiles to: as it is kept, or as `compile` says, which is
    /// then kept.
    pub fn get_or_compile(
        &self,
        text: &str,
        compile: impl FnOnce(&str) -> Result<T, E>,
    ) -> Outcome<T, E> {
        // Compiled outside the lock: two that miss at once may both compile,
        // and the first one kept stays.
        self.get(text)
            .unwrap_or_else(|| self.keep(text, compile(text).map(Arc::new)))
    }

    /// Keep what `text` compiled to, and give back what is kept: the outcome
    /// that was there first, if any.
    pub fn keep(&self, text: &str, outcome: Outcome<T, E>) -> Outcome<T, E> {
        let weight = (self.weigh)(text);
        let mut kept = self.kept.write();
        if let Some(place) = kept.places.get(text) {
            return kept.entries[*place].outcome.clone();
        }
        if weight > self.bound {
            return outcome;
        }
        while kept.weight + weight > self.bound {
            let place = rand::thread_rng().gen_range(0..kept.entries.len());
            kept.remove(place);
        }
        let text: Arc<str> = text.into();
        let place = kept.entries.len();
        kept.places.insert(Arc::clone(&text), place);
        kept.weight += weight;
        kept.entries.push(Entry {
            text,
            weight,
            outcome: outcome.clone(),
        });
        outcome
    }

    /// How many patterns are kept.
    pub fn len(&self) -> usize {
        self.kept.read().entries.len()
    }

    /// Whether none is.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the kept ones weigh together, never more than the bound.
    pub fn weight(&self) -> usize {
        self.kept.read().weight
    }
}

impl<T, E> Kept<T, E> {
    fn remove(&mut self, place: usize) {
        let gone = self.entries.swap_remove(place);
        self.places.remove(&gone.text);
        self.weight -= gone.weight;
        if let Some(moved) = self.entries.get(place) {
            self.places.insert(Arc::clone(&moved.text), place);
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap freely.
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::Cell;

    type Store = PatternStore<String, &'static str>;

    #[test]
    fn a_text_is_compiled_once_whatever_it_compiles_to() {
        let store = Store::new(10, |_| 1);
        let compiled = Cell::new(0);
        let ask = |text: &str, outcome: Result<&str, &'static str>| {
            store.get_or_compile(text, |_| {
                compiled.set(compiled.get() + 1);
                outcome.map(str::to_string)
            })
        };
        let first = ask("a", Ok("A")).unwrap();
        assert!(Arc::ptr_eq(&first, &ask("a", Ok("other")).unwrap()));
        assert_eq!(ask("(", Err("not closed")), Err("not closed"));
        assert_eq!(ask("(", Ok("other")), Err("not closed"));
        assert_eq!(compiled.get(), 2);
    }

    #[test]
    fn one_entry_past_the_bound_takes_the_place_of_one() {
        let store = Store::new(100, |_| 1);
        for n in 0..100 {
            let _ = store.keep(&n.to_string(), Ok(Arc::new(n.to_string())));
        }
        assert_eq!(store.len(), 100);
        let _ = store.keep("one more", Err("refused"));
        assert_eq!((store.len(), store.weight()), (100, 100));
        assert_eq!(store.get("one more"), Some(Err("refused")));
        let left: Vec<String> = (0..100)
            .map(|n| n.to_string())
            .filter(|n| store.get(n).is_some())
            .collect();
        assert_eq!(left.len(), 99);
        // Each is still found as itself, wherever it was moved to.
        for n in left {
            assert_eq!(*store.get(&n).unwrap().unwrap(), n);
        }
    }

    #[test]
    fn the_weight_never_passes_the_bound() {
        let store = Store::new(50, str::len);
        for n in 1..200 {
            let _ = store.keep(&"x".repeat(n), Ok(Arc::new(String::new())));
            assert!(store.weight() <= 50, "{n}");
        }
        // What is larger than the whole store is answered and not kept.
        let long = "y".repeat(51);
        assert!(store.keep(&long, Ok(Arc::default())).is_ok());
        assert!(store.get(&long).is_none() && !store.is_empty());
    }
}
