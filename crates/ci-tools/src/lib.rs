//! Repository checks that CI and the local gate run, written in Rust: new
//! checks and tools go here rather than into a script, so the compiler checks
//! their types before they run.
//!
//! Each check is a binary of this crate, built once per job by
//! `scripts/ci-tools-bin.sh` and then called directly (`CI_CHECK_<NAME>`
//! names its path), never through `cargo run`, which builds on every call:
//!
//! * `ci-check-image-registries`: no container image from Docker Hub where a
//!   mirror exists ([`image_registries`]).
//! * `ci-check-no-new-python`: no tracked Python file outside the allowlist
//!   ([`no_new_python`]).
//! * `flake-gate`: the tests a change adds or changes run 20 times in two
//!   shuffled lanes before it merges, at least once when the pull
//!   request's time budget allows no more ([`flake_gate`]).
//! * `flake-gate-issues`: the daily flake gate run on `main` opens or
//!   comments on a `flake` issue for each test it finds failing
//!   ([`flake_gate::issues`]).
//! * `ci-time-issues`: opens or comments on a `ci-time` issue for each test,
//!   target or suite whose median time on `main` is over its limit
//!   ([`time_issues`]).
//! * `flake-lint`: no test skips where CI would report it green
//!   ([`flake_lint`]).
//! * `ci-check-cache-env`: the Flake gate's rust-cache step computes the key
//!   Build tests saves, and every workflow pins one toolchain ([`cache_env`]).
//! * `ci-check-pending-list`: the tools coverage pending list never gains a
//!   line ([`pending_list`]).
//! * `ci-check-site-manifests`: `ci.yml` skips `deploy/aws/sites/` alone, and
//!   `site-manifests.yml` covers it ([`site_manifests`]).
//! * `ci-check-self-hosted-actor`: every `runs-on` route to the self hosted
//!   runner requires `github.actor == 'jeremyandrews'` ([`self_hosted_actor`]).
//! * `ci-check-shared-files`: warns when a pull request changes a bot owned
//!   file by hand, and names the command beside a changed generated file
//!   ([`shared_files`]); it never fails.
//!
//! And one that decides rather than checks: `ci-changed-jobs`, what a pull
//! request needs of the Coverage job, the theme checks, the Test shards'
//! second pass and the release image ([`changed_jobs`]).
//!
//! And one that is only a unit test, on the repository's own files:
//! `database_role`, that no CI job or Compose file connects as a superuser.
//!
//! Nothing here ships: the crate is not a default member, and no release
//! build or image builds it.

pub mod cache_env;
pub mod changed_jobs;
pub mod database_role;
pub mod flake_gate;
pub mod flake_lint;
pub mod image_registries;
pub mod no_new_python;
pub mod paths;
pub mod pending_list;
pub mod pystr;
pub mod self_hosted_actor;
pub mod shared_files;
pub mod site_manifests;
pub mod time_issues;

/// A GitHub Actions warning annotation for `message`, escaped as [`error_line`]
/// escapes it.
pub fn warning_line(message: &str) -> String {
    format!("::warning::{}", escape(message))
}

fn escape(message: &str) -> String {
    message
        .replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

/// A GitHub Actions error annotation for `message`, escaped as the runner
/// reads workflow command data (`%`, carriage return and newline), so a file
/// name holding a newline cannot start a workflow command of its own.
pub fn error_line(message: &str) -> String {
    format!("::error::{}", escape(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_annotation_cannot_start_another_command() {
        assert_eq!(
            error_line("a\n::warning::b.py: 100% new\r"),
            "::error::a%0A::warning::b.py: 100%25 new%0D"
        );
        assert_eq!(error_line("reg.yml:1: x"), "::error::reg.yml:1: x");
    }
}
