//! Trovato CMS load test, on Goose (<https://docs.rs/goose>).
//!
//! Three scenarios, selectable with Goose's own `--scenarios` flag (a comma
//! separated list, `--scenarios-list` prints the exact names):
//!
//! - `anonymous`: the front page, the newest item, a tag page and the feed,
//!   weighted toward item pages.
//! - `search`: one-word searches from a small fixed word list the generator
//!   uses.
//! - `editor`: signs in as the generated administrator, views
//!   `/admin/content`, opens an item's edit form and saves it with a changed
//!   title, all through the real forms pipeline (`_form_build_id`, the
//!   single-use `_token`). Each virtual user claims an item of its own when
//!   it starts, so no two users save the same row. A save counts as a
//!   success only when the response proves it saved: the redirect left the
//!   edit form and the page it landed on says the item with the new title
//!   "has been updated". A bare `200` is never enough, because a validation
//!   error answers one too (`trovato_loadtest::save_succeeded`).
//!
//! The binary needs the crate's `goose` feature (`--features goose`), which
//! no workspace build turns on: `benchmarks/load-test/Cargo.toml` says why.
//!
//! Every request carries a stable name for the metrics and both reports
//! (`--report-file report.md`, `.json`, `.html`): `front`, `item`, `tag`,
//! `feed`, `search`, `admin_content`, `edit_form`, `save`.
//!
//! ```sh
//! cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
//!   --host http://127.0.0.1:3000 \
//!   --scenarios anonymous --users 8 --run-time 2m --report-file /tmp/anon.md
//!
//! TROVATO_ADMIN_PASSWORD=bench-password-1 \
//!   cargo run --release -p trovato-loadtest --features goose --bin loadtest -- \
//!     --host http://127.0.0.1:3000 \
//!     --scenarios editor --users 8 --run-time 2m --report-file /tmp/editor.md
//! ```
//!
//! The `editor` scenario signs in as `TROVATO_ADMIN_USER` (default
//! `gen_admin`, the account `trovato generate` always writes) with
//! `TROVATO_ADMIN_PASSWORD` (no silent default beyond the one documented in
//! `docs/performance/MEASURING.md` for a site this repo generated itself).
//!
//! Start the server with its rate limits raised, the `login` and `forms`
//! buckets too for `editor` (`docs/performance/MEASURING.md` lists them):
//! otherwise the defaults answer `429` within seconds, and the run measures
//! the rate limiter instead of the pages and the saves.
//!
//! Goose's own latency numbers are time to first byte (its `client.execute()`
//! returns once the response headers arrive, before the body is read), not
//! full response time; `scripts/bench.sh`'s numbers, which time the whole
//! body, are not directly comparable to these. Goose follows redirects the
//! way a browser does, so `save` is the form post plus the item page it
//! redirects to, up to that page's headers.

use goose::goose::GooseResponse;
use goose::metrics::GooseRequestMetric;
use goose::prelude::*;
use rand::Rng;
use trovato_loadtest::{
    claim_first_unclaimed, edit_links, first_item_link, form_block, is_signed_in_page,
    save_succeeded, scrape_form_fields, set_field,
};

/// A tag slug every generated site has (`trovato generate` writes
/// `topic-1`..`topic-6`, `crates/kernel/src/generate.rs`).
const TAG_PATH: &str = "/blog/tag/topic-1";

/// A few of `crates/kernel/src/generate.rs`'s `WORDS`: every generated title
/// has three words from that list, so a search for one matches roughly a
/// twentieth of the site. Kept short and copied rather than imported, since
/// depending on the kernel crate for five words is not worth the coupling.
const SEARCH_WORDS: &[&str] = &["river", "stone", "lantern", "harbor", "meadow"];

/// The administrator account every generated site has.
const DEFAULT_ADMIN_USER: &str = "gen_admin";

fn admin_user() -> String {
    std::env::var("TROVATO_ADMIN_USER").unwrap_or_else(|_| DEFAULT_ADMIN_USER.to_string())
}

/// The administrator's password, from `TROVATO_ADMIN_PASSWORD`, or the end
/// of the run: an editor run signs in and changes items, so it never guesses
/// a password for whatever host it was pointed at.
fn admin_password() -> String {
    std::env::var("TROVATO_ADMIN_PASSWORD").unwrap_or_else(|_| {
        eprintln!(
            "the editor scenario needs TROVATO_ADMIN_PASSWORD, the --admin-password \
             the site was generated with"
        );
        std::process::exit(2);
    })
}

/// Per-user state the `anonymous` scenario resolves once, in `on_start`: an
/// item link read off the front page, so every `item` request after hits a
/// real page without scraping it again.
#[derive(Clone, Default)]
struct AnonymousState {
    item_path: String,
}

#[tokio::main]
async fn main() -> Result<(), GooseError> {
    GooseAttack::initialize()?
        // A load test here runs unattended and needs no telnet controller
        // (the WebSocket one is already off by default), and two runs on one
        // machine would otherwise collide on its fixed port.
        .set_default(GooseDefault::NoTelnet, true)?
        .register_scenario(
            scenario!("anonymous")
                .register_transaction(transaction!(resolve_item_link).set_on_start())
                .register_transaction(transaction!(front_page).set_weight(1)?)
                .register_transaction(transaction!(item_page).set_weight(3)?)
                .register_transaction(transaction!(tag_page).set_weight(1)?)
                .register_transaction(transaction!(feed_page).set_weight(1)?),
        )
        .register_scenario(scenario!("search").register_transaction(transaction!(search_page)))
        .register_scenario(
            scenario!("editor")
                .register_transaction(transaction!(sign_in_and_claim).set_on_start())
                .register_transaction(transaction!(browse_and_save))
                .register_transaction(transaction!(release_claim).set_on_stop()),
        )
        .execute()
        .await?;

    Ok(())
}

/// The whole body of `goose`'s response, with its request metric. Goose
/// records a request as answered once its headers arrive, so a body that
/// fails partway (a dropped connection, a truncated page) is marked failed
/// here; a transport failure Goose has already counted gives an empty body.
async fn read_body(
    user: &mut GooseUser,
    goose: GooseResponse,
) -> Result<(String, GooseRequestMetric), Box<TransactionError>> {
    let mut request = goose.request;
    match goose.response {
        Ok(response) => match response.text().await {
            Ok(body) => Ok((body, request)),
            Err(_) => {
                user.set_failure(
                    "the response body could not be read",
                    &mut request,
                    None,
                    None,
                )?;
                Ok((String::new(), request))
            }
        },
        Err(_) => Ok((String::new(), request)),
    }
}

/// [`read_body`] for a page whose content the scenario does not need.
async fn drain(user: &mut GooseUser, goose: GooseResponse) -> TransactionResult {
    read_body(user, goose).await.map(|_| ())
}

async fn resolve_item_link(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/", "front").await?;
    let (body, _) = read_body(user, goose).await?;
    let Some(item_path) = first_item_link(&body) else {
        eprintln!(
            "the front page linked to no /item/ page; generate a site with at least one post first"
        );
        std::process::exit(1);
    };
    user.set_session_data(AnonymousState { item_path });
    Ok(())
}

async fn front_page(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/", "front").await?;
    drain(user, goose).await
}

async fn item_page(user: &mut GooseUser) -> TransactionResult {
    let path = user
        .get_session_data::<AnonymousState>()
        .map(|s| s.item_path.clone())
        .unwrap_or_default();
    let goose = user.get_named(&path, "item").await?;
    drain(user, goose).await
}

async fn tag_page(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named(TAG_PATH, "tag").await?;
    drain(user, goose).await
}

async fn feed_page(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/blog/feed.xml", "feed").await?;
    drain(user, goose).await
}

async fn search_page(user: &mut GooseUser) -> TransactionResult {
    let word = SEARCH_WORDS[rand::thread_rng().gen_range(0..SEARCH_WORDS.len())];
    let goose = user
        .get_named(&format!("/search?q={word}"), "search")
        .await?;
    drain(user, goose).await
}

/// Read the form posting to `path` off `html`, or end the run: at start up,
/// a page without its form means the site is not the one this tool was
/// written for.
fn fields_of_form(html: &str, path: &str) -> Vec<(String, String)> {
    let Some(block) = form_block(html, path) else {
        eprintln!("no form posting to {path} on its page; is this a generated Trovato site?");
        std::process::exit(1);
    };
    scrape_form_fields(block)
}

async fn sign_in(user: &mut GooseUser) -> TransactionResult {
    // Before any request: without a password there is nothing to try.
    let password = admin_password();
    let form_path = "/user/login";
    let goose = user.get_named(form_path, "login_form").await?;
    let (html, _) = read_body(user, goose).await?;
    let mut fields = fields_of_form(&html, form_path);
    set_field(&mut fields, "username", admin_user());
    set_field(&mut fields, "password", password);

    let request_builder = user
        .get_request_builder(&GooseMethod::Post, form_path)?
        .form(&fields);
    let goose_request = GooseRequest::builder()
        .method(GooseMethod::Post)
        .path(form_path)
        .name("login")
        .set_request_builder(request_builder)
        .build();
    let goose = user.request(goose_request).await?;
    let (body, _) = read_body(user, goose).await?;
    if !is_signed_in_page(&body) {
        eprintln!(
            "signing in as {:?} did not reach a signed in page; is TROVATO_ADMIN_PASSWORD right \
             for this site?",
            admin_user()
        );
        std::process::exit(1);
    }
    Ok(())
}

/// Every edit path a virtual user has claimed, across all of them.
static CLAIMED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Per-user state of the `editor` scenario: the one item this virtual user
/// edits, claimed once in `on_start` so no two users ever save the same row.
/// Two editors on one item would race each other: one opens the form, the
/// other saves, and the first save then works against a changed item, so the
/// scenario would measure its own collisions instead of the save path.
#[derive(Clone)]
struct EditorState {
    edit_path: String,
}

/// Sign in, then claim an item of this user's own off the content list.
async fn sign_in_and_claim(user: &mut GooseUser) -> TransactionResult {
    sign_in(user).await?;
    let goose = user.get_named("/admin/content", "admin_content").await?;
    let (list_html, _) = read_body(user, goose).await?;
    let links = edit_links(&list_html);
    let claimed = {
        let mut claimed = CLAIMED.lock().unwrap_or_else(|p| p.into_inner());
        claim_first_unclaimed(&mut claimed, &links)
    };
    let Some(edit_path) = claimed else {
        eprintln!(
            "the first page of /admin/content listed {} editable items, fewer than \
             the editor users; run at most that many",
            links.len()
        );
        std::process::exit(1);
    };
    user.set_session_data(EditorState { edit_path });
    Ok(())
}

/// Give this user's item back when it stops, so a test plan that ramps
/// users down and up again does not run out of unclaimed items.
async fn release_claim(user: &mut GooseUser) -> TransactionResult {
    if let Some(state) = user.get_session_data::<EditorState>() {
        let mut claimed = CLAIMED.lock().unwrap_or_else(|p| p.into_inner());
        claimed.retain(|path| *path != state.edit_path);
    }
    Ok(())
}

async fn browse_and_save(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/admin/content", "admin_content").await?;
    drain(user, goose).await?;
    let edit_path = user
        .get_session_data::<EditorState>()
        .map(|s| s.edit_path.clone())
        .unwrap_or_default();

    let goose = user.get_named(&edit_path, "edit_form").await?;
    let (form_html, mut form_request) = read_body(user, goose).await?;
    // One bad answer (an error page, a lost session) fails this iteration
    // and is counted; the run, its other users and its report go on.
    let Some(block) = form_block(&form_html, &edit_path) else {
        return user.set_failure(
            "the edit form was not on its page",
            &mut form_request,
            None,
            Some(&form_html),
        );
    };
    let mut fields = scrape_form_fields(block);

    let title = format!(
        "TP6 load test save {}-{}",
        user.weighted_users_index,
        rand::random::<u32>()
    );
    set_field(&mut fields, "title", title.clone());

    let request_builder = user
        .get_request_builder(&GooseMethod::Post, &edit_path)?
        .form(&fields);
    let goose_request = GooseRequest::builder()
        .method(GooseMethod::Post)
        .path(edit_path.as_str())
        .name("save")
        .set_request_builder(request_builder)
        .build();
    let mut goose = user.request(goose_request).await?;

    // A save counts only when the response proves it (`save_succeeded`):
    // a validation error answers 200 with the posted title echoed back, so
    // neither the status nor the title alone is proof.
    match goose.response {
        Ok(response) => {
            let status = response.status().as_u16();
            let final_path = response.url().path().to_string();
            let body = response.text().await.unwrap_or_default();
            if save_succeeded(status, &final_path, &edit_path, &body, &title) {
                user.set_success(&mut goose.request)?;
            } else {
                // No title in the text: Goose counts failures by their text,
                // and one entry per random title would grow without end.
                return user.set_failure(
                    &format!(
                        "save answered {status} at {final_path} \
                         without saying the item was updated"
                    ),
                    &mut goose.request,
                    None,
                    Some(&body),
                );
            }
        }
        Err(_) => {
            // A transport failure: goose has already counted it as a failure.
        }
    }
    Ok(())
}

// A test's setup (a local port, a fixed URL) failing is a broken test
// machine, which `expect` reports by name.
#[allow(clippy::expect_used)]
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A one-thread HTTP server: `/tag` claims a 1000 byte body and sends 5
    /// bytes before closing, every other path answers `500` with no form.
    fn spawn_test_server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a test port");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let response: &[u8] = if request.starts_with("GET /tag ") {
                    b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\nshort"
                } else {
                    b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\noops"
                };
                let _ = stream.write_all(response);
            }
        });
        format!("http://{addr}/")
    }

    fn single_user(base: &str) -> GooseUser {
        let url = reqwest::Url::parse(base).expect("test URL");
        GooseUser::single(url, &goose::config::GooseConfiguration::default())
            .expect("a single Goose user")
    }

    /// A page whose body breaks off is a failed request, not a success
    /// timed at its headers.
    #[tokio::test]
    async fn a_truncated_body_fails_its_request() {
        let mut user = single_user(&spawn_test_server());
        let goose = user.get_named("/tag", "tag").await;
        assert!(goose.is_ok(), "the headers arrive");
        let drained = match goose {
            Ok(goose) => drain(&mut user, goose).await,
            Err(e) => Err(e),
        };
        assert!(drained.is_err(), "a truncated body must fail the request");
    }

    /// An edit form that does not come back (here a 500) fails that
    /// iteration as a counted failure; it does not end the process, which
    /// would take every other user and the report with it.
    #[tokio::test]
    async fn a_missing_edit_form_fails_the_iteration_not_the_run() {
        let mut user = single_user(&spawn_test_server());
        user.set_session_data(EditorState {
            edit_path: "/admin/content/1/edit".to_string(),
        });
        assert!(browse_and_save(&mut user).await.is_err());
    }
}
