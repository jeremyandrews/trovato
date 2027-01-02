#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B392: the old domain answers `301` to the new one (`SITE_URL_ALIASES`), and
//! `trovato domain rewrite-links` moves stored links.
//!
//! Requires Postgres + Redis.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::TestApp;
use trovato_kernel::services::domain_rewrite;
use uuid::Uuid;

const NEW: &str = "https://new.example.test";

/// The server that answers for `old.example.test` too, started once for the tests
/// that ask it.
async fn moved() -> &'static TestApp {
    static APP: tokio::sync::OnceCell<TestApp> = tokio::sync::OnceCell::const_new();
    APP.get_or_init(|| {
        TestApp::with_config(|c| {
            c.site_url = NEW.to_string();
            c.runtime.site_url = NEW.to_string();
            c.runtime.site_url_aliases = vec!["old.example.test".to_string()];
            c.webauthn_related_origins = vec![NEW.to_string()];
        })
    })
    .await
}

async fn get(app: &TestApp, host: &str, uri: &str) -> axum::response::Response {
    app.request(
        Request::get(uri)
            .header(header::HOST, host)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

#[test]
fn alias_host_gets_a_301_keeping_path_and_query() {
    common::run_test(async {
        let app = moved().await;
        let response = get(app, "Old.Example.Test:8443", "/blog/post?page=2&x=a%20b").await;
        assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(
            response.headers()[header::LOCATION],
            "https://new.example.test/blog/post?page=2&x=a%20b"
        );
        let root = get(app, "old.example.test", "/").await;
        assert_eq!(root.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(
            root.headers()[header::LOCATION],
            "https://new.example.test/"
        );
    });
}

#[test]
fn exempt_paths_are_answered_on_the_alias() {
    common::run_test(async {
        let app = moved().await;
        for path in [
            "/health",
            "/health/live",
            "/.well-known/webauthn",
            "/.well-known/acme-challenge/token123",
        ] {
            let response = get(app, "old.example.test", path).await;
            assert_ne!(response.status(), StatusCode::MOVED_PERMANENTLY, "{path}");
            assert!(!response.headers().contains_key(header::LOCATION), "{path}");
        }
        assert_eq!(
            get(app, "old.example.test", "/health/live").await.status(),
            StatusCode::OK
        );
        assert_eq!(
            get(app, "old.example.test", "/.well-known/webauthn")
                .await
                .status(),
            StatusCode::OK
        );
    });
}

#[test]
fn no_aliases_means_no_redirect_and_other_hosts_are_untouched() {
    common::run_test(async {
        let none = TestApp::with_config(|c| {
            c.site_url = NEW.to_string();
            c.runtime.site_url = NEW.to_string();
        })
        .await;
        let response = get(&none, "old.example.test", "/health").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_ne!(
            get(&none, "old.example.test", "/some/page").await.status(),
            StatusCode::MOVED_PERMANENTLY
        );
        let some = moved().await;
        for host in ["new.example.test", "192.168.1.9:3000", "elsewhere.test"] {
            assert_ne!(
                get(some, host, "/some/page").await.status(),
                StatusCode::MOVED_PERMANENTLY,
                "{host}"
            );
        }
    });
}

#[test]
fn rewrite_links_dry_run_then_apply_then_idempotent() {
    common::run_test(async {
        let app = common::shared_app().await;
        app.ensure_conference_type().await;
        let tag = Uuid::now_v7().simple().to_string();
        let old_host = format!("old-{tag}.example");
        let from = format!("https://{old_host}");
        let to_owned = format!("https://new-{tag}.example.test");
        let to = to_owned.as_str();
        let name = common::username("b392");
        app.create_test_user(&name, "pw-b392-Pass1!", &format!("{name}@example.test"))
            .await;
        let author = common::user_id_of(app, &name).await;
        let db = app.db.clone();

        let item = Uuid::now_v7();
        let revision = Uuid::now_v7();
        let comment = Uuid::now_v7();
        let menu = Uuid::now_v7();
        let tile = Uuid::now_v7();
        let config_key = format!("b392_{tag}");
        let cleanup_db = db.clone();
        let cleanup_key = config_key.clone();
        common::defer_cleanup(move || async move {
            for (sql, id) in [
                ("DELETE FROM item WHERE id=$1", comment),
                ("DELETE FROM item WHERE kind = 7 AND id=$1", menu),
                (common::tiles::REMOVE, tile),
                ("DELETE FROM item WHERE id=$1", item),
            ] {
                let _ = sqlx::query(sql).bind(id).execute(&cleanup_db).await;
            }
            let _ = sqlx::query("DELETE FROM site_config WHERE key=$1")
                .bind(cleanup_key)
                .execute(&cleanup_db)
                .await;
        });
        let body = format!(
            r#"{{"body":{{"value":"<a href=\"http://{old_host}/a\">a</a> <a href=\"{from}/b?x=1\">b</a> <a href=\"{from}.org/c\">other</a> <a href=\"{from}-shop.test/d\">shop</a>"}}}}"#
        );
        sqlx::query("INSERT INTO item (id,type,title,author_id,status,created,changed,fields) VALUES ($1,'conference','B392 item',$2,1,1,1,$3::jsonb)")
            .bind(item).bind(author).bind(&body).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO item_revision (id,item_id,author_id,title,status,fields,created,log) VALUES ($1,$2,$3,'B392 item',1,$4::jsonb,1,'first')")
            .bind(revision).bind(item).bind(author).bind(&body).execute(&db).await.unwrap();
        sqlx::query("UPDATE item SET current_revision_id=$1 WHERE id=$2")
            .bind(revision)
            .bind(item)
            .execute(&db)
            .await
            .unwrap();
        common::comments::Seed {
            id: comment,
            format: "filtered_html",
            created: 1,
            ..common::comments::Seed::new(
                item,
                author,
                &format!("see {from}/x and HTTP://{} done", old_host.to_uppercase()),
            )
        }
        .store(&db)
        .await;
        sqlx::query(
            "UPDATE item SET fields = fields || jsonb_build_object('source', $2::text) WHERE id=$1",
        )
        .bind(comment)
        .bind(format!("{from}/source"))
        .execute(&db)
        .await
        .unwrap();

        common::menu_links::put(
            &db,
            &[common::menu_links::Link {
                id: menu,
                ..common::menu_links::Link::new(
                    trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                    "b392",
                    &format!("{from}/menu"),
                    "B392",
                )
            }],
        )
        .await;
        let site = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let stored = serde_json::json!({
            "id": tile, "machine_name": format!("b392_{tag}"), "label": "B392",
            "config": { "body": format!("<a href=\"{from}/t\">t</a>") },
        });
        common::tiles::put(&db, site, stored).await;
        sqlx::query("INSERT INTO site_config (key,value) VALUES ($1, to_jsonb($2::text))")
            .bind(&config_key)
            .bind(format!("{from}/"))
            .execute(&db)
            .await
            .unwrap();

        // Dry run: counts, examples, nothing changed.
        let dry = domain_rewrite::run(&db, &from, to, false).await.unwrap();
        assert!(!dry.applied);
        let rows = |r: &domain_rewrite::RewriteReport, t: &str| {
            r.targets
                .iter()
                .find(|x| x.table == t)
                .map_or(0, |x| x.rows)
        };
        // The tile is an item too.
        assert_eq!(rows(&dry, "item"), 2);
        for table in ["comment", "menu_link", "site_config"] {
            assert_eq!(rows(&dry, table), 1, "{table}");
        }
        assert!(
            dry.targets
                .iter()
                .find(|t| t.table == "item")
                .unwrap()
                .examples
                .iter()
                .any(|e| e.contains(&old_host))
        );
        let revisions = || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_revision WHERE item_id=$1")
                .bind(item)
                .fetch_one(&db)
        };
        assert_eq!(revisions().await.unwrap(), 1);
        let stored: String = sqlx::query_scalar("SELECT fields::text FROM item WHERE id=$1")
            .bind(item)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(stored.contains(&format!("https://{old_host}/b")));

        // Apply.
        let applied = domain_rewrite::run(&db, &from, to, true).await.unwrap();
        assert!(applied.applied);
        let fields: String = sqlx::query_scalar("SELECT fields::text FROM item WHERE id=$1")
            .bind(item)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(fields.contains(&format!("{to}/a")), "{fields}");
        assert!(fields.contains(&format!("{to}/b?x=1")), "{fields}");
        assert!(
            fields.contains(&format!("{from}.org/c")),
            "boundary: {fields}"
        );
        assert!(
            fields.contains(&format!("{from}-shop.test/d")),
            "boundary: {fields}"
        );
        assert!(!fields.contains(&format!("http://{old_host}/")), "{fields}");
        assert_eq!(revisions().await.unwrap(), 2);
        let (log, current_fields): (String, String) = sqlx::query_as(
            "SELECT r.log, r.fields::text FROM item i JOIN item_revision r ON r.id = i.current_revision_id WHERE i.id=$1",
        ).bind(item).fetch_one(&db).await.unwrap();
        assert_eq!(log, format!("Domain move: {from} to {to}"));
        assert_eq!(current_fields, fields);
        let comment_body: String = sqlx::query_scalar("SELECT body FROM comment WHERE id=$1")
            .bind(comment)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(comment_body, format!("see {to}/x and {to} done"));
        // The fields a comment type adds hold links too.
        let source: String =
            sqlx::query_scalar("SELECT fields->>'source' FROM item WHERE id=$1 AND kind=1")
                .bind(comment)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(source, format!("{to}/source"));

        let path: String = sqlx::query_scalar(common::menu_links::sql(
            "SELECT path FROM {links} l WHERE id=$1",
        ))
        .bind(menu)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(path, format!("{to}/menu"));
        let tile = common::tiles::by_id(&db, tile).await.unwrap();
        let tile_cfg = tile.config.to_string();
        assert!(tile_cfg.contains(&format!("{to}/t")), "{tile_cfg}");
        let site: String =
            sqlx::query_scalar("SELECT value #>> '{}' FROM site_config WHERE key=$1")
                .bind(&config_key)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(site, format!("{to}/"));

        // A second run finds nothing and adds no revision.
        let again = domain_rewrite::run(&db, &from, to, true).await.unwrap();
        assert_eq!(again.total_rows(), 0, "{}", again.render());
        assert_eq!(revisions().await.unwrap(), 2);
    });
}

#[test]
fn boundary_userinfo_scheme_and_default_port_cases() {
    common::run_test(async {
        let app = common::shared_app().await;
        app.ensure_conference_type().await;
        let tag = Uuid::now_v7().simple().to_string();
        let old = format!("old-{tag}.example");
        let to = format!("https://new-{tag}.example.test");
        let name = common::username("b392b");
        app.create_test_user(&name, "pw-b392-Pass1!", &format!("{name}@example.test"))
            .await;
        let author = common::user_id_of(app, &name).await;
        let db = app.db.clone();
        let item = Uuid::now_v7();
        let comment = Uuid::now_v7();
        let (cleanup_db, c) = (db.clone(), comment);
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id=$1")
                .bind(c)
                .execute(&cleanup_db)
                .await;
            let _ = sqlx::query("DELETE FROM item WHERE id=$1")
                .bind(item)
                .execute(&cleanup_db)
                .await;
        });
        sqlx::query("INSERT INTO item (id,type,title,author_id,status,created,changed,fields) VALUES ($1,'conference','B392 b',$2,1,1,1,'{}'::jsonb)")
            .bind(item).bind(author).execute(&db).await.unwrap();
        let body = format!(
            "a https://{old}:443/p b http://{old}:80/q c https://{old}:8443/no d https://{old}@other.test/no e custom-https://{old}/no f https://{old}/yes"
        );
        common::comments::Seed {
            id: comment,
            format: "filtered_html",
            created: 1,
            ..common::comments::Seed::new(item, author, &body)
        }
        .store(&db)
        .await;

        domain_rewrite::run(&db, &format!("https://{old}"), &to, true)
            .await
            .unwrap();
        let got: String = sqlx::query_scalar("SELECT body FROM comment WHERE id=$1")
            .bind(comment)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(
            got,
            format!(
                "a {to}/p b {to}/q c https://{old}:8443/no d https://{old}@other.test/no e custom-https://{old}/no f {to}/yes"
            )
        );

        // A move of the scheme alone is rewritten once, then is a no-op.
        let http = format!("http://{old}");
        sqlx::query("UPDATE item SET fields = jsonb_set(fields, '{body,value}', to_jsonb($2::text)) WHERE id=$1")
            .bind(comment)
            .bind(format!("x {http}/a y https://{old}/keep"))
            .execute(&db)
            .await
            .unwrap();
        let https = format!("https://{old}");
        let first = domain_rewrite::run(&db, &http, &https, true).await.unwrap();
        assert_eq!(first.total_rows(), 1, "{}", first.render());
        let again = domain_rewrite::run(&db, &http, &https, true).await.unwrap();
        assert_eq!(again.total_rows(), 0, "{}", again.render());
    });
}

/// What stands before a link in stored JSON is not what stands before it in the
/// text: a new line is a backslash and the letter n there, which is no part of a
/// word. The count, the examples and the rewrite read it as the text has it, in a
/// comment's body and added fields and in an item's fields; a letter that does
/// stand before the address, or a backslash and a letter somebody wrote, is still
/// one.
#[test]
fn a_link_that_starts_a_line_is_rewritten_and_one_inside_a_word_is_not() {
    common::run_test(async {
        let app = common::shared_app().await;
        app.ensure_conference_type().await;
        let tag = Uuid::now_v7().simple().to_string();
        let old = format!("https://old-{tag}.example");
        let to = format!("https://new-{tag}.example.test");
        let name = common::username("b392c");
        app.create_test_user(&name, "pw-b392-Pass1!", &format!("{name}@example.test"))
            .await;
        let author = common::user_id_of(app, &name).await;
        let db = app.db.clone();
        let cases = [
            ("a new line", "\n", true),
            ("a new line of a Windows text", "\r\n", true),
            ("a return", "\r", true),
            ("a tab", "\t", true),
            ("a form feed", "\u{c}", true),
            ("a backspace", "\u{8}", true),
            ("another control character", "\u{1b}", true),
            ("a quote", "\"", true),
            ("a backslash", "\\", true),
            ("a backslash and a new line", "\\\n", true),
            ("two backslashes and a tab", "\\\\\t", true),
            ("nothing", "", true),
            ("the letter n", "n", false),
            ("a backslash and the letter n", "\\n", false),
            ("two backslashes and the letter t", "\\\\t", false),
            ("a backslash and a code", "\\u001b", false),
            ("a code", "u001b", false),
            ("another scheme", "\ncustom-", false),
            ("four backslashes and a new line", "\\\\\\\\\n", true),
            ("two new lines", "\n\n", true),
        ];
        let mut rows = Vec::new();
        let mut ids: Vec<Uuid> = Vec::new();
        for (what, before, moves) in cases {
            for place in ["item", "body", "added"] {
                let host = Uuid::now_v7();
                ids.push(host);
                sqlx::query("INSERT INTO item (id,type,title,author_id,status,created,changed,fields) VALUES ($1,'conference','B392 c',$2,1,1,1,'{}'::jsonb)")
                    .bind(host).bind(author).execute(&db).await.unwrap();
                let text = |origin: &str| match before {
                    "" => format!("{origin}/a"),
                    _ => format!("see{before}{origin}/a"),
                };
                let (id, path) = match place {
                    "item" => (host, "{note}"),
                    _ => {
                        let id = Uuid::now_v7();
                        common::comments::Seed {
                            id,
                            format: "filtered_html",
                            created: 1,
                            ..common::comments::Seed::new(host, author, "said")
                        }
                        .store(&db)
                        .await;
                        ids.insert(0, id);
                        (
                            id,
                            if place == "body" {
                                "{body,value}"
                            } else {
                                "{note}"
                            },
                        )
                    }
                };
                sqlx::query("UPDATE item SET fields = jsonb_set(fields, $2::text[], to_jsonb($3::text)) WHERE id = $1")
                    .bind(id).bind(path).bind(text(&old)).execute(&db).await.unwrap();
                let wanted = text(if moves { &to } else { &old });
                rows.push((format!("{what}, {place}"), id, path, wanted, moves));
            }
        }
        let cleanup = db.clone();
        common::defer_cleanup(move || async move {
            for id in ids {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(id)
                    .execute(&cleanup)
                    .await;
            }
        });
        let moving = |place: &str| {
            let of = |r: &&(String, Uuid, &str, String, bool)| r.4 && r.0.ends_with(place);
            rows.iter().filter(of).count()
        };

        let report = domain_rewrite::run(&db, &old, &to, false).await.unwrap();
        let of = |table: &str| report.targets.iter().find(|t| t.table == table).unwrap();
        let (items, comments) = (of("item"), of("comment"));
        assert_eq!(items.rows, moving("item"), "{}", report.render());
        assert_eq!(comments.rows, moving("body") + moving("added"));
        for target in [items, comments] {
            let wanted = target.rows.min(domain_rewrite::MAX_EXAMPLES);
            assert_eq!(target.examples.len(), wanted, "an example of each");
            let shows = |e: &String| e.contains(&format!("old-{tag}.example"));
            assert!(target.examples.iter().all(shows), "{:?}", target.examples);
        }

        domain_rewrite::run(&db, &old, &to, true).await.unwrap();
        for (what, id, path, wanted, _) in &rows {
            let got: String =
                sqlx::query_scalar("SELECT fields #>> $2::text[] FROM item WHERE id = $1")
                    .bind(id)
                    .bind(path)
                    .fetch_one(&db)
                    .await
                    .unwrap();
            assert_eq!(&got, wanted, "{what}");
        }
        let again = domain_rewrite::run(&db, &old, &to, false).await.unwrap();
        assert_eq!(again.total_rows(), 0, "{}", again.render());
    });
}

/// An example is the first link of a text with thirty characters before it and
/// forty after, or as many as there are; and of a long text with a link on each
/// line every link is rewritten, and nothing between them.
#[test]
fn an_example_is_cut_around_the_first_link_of_a_long_text() {
    common::run_test(async {
        let app = common::shared_app().await;
        app.ensure_conference_type().await;
        let tag = Uuid::now_v7().simple().to_string();
        let old = format!("https://old-{tag}.example");
        let to = format!("https://new-{tag}.example.test");
        let name = common::username("b392e");
        app.create_test_user(&name, "pw-b392-Pass1!", &format!("{name}@example.test"))
            .await;
        let author = common::user_id_of(app, &name).await;
        let db = app.db.clone();
        let (long, short) = (Uuid::now_v7(), Uuid::now_v7());
        let cleanup = db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind([long, short])
                .execute(&cleanup)
                .await;
        });
        let text = |origin: &str| {
            let lines: Vec<String> = (0..1500).map(|n| format!("{origin}/{n} é \\n")).collect();
            format!("{}|{}", "é".repeat(5000), lines.join("\n"))
        };
        let brief = |origin: &str| format!("{origin}/z");
        for (id, words) in [(long, text(&old)), (short, brief(&old))] {
            sqlx::query("INSERT INTO item (id,type,title,author_id,status,created,changed,fields) VALUES ($1,'conference','B392 e',$2,1,1,1,jsonb_build_object('note',$3::text))")
                .bind(id).bind(author).bind(words).execute(&db).await.unwrap();
        }
        let report = domain_rewrite::run(&db, &old, &to, false).await.unwrap();
        let items = report.targets.iter().find(|t| t.table == "item").unwrap();
        assert_eq!(items.rows, 2, "{}", report.render());
        let after: String = format!(r"/0 é \\n\n{old}").chars().take(40).collect();
        assert_eq!(
            items.examples,
            [
                format!("{}|{old}{after}", "é".repeat(29)),
                format!("{{\"note\": \"{old}/z\"}}"),
            ]
        );
        domain_rewrite::run(&db, &old, &to, true).await.unwrap();
        for (id, wanted) in [(long, text(&to)), (short, brief(&to))] {
            let got: String = sqlx::query_scalar("SELECT fields->>'note' FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap();
            assert!(got == wanted, "{id}: a link is left or a word is changed");
        }
    });
}
