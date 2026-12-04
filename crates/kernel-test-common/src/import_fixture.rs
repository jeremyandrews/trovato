//! A synthetic `trovato import` file, for measuring what an import costs as
//! the file grows (B451).
//!
//! The mix follows a real migrated site (KernelTrap: about 3,900 items and
//! 18,000 comments, with aliases and redirects): per item one past revision,
//! about five comments, threaded, one alias and, for every other item, a
//! redirect. A handful of users come first, since every item and comment
//! names an author. Everything is derived from the seed, so the same seed and
//! size give the same bytes, and two seeds give disjoint ids.
//!
//! The ids are recorded in [`Written`], so a test that imports the file can
//! remove exactly what it wrote.

use std::io::{self, Write};

use serde_json::json;
use uuid::Uuid;

/// Authors in every file, ahead of the content that names them.
const USERS: usize = 25;

/// Records per item: the item, one revision, five comments, an alias and,
/// for half the items, a redirect.
const RECORDS_PER_ITEM: f64 = 8.5;

/// What [`write`] wrote: the record count and the ids, for cleanup.
#[derive(Debug, Default, Clone)]
pub struct Written {
    /// Lines written, every one a record.
    pub records: usize,
    /// The users' ids.
    pub users: Vec<Uuid>,
    /// The users' names, for a cleanup that finds them by name.
    pub user_names: Vec<String>,
    /// The items' ids (revisions and comments go with them).
    pub items: Vec<Uuid>,
    /// The aliases' ids.
    pub aliases: Vec<Uuid>,
    /// The redirects' ids.
    pub redirects: Vec<Uuid>,
}

/// A small deterministic generator (SplitMix64): no dependency, and the same
/// sequence on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn uuid(&mut self) -> Uuid {
        let bytes = (u128::from(self.next()) << 64 | u128::from(self.next())).to_be_bytes();
        uuid::Builder::from_random_bytes(bytes).into_uuid()
    }

    /// `words` words of filler prose.
    fn prose(&mut self, words: usize) -> String {
        const WORDS: &[&str] = &[
            "kernel",
            "patch",
            "scheduler",
            "memory",
            "driver",
            "release",
            "thread",
            "lock",
            "page",
            "cache",
            "interrupt",
            "subsystem",
            "filesystem",
            "network",
            "latency",
            "merge",
            "tree",
            "branch",
            "review",
            "maintainer",
            "regression",
            "benchmark",
            "allocator",
            "the",
            "a",
            "of",
            "and",
            "to",
            "in",
            "is",
            "that",
            "with",
            "for",
            "on",
            "this",
        ];
        let mut text = String::with_capacity(words * 8);
        for i in 0..words {
            if i > 0 {
                text.push(' ');
            }
            text.push_str(WORDS[self.below(WORDS.len() as u64) as usize]);
        }
        text
    }
}

/// Write about `records` records (never fewer) to `out`, derived from
/// `seed`, and say what was written. The file imports into any installed
/// site with the `page` content type and the `trovato_redirects` plugin.
pub fn write(records: usize, seed: u64, mut out: impl Write) -> io::Result<Written> {
    let mut rng = Rng(seed);
    let mut written = Written::default();
    let line = |out: &mut dyn Write, value: serde_json::Value| -> io::Result<()> {
        serde_json::to_writer(&mut *out, &value)?;
        out.write_all(b"\n")
    };
    // 2008-01-01 (UTC), and a day.
    let start: i64 = 1_199_145_600;
    let day: i64 = 86_400;

    for n in 0..USERS {
        let id = rng.uuid();
        let name = format!("b451_{seed:x}_{n}");
        line(
            &mut out,
            json!({
                "type": "user", "id": id, "name": name,
                "mail": format!("{name}@example.com"), "created": start,
            }),
        )?;
        written.users.push(id);
        written.user_names.push(name);
    }
    written.records = USERS;

    let items = ((records.saturating_sub(USERS)) as f64 / RECORDS_PER_ITEM).ceil() as usize;
    for n in 0..items {
        let id = rng.uuid();
        let author = written.users[rng.below(USERS as u64) as usize];
        let created = start + n as i64 * day / 4;
        let changed = created + day;
        let title = format!("Item {n}: {}", rng.prose(6));
        let past = format!("<p>{}</p>", rng.prose(250));
        let body = format!("<p>{}</p><p>{}</p>", rng.prose(200), rng.prose(150));
        line(
            &mut out,
            json!({
                "type": "item", "id": id, "item_type": "page", "title": title,
                "author_id": author, "created": created, "changed": changed,
                "revision_id": rng.uuid(), "log": "Imported",
                "fields": {"body": {"value": body, "format": "filtered_html"}},
            }),
        )?;
        line(
            &mut out,
            json!({
                "type": "revision", "id": rng.uuid(), "item_id": id, "author_id": author,
                "title": title, "created": created, "log": "First draft",
                "fields": {"body": {"value": past, "format": "filtered_html"}},
            }),
        )?;
        written.records += 2;

        // Five comments: two at the top, and replies under earlier ones.
        let mut thread: Vec<Uuid> = Vec::new();
        for c in 0..5 {
            let comment = rng.uuid();
            let parent = if c < 2 {
                None
            } else {
                Some(thread[rng.below(thread.len() as u64) as usize])
            };
            let when = changed + (c as i64 + 1) * 3_600;
            line(
                &mut out,
                json!({
                    "type": "comment", "id": comment, "item_id": id, "parent_id": parent,
                    "author_id": written.users[rng.below(USERS as u64) as usize],
                    "subject": rng.prose(5),
                    "body": format!("<p>{}</p>", rng.prose(80)),
                    "created": when, "changed": when,
                }),
            )?;
            thread.push(comment);
        }
        written.records += 5;

        let alias = rng.uuid();
        line(
            &mut out,
            json!({
                "type": "alias", "id": alias, "source": format!("/item/{id}"),
                "alias": format!("/b451-{seed:x}/story/{n}"),
                "created": created, "changed": created,
            }),
        )?;
        written.aliases.push(alias);
        written.records += 1;

        if n % 2 == 0 {
            let redirect = rng.uuid();
            line(
                &mut out,
                json!({
                    "type": "redirect", "id": redirect,
                    "source": format!("/b451-{seed:x}/old/{n}"),
                    "destination": format!("/b451-{seed:x}/story/{n}"),
                    "created": created,
                }),
            )?;
            written.redirects.push(redirect);
            written.records += 1;
        }
        written.items.push(id);
    }
    out.flush()?;
    Ok(written)
}
