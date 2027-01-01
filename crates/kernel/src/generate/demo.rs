//! `trovato generate --demo themes`: the seven demo sites every theme's
//! screenshots and accessibility checks read (`docs/design/themes.md`, "Demo
//! content (part (f))").
//!
//! The words are `assets/demo/themes.toml`; the photos sit beside it, with
//! where each came from in `SOURCES.md`. Every account, file, post and comment
//! id, and each site's tenant id, is derived from its name in that file and
//! every date is written there, so the same file always writes the same rows,
//! but for a `recent` site's dates, moved whole days to the current week.
//! The sites are made by `create_site_with_id`, the path `trovato site create`
//! takes, with those ids.
//!
//! The posts are `demo_post` items, a network type only this command creates:
//! the blog type's body and tags, plus the fields themes read when a type has
//! them (`field_image`, `field_place`, `field_conditions`, `field_position`).
//! A post with a `price` is a `price` item instead (a body and `field_price`),
//! the rows of a venue's price list.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

use crate::content::translation::{Source, TranslationChange, TranslationWrite};
use crate::content::translation_drafts::Asked;
use crate::display::lens::{self, LabelPosition, LensField};
use crate::file::service::{FileStatus, MetadataChoice, StoreFile};
use crate::models::tile_store::TileRow;
use crate::state::AppState;

/// The demos `--demo` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Demo {
    /// Seven sites for the themes: a sailing log, a family journal, kernel
    /// news, photography, a magazine, a farm stay and a project with its
    /// manual.
    Themes,
}

/// The item type of every demo post.
pub const ITEM_TYPE: &str = "demo_post";

/// The item type of a price list's rows.
pub const PRICE_TYPE: &str = "price";

/// Every demo site's host is `<machine name>.demo.test`.
pub const BASE_DOMAIN: &str = "demo.test";

/// A position: decimal latitude, a comma, decimal longitude, each in range.
const POSITION_PATTERN: &str =
    r"-?(90(\.0+)?|[1-8]?[0-9](\.[0-9]+)?), ?-?(180(\.0+)?|(1[0-7][0-9]|[1-9]?[0-9])(\.[0-9]+)?)";

/// The demo's people, sites and posts, as `themes.toml` writes them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Content {
    person: Vec<Person>,
    /// Alt text by photo file name.
    alt: BTreeMap<String, String>,
    /// Menus every site has, but for one that writes its own of that name.
    menu: Vec<Menu>,
    site: Vec<Site>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Person {
    name: String,
    display_name: String,
    avatar: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Site {
    machine_name: String,
    name: String,
    /// The first owns the site; the rest are its authors.
    authors: Vec<String>,
    #[serde(default)]
    categories: Vec<String>,
    /// The label of a sidebar tile listing the categories, each linked to
    /// its first post, with how many posts it holds (the log's trip index).
    index: Option<String>,
    slogan: Option<String>,
    /// The site's `venue` variable (`theme::venue`), as written.
    venue: Option<toml::Value>,
    /// Its posts move by whole days so the newest is from yesterday: a
    /// news site's "this week" is the current one.
    #[serde(default)]
    recent: bool,
    post: Vec<Post>,
    /// Config menus, each link's parent named by its path.
    #[serde(default)]
    menu: Vec<Menu>,
    /// Tiles, placed as a theme places its own.
    #[serde(default)]
    tile: Vec<crate::theme::default_tiles::DefaultTile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Post {
    title: String,
    author: String,
    /// `YYYY-MM-DD HH:MM`, UTC.
    date: String,
    #[serde(default = "english")]
    language: String,
    body: String,
    image: Option<String>,
    place: Option<String>,
    conditions: Option<String>,
    position: Option<String>,
    category: Option<String>,
    #[serde(default)]
    sticky: bool,
    /// On the front page's list; a page or a gallery photo is not.
    #[serde(default = "yes")]
    promote: bool,
    /// Makes the post a `price` item.
    price: Option<String>,
    /// A path the post is also at, in every language the demo has.
    alias: Option<String>,
    /// The body's text format.
    #[serde(default = "filtered_html")]
    format: String,
    /// Block editor content, `[{ type, data }]`, drawn after the body.
    blocks: Option<serde_json::Value>,
    /// Its Italian translation, written when the site has the translations
    /// table.
    it: Option<Translation>,
    #[serde(default)]
    comment: Vec<Comment>,
}

/// A post's title and body in another language.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Translation {
    title: String,
    body: String,
}

/// A config menu: its links in order, top level first under each parent.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Menu {
    name: String,
    link: Vec<MenuLink>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuLink {
    title: String,
    path: String,
    /// The path of the link it sits under.
    parent: Option<String>,
}

/// A comment, in thread order: a reply follows the comment it answers, one
/// level deeper.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Comment {
    by: String,
    #[serde(default)]
    depth: i16,
    subject: Option<String>,
    text: String,
}

fn english() -> String {
    "en".to_string()
}

fn yes() -> bool {
    true
}

fn filtered_html() -> String {
    "filtered_html".to_string()
}

/// The id of the demo row `key` names.
fn id(key: &str) -> Uuid {
    let digest = Sha256::digest(format!("demo:themes:{key}"));
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

/// The tenant id of the demo site `machine_name`, the same on every run.
pub fn tenant_id(machine_name: &str) -> Uuid {
    id(&format!("tenant:{machine_name}"))
}

fn timestamp(date: &str) -> Result<i64> {
    Ok(
        chrono::NaiveDateTime::parse_from_str(date, "%Y-%m-%d %H:%M")
            .with_context(|| format!("{date:?} is not YYYY-MM-DD HH:MM"))?
            .and_utc()
            .timestamp(),
    )
}

/// The seconds, whole days, that move the newest of `posts` to the day
/// before `today`.
fn recent_shift(posts: &[Post], today: chrono::NaiveDate) -> Result<i64> {
    let newest = posts
        .iter()
        .map(|p| p.date.as_str())
        .max()
        .unwrap_or_default();
    let day = chrono::DateTime::from_timestamp(timestamp(newest)?, 0)
        .context("a post date out of range")?
        .date_naive();
    Ok((today - day - chrono::Duration::days(1)).num_seconds())
}

/// The fields of `demo_post`.
pub fn fields() -> Vec<FieldDefinition> {
    let text = |name: &str, label: &str, max: usize, constraints: serde_json::Value| {
        let mut field = FieldDefinition::new(
            name,
            FieldType::Text {
                max_length: Some(max),
            },
        )
        .label(label);
        field.settings = serde_json::json!({ "constraints": constraints });
        field
    };
    // The demo's pictures are files (`generate`), as sites of 1.x have them.
    #[allow(deprecated)]
    let image = FieldType::File;
    vec![
        FieldDefinition::new("field_body", FieldType::TextLong)
            .required()
            .label("Body"),
        FieldDefinition::new("field_blocks", FieldType::Blocks).label("Blocks"),
        FieldDefinition::new("field_image", image).label("Image"),
        text("field_place", "Place", 120, serde_json::json!({})),
        text("field_conditions", "Conditions", 60, serde_json::json!({})),
        text(
            "field_position",
            "Position",
            40,
            serde_json::json!({ "pattern": POSITION_PATTERN }),
        ),
        FieldDefinition::new("field_tags", FieldType::CategoryReference("tags".into()))
            .cardinality(-1)
            .label("Category"),
    ]
}

/// The fields of `price`.
pub fn price_fields() -> Vec<FieldDefinition> {
    vec![
        FieldDefinition::new("field_body", FieldType::TextLong)
            .required()
            .label("Description"),
        FieldDefinition::new(
            "field_price",
            FieldType::Text {
                max_length: Some(40),
            },
        )
        .required()
        .label("Price"),
    ]
}

/// Seed `demo` from the files in `assets` into `state`'s database. Every
/// account's password is `password`; `demo_admin` administers the network.
pub async fn seed(
    state: &AppState,
    demo: Demo,
    assets: &Path,
    password: &str,
    network_host: Option<&str>,
) -> Result<super::GenerateReport> {
    let pool = state.db();
    if password.chars().count() < 12 {
        bail!("--admin-password must be at least 12 characters");
    }
    let wanted = serde_json::json!({ "demo": demo });
    if super::already_generated(pool, &wanted).await? {
        return Ok(super::GenerateReport {
            already_present: true,
            ..super::GenerateReport::default()
        });
    }
    let path = assets.join("themes.toml");
    let content: Content = toml::from_str(
        &std::fs::read_to_string(&path)
            .with_context(|| format!("reading {} (run from a checkout)", path.display()))?,
    )
    .with_context(|| format!("parsing {}", path.display()))?;
    let definitions = fields();
    let mut report = super::GenerateReport::default();
    let started = std::time::Instant::now();

    let hash = crate::models::user::hash_password(password)?;
    let mut tx = pool.begin().await?;
    let people = content
        .person
        .iter()
        .map(|p| (p.name.as_str(), p.display_name.as_str(), false));
    for (name, display_name, admin) in people.chain([("demo_admin", "Demo administrator", true)]) {
        sqlx::query(
            "INSERT INTO users (id, name, display_name, pass, mail, status, created, \
             pass_changed) VALUES ($1, $2, $3, $4, $2 || '@example.invalid', 1, to_timestamp(1672531200), NOW()) \
             RETURNING create_profiles(ARRAY[id])",
        )
        .bind(id(&format!("user:{name}")))
        .bind(name)
        .bind(display_name)
        .bind(&hash)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("writing the account {name}"))?;
        if admin {
            sqlx::query(
                "INSERT INTO user_roles (user_id, role_id) \
                 SELECT $1, id FROM roles WHERE is_admin AND tenant_id IS NULL AND name = 'administrator'",
            )
            .bind(id(&format!("user:{name}")))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("giving {name} the administrator role"))?;
        }
    }
    let created = crate::services::user::account_created_event(Uuid::nil(), None, "generate", true);
    // The database was empty, so these are exactly the accounts written above.
    crate::audit::record_for_each_account(
        &mut tx,
        &created,
        "SELECT id FROM users WHERE id NOT IN (SELECT ur.user_id FROM user_roles ur \
         JOIN roles r ON r.id = ur.role_id WHERE r.is_admin) \
         AND id <> '00000000-0000-0000-0000-000000000000' ORDER BY 1",
    )
    .await?;
    crate::audit::record_for_each_account(
        &mut tx,
        &created.detail("admin", true),
        "SELECT ur.user_id FROM user_roles ur JOIN roles r ON r.id = ur.role_id \
         WHERE r.is_admin ORDER BY 1",
    )
    .await?;
    for (code, label) in [("it", "Italiano"), ("el", "Ελληνικά")] {
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ($1, $2, 1, false, 'ltr') ON CONFLICT (id) DO NOTHING",
        )
        .bind(code)
        .bind(label)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    crate::models::ItemType::create(
        pool,
        crate::models::CreateItemType {
            kind: "content".to_string(),
            type_name: ITEM_TYPE.to_string(),
            label: "Demo post".to_string(),
            description: Some("A post of the theme demo sites".to_string()),
            has_title: Some(true),
            title_label: None,
            plugin: crate::plugin::names::CORE.to_string(),
            settings: Some(serde_json::json!({ "fields": definitions })),
        },
    )
    .await?;
    save_lenses(pool, &definitions).await?;
    let prices = price_fields();
    crate::models::ItemType::create(
        pool,
        crate::models::CreateItemType {
            kind: "content".to_string(),
            type_name: PRICE_TYPE.to_string(),
            label: "Price".to_string(),
            description: Some("A row of a venue's price list".to_string()),
            has_title: Some(true),
            title_label: None,
            plugin: crate::plugin::names::CORE.to_string(),
            settings: Some(serde_json::json!({ "fields": prices })),
        },
    )
    .await?;
    save_price_lens(pool, &prices).await?;

    let mut posts = 0u64;
    for site in &content.site {
        let owner = site
            .authors
            .first()
            .with_context(|| format!("{} names no author", site.machine_name))?;
        let owner = id(&format!("user:{owner}"));
        let tenant = crate::services::tenant_service::create_site_with_id(
            pool,
            Some(tenant_id(&site.machine_name)),
            &site.name,
            &site.machine_name,
            owner,
            Some(BASE_DOMAIN),
            network_host,
            None,
        )
        .await
        .with_context(|| format!("creating the site {}", site.machine_name))?
        .tenant
        .id;
        // The site's own accounts, one for each author: copies of the people
        // above, with their passwords, since an account belongs to one site
        // (the owner's was made with the site; it takes the password).
        let mut everyone: Vec<&String> = site.authors.iter().collect();
        for post in &site.post {
            everyone.push(&post.author);
            everyone.extend(post.comment.iter().map(|c| &c.by));
        }
        let mut seen = std::collections::HashSet::new();
        everyone.retain(|name| seen.insert(name.as_str()));
        for author in everyone {
            let source = id(&format!("user:{author}"));
            let own = crate::services::tenant_service::site_account_id(tenant, source);
            sqlx::query(
                "INSERT INTO users (id, name, display_name, pass, mail, status, created, \
                 pass_changed, tenant_id) \
                 SELECT $1, name, display_name, pass, mail, status, created, pass_changed, $3 \
                 FROM users WHERE id = $2 \
                 ON CONFLICT (id) DO UPDATE SET pass = EXCLUDED.pass, \
                 pass_changed = EXCLUDED.pass_changed \
                 RETURNING create_profiles(ARRAY[id])",
            )
            .bind(own)
            .bind(source)
            .bind(tenant)
            .execute(pool)
            .await
            .with_context(|| format!("writing {author}'s account on {}", site.machine_name))?;
        }
        for author in site.authors.iter().skip(1) {
            crate::services::site_roles::add_member(pool, &site.machine_name, author, &["author"])
                .await?;
        }
        crate::models::SiteConfig::set_for_tenant(
            pool,
            "site_name",
            serde_json::json!(site.name),
            tenant,
        )
        .await?;
        if let Some(slogan) = &site.slogan {
            crate::models::SiteConfig::set_for_tenant(
                pool,
                "site_slogan",
                serde_json::json!(slogan),
                tenant,
            )
            .await?;
        }
        if let Some(venue) = &site.venue {
            crate::models::SiteConfig::set_for_tenant(
                pool,
                "venue",
                serde_json::to_value(venue)?,
                tenant,
            )
            .await?;
        }

        let mut photos: HashMap<&str, Uuid> = HashMap::new();
        let avatars = content
            .person
            .iter()
            .filter(|p| site.authors.contains(&p.name))
            .filter_map(|p| p.avatar.as_deref().map(|a| (p, a)));
        for (person, avatar) in avatars {
            let file = store(state, &content, assets, site, tenant, &person.name, avatar).await?;
            sqlx::query("UPDATE users SET data = data || jsonb_build_object('avatar', $2::text) WHERE id = $1")
                .bind(crate::services::tenant_service::site_account_id(
                    tenant,
                    id(&format!("user:{}", person.name)),
                ))
                .bind(file.to_string())
                .execute(pool)
                .await?;
        }
        let mut tags = HashMap::new();
        for (n, label) in site.categories.iter().enumerate() {
            let tag = id(&format!("tag:{}:{label}", site.machine_name));
            // A tag item of the site's own (BG11 part 13), Live, with its one
            // revision, as `trovato generate` writes its tags.
            let slug = format!(
                "{}-{}",
                site.machine_name,
                label.to_lowercase().replace(' ', "-")
            );
            sqlx::query(
                "WITH made AS ( \
                   INSERT INTO item (id, type, title, author_id, status, created, changed, \
                                     promote, sticky, fields, language, item_group_id, \
                                     tenant_id, category_id) \
                   VALUES ($1, 'tag', $2, '00000000-0000-0000-0000-000000000000', 1, 0, 0, \
                           0, 0, jsonb_build_object('weight', $3::int, 'slug', $4::text), \
                           'en', $1, $5, 'tags') \
                   RETURNING id, title, fields, tenant_id), \
                 revision AS ( \
                   INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                              created, log, tenant_id) \
                   SELECT $6, id, '00000000-0000-0000-0000-000000000000', title, 1, fields, \
                          0, 'Initial revision', tenant_id FROM made RETURNING id) \
                 SELECT 1",
            )
            .bind(tag)
            .bind(label)
            .bind(i32::try_from(n)?)
            .bind(&slug)
            .bind(tenant)
            .bind(id(&format!("tag-revision:{}:{label}", site.machine_name)))
            .execute(pool)
            .await?;
            sqlx::query("UPDATE item SET current_revision_id = $2 WHERE id = $1")
                .bind(tag)
                .bind(id(&format!("tag-revision:{}:{label}", site.machine_name)))
                .execute(pool)
                .await?;
            crate::gather::term_taps::item_inserted(pool, tag).await;
            tags.insert(label.as_str(), tag);
        }

        if let Some(label) = &site.index {
            write_index(pool, site, tenant, label).await?;
        }

        let shift = if site.recent {
            recent_shift(&site.post, chrono::Utc::now().date_naive())?
        } else {
            0
        };
        for post in &site.post {
            let key = format!("{}:{}", site.machine_name, post.title);
            let mut fields = serde_json::json!({
                "field_body": { "value": post.body.trim(), "format": post.format },
            });
            let (item_type, definitions) = match &post.price {
                Some(price) => {
                    fields["field_price"] = serde_json::json!(price);
                    (PRICE_TYPE, &prices)
                }
                None => (ITEM_TYPE, &definitions),
            };
            if let Some(image) = &post.image {
                let file = match photos.get(image.as_str()) {
                    Some(file) => *file,
                    None => {
                        let file =
                            store(state, &content, assets, site, tenant, &post.author, image)
                                .await?;
                        photos.insert(image, file);
                        file
                    }
                };
                fields["field_image"] = serde_json::json!(file.to_string());
            }
            if let Some(blocks) = &post.blocks {
                fields["field_blocks"] = blocks.clone();
            }
            for (name, value) in [
                ("field_place", &post.place),
                ("field_conditions", &post.conditions),
                ("field_position", &post.position),
            ] {
                if let Some(value) = value {
                    fields[name] = serde_json::json!(value);
                }
            }
            if let Some(category) = &post.category {
                let tag = tags
                    .get(category.as_str())
                    .with_context(|| format!("{key}: no category {category:?}"))?;
                fields["field_tags"] = serde_json::json!([tag.to_string()]);
            }
            let refused: Vec<String> = definitions
                .iter()
                .flat_map(|d| crate::content::constraints::check(d, None, &fields))
                .map(|e| e.message)
                .collect();
            if !refused.is_empty() {
                bail!("{key}: {}", refused.join("; "));
            }
            let item = id(&format!("item:{key}"));
            let created = timestamp(&post.date)? + shift;
            let author = crate::services::tenant_service::site_account_id(
                tenant,
                id(&format!("user:{}", post.author)),
            );
            let mut tx = pool.begin().await?;
            sqlx::query(
                "WITH rev AS ( \
                   INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                                              created, log, tenant_id) \
                   VALUES ($2, $1, $3, $4, 1, $5, $6, 'demo', $8) \
                 ) \
                 INSERT INTO item (id, current_revision_id, type, title, author_id, status, \
                                   created, changed, promote, sticky, fields, \
                                   language, item_group_id, tenant_id) \
                 VALUES ($1, $2, $9, $4, $3, 1, $6, $6, $11, $7, $5, $10, $1, $8)",
            )
            .bind(item)
            .bind(id(&format!("revision:{key}")))
            .bind(author)
            .bind(&post.title)
            .bind(&fields)
            .bind(created)
            .bind(i16::from(post.sticky))
            .bind(tenant)
            .bind(item_type)
            .bind(&post.language)
            .bind(i16::from(post.promote))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("writing {key}"))?;
            // Its photo's media item, with the words the content set has for it.
            let refs =
                crate::content::file_refs::references_of(&mut tx, item, item_type, &fields).await?;
            crate::content::media::adopt_files(
                &mut tx,
                crate::content::item_write::ItemRow {
                    id: item,
                    item_type,
                    fields: &fields,
                    menu: None,
                },
                &refs.ids,
                &refs.named,
                Some(state.files().storage().as_ref()),
                None,
            )
            .await?;
            if let Some(image) = &post.image
                && let (Some(file), Some(alt)) =
                    (photos.get(image.as_str()), content.alt.get(image.as_str()))
            {
                crate::content::media::give_alt(&mut tx, *file, alt).await?;
            }
            // The row's side effects, as every item write runs them.
            crate::content::item_write::apply_row_effects(
                &mut tx,
                None,
                Some(crate::content::item_write::ItemRow {
                    id: item,
                    item_type,
                    fields: &fields,
                    menu: None,
                }),
                crate::content::item_write::WriteStage::Row,
            )
            .await
            .with_context(|| format!("claiming the unique values of {key}"))?;
            if let Some(alias) = &post.alias {
                for language in ["en", "it"] {
                    sqlx::query(
                        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, \
                         changed, tenant_id) VALUES ($1, $2, $3, $4, $5, $6, $6, $7)",
                    )
                    .bind(id(&format!("alias:{key}:{language}")))
                    .bind(format!("/item/{item}"))
                    .bind(alias)
                    .bind(language)
                    .bind(crate::models::stage::LIVE_STAGE_ID)
                    .bind(created)
                    .bind(tenant)
                    .execute(&mut *tx)
                    .await
                    .with_context(|| format!("writing the alias of {key}"))?;
                }
            }
            let mut parents: Vec<Uuid> = Vec::new();
            for (n, comment) in post.comment.iter().enumerate() {
                let depth = usize::try_from(comment.depth)?;
                if depth > parents.len() {
                    bail!("{key}: comment {n} is deeper than the one before it allows");
                }
                parents.truncate(depth);
                let comment_id = id(&format!("comment:{key}:{n}"));
                // Each a quarter of an hour after the one before, from an
                // hour after the post.
                let at = created + 3600 + 900 * i64::try_from(n)?;
                let mut fields = serde_json::json!({ "body": {
                    "value": format!("<p>{}</p>", comment.text.trim()),
                    "format": "filtered_html",
                } });
                if let Some(parent) = parents.last() {
                    fields["parent"] = serde_json::json!(parent);
                }
                crate::content::comment_kind::place_import(
                    &mut tx,
                    &crate::content::comment_kind::ImportedComment {
                        id: comment_id,
                        host_id: item,
                        item_type: crate::content::comment_kind::COMMENT_TYPE,
                        parent_id: parents.last().copied(),
                        author_id: crate::services::tenant_service::site_account_id(
                            tenant,
                            id(&format!("user:{}", comment.by)),
                        ),
                        title: comment.subject.as_deref().unwrap_or_default(),
                        fields: &fields,
                        status: crate::models::CommentStatus::Published.as_i16(),
                        created: at,
                        changed: at,
                    },
                )
                .await
                .with_context(|| format!("writing comment {n} of {key}"))?;
                parents.push(comment_id);
            }
            if let Some(it) = &post.it {
                crate::content::ItemService::write_translation(
                    &mut tx,
                    &TranslationWrite {
                        item_id: item,
                        language: "it",
                        change: TranslationChange::Save {
                            title: &it.title,
                            fields: &serde_json::json!({
                                "field_body": { "value": it.body.trim(), "format": post.format },
                            }),
                            machine_draft: None,
                        },
                        asked: Asked::Record(
                            true,
                            &crate::tap::UserContext::administrator(Uuid::nil(), Vec::new()),
                        ),
                        seen: crate::content::translation_drafts::Seen::Unsaid,
                        at: Some(created),
                        author: None,
                        source: Source::Current,
                        record: None,
                    },
                    &Default::default(),
                )
                .await
                .with_context(|| format!("the Italian of {key}"))?;
            }
            tx.commit().await?;
            posts += 1;
        }
        let shared = content.menu.iter().filter(|menu| {
            let own = site.menu.iter().any(|own| own.name == menu.name);
            !own
        });
        for menu in site.menu.iter().chain(shared) {
            let link_id =
                |path: &str| id(&format!("menu:{}:{}:{path}", site.machine_name, menu.name));
            // The site's own main menu takes the place of the one it was made
            // with.
            if menu.name == "main" {
                crate::services::site_menu::Replacement::of_main_links(
                    menu.link.iter().map(|link| link_id(&link.path)),
                )
                .apply(pool, tenant)
                .await?;
            }
            let links = menu
                .link
                .iter()
                .enumerate()
                .map(|(weight, link)| {
                    Ok(crate::models::MenuLink {
                        id: link_id(&link.path),
                        menu_name: menu.name.clone(),
                        path: link.path.clone(),
                        title: link.title.clone(),
                        parent_id: link.parent.as_deref().map(link_id),
                        weight: i32::try_from(weight)?,
                        hidden: false,
                        plugin: crate::plugin::names::CORE.to_string(),
                        stage_id: crate::models::stage::LIVE_STAGE_ID,
                        follows_page: false,
                        created: 0,
                        changed: 0,
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            crate::models::menu_link_store::add_set(pool, tenant, &menu.name, &links)
                .await
                .with_context(|| format!("the {} menu of {}", menu.name, site.machine_name))?;
        }
        crate::theme::default_tiles::place(pool, tenant, &site.tile).await?;
    }
    crate::menu::invalidate_config_menus();
    for (key, value) in [
        ("installed", serde_json::json!(true)),
        (super::MARKER, wanted),
    ] {
        crate::models::SiteConfig::set(pool, key, value).await?;
    }
    report.phases.push(super::PhaseReport {
        name: "demo sites",
        rows: posts,
        seconds: started.elapsed().as_secs_f64(),
    });
    Ok(report)
}

/// Store the photo `file` on `site` as `owner`'s. A photo with no alt text in the
/// content set is refused: the media item its post gives it takes the words.
async fn store(
    state: &AppState,
    content: &Content,
    assets: &Path,
    site: &Site,
    tenant: Uuid,
    owner: &str,
    file: &str,
) -> Result<Uuid> {
    let data = std::fs::read(assets.join(file))
        .with_context(|| format!("reading {}", assets.join(file).display()))?;
    if !content.alt.contains_key(file) {
        bail!("{file} has no alt text in themes.toml");
    }
    let stored = state
        .files()
        .store_within_ceiling(StoreFile {
            id: id(&format!("file:{}:{file}", site.machine_name)),
            owner_id: crate::services::tenant_service::site_account_id(
                tenant,
                id(&format!("user:{owner}")),
            ),
            filename: file,
            mime_type: "image/jpeg",
            data: &data,
            status: FileStatus::Permanent,
            tenant_id: Some(tenant),
            metadata: MetadataChoice::SiteDefault,
        })
        .await
        .with_context(|| format!("storing {file}"))?;
    Ok(stored.id)
}

/// The site's index tile in its first sidebar: a list of its categories,
/// each linked to its first post and followed by its number of posts.
async fn write_index(pool: &sqlx::PgPool, site: &Site, tenant: Uuid, label: &str) -> Result<()> {
    let mut list = String::from("<ul>");
    for category in &site.categories {
        let posts: Vec<&Post> = site
            .post
            .iter()
            .filter(|p| p.category.as_deref() == Some(category.as_str()))
            .collect();
        let Some(first) = posts.iter().min_by_key(|p| &p.date) else {
            continue;
        };
        let item = id(&format!("item:{}:{}", site.machine_name, first.title));
        list.push_str(&format!(
            "<li><a href=\"/item/{item}\">{}</a> {}</li>",
            crate::routes::helpers::html_escape(category),
            match posts.len() {
                1 => "1 entry".to_string(),
                n => format!("{n} entries"),
            },
        ));
    }
    list.push_str("</ul>");
    let tile = crate::models::tile::Tile {
        id: id(&format!("tile:{}:index", site.machine_name)),
        machine_name: format!("{}_index", site.machine_name),
        label: label.to_string(),
        region: "sidebar".to_string(),
        tile_type: "custom_html".to_string(),
        config: serde_json::json!({ "body": list, "format": "filtered_html" }),
        visibility: serde_json::json!({}),
        weight: 0,
        status: 1,
        plugin: crate::plugin::names::CORE.to_string(),
        stage_id: crate::models::stage::LIVE_STAGE_ID,
        created: 0,
        changed: 0,
        fields: None,
        placed: None,
    };
    let writing = || format!("writing the {} index", site.machine_name);
    let mut tx = pool.begin().await?;
    let (row, _) = TileRow::of(&mut tx, &tile, tenant, None)
        .await
        .with_context(writing)?;
    row.insert(&mut tx).await.with_context(writing)?;
    tx.commit().await.with_context(writing)?;
    Ok(())
}

/// A price row's `compact` lens: its description and price, which
/// Locanda's `lens/compact--price.html` draws under the title.
async fn save_price_lens(pool: &sqlx::PgPool, definitions: &[FieldDefinition]) -> Result<()> {
    let mut config = lens::ResolvedLens::generated(lens::COMPACT, definitions).config;
    config.fields = ["field_body", "field_price"]
        .into_iter()
        .map(|name| LensField::new(name, None, serde_json::Map::new(), LabelPosition::Hidden))
        .collect();
    if let Err(errors) =
        crate::display::store::save(pool, PRICE_TYPE, lens::COMPACT, &config, definitions).await?
    {
        bail!("the {} lens of {PRICE_TYPE}: {errors:?}", lens::COMPACT);
    }
    Ok(())
}

/// Draw the image on the post page and in the front page teaser: the
/// generated lenses draw a File field as a link.
async fn save_lenses(pool: &sqlx::PgPool, definitions: &[FieldDefinition]) -> Result<()> {
    let image = || {
        let mut entry = LensField::new(
            "field_image",
            Some("image"),
            serde_json::Map::new(),
            LabelPosition::Hidden,
        );
        entry.values.first = Some(1);
        entry
    };
    for name in [lens::FULL, lens::SUMMARY] {
        let mut config = lens::ResolvedLens::generated(name, definitions).config;
        config.fields.retain(|f| f.field != "field_image");
        let at = usize::from(name == lens::SUMMARY);
        config.fields.insert(at, image());
        if let Err(errors) =
            crate::display::store::save(pool, ITEM_TYPE, name, &config, definitions).await?
        {
            bail!("the {name} lens of {ITEM_TYPE}: {errors:?}");
        }
    }
    Ok(())
}

#[cfg(test)]
// A test fails by panicking, naming what was wrong.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A top level string key of `themes/<name>/theme.toml`, and the theme's
    /// base; `None` for a theme not under `themes/` (stock is built in).
    fn manifest_key(
        themes: &Path,
        name: &str,
        key: &str,
    ) -> Option<(Option<String>, Option<String>)> {
        let text = std::fs::read_to_string(themes.join(name).join("theme.toml")).ok()?;
        let manifest: toml::Value =
            toml::from_str(&text).unwrap_or_else(|e| panic!("themes/{name}/theme.toml: {e}"));
        let string = |k: &str| {
            manifest.get(k).map(|v| {
                v.as_str()
                    .unwrap_or_else(|| panic!("themes/{name}/theme.toml: {k} is not a string"))
                    .to_string()
            })
        };
        Some((string(key), string("base")))
    }

    /// A recent site's newest post lands on the day before the run, at its
    /// own time of day, and every post keeps its distance from it.
    #[test]
    fn a_recent_site_moves_its_newest_post_to_yesterday() {
        let posts: Vec<Post> = ["2025-11-24 09:00", "2025-11-17 08:30"]
            .iter()
            .map(|date| Post {
                title: String::new(),
                author: String::new(),
                date: (*date).to_string(),
                language: english(),
                body: String::new(),
                image: None,
                place: None,
                conditions: None,
                position: None,
                category: None,
                sticky: false,
                promote: true,
                price: None,
                alias: None,
                format: filtered_html(),
                blocks: None,
                it: None,
                comment: Vec::new(),
            })
            .collect();
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let shift = recent_shift(&posts, today).unwrap();
        let moved = |date: &str| timestamp(date).unwrap() + shift;
        assert_eq!(
            moved("2025-11-24 09:00"),
            timestamp("2026-12-20 09:00").unwrap()
        );
        assert_eq!(
            moved("2025-11-17 08:30"),
            timestamp("2026-12-13 08:30").unwrap()
        );
    }

    /// Every theme under `themes/` names the demo site its signature is
    /// drawn for, `demo_site` in its `theme.toml` or its base's, and the site
    /// is one this generator writes. The Theme accessibility job runs a shard
    /// for every theme there and checks it on that site, so a new theme
    /// without one fails here rather than at its shard's start.
    #[test]
    fn every_theme_names_a_demo_site_the_generator_writes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let demo = root.join("assets/demo/themes.toml");
        let content: Content = toml::from_str(
            &std::fs::read_to_string(&demo).unwrap_or_else(|e| panic!("{}: {e}", demo.display())),
        )
        .unwrap_or_else(|e| panic!("{}: {e}", demo.display()));
        let sites: Vec<&str> = content
            .site
            .iter()
            .map(|s| s.machine_name.as_str())
            .collect();

        let themes = root.join("themes");
        let mut names: Vec<String> = std::fs::read_dir(&themes)
            .expect("themes/ is readable")
            .filter_map(|entry| {
                let path = entry.expect("a themes/ entry").path();
                path.join("theme.toml").is_file().then(|| {
                    path.file_name()
                        .expect("a name")
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .collect();
        names.sort();
        assert!(!names.is_empty(), "no themes/*/theme.toml");

        for name in &names {
            let mut current = Some(name.clone());
            let mut found = None;
            // A chain is at most child, base, stock; the bound only stops a loop.
            for _ in 0..crate::theme::registry::MAX_DEPTH {
                let Some(theme) = current.take() else { break };
                let Some((site, base)) = manifest_key(&themes, &theme, "demo_site") else {
                    break;
                };
                if site.is_some() {
                    found = site;
                    break;
                }
                current = base;
            }
            let site = found.unwrap_or_else(|| {
                panic!(
                    "themes/{name}/theme.toml names no demo site: add demo_site = \"<site>\" at \
                     its top level (one of {sites:?}), or give it a base that does"
                )
            });
            assert!(
                sites.contains(&site.as_str()),
                "themes/{name}: demo_site = {site:?} is not a site `trovato generate --demo \
                 themes` writes ({sites:?}, assets/demo/themes.toml)"
            );
        }
    }
}
