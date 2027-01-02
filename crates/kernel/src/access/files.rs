//! Who may be served a file, as SQL (BG15 part 6a): the media rule
//! ([`super::media`]) of the media items that hold it.
//!
//! A file belongs to a media item, its owner (`file_managed.media_id`). An
//! older media item may show the same file without owning it. Both are the
//! file's *holders*, and a viewer who may view a holder is served the file:
//!
//! - they see every media item of the site ([`super::media::sees_all_media`]);
//! - they are the holder's signed in author;
//! - an item they may view uses the holder, by the item check's own rule: the
//!   published uses first, read by the index of published uses alone, then
//!   every other one, stopping at the first the viewer may view. No number of
//!   uses cuts the search short.
//!
//! A use that names the media item itself (a `RecordReference` to it), rather
//! than its file, opens the file only while the media item is published, on
//! Live and in no group ([`shown_by_use`]).
//!
//! Most files a site serves are on a page everyone may view. Those are not
//! decided here: the read of the file itself says that its media item has a
//! public use, by the count kept for it ([`crate::aggregate::media_uses`]),
//! and a viewer who may read published content is served it. The count never
//! says more than the rule here would: it leaves out a file that waits on a
//! stage, a media item that is not on Live, a use that names the media item
//! itself, and every use a group rule or a plugin could have a say in.
//!
//! A published translation shows a file on the page of its original, so it opens
//! the file to who may view that original: its status, stage, site, groups and
//! plugins decide, and nothing of the translation's own row but that it is
//! published and shows the field ([`translations_from`]). The count leaves such a use out.
//!
//! Its uploader is also served a file no content item uses.
//!
//! A file with no owner is an upload no item uses yet: it is its uploader's
//! alone, which the caller decides from the file's own row. Every item write
//! gives the files it uses an owner ([`crate::content::media::adopt_files`]).
//!
//! A file with `media_stage_id` set is a stage's version of its media item. It
//! is decided among the uses of that stage alone, so no use on Live opens it,
//! and every item is judged as that stage reads it: by the status and fields of
//! its open revision there, when it has one ([`Reading::Stage`]). That the
//! stage exists and its viewer may read stages at all is asked before this
//! ([`crate::content::ItemService::file_access`]).
//!
//! Every value written into the text here is the query builder's escaped
//! output or a constant; file ids and the viewer's id are bound.

use super::decide::ViewerFacts;
use super::sql::{content_rule, fast_path_on, live_stage};
use crate::content::kind::{MEDIA_CODE, TRANSLATION_CODE, listable_predicate_on};
use crate::group::GroupPredicate;

/// The row aliased `alias` is on Live, or on a stage that exists on its own site and, when
/// `open_to_all`, is not an Internal one: the item check's stage step, with
/// the stage read in the statement. A visibility the kernel does not know is
/// Internal, as [`crate::models::stage::StageVisibility`] reads it.
fn on_a_stage(alias: &str, open_to_all: bool) -> String {
    let visible = if open_to_all {
        " AND sc.visibility IN ('public', 'accessible')"
    } else {
        ""
    };
    format!(
        "({alias}.stage_id = {live} OR EXISTS (SELECT 1 FROM stage_config sc \
         JOIN category_tag ct ON ct.id = sc.tag_id AND ct.category_id = 'stages' \
         WHERE sc.tag_id = {alias}.stage_id AND ct.tenant_id = {alias}.tenant_id{visible}))",
        live = live_stage(),
    )
}

/// Which version of an item a file's rule judges it by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The item's own row: every file is Live.
    Live,
    /// The version of the stage the file waits on, for a file that waits on
    /// one: a Live item's open revision in that stage, over its row, as the
    /// stage's readers see it (`ItemService::overlay_pending`). The item's own
    /// row for any other file.
    Stage,
}

impl Reading {
    /// The items, as a `FROM` entry named `alias`, as the file row `file` is
    /// judged by.
    fn items(self, alias: &str, file: &str) -> String {
        match self {
            Self::Live => format!("item {alias}"),
            Self::Stage => format!(
                "(SELECT i.id, i.type, i.tenant_id, i.author_id, i.kind, i.stage_id, \
                 COALESCE(v.status, i.status) AS status, COALESCE(v.fields, i.fields) AS fields \
                 FROM item i LEFT JOIN (stage_item_revision p \
                     JOIN item_revision v ON v.id = p.revision_id) \
                 ON p.item_id = i.id AND p.stage_id = {file}.media_stage_id \
                 AND i.stage_id = {live}) {alias}",
                live = live_stage(),
            ),
        }
    }
}

/// Which `item` rows, the content items that use a file's holders, the viewer
/// may view.
#[derive(Debug, Clone)]
pub(crate) struct SourceRule {
    /// Over a published item on Live.
    published: String,
    /// Over any other item, its stage step included.
    other: String,
    /// The version of each item it judges.
    reading: Reading,
}

impl SourceRule {
    /// The item check for `viewer` over a source row, reading the viewer's id
    /// at `author_param`: the site rule for a row no group governs, `group`
    /// for one it does. When plugins vote, only what no plugin can change is
    /// admitted, and [`undecided_sql`] names the rows to ask them about.
    pub(crate) fn of(
        viewer: &ViewerFacts,
        group: Option<&GroupPredicate>,
        plugins_vote: bool,
        author_param: &str,
        reading: Reading,
    ) -> Self {
        let not_internal = on_a_stage("item", true);
        let whole = |not_internal: Option<&str>| {
            let site = if plugins_vote {
                fast_path_on(viewer, "view", not_internal, "item").map_or_else(
                    || "FALSE".to_string(),
                    |fast| format!("({} AND {fast})", listable_predicate_on("item")),
                )
            } else {
                content_rule(viewer, "view", not_internal, author_param, "item").0
            };
            match group {
                Some(group) => group.deciding_governed_rows(&site),
                None => format!("({site})"),
            }
        };
        Self {
            // Live is always Public.
            published: whole(None),
            other: format!(
                "({} AND {})",
                on_a_stage("item", !viewer.authenticated),
                whole(Some(&not_internal))
            ),
            reading,
        }
    }

    /// The rule for a listing, which reads the stages of its request: `rule`
    /// over the source row, wherever `stages` holds.
    pub(crate) fn listing(rule: &str, stages: &str, reading: Reading) -> Self {
        let rule = format!("({stages} AND {rule})");
        Self {
            published: rule.clone(),
            other: rule,
            reading,
        }
    }

    /// An item the viewer may view uses the media item `media`, for the file
    /// row `file` (both SQL names written in this crate).
    pub(crate) fn uses(&self, media: &str, file: &str) -> String {
        format!(
            "(({file}.media_stage_id IS NULL AND EXISTS (SELECT 1 FROM item_reference r \
             JOIN item ON item.id = r.source_id \
             WHERE r.target_id = {media} AND r.source_live_published \
             AND r.tenant_id = {file}.tenant_id AND item.tenant_id = {file}.tenant_id \
             AND item.stage_id = {live} AND {published} AND {shown} AND {by_value})) \
             OR EXISTS (SELECT 1 {from} AND NOT r.source_live_published AND {other} \
             AND {shown} AND {by_value}) \
             OR EXISTS (SELECT 1 {translations} AND {other} \
             AND {translation_shown} AND {translation_by_value}))",
            by_value = crate::content::references::not_by_link("item", "r"),
            live = live_stage(),
            shown = shown_by_use("item", media, file, self.reading),
            translations = translations_from(media, file, self.reading),
            translation_shown = shown_by_use("words", media, file, self.reading),
            translation_by_value = crate::content::references::not_by_link("words", "r"),
            published = self.published,
            from = uses_from(media, file, self.reading),
            other = self.other,
        )
    }
}

/// The use `r` by the row `source` shows the file of the media item `media`: it
/// names the file, or the media item is one every reader of its users may see.
///
/// A page that names a media item kept as a draft, or put in a group, did not
/// show its picture to a visitor when media items were content, and does not
/// now. A file attached or embedded shows whatever its media item's status:
/// that item was made for it, unpublished. A value names the media item when a
/// string anywhere in it is that item's id, in any form a uuid is written in.
fn shown_by_use(source: &str, media: &str, file: &str, reading: Reading) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM {items} WHERE w.id = {media} AND {open}) \
          OR NOT {names})",
        items = reading.items("w", file),
        open = shown_to_readers("w"),
        names = names_uuid(&format!("{source}.fields -> r.field"), media),
    )
}

/// The media item row `media` is one every reader of an item naming it may see:
/// published, on Live, and in no group. What the `Media` field's formatter asks
/// too ([`crate::content::media_load`]), so a page and its files agree.
pub(crate) fn shown_to_readers(media: &str) -> String {
    format!(
        "({media}.status = 1 AND {media}.stage_id = {live} \
          AND NOT EXISTS (SELECT 1 FROM group_relationship wg \
             WHERE wg.target_type = 'item' AND wg.target_id = {media}.id \
             AND wg.kind = 'content'))",
        live = live_stage(),
    )
}

/// The longest a value naming a uuid is once its ends are trimmed: every form
/// a uuid is written in is shorter, and a longer text is not looked into.
pub(crate) const UUID_TEXT_MAX: usize = 64;

/// Whether a string anywhere in the JSON `value` is the uuid `id`, in any form
/// one is read in (`file_refs::uuid_values`): any case, with or without
/// hyphens, in braces, as a URN, with space around it.
pub(crate) fn names_uuid(value: &str, id: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM jsonb_path_query({value}, '$.** ? (@.type() == \"string\")') v \
         WHERE CASE WHEN length(btrim(v #>> '{{}}', E' \\t\\n\\r')) <= {UUID_TEXT_MAX} \
           THEN {bare} = replace({id}::text, '-', '') ELSE FALSE END)",
        bare = uuid_text("v #>> '{}'"),
    )
}

/// The text `text` with all but the digits of a uuid left out, whatever form it
/// is written in ([`names_uuid`]): 32 hexadecimal digits when it is one.
pub(crate) fn uuid_text(text: &str) -> String {
    format!("lower(regexp_replace({text}, '[{{}}[:space:]-]|urn:uuid:', '', 'gi'))")
}

/// The items whose values use the media item `media` as the file row `file`
/// is shown: on the file's stage when it waits on one, else on the stage each
/// item itself is on.
fn uses_from(media: &str, file: &str, reading: Reading) -> String {
    format!(
        "FROM item_reference r JOIN {items} ON item.id = r.source_id \
         WHERE r.target_id = {media} AND r.tenant_id = {file}.tenant_id \
         AND item.tenant_id = {file}.tenant_id \
         AND r.stage_id = COALESCE({file}.media_stage_id, item.stage_id)",
        items = reading.items("item", file),
    )
}

/// [`uses_from`] for the uses by published translations, as `words`: `item` is
/// the original of each, by whose row the use is judged. A value the page does
/// not show is no use: a field that is the same in every language now can still
/// hold one (`translation_shows`, in the database).
fn translations_from(media: &str, file: &str, reading: Reading) -> String {
    format!(
        "FROM item_reference r JOIN item words ON words.id = r.source_id \
         AND words.kind = {TRANSLATION_CODE} AND words.status = 1 \
         JOIN {items} ON item.id = words.host_id \
         WHERE r.target_id = {media} AND r.tenant_id = {file}.tenant_id \
         AND words.tenant_id = {file}.tenant_id AND item.tenant_id = {file}.tenant_id \
         AND r.stage_id = COALESCE({file}.media_stage_id, item.stage_id) \
         AND translation_shows(item.type, item.tenant_id, r.field)",
        items = reading.items("item", file),
    )
}

/// The media items besides the owner that show the file row `file`, as `h`:
/// each uses the owner through its own source field, whose value names the
/// file.
fn other_holders(file: &str, reading: Reading) -> String {
    format!(
        "FROM item_reference hr JOIN {items} ON h.id = hr.source_id \
         JOIN LATERAL item_type_of(h.tenant_id, h.type) ht ON TRUE \
         WHERE hr.target_id = {file}.media_id AND hr.tenant_id = {file}.tenant_id \
         AND h.tenant_id = {file}.tenant_id AND h.kind = {MEDIA_CODE} \
         AND hr.stage_id = COALESCE({file}.media_stage_id, h.stage_id) \
         AND hr.field = ht.settings -> 'media' ->> 'source_field' \
         AND {names}",
        items = reading.items("h", file),
        names = names_uuid("h.fields -> hr.field", &format!("{file}.id")),
    )
}

/// The `WITH` of a subquery asking about [`other_holders`], as `held`.
///
/// They are found before anything is asked of them: in one query the planner
/// would price the uses of a holder once for each use of the owner, and
/// compile the statement (PostgreSQL's JIT) on every request.
pub(crate) fn held_by_others(file: &str, reading: Reading) -> String {
    format!(
        "WITH held AS MATERIALIZED (SELECT h.id, h.author_id, h.stage_id, h.tenant_id {})",
        other_holders(file, reading)
    )
}

/// The statement that decides the files `$1` for one viewer, whose id is `$2`
/// and who is a signed in person when `$3`: a row `(file_id, open)` for each.
///
/// When plugins vote, a file not open has a row for each item a plugin's
/// answer may open it through, with what the plugins are told of it
/// ([`undecided_sql`]); `declared` is [`super::sql::declared_fields_sql`]'s
/// expression over `item`.
///
/// Each file has an owner. What needs no read of the uses (a viewer who sees
/// every media item, the owner's author, an unused file) the caller has decided from the file's own
/// row. A `group` predicate reads the viewer's id at `$2` too
/// ([`GroupPredicate::reading_viewer_at`]). `reading` is [`Reading::Stage`]
/// when any of the files waits on a stage.
pub(crate) fn decide_sql(
    viewer: &ViewerFacts,
    group: Option<&GroupPredicate>,
    plugins_vote: bool,
    declared: Option<&str>,
    reading: Reading,
) -> String {
    let rule = SourceRule::of(viewer, group, plugins_vote, "$2", reading);
    // The media rule's stage step: no Internal stage for the anonymous.
    let (owner_shown, holder_shown) = if viewer.authenticated {
        ("TRUE".to_string(), "TRUE".to_string())
    } else {
        (
            format!(
                "EXISTS (SELECT 1 FROM item m WHERE m.id = f.media_id AND {})",
                on_a_stage("m", true)
            ),
            on_a_stage("h", true),
        )
    };
    let held = held_by_others("f", reading);
    // What takes a file from its uploader: a content item that uses it. A
    // translation takes none: its uploader may not be one who may view the
    // original, and read the file until now.
    let content = format!("item.kind NOT IN ({MEDIA_CODE}, {TRANSLATION_CODE})");
    let open = format!(
        "({owner_shown} AND {owner_used}) \
         OR EXISTS ({held} SELECT 1 FROM held h WHERE {holder_shown} \
                    AND (($3 AND h.author_id = $2) OR {holder_used})) \
         OR ($3 AND f.owner_id = $2 \
             AND NOT EXISTS (SELECT 1 {owner_uses} AND {content}) \
             AND NOT EXISTS ({held} SELECT 1 FROM held h \
                             WHERE EXISTS (SELECT 1 {holder_uses} AND {content})))",
        owner_used = rule.uses("f.media_id", "f"),
        holder_used = rule.uses("h.id", "f"),
        owner_uses = uses_from("f.media_id", "f", reading),
        holder_uses = uses_from("h.id", "f", reading),
    );
    if !plugins_vote {
        return format!(
            "SELECT f.id AS file_id, ({open}) AS open FROM file_managed f WHERE f.id = ANY($1)"
        );
    }
    let undecided = undecided_sql(
        viewer,
        group,
        (&owner_shown, &holder_shown),
        declared,
        reading,
    );
    format!(
        "WITH f AS MATERIALIZED (SELECT f.id, f.tenant_id, f.media_id, f.media_stage_id, \
         ({open}) AS open FROM file_managed f WHERE f.id = ANY($1)) \
         SELECT f.id AS file_id, f.open, u.id, u.type, u.author_id, u.status, u.stage_id, \
         u.kind, u.fields, sc.machine_name, sc.visibility \
         FROM f LEFT JOIN LATERAL ({undecided}) u ON TRUE \
         LEFT JOIN stage_config sc ON sc.tag_id = u.stage_id"
    )
}

/// The items through which a plugin may open the file row `f`, none once it is
/// open: every use of its holders that the stage step lets through, no group governs and the published fast
/// path leaves open. `owner_shown` and `holder_shown` are the media rule's
/// stage step over the owner and over a holder.
fn undecided_sql(
    viewer: &ViewerFacts,
    group: Option<&GroupPredicate>,
    (owner_shown, holder_shown): (&str, &str),
    declared: Option<&str>,
    reading: Reading,
) -> String {
    let not_internal = on_a_stage("item", true);
    let fast = fast_path_on(viewer, "view", Some(&not_internal), "item")
        .map(|fast| format!(" AND NOT ({fast})"))
        .unwrap_or_default();
    let governed = group
        .map(|group| format!(" AND NOT ({})", group.governed_sql()))
        .unwrap_or_default();
    let region = format!(
        "{content} AND {stage}{fast}{governed}",
        content = listable_predicate_on("item"),
        stage = on_a_stage("item", !viewer.authenticated),
    );
    let columns = format!(
        "item.id, item.type, item.author_id, item.status, item.stage_id, item.kind, \
         COALESCE({}, 'null'::jsonb) AS fields",
        declared.unwrap_or("NULL::jsonb")
    );
    let holders = other_holders("f", reading);
    // Each use by an item, and each by a translation, whose original is asked
    // about.
    let through = |media: &str| {
        [
            ("item", uses_from(media, "f", reading)),
            ("words", translations_from(media, "f", reading)),
        ]
        .map(|(source, uses)| {
            format!(
                "SELECT {columns} {uses} AND NOT f.open AND {region} AND {shown}",
                shown = shown_by_use(source, media, "f", reading)
            )
        })
        .join(" UNION ALL ")
    };
    format!(
        "SELECT o.* FROM ({of_owner}) o WHERE {owner_shown} \
         UNION ALL \
         SELECT s.* FROM (SELECT h.id, h.stage_id, h.tenant_id {holders} AND NOT f.open) h \
         JOIN LATERAL ({of_holder}) s ON {holder_shown}",
        of_owner = through("f.media_id"),
        of_holder = through("h.id"),
    )
}

#[cfg(test)]
// Tests may unwrap: a failure is the report.
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn viewer(authenticated: bool, permissions: &[&str]) -> ViewerFacts {
        ViewerFacts {
            id: Uuid::from_u128(7),
            authenticated,
            admin: false,
            background: false,
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
            site_roles: Vec::new(),
        }
    }

    /// The viewer's id and the files are bound, so every viewer holding the
    /// same grants runs one statement.
    #[test]
    fn two_viewers_with_the_same_grants_share_a_statement() {
        let one = viewer(true, &["access content", "view own unpublished content"]);
        let mut other = one.clone();
        other.id = Uuid::from_u128(8);
        for votes in [false, true] {
            assert_eq!(
                decide_sql(&one, None, votes, None, Reading::Live),
                decide_sql(&other, None, votes, None, Reading::Live)
            );
        }
        assert!(!decide_sql(&one, None, true, None, Reading::Live).contains(&one.id.to_string()));
    }

    /// Every item a stage's file is judged by is the stage's version of it, what
    /// the plugins are told included, and only then.
    #[test]
    fn a_file_waiting_on_a_stage_reads_the_stages_versions() {
        let reader = viewer(true, &["access content"]);
        let sql = |reading| decide_sql(&reader, None, true, Some("item.fields"), reading);
        assert!(!sql(Reading::Live).contains("stage_item_revision"));
        let staged = sql(Reading::Stage);
        for alias in ["item", "h", "w"] {
            let version = Reading::Stage.items(alias, "f");
            assert!(staged.contains(&version), "{alias}: {staged}");
        }
    }

    /// The published uses are asked first and by the literal the partial index
    /// is built on, and never for a file that waits on a stage.
    #[test]
    fn published_uses_come_first_and_only_for_a_file_on_live() {
        let rule = SourceRule::of(
            &viewer(false, &["access content"]),
            None,
            false,
            "$2",
            Reading::Live,
        );
        let uses = rule.uses("f.media_id", "f");
        assert!(
            uses.starts_with("((f.media_stage_id IS NULL AND EXISTS ("),
            "{uses}"
        );
        let published = uses.find("AND r.source_live_published").unwrap();
        let other = uses.find("AND NOT r.source_live_published").unwrap();
        assert!(published < other, "{uses}");
    }

    /// Where plugins vote, a role's grant is not taken as the answer: a plugin
    /// may deny the item, so its row is asked about.
    #[test]
    fn a_role_grant_waits_for_the_plugins() {
        let editor = viewer(true, &["access content", "view any article"]);
        let alone = SourceRule::of(&editor, None, false, "$2", Reading::Live);
        assert!(alone.other.contains("article"), "{alone:?}");
        let asked = SourceRule::of(&editor, None, true, "$2", Reading::Live);
        assert!(!asked.other.contains("article"), "{asked:?}");
        assert!(
            !decide_sql(&editor, None, false, None, Reading::Live).contains("LEFT JOIN LATERAL")
        );
        assert!(decide_sql(&editor, None, true, None, Reading::Live).contains("LEFT JOIN LATERAL"));
    }

    /// A viewer nothing is granted sees no source.
    #[test]
    fn nothing_granted_admits_no_source() {
        for votes in [false, true] {
            let rule = SourceRule::of(&viewer(false, &[]), None, votes, "$2", Reading::Live);
            assert_eq!(rule.published, "(FALSE)");
        }
    }
}
