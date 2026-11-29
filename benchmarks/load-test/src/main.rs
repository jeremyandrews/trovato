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
//!   single-use `_token`). A save counts as a success only when the response
//!   proves the title changed (the redirect lands on `/admin/content` and
//!   that page shows the new title); a bare `200` is never enough, because a
//!   stale form answers one too (see `save` below).
//!
//! Every request carries a stable name for the metrics and both reports
//! (`--report-file report.md`, `.json`, `.html`): `front`, `item`, `tag`,
//! `feed`, `search`, `admin_content`, `edit_form`, `save`.
//!
//! ```sh
//! cargo run --release -p trovato-loadtest -- --host http://127.0.0.1:3000 \
//!   --scenarios anonymous --users 8 --run-time 2m --report-file /tmp/anon.md
//!
//! TROVATO_ADMIN_PASSWORD=bench-password-1 \
//!   cargo run --release -p trovato-loadtest -- --host http://127.0.0.1:3000 \
//!   --scenarios editor --users 8 --run-time 2m --report-file /tmp/editor.md
//! ```
//!
//! The `editor` scenario signs in as `TROVATO_ADMIN_USER` (default
//! `gen_admin`, the account `trovato generate` always writes) with
//! `TROVATO_ADMIN_PASSWORD` (no silent default beyond the one documented in
//! `docs/performance/MEASURING.md` for a site this repo generated itself).

use goose::goose::GooseResponse;
use goose::prelude::*;
use rand::Rng;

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

/// This repo's own documented default for a site it generated itself
/// (`docs/performance/MEASURING.md`); never assumed for any other site.
const DEFAULT_ADMIN_PASSWORD: &str = "bench-password-1";

fn admin_user() -> String {
    std::env::var("TROVATO_ADMIN_USER").unwrap_or_else(|_| DEFAULT_ADMIN_USER.to_string())
}

fn admin_password() -> String {
    std::env::var("TROVATO_ADMIN_PASSWORD").unwrap_or_else(|_| {
        eprintln!(
            "TROVATO_ADMIN_PASSWORD not set; using {DEFAULT_ADMIN_PASSWORD:?}, \
             this repo's documented default for a site it generated itself \
             (docs/performance/MEASURING.md). Set it for any other site."
        );
        DEFAULT_ADMIN_PASSWORD.to_string()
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
                .register_transaction(transaction!(sign_in).set_on_start())
                .register_transaction(transaction!(browse_and_save)),
        )
        .execute()
        .await?;

    Ok(())
}

/// The response body of a successful `GooseResponse`, discarding a transport
/// failure's body (there is none to read); goose has already recorded the
/// request's timing and, absent an override, its success or failure by
/// status code before this ever runs.
async fn body_of(goose: GooseResponse) -> String {
    match goose.response {
        Ok(response) => response.text().await.unwrap_or_default(),
        Err(_) => String::new(),
    }
}

/// Every `href="..."` value in `html`, decoded (Tera's default autoescape
/// entity-encodes `/` as `&#x2F;` in an attribute it did not mark `safe`, so
/// a plain link's `href` needs the same unescape a form field's value does).
fn hrefs(html: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("href=\"") {
        let value_start = start + "href=\"".len();
        let Some(end) = rest[value_start..].find('"') else {
            break;
        };
        links.push(unescape(&rest[value_start..value_start + end]));
        rest = &rest[value_start + end..];
    }
    links
}

/// The first `/item/<id>` (or URL-alias) link in `html`: the newest item, as
/// the front page links to it.
fn first_item_link(html: &str) -> Option<String> {
    hrefs(html)
        .into_iter()
        .find(|href| href.starts_with("/item/"))
}

async fn resolve_item_link(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/", "front").await?;
    let body = body_of(goose).await;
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
    body_of(goose).await;
    Ok(())
}

async fn item_page(user: &mut GooseUser) -> TransactionResult {
    let path = user
        .get_session_data::<AnonymousState>()
        .map(|s| s.item_path.clone())
        .unwrap_or_default();
    let goose = user.get_named(&path, "item").await?;
    body_of(goose).await;
    Ok(())
}

async fn tag_page(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named(TAG_PATH, "tag").await?;
    body_of(goose).await;
    Ok(())
}

async fn feed_page(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/blog/feed.xml", "feed").await?;
    body_of(goose).await;
    Ok(())
}

async fn search_page(user: &mut GooseUser) -> TransactionResult {
    let word = SEARCH_WORDS[rand::thread_rng().gen_range(0..SEARCH_WORDS.len())];
    let goose = user
        .get_named(&format!("/search?q={word}"), "search")
        .await?;
    body_of(goose).await;
    Ok(())
}

/// The value of `tag`'s first `attr="..."` attribute (`attr` wanted without
/// its own quote or leading space, e.g. `"value"`, `"name"`).
fn attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!(" {attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(&tag[start..start + end])
}

/// Tera's default autoescape (`tera::utils::escape_html`) turns `&`, `<`,
/// `>`, `"`, `'` and `/` into `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#x27;` and
/// `&#x2F;` in every attribute value and element body it writes that is not
/// explicitly marked `safe` (`templates/form/form.html`'s form action is the
/// one exception this tool relies on). Undoing exactly those six (`&amp;`
/// last, so it cannot re-create an entity the others already resolved) reads
/// a field's value, or a link's `href`, back the way a browser would.
fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&")
}

/// The `<form ...>...</form>` block whose `action` is `path`: the one form
/// this page's edit (or sign-in) belongs to, isolated from any other form on
/// the page (the site's logout button, a search box). Tera's admin form
/// template leaves `action` to plain autoescape (so its slashes come back
/// `&#x2F;`-encoded) while the public one explicitly keeps them literal
/// (`escape_xml`, `templates/form/form.html`), so `action` is read through
/// `unescape` either way rather than matched as a literal substring.
fn form_block<'a>(html: &'a str, path: &str) -> &'a str {
    let mut search_from = 0;
    while let Some(rel_start) = html[search_from..].find("<form") {
        let form_start = search_from + rel_start;
        let Some(tag_end) = html[form_start..].find('>') else {
            break;
        };
        let tag = &html[form_start..form_start + tag_end];
        let content_start = form_start + tag_end + 1;
        if attr(tag, "action").map(unescape).as_deref() == Some(path) {
            let form_end = html[content_start..]
                .find("</form>")
                .map(|i| content_start + i + "</form>".len())
                .unwrap_or_else(|| panic!("no </form> closing the form posting to {path:?}"));
            return &html[form_start..form_end];
        }
        search_from = content_start;
    }
    panic!("no form posts to {path:?} on this page")
}

/// Every `(name, value)` a browser would post back for `block`, read the way
/// it reads them: a checkbox or radio only when `checked`, a `<select>`'s
/// `selected` option(s), a `<textarea>`'s text, every other `<input>` by its
/// `value` (or empty, Tera's own rule for a field with nothing in it).
/// Submit buttons, files and resets are never posted.
fn scrape_form_fields(block: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();

    let mut rest = block;
    while let Some(start) = rest.find("<input") {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + end];
        rest = &rest[start + end + 1..];
        let kind = attr(tag, "type").unwrap_or("text");
        if matches!(kind, "submit" | "button" | "image" | "reset" | "file") {
            continue;
        }
        let Some(name) = attr(tag, "name") else {
            continue;
        };
        if matches!(kind, "checkbox" | "radio") && !tag.contains(" checked") {
            continue;
        }
        let value = attr(tag, "value").unwrap_or("");
        fields.push((name.to_string(), unescape(value)));
    }

    let mut rest = block;
    while let Some(start) = rest.find("<textarea") {
        let Some(tag_end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + tag_end];
        let content_start = start + tag_end + 1;
        let Some(close) = rest[content_start..].find("</textarea>") else {
            break;
        };
        if let Some(name) = attr(tag, "name") {
            fields.push((
                name.to_string(),
                unescape(&rest[content_start..content_start + close]),
            ));
        }
        rest = &rest[content_start + close + "</textarea>".len()..];
    }

    let mut rest = block;
    while let Some(start) = rest.find("<select") {
        let Some(tag_end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + tag_end];
        let content_start = start + tag_end + 1;
        let Some(close) = rest[content_start..].find("</select>") else {
            break;
        };
        let content = &rest[content_start..content_start + close];
        if let Some(name) = attr(tag, "name") {
            let mut options = content;
            while let Some(opt_start) = options.find("<option") {
                let Some(opt_end) = options[opt_start..].find('>') else {
                    break;
                };
                let option = &options[opt_start..opt_start + opt_end];
                if option.contains(" selected")
                    && let Some(value) = attr(option, "value")
                {
                    fields.push((name.to_string(), unescape(value)));
                }
                options = &options[opt_start + opt_end + 1..];
            }
        }
        rest = &rest[content_start + close + "</select>".len()..];
    }

    fields
}

/// Replace every `name` entry in `fields` with one `value`, or add it.
fn set_field(fields: &mut Vec<(String, String)>, name: &str, value: String) {
    fields.retain(|(k, _)| k != name);
    fields.push((name.to_string(), value));
}

async fn sign_in(user: &mut GooseUser) -> TransactionResult {
    let form_path = "/user/login";
    let goose = user.get(form_path).await?;
    let html = body_of(goose).await;
    let mut fields = scrape_form_fields(form_block(&html, form_path));
    set_field(&mut fields, "username", admin_user());
    set_field(&mut fields, "password", admin_password());

    let request_builder = user
        .get_request_builder(&GooseMethod::Post, form_path)?
        .form(&fields);
    let goose_request = GooseRequest::builder()
        .method(GooseMethod::Post)
        .path(form_path)
        .set_request_builder(request_builder)
        .build();
    let goose = user.request(goose_request).await?;
    let body = body_of(goose).await;
    if !body.contains("site_logout_form") {
        eprintln!(
            "signing in as {:?} did not reach a signed-in page; is TROVATO_ADMIN_PASSWORD right \
             for this site?",
            admin_user()
        );
        std::process::exit(1);
    }
    Ok(())
}

/// Every `/admin/content/<id>/edit` link `html` lists.
fn edit_links(html: &str) -> Vec<String> {
    hrefs(html)
        .into_iter()
        .filter(|href| href.starts_with("/admin/content/") && href.ends_with("/edit"))
        .collect()
}

/// Whether a save of the edit form really happened: the response landed on
/// the content list (not back on the edit form, which a stale
/// `_form_build_id` or a rejected `_token` both answer at `200` too, the
/// forms pipeline's own inline error or "This form has expired" page), and
/// that list shows the title this save set. Neither alone is proof: the list
/// page can be reached without this save (another one just landed there),
/// and the title alone can appear on a re-displayed, unsaved edit form
/// (`value="..."` echoes back whatever was posted). A bare success status is
/// never checked here on its own, because both failure pages answer `200`.
fn save_succeeded(landed_on_list: bool, body: &str, new_title: &str) -> bool {
    landed_on_list && body.contains(new_title)
}

async fn browse_and_save(user: &mut GooseUser) -> TransactionResult {
    let goose = user.get_named("/admin/content", "admin_content").await?;
    let list_html = body_of(goose).await;
    let links = edit_links(&list_html);
    if links.is_empty() {
        eprintln!(
            "/admin/content listed no editable item; generate a site with at least one post first"
        );
        std::process::exit(1);
    }
    // A stable item per virtual user, so concurrent editors save different
    // rows instead of racing the same one.
    let edit_path = links[user.weighted_users_index % links.len()].to_string();

    let goose = user.get_named(&edit_path, "edit_form").await?;
    let form_html = body_of(goose).await;
    let mut fields = scrape_form_fields(form_block(&form_html, &edit_path));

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

    // A save counts only when the response proves it: the redirect landed on
    // the content list, and that page shows the new title. A stale
    // `_form_build_id` answers its own page at 200 too (the forms pipeline's
    // "This form has expired" error), so a bare 200 is never enough on its
    // own; see `save_succeeded`, the module docs and
    // docs/performance/PLAN.md's Method.
    match goose.response {
        Ok(response) => {
            let landed_on_list = response.url().path() == "/admin/content";
            let body = response.text().await.unwrap_or_default();
            if save_succeeded(landed_on_list, &body, &title) {
                user.set_success(&mut goose.request)?;
            } else {
                return user.set_failure(
                    "save did not redirect to the content list with the new title",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_newest_item_link() {
        let html = r#"<article><a href="/item/abc-123">Title</a></article>"#;
        assert_eq!(first_item_link(html), Some("/item/abc-123".to_string()));
        assert_eq!(first_item_link("<p>no items here</p>"), None);
    }

    #[test]
    fn scrapes_text_hidden_and_unchecked_fields() {
        let html = r#"<form id="f" action="/user/login" method="post">
            <input type="hidden" name="_token" value="tok-1">
            <input type="hidden" name="_form_build_id" value="build-1">
            <input type="text" id="username" name="username" value="">
            <input type="checkbox" name="remember_me" value="1">
            <input type="submit" name="op" value="Sign in">
        </form>"#;
        let fields = scrape_form_fields(form_block(html, "/user/login"));
        assert!(fields.contains(&("_token".to_string(), "tok-1".to_string())));
        assert!(fields.contains(&("_form_build_id".to_string(), "build-1".to_string())));
        assert!(fields.contains(&("username".to_string(), String::new())));
        // Unchecked, so never posted, exactly like a browser.
        assert!(!fields.iter().any(|(k, _)| k == "remember_me"));
        // A submit button is never posted either.
        assert!(!fields.iter().any(|(k, _)| k == "op"));
    }

    #[test]
    fn scrapes_checked_boxes_selected_options_and_textareas() {
        let html = r#"<form id="f" action="/admin/content/1/edit" method="post">
            <input type="checkbox" id="status" name="status" value="1" checked>
            <select name="field_mode"><option value="a">A</option><option value="b" selected>B</option></select>
            <textarea name="field_body">Hello &amp; welcome</textarea>
        </form>"#;
        let fields = scrape_form_fields(form_block(html, "/admin/content/1/edit"));
        assert!(fields.contains(&("status".to_string(), "1".to_string())));
        assert!(fields.contains(&("field_mode".to_string(), "b".to_string())));
        assert!(fields.contains(&("field_body".to_string(), "Hello & welcome".to_string())));
    }

    #[test]
    fn isolates_the_named_form_from_others_on_the_page() {
        let html = r#"<form id="logout" action="/user/logout" method="post">
            <input type="hidden" name="_token" value="logout-token">
            </form>
            <form id="edit" action="/admin/content/42/edit" method="post">
            <input type="hidden" name="_token" value="edit-token">
            </form>"#;
        let fields = scrape_form_fields(form_block(html, "/admin/content/42/edit"));
        assert_eq!(
            fields,
            vec![("_token".to_string(), "edit-token".to_string())]
        );
    }

    #[test]
    fn lists_edit_links_from_the_content_page() {
        let html = r#"<a href="/admin/content/11/edit">Edit</a>
            <a href="/admin/content/11/revisions">Revisions</a>
            <a href="/admin/content/22/edit">Edit</a>"#;
        assert_eq!(
            edit_links(html),
            vec!["/admin/content/11/edit", "/admin/content/22/edit"]
        );
    }

    /// Tera's default autoescape entity-encodes `/` as `&#x2F;` in any `href`
    /// it did not explicitly mark `safe` (confirmed live against the admin
    /// content list and the front page while writing this tool), so a link
    /// scraper that does not decode it finds nothing on a real page.
    #[test]
    fn finds_links_tera_has_entity_encoded() {
        let html = r#"<a href="&#x2F;item&#x2F;0940c26c-1e81-ba17-9efb-bf47da95393e">Title</a>"#;
        assert_eq!(
            first_item_link(html),
            Some("/item/0940c26c-1e81-ba17-9efb-bf47da95393e".to_string())
        );

        let html = r#"<a href="&#x2F;admin&#x2F;content&#x2F;11&#x2F;edit">Edit</a>"#;
        assert_eq!(edit_links(html), vec!["/admin/content/11/edit"]);
    }

    /// A stale `_form_build_id` (or a rejected `_token`) answers its own page
    /// at `200`, echoing back whatever title was posted in a `value="..."`
    /// field: a save check that accepted any `200`, or a bare title match
    /// with no redirect check, would call this a successful save. It is not
    /// one: the edit form never redirected anywhere.
    #[test]
    fn save_succeeded_rejects_a_stale_form_token_page() {
        let title = "TP6 load test save 3-123456";
        let stale_form_page = format!(
            r#"<p>This form has expired. Reload the page and submit again.</p>
               <input type="hidden" name="title" value="{title}">"#
        );
        assert!(
            !save_succeeded(false, &stale_form_page, title),
            "a 200 that echoes the title back on the same edit form is not a save"
        );
    }

    #[test]
    fn save_succeeded_requires_both_the_redirect_and_the_title() {
        let title = "TP6 load test save 3-123456";
        let list_with_old_titles = "<table><tr><td>Some other post</td></tr></table>";
        let list_with_new_title = format!("<table><tr><td>{title}</td></tr></table>");

        // Landed on the list, but it does not show this save's title (a
        // concurrent save to the same row could have overwritten it first).
        assert!(!save_succeeded(true, list_with_old_titles, title));
        // Shows the title, but only because it never left the edit form.
        assert!(!save_succeeded(false, &list_with_new_title, title));
        // Both: a real save.
        assert!(save_succeeded(true, &list_with_new_title, title));
    }

    /// The revert check (TP6 step 5): a save check that accepts any `200`
    /// status, with no redirect and no title check, is exactly the bug
    /// `save_succeeded` exists to avoid. Demonstrated here against the same
    /// stale-form-token fixture as `save_succeeded_rejects_a_stale_form_token_page`,
    /// with the failing-then-passing output quoted in the PR.
    #[test]
    fn revert_check_a_bare_200_would_wrongly_accept_the_stale_form_page() {
        fn naive_status_only_check(status_is_success: bool) -> bool {
            status_is_success
        }

        let title = "TP6 load test save 3-123456";
        let stale_form_page = format!(
            r#"<p>This form has expired. Reload the page and submit again.</p>
               <input type="hidden" name="title" value="{title}">"#
        );
        // The stale-form page is still answered with a 200 status.
        let naive_result = naive_status_only_check(true);
        println!(
            "revert check: naive status-only save check on a stale-form-token 200 -> {}",
            if naive_result {
                "WRONGLY ACCEPTED (this is the bug)"
            } else {
                "rejected"
            }
        );
        assert!(
            naive_result,
            "the naive check (status.is_success() alone) wrongly treats this 200 as a save"
        );

        let real_result = save_succeeded(false, &stale_form_page, title);
        println!(
            "revert check: save_succeeded on the same stale-form-token page -> {}",
            if real_result {
                "WRONGLY ACCEPTED"
            } else {
                "correctly rejected"
            }
        );
        assert!(
            !real_result,
            "save_succeeded must reject a stale-form-token page that never redirected"
        );
    }
}
