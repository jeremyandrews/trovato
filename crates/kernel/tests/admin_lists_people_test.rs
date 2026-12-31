#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The listing pattern on the people, comments, files and media listings; the
//! media library pages by cursor, so it is checked for its filter and pager.
//!
//! Each listing takes a text filter `q` (with its own selects), sorts by its
//! columns from a fixed list, pages with links that keep the filter, says how
//! many rows matched, and tells a filter that matched nothing apart from a
//! listing that is empty. Before, people loaded every account on one page,
//! files stopped at the hundredth, and the comments and media pagers were
//! hand-written links.
//!
//! Every row a test makes carries a fresh tag, so a shared database does not
//! interfere, and is deleted when the test ends. Requires Postgres + Redis.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, test_ip_for};
use uuid::Uuid;

const PASSWORD: &str = "correct-horse-battery-staple";

/// A fresh tag: lowercase hex, so it is never an ILIKE wildcard.
fn tag() -> String {
    format!("lp{}", Uuid::now_v7().simple())
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for("b199lists-people"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        String::from_utf8_lossy(&bytes)
            .replace("&#x2F;", "/")
            .replace("&amp;", "&"),
    )
}

/// An administrator's session; the account goes when the test ends. Returns
/// the cookies and the account's id.
async fn admin(app: &TestApp) -> (String, Uuid) {
    let name = common::username("lpadmin");
    let cookies = app
        .create_and_login_admin(&name, PASSWORD, &format!("{name}@test.local"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (cookies, id)
}

/// Where `needle` first appears in `html`, which must contain it.
fn at(html: &str, needle: &str) -> usize {
    html.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` is on the page"))
}

/// The page's table body, so a header's or the filter's words are not taken
/// for a row.
/// Whether a row's Delete is named by the element holding `name`: its
/// `aria-labelledby` is `act-delete-{key} row-{key}`, and `row-{key}` holds
/// `name` alone.
fn deletes_named(html: &str, name: &str) -> bool {
    html.match_indices(r#"aria-labelledby="act-delete-"#)
        .any(|(at, _)| {
            let rest = &html[at + r#"aria-labelledby=""#.len()..];
            let refs = &rest[..rest.find('"').unwrap_or(0)];
            let Some(row) = refs.split(' ').nth(1) else {
                return false;
            };
            html.match_indices(&format!(r#"id="{row}""#)).any(|(i, _)| {
                let after = &html[i..];
                after
                    .find('>')
                    .is_some_and(|gt| after[gt + 1..].starts_with(&format!("{name}<")))
            })
        })
}

fn tbody(html: &str) -> &str {
    let start = html.find("<tbody>").expect("a table body");
    let end = start + html[start..].find("</tbody>").unwrap();
    &html[start..end]
}

/// The sort parameter is honoured both ways and marked on its header, and an
/// unknown one falls back to the default without an error.
async fn check_sort(
    app: &TestApp,
    cookies: &str,
    base: &str,
    key: &str,
    first: &str,
    second: &str,
) {
    let (status, html) = get(app, cookies, &format!("{base}&sort={key}")).await;
    assert_eq!(status, StatusCode::OK);
    let body = tbody(&html);
    assert!(at(body, first) < at(body, second), "{base} sorted by {key}");
    assert!(
        html.contains(r#"aria-sort="ascending""#),
        "{base}: ascending is marked"
    );

    let (_, html) = get(app, cookies, &format!("{base}&sort=-{key}")).await;
    let body = tbody(&html);
    assert!(
        at(body, second) < at(body, first),
        "{base} sorted by -{key}"
    );
    assert!(
        html.contains(r#"aria-sort="descending""#),
        "{base}: descending is marked"
    );

    let (status, html) = get(app, cookies, &format!("{base}&sort=id%3B+DROP+TABLE+x")).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{base}: an unknown sort is not an error"
    );
    let body = tbody(&html);
    assert!(body.contains(first) && body.contains(second));
    assert!(
        html.contains("aria-sort="),
        "{base}: the default sort is marked"
    );
}

// =============================================================================
// People
// =============================================================================

#[test]
fn people_filter_sort_page_and_empty_states() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, _) = admin(app).await;
        let tag = tag();
        let pool = app.db.clone();
        let like = format!("{tag}%");
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE name LIKE $1")
                .bind(like)
                .execute(&pool)
                .await;
        });

        let alpha = format!("{tag}-alpha");
        let beta = format!("{tag}-beta");
        for (name, mail) in [(&alpha, "zz"), (&beta, "aa")] {
            sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
                .bind(Uuid::now_v7())
                .bind(name)
                .bind(format!("{mail}-{name}@test.local"))
                .execute(&app.db)
                .await
                .unwrap();
        }

        // The text filter narrows to the matching row, by name or by email.
        let (status, html) = get(app, &cookies, &format!("/admin/people?q={alpha}")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&alpha));
        assert!(!html.contains(&beta), "the filter leaves out the other row");
        assert!(html.contains("1 result"), "the count says how many matched");
        assert!(html.contains("table--stack"));
        assert!(
            deletes_named(&html, &alpha),
            "a row action names its object"
        );
        let (_, html) = get(app, &cookies, &format!("/admin/people?q=aa-{tag}")).await;
        assert!(
            html.contains(&beta) && !html.contains(&alpha),
            "email matches too"
        );

        // Sorted by name and by email, which order the two the other way.
        let base = format!("/admin/people?q={tag}");
        check_sort(app, &cookies, &base, "name", &alpha, &beta).await;
        check_sort(app, &cookies, &base, "email", &beta, &alpha).await;

        // A filter that matches nothing says so, and offers to clear it.
        let (_, html) = get(app, &cookies, &format!("/admin/people?q=none-{tag}")).await;
        assert!(html.contains("No users match this filter."));
        assert!(html.contains(r#"href="/admin/people""#));

        // A second page, whose links keep the filter.
        sqlx::query(
            "INSERT INTO users (id, name, pass, mail) \
             SELECT gen_random_uuid(), $1 || '-many-' || lpad(g::text, 3, '0'), '', \
                    $1 || '-' || g || '@test.local' \
             FROM generate_series(1, 51) g",
        )
        .bind(&tag)
        .execute(&app.db)
        .await
        .unwrap();
        let (_, html) = get(app, &cookies, &format!("/admin/people?q={tag}&sort=-name")).await;
        assert!(
            html.contains("53 results, page 1 of 2"),
            "the count names the pages"
        );
        assert!(
            html.contains(&format!("/admin/people?q={tag}&sort=-name&page=2")),
            "the pager keeps the filter and the sort"
        );
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/people?q={tag}&sort=-name&page=2"),
        )
        .await;
        assert!(html.contains("53 results, page 2 of 2"));
        assert!(
            html.contains(&alpha),
            "the last name sorts onto the last page"
        );
    });
}

// =============================================================================
// Comments
// =============================================================================

/// A page to comment on; it and its comments go when the test ends.
async fn commented_item(app: &TestApp, author: Uuid, tag: &str) -> Uuid {
    let item_id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
         sticky, fields, language) \
         VALUES ($1, 'page', $2, $3, 1, $4, $4, 0, 0, '{}'::jsonb, 'en')",
    )
    .bind(item_id)
    .bind(format!("Commented {tag}"))
    .bind(author)
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query(common::comments::REMOVE_ON)
            .bind(item_id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item_id)
            .execute(&pool)
            .await;
    });
    item_id
}

async fn comment(
    app: &TestApp,
    item: Uuid,
    author: Uuid,
    subject: &str,
    status: i16,
    created: i64,
) {
    common::comments::Seed {
        subject,
        status,
        created,
        ..common::comments::Seed::new(item, author, &format!("The body of {subject}"))
    }
    .store(&app.db)
    .await;
}

#[test]
fn comments_filter_sort_page_and_empty_states() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (cookies, admin_id) = admin(app).await;
        let tag = tag();
        let item = commented_item(app, admin_id, &tag).await;

        // A second author, to filter by.
        let writer = format!("{tag}-writer");
        let writer_id = Uuid::now_v7();
        sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
            .bind(writer_id)
            .bind(&writer)
            .bind(format!("{writer}@test.local"))
            .execute(&app.db)
            .await
            .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query(common::comments::REMOVE_BY)
                .bind(writer_id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(writer_id)
                .execute(&pool)
                .await;
        });

        let now = chrono::Utc::now().timestamp();
        let older = format!("{tag}-older");
        let newer = format!("{tag}-newer");
        comment(app, item, admin_id, &older, 1, now - 100).await;
        comment(app, item, writer_id, &newer, 0, now).await;

        // By subject or body, and by author.
        let (status, html) =
            get(app, &cookies, &format!("/admin/content/comments?q={older}")).await;
        assert_eq!(status, StatusCode::OK);
        let body = tbody(&html);
        assert!(body.contains(&older) && !body.contains(&newer));
        assert!(html.contains("1 result"));
        assert!(html.contains("table--stack"));
        assert!(
            deletes_named(&html, &older),
            "a row action names its object"
        );
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content/comments?q={writer}"),
        )
        .await;
        let body = tbody(&html);
        assert!(
            body.contains(&newer) && !body.contains(&older),
            "author matches too"
        );
        // The existing status select still filters, with the text filter.
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content/comments?q={tag}&status=0"),
        )
        .await;
        let body = tbody(&html);
        assert!(body.contains(&newer) && !body.contains(&older));

        let base = format!("/admin/content/comments?q={tag}");
        check_sort(app, &cookies, &base, "posted", &older, &newer).await;

        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content/comments?q=none-{tag}"),
        )
        .await;
        assert!(html.contains("No comments match this filter."));
        assert!(html.contains(r#"href="/admin/content/comments""#));

        for g in 1..=51 {
            common::comments::Seed {
                subject: &format!("{tag}-many-{g}"),
                created: now - 1000 - g,
                ..common::comments::Seed::new(item, admin_id, "Many")
            }
            .store(&app.db)
            .await;
        }
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content/comments?q={tag}&status=1"),
        )
        .await;
        assert!(
            html.contains("52 results, page 1 of 2"),
            "the count follows the filter"
        );
        assert!(
            html.contains(&format!("/admin/content/comments?q={tag}&status=1&page=2")),
            "the pager keeps the filter"
        );
        // The old address still works.
        let (status, html) = get(
            app,
            &cookies,
            &format!("/admin/content/comments?q={tag}&status=1&page=2"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("52 results, page 2 of 2"));
    });
}

// =============================================================================
// Files and media
// =============================================================================

/// A managed file row, gone when the test ends.
async fn file(
    app: &TestApp,
    owner: Uuid,
    name: &str,
    mime: &str,
    size: i64,
    status: i16,
    created: i64,
) {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)",
    )
    .bind(id)
    .bind(owner)
    .bind(name)
    .bind(format!("local://lists-test/{id}"))
    .bind(mime)
    .bind(size)
    .bind(status)
    .bind(created)
    .execute(&app.db)
    .await
    .unwrap();
}

/// Delete every file whose name carries `tag` when the test ends.
fn forget_files(app: &TestApp, tag: &str) {
    let pool = app.db.clone();
    let like = format!("{tag}%");
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM file_managed WHERE filename LIKE $1")
            .bind(like)
            .execute(&pool)
            .await;
    });
}

/// Fifty-one more files whose names carry `tag`.
async fn many_files(app: &TestApp, owner: Uuid, tag: &str, now: i64) {
    sqlx::query(
        "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
         created, changed) \
         SELECT gen_random_uuid(), $1, $2 || '-many-' || g || '.png', \
                'local://lists-test/' || $2 || '/' || g, 'image/png', 10, 1, $3 - 1000 - g, $3 \
         FROM generate_series(1, 51) g",
    )
    .bind(owner)
    .bind(tag)
    .bind(now)
    .execute(&app.db)
    .await
    .unwrap();
}

#[test]
fn files_filter_sort_page_and_empty_states() {
    run_test(async {
        let app = shared_app().await;
        let (cookies, admin_id) = admin(app).await;
        let tag = tag();
        forget_files(app, &tag);
        let now = chrono::Utc::now().timestamp();
        let small = format!("{tag}-a-small.txt");
        let large = format!("{tag}-b-large.txt");
        file(app, admin_id, &small, "text/plain", 100, 0, now - 100).await;
        file(app, admin_id, &large, "text/plain", 900_000, 1, now).await;

        let (status, html) = get(app, &cookies, &format!("/admin/content/files?q={small}")).await;
        assert_eq!(status, StatusCode::OK);
        let body = tbody(&html);
        assert!(body.contains(&small) && !body.contains(&large));
        assert!(html.contains("1 result"));
        assert!(html.contains("table--stack"));
        assert!(
            deletes_named(&html, &small),
            "a row action names its object"
        );
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content/files?q={tag}&status=1"),
        )
        .await;
        let body = tbody(&html);
        assert!(
            body.contains(&large) && !body.contains(&small),
            "the status select still filters"
        );

        let base = format!("/admin/content/files?q={tag}");
        check_sort(app, &cookies, &base, "name", &small, &large).await;
        check_sort(app, &cookies, &base, "size", &small, &large).await;
        check_sort(app, &cookies, &base, "uploaded", &small, &large).await;

        let (_, html) = get(app, &cookies, &format!("/admin/content/files?q=none-{tag}")).await;
        assert!(html.contains("No files match this filter."));
        assert!(html.contains(r#"href="/admin/content/files""#));

        many_files(app, admin_id, &tag, now).await;
        let (_, html) = get(app, &cookies, &format!("/admin/content/files?q={tag}")).await;
        assert!(html.contains("53 results, page 1 of 2"));
        assert!(
            html.contains(&format!("/admin/content/files?q={tag}&page=2")),
            "the pager keeps the filter"
        );
        let (_, html) = get(
            app,
            &cookies,
            &format!("/admin/content/files?q={tag}&page=2"),
        )
        .await;
        assert!(html.contains("53 results, page 2 of 2"));
    });
}

/// A media item of `item_type`, created `at`, gone when the test ends.
async fn media_item(
    app: &'static TestApp,
    author: Uuid,
    item_type: &str,
    title: &str,
    at: i64,
) -> Uuid {
    let item = trovato_kernel::models::Item::create(
        &app.db,
        trovato_kernel::models::CreateItem {
            item_type: item_type.to_string(),
            title: title.to_string(),
            author_id: author,
            status: Some(0),
            promote: Some(0),
            sticky: Some(0),
            fields: Some(serde_json::json!({})),
            stage_id: None,
            language: None,
            log: None,
        },
    )
    .await
    .unwrap();
    let id = item.id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "UPDATE item SET current_revision_id = NULL WHERE id = $1",
            "DELETE FROM item_revision WHERE item_id = $1",
            "DELETE FROM item WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    sqlx::query("UPDATE item SET created = $2, changed = $2 WHERE id = $1")
        .bind(id)
        .bind(at)
        .execute(&app.db)
        .await
        .unwrap();
    id
}

/// The media items a library page lists, in order: each name carries `row-<id>`.
fn media_rows(html: &str) -> Vec<Uuid> {
    html.split("id=\"row-")
        .skip(1)
        .map(|rest| Uuid::parse_str(&rest[..36]).unwrap())
        .collect()
}

/// The types of `ids`, each once.
async fn types_of(app: &TestApp, ids: &[Uuid]) -> Vec<String> {
    sqlx::query_scalar("SELECT DISTINCT type FROM item WHERE id = ANY($1) ORDER BY type")
        .bind(ids)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// The library's "next" link, as a browser reads it.
fn next_link(html: &str) -> Option<String> {
    let at = html.find("rel=\"next\"")?;
    let tag = &html[html[..at].rfind("<a ").unwrap()..];
    let tag = &tag[..tag.find('>').unwrap()];
    let href = tag.split("href=\"").nth(1).unwrap();
    Some(href[..href.find('"').unwrap()].to_string())
}

/// The media library at `/admin/content/media`: the type filter lists that type
/// alone, a filter that matches nothing says so and links to the whole list,
/// and "next" keeps the filter and leads past the rows of the first page. The
/// library has no name search, total or page numbers: it pages by cursor.
#[test]
fn media_filter_count_page_and_empty_states() {
    run_test(async {
        // This test makes the newest media on the shared site, and another
        // copy of it (another process on this database) deleting its own
        // newest rows mid request would take one from this page. One copy
        // at a time owns the head of the list.
        static NEWEST_MEDIA: common::SiteLock = common::SiteLock::new("newest_media");
        let app = shared_app().await;
        NEWEST_MEDIA.hold().await;
        // The type select offers the site's media types: the media plugin's.
        common::ensure_plugin_tables(app, "trovato_media");
        app.state.content_types().reload_from_db().await.unwrap();
        let (cookies, admin_id) = admin(app).await;
        let tag = tag();
        // Newer than any other test's media, so they lead the first page.
        let future = chrono::Utc::now().timestamp() + 3_000_000;
        let picture = media_item(app, admin_id, "image", &format!("{tag} picture"), future).await;
        let paper = media_item(app, admin_id, "document", &format!("{tag} paper"), future).await;

        let (status, html) = get(app, &cookies, "/admin/content/media?type=document").await;
        assert_eq!(status, StatusCode::OK);
        let rows = media_rows(&html);
        assert!(rows.contains(&paper) && !rows.contains(&picture));
        assert_eq!(
            types_of(app, &rows).await,
            ["document"],
            "the type filter lists that type alone"
        );

        let (status, html) = get(
            app,
            &cookies,
            &format!("/admin/content/media?type=none{tag}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(media_rows(&html).is_empty());
        assert!(html.contains("No media matches this filter."));
        // The empty state's own link, not one of the navigation's.
        let empty = &html[html
            .find("<div class=\"empty-state\">")
            .expect("an empty state")..];
        let empty = &empty[..empty.find("</div>").unwrap()];
        let clear = empty
            .split("href=\"")
            .nth(1)
            .map(|href| href[..href.find('"').unwrap()].replace("&#x2F;", "/"))
            .expect("the empty state links to the list without the filter");
        assert_eq!(clear, "/admin/content/media");
        let (status, html) = get(app, &cookies, &clear).await;
        assert_eq!(status, StatusCode::OK);
        let rows = media_rows(&html);
        assert!(
            rows.contains(&paper) && rows.contains(&picture),
            "the link clears the filter"
        );

        // The name search: a word of one item's name lists that item, not
        // the others.
        let (status, html) = get(
            app,
            &cookies,
            &format!("/admin/content/media?q={tag}+picture"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let rows = media_rows(&html);
        assert!(
            rows.contains(&picture) && !rows.contains(&paper),
            "a word of the name lists that item alone: {rows:?}"
        );

        for n in 1..=51 {
            media_item(
                app,
                admin_id,
                "image",
                &format!("{tag} many {n}"),
                future - n,
            )
            .await;
        }
        let (_, html) = get(app, &cookies, "/admin/content/media?type=image").await;
        let first = media_rows(&html);
        assert_eq!(first.len(), 50, "a page holds 50");
        assert!(first.contains(&picture));
        let next = next_link(&html).expect("a second page");
        assert!(
            next.starts_with("/admin/content/media?type=image&after="),
            "the pager keeps the filter: {next}"
        );
        let (status, html) = get(app, &cookies, &next).await;
        assert_eq!(status, StatusCode::OK);
        let second = media_rows(&html);
        assert!(!second.is_empty(), "the second page lists media");
        assert!(
            second.iter().all(|id| !first.contains(id)),
            "the second page lists no row of the first"
        );
        assert_eq!(types_of(app, &second).await, ["image"]);
    });
}
