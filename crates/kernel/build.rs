//! Rebuild the kernel when a file is added to `migrations/`.
//!
//! `sqlx::migrate!` in `src/db.rs` embeds the migrations at compile time, and
//! cargo only knew to recompile when an embedded file changed, so a migration
//! added by `scripts/new-migration.sh` was missing from the binary and the
//! tests until some Rust file changed too. This is the build script sqlx's
//! documentation gives for that.

fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
