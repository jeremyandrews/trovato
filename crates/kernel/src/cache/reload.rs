//! Registries read whole from the database, where the newest reload wins.
//!
//! Text formats, lens configurations and the like are held in memory and
//! replaced whole: read every row, then put the new set in. Two reloads often
//! overlap (a save, a generation bump), and the one that read first may be
//! the last to put its set in, which would take out what was saved between
//! the two reads until something reloads again.

use std::sync::atomic::{AtomicU64, Ordering};

/// Orders one registry's reloads without making any wait for another: a
/// reload that finishes after one begun later publishes nothing.
pub(crate) struct ReloadOrder {
    /// The number of the reload begun last.
    begun: AtomicU64,
    /// The number of the reload that published last. Held only to publish,
    /// which swaps in a set already built.
    published: parking_lot::Mutex<u64>,
}

impl ReloadOrder {
    /// One per registry, beside what it orders.
    pub(crate) const fn new() -> Self {
        Self {
            begun: AtomicU64::new(0),
            published: parking_lot::const_mutex(0),
        }
    }

    /// Run `read`, then hand what it read to `publish`, unless a reload begun
    /// after this one has published already. Either way, once this returns
    /// `Ok` what is held was read after this call began.
    ///
    /// `read` builds the whole set, so that `publish` only swaps it in; what
    /// `publish` returns, the set it took out, is dropped once the next reload
    /// may publish.
    ///
    /// # Errors
    ///
    /// The error of `read`; nothing is published then.
    pub(crate) async fn run<T, R, E>(
        &self,
        read: impl Future<Output = Result<T, E>>,
        publish: impl FnOnce(T) -> R,
    ) -> Result<(), E> {
        let number = self.begun.fetch_add(1, Ordering::SeqCst) + 1;
        let fresh = read.await?;
        let mut published = self.published.lock();
        let old = (number > *published).then(|| {
            *published = number;
            publish(fresh)
        });
        drop(published);
        drop(old);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)] // tests
mod reload_order_tests {
    /// One reload reads, a row is saved, a second reload reads and publishes,
    /// and only then does the first finish: the saved row is still held.
    #[tokio::test]
    async fn a_reload_that_read_first_never_publishes_last() {
        let order = super::ReloadOrder::new();
        let stored = parking_lot::Mutex::new(vec!["old"]);
        let held = parking_lot::Mutex::new(Vec::new());
        let (has_read, go_on) = (tokio::sync::Notify::new(), tokio::sync::Notify::new());

        let older = order.run(
            async {
                let rows = stored.lock().clone();
                has_read.notify_one();
                go_on.notified().await;
                Ok::<_, &str>(rows)
            },
            |rows| *held.lock() = rows,
        );
        let newer = async {
            has_read.notified().await;
            stored.lock().push("new");
            let done = order
                .run(async { Ok::<_, &str>(stored.lock().clone()) }, |rows| {
                    *held.lock() = rows;
                })
                .await;
            go_on.notify_one();
            done
        };
        assert_eq!(tokio::join!(older, newer), (Ok(()), Ok(())));
        assert_eq!(*held.lock(), ["old", "new"]);
    }

    /// A reload whose read fails changes nothing, and does not stop an older
    /// one still reading from publishing.
    #[tokio::test]
    async fn a_reload_that_cannot_read_leaves_what_is_held() {
        let order = super::ReloadOrder::new();
        let held = parking_lot::Mutex::new(1);
        let older = order.run(
            async {
                let failed = order
                    .run(async { Err::<i32, _>("away") }, |n| *held.lock() = n)
                    .await;
                assert_eq!((failed, *held.lock()), (Err("away"), 1));
                Ok::<_, &str>(2)
            },
            |n| *held.lock() = n,
        );
        older.await.expect("the older reload");
        assert_eq!(*held.lock(), 2);
    }
}
