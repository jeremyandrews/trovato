//! Write a synthetic `trovato import` file (B451), for
//! `scripts/import-memory.sh` and for measuring an import by hand:
//!
//! ```sh
//! cargo run -p trovato-kernel --example import_fixture -- 50000 1 big.ndjson
//! ```
//!
//! Arguments: about how many records, the seed, and the file to write. The
//! generator is `trovato_kernel_test_common::import_fixture`.

use anyhow::{Context, Result};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: import_fixture <records> <seed> <file>";
    let records: usize = args.next().context(usage)?.parse().context(usage)?;
    let seed: u64 = args.next().context(usage)?.parse().context(usage)?;
    let path = args.next().context(usage)?;
    let file = std::fs::File::create(&path).with_context(|| format!("cannot create {path}"))?;
    let written = trovato_kernel_test_common::import_fixture::write(
        records,
        seed,
        std::io::BufWriter::new(file),
    )?;
    println!(
        "{path}: {} records, {} items",
        written.records,
        written.items.len()
    );
    Ok(())
}
