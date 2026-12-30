// Test code: an unwrap or expect that fails is the failure report.
#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Translations in `trovato import` (BG167,
//! `docs/design/translations-as-items.md`, T10): a `translation` record brings
//! an item's words in one language with the ids and dates they had, `revision`
//! records bring their history, and the same file again writes nothing. An
//! import loses no word that is on the site, and what it cannot store as the
//! file says it is refused with the line that says so.
//!
//! Each test makes a type and items of its own and imports a file, as the
//! command does.
//!
//! Requires Postgres and Redis.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request as Get, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::content::moderation::Request;
use trovato_kernel::import::{ImportFailed, ImportOptions, ImportReport, import, import_as};
use trovato_kernel::models::User;
use trovato_kernel::services::operator::Operator;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The first of January of these years (UTC).
const Y2014: i64 = 1_388_534_400;
const Y2015: i64 = 1_420_070_400;
const Y2016: i64 = 1_451_606_400;
const Y2017: i64 = 1_483_228_800;
/// After every save this test makes on the site.
const Y2100: i64 = 4_102_444_800;

/// Imports at once in this process: each holds a connection while its checks
/// take another from the shared pool.
static AT_ONCE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn file(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

async fn run(app: &TestApp, lines: &[Value]) -> anyhow::Result<ImportReport> {
    let _turn = AT_ONCE.acquire().await.unwrap();
    import(&app.state, file(lines).as_bytes(), false).await
}

/// Import `lines`, which must pass.
async fn imported(app: &TestApp, lines: &[Value]) -> ImportReport {
    run(app, lines).await.unwrap_or_else(|e| panic!("{e:#}"))
}

/// Import `lines`, which must be refused at the last of them: why.
async fn refused(app: &TestApp, lines: &[Value]) -> String {
    let error = run(app, lines).await.expect_err("the file is refused");
    let failed = error
        .downcast_ref::<ImportFailed>()
        .unwrap_or_else(|| panic!("a line is named: {error:#}"));
    assert_eq!(failed.line, lines.len(), "{failed}");
    failed.message.clone()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// A site with Italian and French, a type of its own and somebody who wrote
/// its items; the type and the items go when the test ends.
struct House {
    app: &'static TestApp,
    name: String,
    author: Uuid,
}

impl House {
    async fn new(moderated: bool) -> Self {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        app.ensure_plugin_enabled("trovato_content_translation")
            .await;
        for (id, label) in [("it", "Italian"), ("fr", "French")] {
            sqlx::query("INSERT INTO language (id, label) VALUES ($1, $2) ON CONFLICT DO NOTHING")
                .bind(id)
                .bind(label)
                .execute(&app.db)
                .await
                .unwrap();
        }
        app.state.reload_languages().await.unwrap();
        let (author, _) = common::user_holding(app, "bg167f", &["access content"]).await;
        let name = format!("house_{}", &Uuid::now_v7().simple().to_string()[18..]);
        let owned = name.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(&owned).execute(&app.db).await;
            }
            app.state.content_types().invalidate(&owned);
        });
        let house = Self { app, name, author };
        house.with_fields(moderated, json!([])).await;
        house
    }

    /// Give the type its fields, and `more`.
    async fn with_fields(&self, moderated: bool, more: Value) {
        let mut fields = json!([
            {"field_name": "tagline", "label": "Tagline", "field_type": {"Text": {"max_length": null}}},
            {"field_name": "body", "label": "Body", "field_type": "TextLong"},
            {"field_name": "price", "label": "Price", "field_type": "Integer"},
            {"field_name": "booking", "label": "Booking", "field_type": "Link"},
            {"field_name": "map", "label": "Map", "field_type": "Link",
             "settings": {"translatable": true}}
        ]);
        // One of `more` stands for the field of its name.
        let fields = fields.as_array_mut().unwrap();
        for field in more.as_array().unwrap() {
            fields.retain(|f| f["field_name"] != field["field_name"]);
            fields.push(field.clone());
        }
        self.app
            .state
            .content_types()
            .replace(
                &self.name,
                "House",
                None,
                json!({"moderation": moderated, "fields": fields}),
            )
            .await
            .expect("save the type");
    }

    /// The farmhouse in English.
    fn item(&self, id: Uuid, changed: i64) -> Value {
        json!({
            "type": "item", "id": id, "item_type": self.name, "title": "The farmhouse",
            "author_id": self.author, "created": Y2014, "changed": changed, "language": "en",
            "fields": {
                "tagline": "Quiet", "price": 100,
                "body": {"value": "<p>Old stone</p>", "format": "filtered_html"},
                "booking": {"uri": "/book", "title": "Book"}
            }
        })
    }

    /// Its words in `language`.
    fn words(&self, id: Uuid, item: Uuid, language: &str, title: &str, changed: i64) -> Value {
        json!({
            "type": "translation", "id": id, "item_id": item, "language": language,
            "title": title, "author_id": self.author, "created": Y2015, "changed": changed,
            "fields": {
                "tagline": format!("{title}, tagline"),
                "body": {"value": format!("<p>{title}</p>"), "format": "filtered_html"}
            }
        })
    }

    /// A past version of an item or of a translation.
    fn past(&self, id: Uuid, of: Uuid, title: &str, created: i64) -> Value {
        json!({
            "type": "revision", "id": id, "item_id": of, "author_id": self.author,
            "title": title, "created": created, "log": format!("saved {created}"),
            "fields": {"tagline": format!("{title}, tagline")}
        })
    }

    /// The versions of the translation `id`, oldest first.
    async fn versions(&self, id: Uuid) -> Vec<Version> {
        sqlx::query_as(
            "SELECT r.id, r.title, r.fields, r.status, r.created, r.author_id AS author, r.log, \
                    r.moderation_state AS state, r.source_revision_id AS source, \
                    r.id = i.current_revision_id AS current \
             FROM item_revision r JOIN item i ON i.id = r.item_id \
             WHERE i.id = $1 ORDER BY r.created, r.id",
        )
        .bind(id)
        .fetch_all(&self.app.db)
        .await
        .unwrap()
    }

    /// Everything an import may write of `item` and its languages, with the
    /// transaction that wrote each row: the same again means nothing was.
    async fn everything(&self, item: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "WITH mine AS (SELECT id FROM item WHERE id = $1 OR host_id = $1) \
             SELECT 'item ' || i.id || ' ' || i.xmin::text || ' ' || i::text FROM item i \
              WHERE i.id IN (SELECT id FROM mine) \
             UNION ALL SELECT 'version ' || r.id || ' ' || r.xmin::text FROM item_revision r \
              WHERE r.item_id IN (SELECT id FROM mine) \
             UNION ALL SELECT 'reference ' || r.xmin::text || ' ' || r::text FROM item_reference r \
              WHERE r.source_id IN (SELECT id FROM mine) \
             UNION ALL SELECT 'queued ' || q.xmin::text || ' ' || q::text FROM search_index_queue q \
              WHERE q.item_id IN (SELECT id FROM mine) \
             ORDER BY 1",
        )
        .bind(item)
        .fetch_all(&self.app.db)
        .await
        .unwrap()
    }

    /// The title readers are shown of `item` in `language`.
    async fn shown(&self, item: Uuid, language: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT title FROM item_translation WHERE item_id = $1 AND language = $2",
        )
        .bind(item)
        .bind(language)
        .fetch_optional(&self.app.db)
        .await
        .unwrap()
    }

    /// Save the Italian of `item` on the site, as an editor does.
    async fn save(&self, item: Uuid, title: &str) {
        self.app
            .state
            .items()
            .translate(item, "it", title, &json!({"tagline": title}), &admin())
            .await
            .expect("save on the site");
    }

    /// Give the item `item` these values on the site.
    async fn change(&self, item: Uuid, fields: Value) {
        let update = trovato_kernel::models::UpdateItem {
            fields: Some(fields),
            ..serde_json::from_value(json!({})).unwrap()
        };
        let items = self.app.state.items();
        items.update(item, update, &admin()).await.unwrap().unwrap();
    }

    /// Hold the item `id` as somebody else does: with the process that does.
    async fn hold(&self, id: Uuid) -> (sqlx::Transaction<'static, sqlx::Postgres>, i32) {
        let mut other = self.app.db.begin().await.unwrap();
        let holder =
            sqlx::query_scalar("SELECT pg_backend_pid() FROM item WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut *other)
                .await
                .unwrap();
        (other, holder)
    }

    /// Go on with `importing` until it waits for `holder`.
    async fn waits_for(
        &self,
        holder: i32,
        importing: std::pin::Pin<&mut impl Future<Output = anyhow::Result<ImportReport>>>,
    ) {
        let mut importing = importing;
        loop {
            let waiting = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&self.app.db);
            tokio::select! {
                done = &mut importing => panic!("did not wait for the item: {done:?}"),
                waits = waiting => if waits.unwrap() { break },
            }
        }
    }

    /// Keep a draft of the Italian of `item` beside its published words.
    async fn draft(&self, item: Uuid, title: &str, moderated: bool) {
        let fields = json!({"tagline": title});
        let asked = if moderated {
            Request::State("draft")
        } else {
            Request::Status(0)
        };
        let save = trovato_kernel::content::TranslationSave {
            title,
            fields: &fields,
            asked,
            machine_draft: None,
            source: None,
            seen: Default::default(),
        };
        let (_, draft) = self
            .app
            .state
            .items()
            .translate_with(item, "it", save, &admin())
            .await
            .expect("save a draft");
        assert!(draft);
    }

    /// The latest words of `item` in Italian, as its editor goes on from them.
    async fn in_work(&self, item: Uuid) -> trovato_kernel::content::translation_drafts::InWork {
        let items = self.app.state.items();
        items
            .translation_in_work(item, "it")
            .await
            .unwrap()
            .unwrap()
    }

    /// What a visitor reads at `path`.
    async fn visit(&self, path: &str) -> String {
        let request = Get::get(path).body(Body::empty()).unwrap();
        let response = self.app.request(request).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024).await;
        String::from_utf8_lossy(&bytes.unwrap()).into_owned()
    }
}

/// A version as it is stored.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct Version {
    id: Uuid,
    title: String,
    fields: Value,
    status: i16,
    created: i64,
    author: Uuid,
    log: Option<String>,
    state: Option<String>,
    source: Option<Uuid>,
    current: bool,
}

fn titles(versions: &[Version]) -> Vec<(&str, i64, bool)> {
    let of = |v: &Version| (v.created, v.current);
    versions
        .iter()
        .map(|v| (v.title.as_str(), of(v).0, of(v).1))
        .collect()
}

/// The test the design names: an item and two languages, each with the history
/// it had, and the file again.
#[test]
fn a_file_with_an_item_and_two_languages_imports_once() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, first, now, it, it_first, it_now, fr] = std::array::from_fn(|_| Uuid::now_v7());
        let (translator, _) = common::user_holding(app, "bg167f_it", &["access content"]).await;
        let mut original = house.item(item, Y2017);
        original["revision_id"] = json!(now);
        let mut italian = house.words(it, item, "it", "Il casale", Y2016);
        italian["revision_id"] = json!(it_now);
        italian["revision_author_id"] = json!(translator);
        italian["log"] = json!("Corretto");
        italian["source_revision_id"] = json!(first);
        let mut before = house.past(it_first, it, "La cascina", Y2015);
        before["source_revision_id"] = json!(first);
        let lines = [
            original,
            house.past(first, item, "The barn", Y2014),
            italian,
            before,
            house.words(fr, item, "fr", "La ferme", Y2016),
        ];
        let report = imported(app, &lines).await;
        assert_eq!(report.of("translation").created, 2);
        assert_eq!(report.of("revision").created, 2);
        assert_eq!(report.changes(), 5);

        // The translation is the item the file names, on its original.
        let rows: Vec<(Uuid, String, i16, i64, i64, Uuid, i16)> = sqlx::query_as(
            "SELECT id, language::text, status, created, changed, author_id, kind FROM item \
             WHERE host_id = $1 ORDER BY language",
        )
        .bind(item)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let row = |id, language: &str| (id, language.to_string(), 1, Y2015, Y2016, house.author, 8);
        assert_eq!(rows, [row(fr, "fr"), row(it, "it")]);

        let versions = house.versions(it).await;
        assert_eq!(
            titles(&versions),
            [("La cascina", Y2015, false), ("Il casale", Y2016, true)]
        );
        assert_eq!([versions[0].id, versions[1].id], [it_first, it_now]);
        assert_eq!(versions[0].author, house.author);
        assert_eq!(versions[1].author, translator);
        assert_eq!(versions[1].log.as_deref(), Some("Corretto"));
        assert_eq!([versions[0].source, versions[1].source], [Some(first); 2]);
        // A file that does not say what the words were made from: the version of
        // the original there is, as with every other writer.
        assert_eq!(house.versions(fr).await[0].source, Some(now));

        // Readers have both languages, and the original's price in each.
        for (language, title) in [("it", "Il casale"), ("fr", "La ferme")] {
            let page = house.visit(&format!("/{language}/item/{item}")).await;
            assert!(page.contains(title), "{language}");
            assert!(page.contains(&format!("{title}, tagline")), "{language}");
        }

        let stored = house.everything(item).await;
        let again = imported(app, &lines).await;
        assert_eq!(again.changes(), 0, "{:?}", again.counts);
        assert_eq!(again.of("translation").unchanged, 2);
        assert_eq!(again.of("revision").unchanged, 2);
        assert_eq!(house.everything(item).await, stored);
    });
}

/// What an import drops or changes of a record on the way in does not make the
/// same record a change the next time: a fact that is the same in every
/// language, a link of which the title alone is translated, a value that is the
/// original's own, a value written another way than it is stored.
#[test]
fn words_that_are_stored_another_way_are_the_same_the_next_time() {
    run_test(async {
        let house = House::new(false).await;
        let phone = json!([
            {"field_name": "phone", "label": "Phone", "field_type": "Telephone",
             "settings": {"translatable": true}},
            {"field_name": "fax", "label": "Fax", "field_type": "Telephone"}
        ]);
        house.with_fields(false, phone).await;
        let [item, it, past] = std::array::from_fn(|_| Uuid::now_v7());
        let mut original = house.item(item, Y2016);
        original["fields"]["fax"] = json!("+39 055 123456");
        let mut italian = house.words(it, item, "it", "Il casale", Y2016);
        italian["fields"] = json!({
            "tagline": "Quiet", "price": 100, "phone": "+39 055 654321", "fax": "+39 055 123456",
            "booking": {"uri": "/book", "title": "Prenota", "new_tab": false},
            "map": {"uri": "/mappa", "title": ""}
        });
        let mut old = house.past(past, it, "La cascina", Y2015);
        // The price and the address of the link were others then.
        old["fields"] = json!({
            "tagline": "Tranquillo", "price": 90, "phone": "+39 055 654321",
            "booking": {"uri": "/old", "title": "Prenotare"}
        });
        let lines = [original, italian, old];
        assert_eq!(imported(house.app, &lines).await.changes(), 3);
        let versions = house.versions(it).await;
        assert_eq!(
            versions[0].fields["_words"],
            json!({"booking": {"title": "Prenotare"}})
        );
        assert_eq!(versions[0].fields.get("price"), None);
        let words = &versions[1].fields;
        assert_eq!(words["_words"], json!({"booking": {"title": "Prenota"}}));
        for shared in ["price", "booking", "fax"] {
            assert_eq!(words.get(shared), None, "{shared}");
        }
        assert_eq!(words["map"], json!({"uri": "/mappa"}));
        assert_eq!(words["phone"]["e164"], "+39055654321");

        let stored = house.everything(item).await;
        assert_eq!(imported(house.app, &lines).await.changes(), 0);
        assert_eq!(house.everything(item).await, stored);

        // The words alone, once the price has changed on the site.
        house.change(item, json!({"price": 120})).await;
        assert_eq!(imported(house.app, &lines[1..]).await.changes(), 0);
    });
}

/// A record over words that were edited on the site since: a later one makes a
/// version beside theirs, and an earlier one is refused, as an item's is.
#[test]
fn an_import_keeps_what_was_written_on_the_site() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let lines = [
            house.item(item, Y2016),
            house.words(it, item, "it", "Il casale", Y2016),
        ];
        imported(app, &lines).await;
        house.save(item, "La masseria").await;

        let stored = house.everything(item).await;
        let why = refused(app, &lines).await;
        assert!(why.contains(&it.to_string()), "{why}");
        assert!(why.contains("earlier"), "{why}");
        assert_eq!(house.everything(item).await, stored);

        let later = house.words(it, item, "it", "Il podere", Y2100);
        let report = imported(app, std::slice::from_ref(&later)).await;
        assert_eq!(report.of("translation").updated, 1);
        let versions = house.versions(it).await;
        let words: Vec<_> = versions
            .iter()
            .map(|v| (v.title.as_str(), v.current))
            .collect();
        assert_eq!(
            words,
            [
                ("Il casale", false),
                ("La masseria", false),
                ("Il podere", true)
            ]
        );
        assert_eq!(house.shown(item, "it").await.as_deref(), Some("Il podere"));
        assert_eq!(imported(app, &[later]).await.changes(), 0);
    });
}

/// A record with other dates and the same words says nothing of what the words
/// were made from, so the note that the original changed since stays.
#[test]
fn a_record_that_only_moves_a_date_does_not_say_that_the_words_fit() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, was, it] = std::array::from_fn(|_| Uuid::now_v7());
        let mut original = house.item(item, Y2015);
        original["revision_id"] = json!(was);
        let words = house.words(it, item, "it", "Il casale", Y2015);
        imported(app, &[original, words]).await;
        let mut changed = house.item(item, Y2016);
        changed["title"] = json!("The old farmhouse");
        let later = house.words(it, item, "it", "Il casale", Y2017);
        let report = imported(app, &[changed, later]).await;
        assert_eq!(report.changes(), 2);
        let versions = house.versions(it).await;
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[1].source, Some(was));
    });
}

/// On a type that is not moderated an import publishes its words, and a draft
/// that waits goes on waiting on top of them, whatever the ids of the file.
#[test]
fn a_draft_goes_on_waiting() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let words = house.words(it, item, "it", "Il casale", Y2016);
        imported(app, &[house.item(item, Y2016), words.clone()]).await;
        house.draft(item, "Una bozza", false).await;
        // The same words again, beside the draft.
        assert_eq!(imported(app, &[words]).await.changes(), 0);

        let mut later = house.words(it, item, "it", "Il podere", Y2100);
        // Sorts after every id the site makes.
        let last = Uuid::from_u128(u128::MAX - Uuid::now_v7().as_u128());
        later["revision_id"] = json!(last);
        imported(app, &[later]).await;
        assert_eq!(house.shown(item, "it").await.as_deref(), Some("Il podere"));
        let work = house.in_work(item).await;
        assert_eq!(work.latest().title, "Una bozza");
        assert_eq!(work.latest().status, 0);
        assert_eq!(house.versions(it).await.len(), 4);
    });
}

/// On a moderated type the workflow says what an import may do, as of an item:
/// a published record is in a published state, one that is not is a draft, a
/// change beside a waiting draft is refused, and somebody named with `--as`
/// who may not publish does not.
#[test]
fn an_import_follows_the_workflow() {
    run_test(async {
        let house = House::new(true).await;
        let app = house.app;
        let [item, it, fr] = std::array::from_fn(|_| Uuid::now_v7());
        let italian = house.words(it, item, "it", "Il casale", Y2016);
        let mut french = house.words(fr, item, "fr", "La ferme", Y2016);
        french["status"] = json!(0);
        let lines = [house.item(item, Y2016), italian.clone(), french];
        imported(app, &lines).await;
        let state = async |id| house.versions(id).await[0].state.clone();
        assert_eq!(state(it).await.as_deref(), Some("published"));
        assert_eq!(state(fr).await.as_deref(), Some("draft"));
        assert_eq!(house.shown(item, "fr").await, None);
        let page = house.visit(&format!("/fr/item/{item}")).await;
        assert!(!page.contains("La ferme"));

        house.draft(item, "Una bozza", true).await;
        let stored = house.everything(item).await;
        assert_eq!(imported(app, &lines).await.changes(), 0);
        let why = refused(app, &[house.words(it, item, "it", "Il podere", Y2100)]).await;
        assert!(why.contains("draft waiting"), "{why}");
        assert_eq!(house.everything(item).await, stored);

        // Somebody who may write drafts, and not publish.
        let may = [
            "access content",
            "use editorial transition create_new_draft",
            "use text format filtered_html",
        ];
        let (id, _) = common::user_holding(app, "bg167f_as", &may).await;
        let person = User::find_by_id(&app.db, id).await.unwrap().unwrap();
        let second = Uuid::now_v7();
        let of = |status: i16| {
            let mut words = house.words(Uuid::now_v7(), second, "it", "Il fienile", Y2016);
            words["status"] = json!(status);
            words
        };
        let mut original = house.item(second, Y2016);
        original["status"] = json!(0);
        imported(app, &[original]).await;
        let import_as_them = async |words: Value| {
            let operator = Operator::Person(Box::new(person.clone()));
            let text = file(&[words]);
            import_as(
                &app.state,
                text.as_bytes(),
                false,
                ImportOptions::default(),
                &operator,
            )
            .await
        };
        let why = import_as_them(of(1)).await.expect_err("may not publish");
        assert!(format!("{why:#}").contains("workflow"), "{why:#}");
        assert_eq!(import_as_them(of(0)).await.unwrap().changes(), 1);
    });
}

/// Every record that cannot be stored as it says fails with what is wrong, and
/// nothing of its file is written.
#[test]
fn a_record_that_cannot_be_stored_is_refused_by_name() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, other, it, comment] = std::array::from_fn(|_| Uuid::now_v7());
        imported(
            app,
            &[
                house.item(item, Y2016),
                house.item(other, Y2016),
                house.words(it, item, "it", "Il casale", Y2016),
                json!({"type": "comment", "id": comment, "item_id": other,
                       "author_id": house.author, "body": "Lovely", "created": Y2016,
                       "changed": Y2016}),
            ],
        )
        .await;
        let current = house.versions(it).await[0].id;
        let nowhere = Uuid::now_v7();
        let fresh = || house.words(Uuid::now_v7(), other, "it", "Il fienile", Y2016);
        let with = |key: &str, value: Value| {
            let mut words = fresh();
            words[key] = value;
            words
        };
        let field = |name: &str, value: Value| {
            let mut words = fresh();
            words["fields"][name] = value;
            words
        };
        let id = it.to_string();
        let cases: Vec<(Value, Vec<&str>)> = vec![
            (with("language", json!("xx")), vec!["'xx'", "languages"]),
            (with("language", json!("en")), vec!["own language"]),
            (with("item_id", json!(nowhere)), vec!["does not exist"]),
            (
                with("item_id", json!(comment)),
                vec!["comment is not translated"],
            ),
            (with("item_id", json!(it)), vec!["is not translated"]),
            (with("title", json!(" ")), vec!["title"]),
            (with("title", json!("a".repeat(256))), vec!["255"]),
            (with("status", json!(2)), vec!["status"]),
            (with("changed", json!(Y2014)), vec!["before created"]),
            (
                with("author_id", json!(nowhere)),
                vec!["author_id", "not a user"],
            ),
            (with("fields", json!(["no"])), vec!["fields"]),
            (with("stage", json!("spring")), vec!["stage"]),
            (
                with("source_revision_id", json!(current)),
                vec!["source_revision_id", "version of item"],
            ),
            // What is the same in every language, with another value.
            (
                field("price", json!(90)),
                vec!["price", "same in every language"],
            ),
            (
                field("booking", json!({"uri": "/other", "title": "Prenota"})),
                vec!["booking", "title"],
            ),
            (
                field("taglin", json!("Tranquillo")),
                vec!["taglin", "no field"],
            ),
            (
                field("_words", json!({"booking": {"title": "Prenota"}})),
                vec!["_words"],
            ),
            // The checks of an item's values.
            (
                field("body", json!({"value": "x", "format": "no_such"})),
                vec!["Body", "no_such"],
            ),
            (field("tagline", json!({"a": [1]})), vec!["Tagline"]),
            (
                field("map", json!({"uri": "javascript:alert(1)"})),
                vec!["Map"],
            ),
            (field("map", json!({"target_item": nowhere})), vec!["Map"]),
            // Ids: this one is the Italian of another item, that one no
            // translation, and an item has one translation into a language.
            (with("id", json!(it)), vec![&id, "keeps its item"]),
            (
                house.words(it, item, "fr", "La ferme", Y2017),
                vec![&id, "keeps its item"],
            ),
            (with("id", json!(other)), vec!["is not a translation"]),
            (with("id", json!(Uuid::nil())), vec!["nil"]),
            (
                house.words(Uuid::now_v7(), item, "it", "Il podere", Y2017),
                vec![&id, "already has"],
            ),
            // A version id that is taken.
            (with("revision_id", json!(current)), vec!["already stored"]),
            // What an item's line may not do to a translation.
            (
                json!({"type": "delete", "kind": "item", "id": it}),
                vec!["is a translation"],
            ),
        ];
        let stored = (house.everything(item).await, house.everything(other).await);
        for (line, words) in cases {
            let good = house.words(Uuid::now_v7(), other, "fr", "La grange", Y2016);
            let why = refused(app, &[good, line.clone()]).await;
            for word in words {
                assert!(why.contains(word), "{line}: {why:?} names {word:?}");
            }
        }
        let now = (house.everything(item).await, house.everything(other).await);
        assert_eq!(now, stored);
    });
}

/// The words of a language saved on the site are not deleted for good by a line
/// that deletes an item, nor changed by one that writes an item.
#[test]
fn a_line_about_an_item_does_not_reach_a_translation() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let item = Uuid::now_v7();
        imported(app, &[house.item(item, Y2016)]).await;
        house.save(item, "Il casale").await;
        let it = house.in_work(item).await.id;
        let stored = house.everything(item).await;
        let mut line = house.item(it, Y2100);
        line["language"] = json!("it");
        for line in [line, json!({"type": "delete", "kind": "item", "id": it})] {
            // Refused or not, what counts is what is left.
            let _ = run(app, &[line]).await;
            assert_eq!(house.everything(item).await, stored);
        }
    });
}

/// A language saved on the site gets a history from a file too, held to the
/// fields of its original.
#[test]
fn a_translation_written_on_the_site_gets_its_history() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let item = Uuid::now_v7();
        imported(app, &[house.item(item, Y2016)]).await;
        house.save(item, "Il casale").await;
        let it = house.in_work(item).await.id;
        let mut old = house.past(Uuid::now_v7(), it, "La cascina", Y2015);
        old["fields"]["price"] = json!(90);
        assert_eq!(imported(app, &[old]).await.changes(), 1);
        let versions = house.versions(it).await;
        assert_eq!(versions.len(), 2);
        assert_eq!(
            versions[0].fields,
            json!({"tagline": "La cascina, tagline"})
        );
    });
}

/// An item's own revision was made from nothing.
#[test]
fn only_a_translations_revision_says_what_it_was_made_from() {
    run_test(async {
        let house = House::new(false).await;
        let item = Uuid::now_v7();
        let mut past = house.past(Uuid::now_v7(), item, "The barn", Y2014);
        past["source_revision_id"] = json!(Uuid::now_v7());
        let why = refused(house.app, &[house.item(item, Y2016), past]).await;
        // Not the error of a key that the record does not have, which names it too.
        assert!(
            why.contains(&format!("item {item} is no translation")),
            "{why}"
        );
    });
}

/// Another site's item gets no words, and another site's translation is not
/// changed, taken off the site or given a history.
#[test]
fn another_sites_translations_are_out_of_reach() {
    run_test(async {
        use trovato_kernel::tenant_scope::{Scope, scope};
        let house = House::new(false).await;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let words = house.words(it, item, "it", "Il casale", Y2016);
        imported(house.app, &[house.item(item, Y2016), words]).await;
        let stored = house.everything(item).await;
        for line in [
            house.words(Uuid::now_v7(), item, "fr", "La ferme", Y2017),
            house.words(it, item, "it", "Il podere", Y2017),
            house.past(Uuid::now_v7(), it, "La cascina", Y2015),
            json!({"type": "delete", "kind": "translation", "id": it}),
        ] {
            let elsewhere = Scope {
                tenant: Uuid::now_v7(),
                network_host: false,
            };
            let why = scope(elsewhere, refused(house.app, &[line])).await;
            assert!(why.contains("another site"), "{why}");
        }
        assert_eq!(house.everything(item).await, stored);
    });
}

/// The words may come in a file of their own, after the item's, and name an
/// item that a later line brings, as an item may. They do not come before the
/// item they are of.
#[test]
fn a_translation_comes_after_its_item() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it, later] = std::array::from_fn(|_| Uuid::now_v7());
        let mut words = house.words(it, item, "it", "Il casale", Y2016);
        words["fields"]["map"] = json!({"target_item": later});
        let why = refused(app, std::slice::from_ref(&words)).await;
        assert!(why.contains("earlier line"), "{why}");
        let why = refused(
            app,
            &[
                house.item(item, Y2016),
                house.past(later, it, "La cascina", Y2015),
            ],
        )
        .await;
        assert!(why.contains("earlier line"), "{why}");

        imported(app, &[house.item(item, Y2016)]).await;
        sqlx::query("DELETE FROM search_index_queue WHERE item_id = $1")
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();
        let why = run(app, std::slice::from_ref(&words))
            .await
            .expect_err("names nothing");
        assert!(format!("{why:#}").contains("Map"), "{why:#}");
        let lines = [words, house.item(later, Y2016)];
        assert_eq!(imported(app, &lines).await.changes(), 2);
        let targets: Vec<Uuid> =
            sqlx::query_scalar("SELECT target_id FROM item_reference WHERE source_id = $1")
                .bind(it)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(targets, [later]);
        // The page that changed is the original's: the static search index
        // reads it again.
        let queued: Vec<Uuid> =
            sqlx::query_scalar("SELECT item_id FROM search_index_queue WHERE item_id = ANY($1)")
                .bind([item, it])
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(queued, [item]);
    });
}

/// The history of a language is written once, under the words there are, and
/// keeps the words of a field the type has no more.
#[test]
fn a_languages_history_is_never_rewritten_and_never_the_newest() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it, now] = std::array::from_fn(|_| Uuid::now_v7());
        let mut words = house.words(it, item, "it", "Il casale", Y2016);
        words["revision_id"] = json!(now);
        imported(app, &[house.item(item, Y2016), words.clone()]).await;

        let newer = house.past(Uuid::now_v7(), it, "Il podere", Y2017);
        let why = refused(app, &[newer]).await;
        assert!(why.contains("newer"), "{why}");
        // Of the same second, it would be taken for a draft that waits.
        let last = Uuid::from_u128(u128::MAX - Uuid::now_v7().as_u128());
        let why = refused(app, &[house.past(last, it, "Il podere", Y2016)]).await;
        assert!(why.contains("same time"), "{why}");

        let mut old = house.past(Uuid::now_v7(), it, "La cascina", Y2015);
        old["status"] = json!(0);
        old["fields"]["motto"] = json!("Pietra e vino");
        assert_eq!(imported(app, std::slice::from_ref(&old)).await.changes(), 1);
        let versions = house.versions(it).await;
        assert_eq!(
            titles(&versions),
            [("La cascina", Y2015, false), ("Il casale", Y2016, true)]
        );
        assert_eq!(versions[0].status, 0);
        assert_eq!(versions[0].fields["motto"], "Pietra e vino");
        // Not said, not known.
        assert_eq!(versions[0].source, None);
        assert_eq!(house.shown(item, "it").await.as_deref(), Some("Il casale"));
        assert_eq!(house.in_work(item).await.waiting, None);
        assert_eq!(imported(app, std::slice::from_ref(&old)).await.changes(), 0);

        old["title"] = json!("La baita");
        let why = refused(app, &[old]).await;
        assert!(why.contains("never rewritten"), "{why}");

        // Going back to it brings its words back.
        let items = app.state.items();
        items
            .revert_translation(item, "it", versions[0].id, &admin())
            .await
            .expect("go back");
        assert_eq!(house.in_work(item).await.latest().title, "La cascina");
    });
}

/// `status` 0, and a `delete` of a translation, take the language off the site
/// and keep its words. A `delete` of the item takes its languages with it.
#[test]
fn a_file_takes_a_language_off_the_site_and_keeps_its_words() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it, fr] = std::array::from_fn(|_| Uuid::now_v7());
        let french = house.words(fr, item, "fr", "La ferme", Y2016);
        let lines = [
            house.item(item, Y2016),
            house.words(it, item, "it", "Il casale", Y2016),
            french.clone(),
        ];
        imported(app, &lines).await;

        let gone = json!({"type": "delete", "kind": "translation", "id": it});
        let report = imported(app, std::slice::from_ref(&gone)).await;
        assert_eq!(report.of("translation").deleted, 1);
        assert_eq!(house.shown(item, "it").await, None);
        let versions = house.versions(it).await;
        assert_eq!(versions.len(), 2);
        assert_eq!(
            (versions[1].title.as_str(), versions[1].status),
            ("Il casale", 0)
        );
        let report = imported(app, &[gone]).await;
        assert_eq!(report.of("translation").unchanged, 1);
        let nobody = json!({"type": "delete", "kind": "translation", "id": Uuid::now_v7()});
        assert_eq!(imported(app, &[nobody]).await.changes(), 0);
        let wrong = json!({"type": "delete", "kind": "translation", "id": item});
        assert!(
            refused(app, &[wrong])
                .await
                .contains("is not a translation")
        );

        let mut off = french;
        off["status"] = json!(0);
        off["changed"] = json!(Y2017);
        assert_eq!(imported(app, std::slice::from_ref(&off)).await.changes(), 1);
        assert_eq!(house.shown(item, "fr").await, None);
        assert_eq!(imported(app, &[off]).await.changes(), 0);

        let all = json!({"type": "delete", "kind": "item", "id": item});
        assert_eq!(imported(app, &[all]).await.changes(), 1);
        assert_eq!(house.everything(item).await, Vec::<String>::new());
        assert_eq!(house.versions(it).await, []);
    });
}

/// A dry run says what the file would do, and writes nothing.
#[test]
fn a_dry_run_of_translations_writes_nothing() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        imported(app, &[house.item(item, Y2016)]).await;
        let stored = house.everything(item).await;
        let lines = [
            house.words(it, item, "it", "Il casale", Y2016),
            house.past(Uuid::now_v7(), it, "La cascina", Y2015),
        ];
        let report = import(&app.state, file(&lines).as_bytes(), true)
            .await
            .unwrap();
        assert!(report.dry_run);
        assert_eq!(report.of("translation").created, 1);
        assert_eq!(report.of("revision").created, 1);
        assert!(
            report
                .lines()
                .iter()
                .any(|l| l.contains("translation: 1 created"))
        );
        assert_eq!(house.everything(item).await, stored);
    });
}

/// Every line about a translation holds the original first, as every writer
/// does: in the other order an import and a save would each hold what the other
/// needs.
#[test]
fn an_import_holds_an_item_before_its_translation() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let words = house.words(it, item, "it", "Il casale", Y2016);
        imported(app, &[house.item(item, Y2016), words]).await;
        for line in [
            house.words(it, item, "it", "Il podere", Y2017),
            house.past(Uuid::now_v7(), it, "La cascina", Y2015),
            json!({"type": "delete", "kind": "translation", "id": it}),
        ] {
            let (mut other, holder) = house.hold(item).await;
            let lines = [line];
            let mut importing = std::pin::pin!(run(app, &lines));
            house.waits_for(holder, importing.as_mut()).await;
            let free = sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE NOWAIT")
                .bind(it)
                .execute(&mut *other)
                .await;
            other.rollback().await.unwrap();
            let report = importing.await;
            free.unwrap_or_else(|e| panic!("{}: the translation is held: {e}", lines[0]));
            assert_eq!(report.expect("imports").changes(), 1);
        }
    });
}

/// A person deletes a language for good while an import that brings an old
/// version of it waits for the item: there is no history to add to then, and the
/// old words do not come up as the published ones.
#[test]
fn an_old_version_does_not_bring_a_deleted_language_back() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let words = house.words(it, item, "it", "Il casale", Y2016);
        imported(app, &[house.item(item, Y2016), words]).await;
        let (mut other, holder) = house.hold(item).await;
        let lines = [house.past(Uuid::now_v7(), it, "La cascina", Y2015)];
        let mut importing = std::pin::pin!(run(app, &lines));
        house.waits_for(holder, importing.as_mut()).await;
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(it)
            .execute(&mut *other)
            .await
            .unwrap();
        other.commit().await.unwrap();
        let done = importing.await;
        assert_eq!(house.shown(item, "it").await, None);
        assert_eq!(house.versions(it).await, []);
        let why = format!("{:#}", done.expect_err("nothing to add it to"));
        assert!(why.contains("does not exist"), "{why}");
    });
}

/// What the item's link is called today is not what a record is compared by: a
/// record without a title for it is the same one after the item's got one, or
/// lost it.
#[test]
fn a_title_the_item_gets_or_loses_does_not_change_a_record() {
    run_test(async {
        for (then, later) in [(None, Some("Book")), (Some("Book"), None)] {
            let house = House::new(false).await;
            let app = house.app;
            let link = |title: Option<&str>| match title {
                Some(title) => json!({"uri": "/book", "title": title}),
                None => json!({"uri": "/book"}),
            };
            let [item, it, now, old] = std::array::from_fn(|_| Uuid::now_v7());
            let mut original = house.item(item, Y2016);
            original["fields"]["booking"] = link(then);
            let mut words = house.words(it, item, "it", "Il casale", Y2016);
            words["revision_id"] = json!(now);
            words["fields"]["booking"] = link(None);
            let mut past = house.past(old, it, "La cascina", Y2015);
            past["fields"]["booking"] = link(None);
            let lines = [original, words, past];
            assert_eq!(imported(app, &lines).await.changes(), 3);

            house.change(item, json!({"booking": link(later)})).await;
            let stored = house.everything(item).await;
            for line in &lines[1..] {
                let again = imported(app, std::slice::from_ref(line)).await;
                assert_eq!(again.changes(), 0, "{then:?} to {later:?}: {line}");
                assert_eq!(again.warnings, Vec::<String>::new());
            }
            assert_eq!(house.everything(item).await, stored);

            // Another title than the stored one is another version.
            let mut titled = past_of(&lines[2], Uuid::now_v7());
            titled["fields"]["booking"] = link(Some("Prenota"));
            imported(app, std::slice::from_ref(&titled)).await;
            titled["fields"]["booking"] = link(Some("Riserva"));
            let why = refused(app, &[titled]).await;
            assert!(why.contains("never rewritten"), "{why}");
        }
    });
}

/// `line` under another id.
fn past_of(line: &Value, id: Uuid) -> Value {
    let mut line = line.clone();
    line["id"] = json!(id);
    line
}

/// The title that a language had for a link which the item did not have at the
/// time is kept, and the record that says nothing of it stays the same when the
/// item has the link again.
#[test]
fn a_title_kept_for_the_item_does_not_change_a_record() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let mut words = house.words(it, item, "it", "Il casale", Y2016);
        words["fields"]["booking"] = json!({"uri": "/book", "title": "Prenota"});
        imported(app, &[house.item(item, Y2016), words]).await;
        house.change(item, json!({"booking": null})).await;
        let mut later = house.words(it, item, "it", "Il podere", Y2017);
        later["revision_id"] = json!(Uuid::now_v7());
        imported(app, std::slice::from_ref(&later)).await;
        house
            .change(item, json!({"booking": {"uri": "/book", "title": "Book"}}))
            .await;
        let stored = house.everything(item).await;
        assert_eq!(imported(app, &[later]).await.changes(), 0);
        assert_eq!(house.everything(item).await, stored);
    });
}

/// A field that is translated since: the line that has a value of it which was
/// left out is the same line, and the import says that the value is not there.
#[test]
fn a_field_that_is_translated_since_does_not_change_a_record() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it, now, old] = std::array::from_fn(|_| Uuid::now_v7());
        let mut words = house.words(it, item, "it", "Il casale", Y2016);
        words["revision_id"] = json!(now);
        words["fields"]["price"] = json!(100);
        let mut past = house.past(old, it, "La cascina", Y2015);
        past["fields"]["price"] = json!(90);
        let lines = [house.item(item, Y2016), words, past];
        imported(app, &lines).await;
        let price = json!([{"field_name": "price", "label": "Price", "field_type": "Integer",
                            "settings": {"translatable": true}}]);
        house.with_fields(false, price).await;
        let stored = house.everything(item).await;
        for line in &lines[1..] {
            let again = imported(app, std::slice::from_ref(line)).await;
            assert_eq!(again.changes(), 0, "{line}");
            let [warning] = &again.warnings[..] else {
                panic!("one warning: {:?}", again.warnings)
            };
            assert!(warning.contains("line 1:"), "{warning}");
            assert!(warning.contains("'price'"), "{warning}");
        }
        assert_eq!(house.everything(item).await, stored);
    });
}

/// A past version's own value of a field that is the same in every language is
/// not kept, and the import says so, by line and field; not of the value that the
/// item has, and in one message for many lines.
#[test]
fn a_value_that_a_past_version_cannot_keep_is_named() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        let mut lines = vec![
            house.item(item, Y2016),
            house.words(it, item, "it", "Il casale", Y2016),
        ];
        let past = |created: i64, price: i64, uri: &str| {
            let mut past = house.past(Uuid::now_v7(), it, "La cascina", created);
            past["fields"]["price"] = json!(price);
            past["fields"]["booking"] = json!({"uri": uri, "title": "Prenota"});
            past
        };
        lines.push(past(Y2015, 100, "/book"));
        assert_eq!(imported(app, &lines).await.warnings, Vec::<String>::new());

        let mut lines = vec![past(Y2015 + 1, 90, "/old")];
        lines.extend((2..=13).map(|n| past(Y2015 + n, 90, "/book")));
        let report = imported(app, &lines).await;
        assert_eq!(report.of("revision").created, 13);
        let [both, price] = &report.warnings[..] else {
            panic!("two warnings: {:?}", report.warnings)
        };
        assert!(both.contains("line 1:"), "{both}");
        assert!(both.contains("'booking', 'price'"), "{both}");
        assert!(
            price.contains("lines 2, 3, 4, 5, 6, 7, 8, 9, 10, 11 and 2 more:"),
            "{price}"
        );
        assert!(!price.contains("booking"), "{price}");
        // Said when it is written.
        assert_eq!(imported(app, &lines).await.warnings, Vec::<String>::new());
    });
}

/// Retention and `item revision-delete` take a version of the item that words
/// say they were made from. Words that are stored already are not asked about it.
#[test]
fn a_source_that_is_gone_does_not_change_a_record() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, was, it] = std::array::from_fn(|_| Uuid::now_v7());
        let mut words = house.words(it, item, "it", "Il casale", Y2016);
        let mut past = house.past(Uuid::now_v7(), it, "La cascina", Y2015);
        for line in [&mut words, &mut past] {
            line["source_revision_id"] = json!(was);
        }
        let lines = [
            house.item(item, Y2016),
            house.past(was, item, "The barn", Y2014),
            words.clone(),
            past.clone(),
        ];
        imported(app, &lines).await;
        sqlx::query("DELETE FROM item_revision WHERE id = $1")
            .bind(was)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(
            imported(app, &[words.clone(), past.clone()])
                .await
                .changes(),
            0
        );

        // What is written says something that is there.
        words["changed"] = json!(Y2017);
        for line in [words, past_of(&past, Uuid::now_v7())] {
            let why = refused(app, &[line]).await;
            assert!(why.contains("is not a version of item"), "{why}");
        }
    });
}

/// An old version from another site is kept, as an item's is: the days the item
/// keeps its versions are for those that are made here, or the next cron would
/// take the history away and the next import bring it back.
#[test]
fn an_imported_history_does_not_expire() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let [item, it] = std::array::from_fn(|_| Uuid::now_v7());
        imported(app, &[house.item(item, Y2016)]).await;
        sqlx::query("UPDATE item SET retention_days = 30 WHERE id = $1")
            .bind(item)
            .execute(&app.db)
            .await
            .unwrap();
        let lines = [
            house.words(it, item, "it", "Il casale", Y2016),
            house.past(Uuid::now_v7(), it, "La cascina", Y2015),
        ];
        imported(app, &lines).await;
        let kept: Vec<Option<i32>> = sqlx::query_scalar(
            "SELECT retention_days FROM item_revision WHERE item_id = $1 ORDER BY created",
        )
        .bind(it)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(kept, [None, Some(30)]);
    });
}

/// Imported words are not a machine's draft, whatever they replace; a record that
/// only moves a date says nothing of who wrote them.
#[test]
fn imported_words_are_no_machine_draft() {
    run_test(async {
        let house = House::new(false).await;
        let app = house.app;
        let item = Uuid::now_v7();
        imported(app, &[house.item(item, Y2016)]).await;
        let fields = json!({"tagline": "Bozza"});
        let save = trovato_kernel::content::TranslationSave {
            title: "Bozza",
            fields: &fields,
            asked: Request::Unnamed,
            machine_draft: Some(true),
            source: None,
            seen: Default::default(),
        };
        let items = app.state.items();
        items
            .translate_with(item, "it", save, &admin())
            .await
            .unwrap();
        let it = house.in_work(item).await.id;
        let mut words = house.words(it, item, "it", "Bozza", Y2100);
        words["fields"] = fields.clone();
        assert_eq!(imported(app, &[words.clone()]).await.changes(), 1);
        assert!(items.is_machine_draft(item, "it").await, "the same words");
        words["fields"]["tagline"] = json!("Tranquillo");
        words["changed"] = json!(Y2100 + 1);
        assert_eq!(imported(app, &[words]).await.changes(), 1);
        assert!(!items.is_machine_draft(item, "it").await, "other words");
    });
}
