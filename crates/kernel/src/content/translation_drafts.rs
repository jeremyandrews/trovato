//! Drafts and review of an item's words in one language
//! (`docs/design/translations-as-items.md`, T5): what a write asks about
//! whether readers get the words ([`Asked`]), what that comes to
//! ([`decide`]), and the words an editor goes on from ([`InWork`]).
//!
//! It is what an item does (`content::moderation`):
//!
//! - A draft over published words is a version of the translation that is not
//!   its current one. The row, which is all that a reader's query reads, keeps
//!   the published words. A first translation that is a draft is a row that is
//!   not published.
//! - On a moderated type every version has a state, and the workflow of the
//!   **original's** type decides each move, for each language by itself.
//! - On any other type a save publishes, unless it asks for a draft or goes on
//!   with one. A draft there says so in `item_revision.moderation_state`
//!   ([`DRAFT`]): a version without published words and without a state was
//!   made by taking the language off the site.

use anyhow::{Context, Result};
use serde_json::Value;
use uuid::Uuid;

use super::moderation::{self, ModerationWorkflow, Refusal, Request, Row};
use super::{ItemService, ItemTranslation};
use crate::models::Item;
use crate::tap::UserContext;

/// The state a draft records on a type that is not moderated.
pub const DRAFT: &str = "draft";

/// What a write of a translation asks about whether readers get the words, and
/// who is asked for the right to it on a moderated type.
#[derive(Debug, Clone, Copy)]
pub enum Asked<'a> {
    /// A save or a removal by a person or a plugin: a move of the workflow
    /// that `UserContext` may make. A save that names nothing goes on in the
    /// state the words are in.
    Save(Request<'a>, &'a UserContext),
    /// Going back to a version of this `status` and state.
    Back(i16, Option<&'a str>, &'a UserContext),
    /// A record that says whether the words are published, as a config import's
    /// does: it must reach the row.
    Record(bool, &'a UserContext),
    /// The words of another item's translation, for an item just made from it.
    /// They are stored as they are, and start where new content does.
    Copy,
}

/// One version of a translation, as a write goes on from it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Words {
    /// The version; `None` for a row that has none.
    pub version: Option<Uuid>,
    /// The title.
    pub title: String,
    /// The fields.
    pub fields: Value,
    /// Its published status.
    pub status: i16,
    /// The state it records.
    pub state: Option<String>,
    /// Whether it started from a machine draft.
    pub ai_generated: bool,
    /// The version of the original it was made from.
    pub source: Option<Uuid>,
    /// When the version was made, a Unix timestamp.
    pub dated: Option<i64>,
}

impl Words {
    /// Whether these are a draft in a type of `workflow`, rather than words on the
    /// site or words that were taken off it.
    pub fn is_draft(&self, workflow: Option<&ModerationWorkflow>) -> bool {
        self.status != 1 && is_draft_state(workflow, self.state.as_deref())
    }
}

/// Whether unpublished words that record `state` are a draft: not when the state
/// is one whose words take the row, as Archived does, nor when there is none, as
/// after a removal from a type that is not moderated. There a state may be left
/// from before: the built in workflow says what it was, and any other is a draft,
/// which nothing publishes by mistake.
pub fn is_draft_state(workflow: Option<&ModerationWorkflow>, state: Option<&str>) -> bool {
    let takes_the_row = |workflow: &ModerationWorkflow, state: &str| {
        workflow.state(state).is_some_and(|s| s.default_revision)
    };
    state.is_some_and(|state| match workflow {
        Some(workflow) => !takes_the_row(workflow, state),
        None => !takes_the_row(&moderation::builtin_editorial(), state),
    })
}

/// What the writer of a translation was shown of it, when they say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Seen {
    /// They do not say, as a plugin does not. They are not asked.
    #[default]
    Unsaid,
    /// That there was none.
    Nothing,
    /// This version.
    Version(Uuid),
}

impl Seen {
    /// Whether a save may go over `latest`: it is what they were shown, or what
    /// everybody is.
    fn covers(self, latest: &Words, waits: bool) -> bool {
        match self {
            Self::Unsaid => true,
            _ if latest.status == 1 && !waits => true,
            Self::Nothing => latest.version.is_none(),
            Self::Version(seen) => latest.version == Some(seen),
        }
    }

    /// Refuse a save over words `before` that are not on the site and that its
    /// writer was not shown, in a type of `workflow`.
    ///
    /// # Errors
    ///
    /// [`DraftUnseen`].
    pub fn check(
        self,
        before: Option<&InWork>,
        workflow: Option<&ModerationWorkflow>,
    ) -> Result<(), DraftUnseen> {
        let Some(before) = before else {
            return Ok(());
        };
        let latest = before.latest();
        if self.covers(latest, before.waiting.is_some()) {
            return Ok(());
        }
        Err(DraftUnseen {
            version: latest.version,
            draft: before.waiting.is_some() || latest.is_draft(workflow),
        })
    }
}

/// An item's words in one language, as an editor works on them.
#[derive(Debug, Clone, PartialEq)]
pub struct InWork {
    /// The translation item.
    pub id: Uuid,
    /// Whose it is: who saved it first.
    pub owner: Uuid,
    /// When it was first saved.
    pub created: i64,
    /// When its row last changed.
    pub changed: i64,
    /// What its row holds: what readers have, when that is published.
    pub row: Words,
    /// The draft that waits beside it: the latest version on Live, when that
    /// is not the current one.
    pub waiting: Option<Words>,
}

impl InWork {
    /// The words a save goes on from: those of the draft that waits, or else
    /// the row's.
    pub fn latest(&self) -> &Words {
        self.waiting.as_ref().unwrap_or(&self.row)
    }

    /// The date of a new version `id` made `now`: after the latest there is, by
    /// date and then by id, since the newest is the one that waits. The clock of
    /// the server that wrote that one can be ahead of this one's.
    pub fn date_after(&self, id: Uuid, now: i64) -> i64 {
        let latest = self.latest();
        match (latest.dated, latest.version) {
            (Some(dated), Some(version)) if (dated, version) >= (now, id) => dated + 1,
            _ => now,
        }
    }

    /// Whether readers have the language.
    pub fn is_published(&self) -> bool {
        self.row.status == 1
    }
}

/// What a write comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decided {
    /// The published status of the version.
    pub status: i16,
    /// The state the version records.
    pub state: Option<String>,
    /// Whether it is a draft beside published words, which stay in the row.
    pub forward: bool,
}

impl Decided {
    fn new(status: i16, state: Option<String>) -> Self {
        Self {
            status,
            state,
            forward: false,
        }
    }

    /// Whether `words` are as published, and in the state, that this is.
    pub fn is_state_of(&self, words: &Words, workflow: Option<&ModerationWorkflow>) -> bool {
        // What was stored before states were recorded reads as it always did.
        words.status == self.status
            && (self.status == 1 || words.state.is_some() == self.state.is_some())
            && workflow.is_none_or(|w| Some(state_of(w, words)) == self.state)
    }
}

/// The state `words` are in.
pub fn state_of(workflow: &ModerationWorkflow, words: &Words) -> String {
    workflow.state_of(words.state.as_deref(), words.status)
}

/// What a write that asks for `asked` comes to over what is stored, `before`,
/// in a type whose workflow is `workflow`; `None` where there is none. Pure.
///
/// # Errors
///
/// The workflow's refusal. Nothing may be written then.
pub fn decide(
    workflow: Option<&ModerationWorkflow>,
    before: Option<&InWork>,
    asked: Asked<'_>,
    removes: bool,
) -> Result<Decided, Refusal> {
    let Some(workflow) = workflow else {
        return Ok(decide_plain(before, asked, removes));
    };
    let placed = |state: String| Decided::new(workflow.status_of(&state), Some(state));
    // A language is taken off the site from the state its published words are
    // in, whatever draft waits beside them, and by a move to a state that has
    // the row: a draft would leave readers the words.
    if removes {
        let from = before.map_or_else(
            || workflow.default_state.clone(),
            |b| state_of(workflow, &b.row),
        );
        return match asked {
            Asked::Save(_, user) | Asked::Back(_, _, user) | Asked::Record(_, user) => {
                moderation::apply_record(workflow, &from, 1, 0, user).map(placed)
            }
            Asked::Copy => Ok(Decided::new(0, Some(from))),
        };
    }
    let (request, user) = match asked {
        Asked::Copy => return Ok(placed(workflow.default_state.clone())),
        Asked::Record(published, user) => {
            let status = i16::from(published);
            return match before {
                None => moderation::apply_placement(workflow, status, user),
                Some(b) => {
                    let from = state_of(workflow, b.latest());
                    moderation::apply_record(workflow, &from, b.row.status, status, user)
                }
            }
            .map(placed);
        }
        Asked::Save(request, user) => (request, user),
        Asked::Back(status, _, user) => (Request::Status(status), user),
    };
    let saved = match before {
        None => moderation::apply_create(workflow, request, user, ())?,
        Some(b) => {
            let row = Row {
                status: b.row.status,
                content: (),
            };
            let from = state_of(workflow, b.latest());
            moderation::apply_save(workflow, &from, request, user, row, ())?
        }
    };
    Ok(Decided {
        status: if saved.forward { 0 } else { saved.row.status },
        state: Some(saved.state),
        forward: saved.forward,
    })
}

/// [`decide`] on a type without a workflow, where nobody is refused.
fn decide_plain(before: Option<&InWork>, asked: Asked<'_>, removes: bool) -> Decided {
    let published = Decided::new(1, None);
    let off_the_site = Decided::new(0, None);
    if removes {
        return off_the_site;
    }
    let drafted = before.is_some_and(|b| b.latest().is_draft(None));
    let publishes = match asked {
        Asked::Copy | Asked::Record(true, _) => true,
        // A file says that the words are not on the site, not why.
        Asked::Record(false, _) => {
            let draft = before.filter(|b| b.row.is_draft(None)).is_some();
            return Decided::new(0, draft.then(|| DRAFT.to_string()));
        }
        Asked::Back(status, None, _) if status != 1 => return off_the_site,
        Asked::Back(status, _, _) | Asked::Save(Request::Status(status), _) => status == 1,
        // A form from before the type stopped being moderated.
        Asked::Save(Request::State(state), _) => {
            moderation::builtin_editorial().is_published(state)
        }
        Asked::Save(Request::Unnamed, _) => !drafted,
    };
    if publishes {
        return published;
    }
    Decided {
        status: 0,
        state: Some(DRAFT.to_string()),
        forward: before.is_some_and(InWork::is_published),
    }
}

/// Refuse an old version `id`, made at `at`, of `stored`: of a language that is
/// not there, where it would become the published words, or that would come after
/// the current version, since the newest version of a language is the one an
/// editor goes on from: it would be taken for a draft that waits.
///
/// # Errors
///
/// The refusal.
pub fn refuse_past(stored: Option<&InWork>, id: Uuid, at: i64) -> Result<()> {
    let Some(stored) = stored else {
        anyhow::bail!("revision {id} is of a translation that does not exist");
    };
    let (Some(dated), Some(current)) = (stored.row.dated, stored.row.version) else {
        return Ok(());
    };
    if at > dated {
        anyhow::bail!(
            "a past revision cannot be newer ({at}) than the translation's current version \
             ({dated})"
        );
    }
    if (at, id) > (dated, current) {
        anyhow::bail!(
            "revision {id} is of the same time ({at}) as the translation's current version, \
             {current}, and its id would sort after it: give it an earlier date"
        );
    }
    Ok(())
}

/// How far an item's words in one language are, for the list of its languages.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Standing {
    /// The language.
    pub language: String,
    /// The title of the latest words.
    pub title: String,
    /// Whether readers have the language.
    pub published: bool,
    /// Whether the latest words are a draft: beside the published ones, or
    /// alone.
    pub draft: bool,
    /// The state they record.
    pub state: Option<String>,
}

/// A save refused because the latest words are not on the site and its writer was
/// not shown them ([`Seen`]). Nothing was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DraftUnseen {
    /// The version they were not shown, which they are told of now.
    pub version: Option<Uuid>,
    /// Whether it is a draft, rather than words that were taken off the site.
    pub draft: bool,
}

impl std::fmt::Display for DraftUnseen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.draft {
            "Somebody saved a draft of this translation since you opened it, so yours was not \
             saved. Read theirs under Revisions. To go on with your words, save them again."
        } else {
            "Somebody took this translation off the site since you opened it, so your words \
             were not saved. To go on with them, save them again."
        })
    }
}

impl std::error::Error for DraftUnseen {}

impl ItemService {
    /// The words of `item_id` in `language` that an editor goes on from, a
    /// draft that waits and words taken off the site too. Decides nothing: who
    /// is shown them is the caller's to ask ([`Self::may_translate`]).
    ///
    /// # Errors
    ///
    /// A failed read.
    pub async fn translation_in_work(
        &self,
        item_id: Uuid,
        language: &str,
    ) -> Result<Option<InWork>> {
        let mut conn = self.pool().acquire().await?;
        read_in_work(&mut conn, item_id, language, false).await
    }

    /// How far each translation of `item_id` is, by language, in a type of
    /// `workflow`: for who may translate it, since a draft is said to be there.
    ///
    /// # Errors
    ///
    /// A failed read.
    pub async fn translation_standings(
        &self,
        item_id: Uuid,
        workflow: Option<&ModerationWorkflow>,
    ) -> Result<Vec<Standing>> {
        /// The latest version of a language, and whether it waits.
        #[derive(sqlx::FromRow)]
        struct Latest {
            language: String,
            title: String,
            published: bool,
            state: Option<String>,
            status: i16,
            waits: bool,
        }
        let latest: Vec<Latest> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT t.language::text AS language, COALESCE(r.title, t.title) AS title, \
                    t.status = 1 AS published, r.moderation_state AS state, \
                    COALESCE(r.status, t.status) AS status, \
                    COALESCE(r.id <> t.current_revision_id, FALSE) AS waits \
             FROM item t LEFT JOIN item_revision r ON r.id = {latest} \
             WHERE t.host_id = $1 AND t.kind = 8 ORDER BY t.language",
            latest = crate::models::item::latest_version_sql("t.id")
        )))
        .bind(item_id)
        .fetch_all(self.pool())
        .await
        .context("failed to list the item's languages")?;
        let standing = |l: Latest| Standing {
            draft: l.status != 1 && (l.waits || is_draft_state(workflow, l.state.as_deref())),
            language: l.language,
            title: l.title,
            published: l.published,
            state: l.state,
        };
        Ok(latest.into_iter().map(standing).collect())
    }
}

/// [`ItemService::translation_in_work`] on a caller's connection, holding the
/// translation with `hold`. Its versions are read after the row, so a caller
/// that holds the original, as every writer does, reads the newest.
pub(crate) async fn read_in_work(
    conn: &mut sqlx::PgConnection,
    item_id: Uuid,
    language: &str,
    hold: bool,
) -> Result<Option<InWork>> {
    #[derive(sqlx::FromRow)]
    struct Stored {
        id: Uuid,
        owner: Uuid,
        created: i64,
        changed: i64,
        #[sqlx(flatten)]
        row: Words,
    }
    // The only text spliced is a constant lock clause.
    let stored: Option<Stored> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT i.id, i.author_id AS owner, i.created, i.changed, i.current_revision_id AS version, i.title, i.fields, \
                i.status, r.moderation_state AS state, \
                COALESCE(r.ai_generated, FALSE) AS ai_generated, r.source_revision_id AS source, \
                r.created AS dated \
         FROM item i LEFT JOIN item_revision r ON r.id = i.current_revision_id \
         WHERE i.host_id = $1 AND i.language = $2 AND i.kind = 8{}",
        if hold { " FOR UPDATE OF i" } else { "" }
    )))
    .bind(item_id)
    .bind(language)
    .fetch_optional(&mut *conn)
    .await
    .context("failed to read the stored translation")?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let latest = Item::latest_revision(&mut *conn, stored.id).await?;
    let waiting = match latest.filter(|l| Some(l.id) != stored.row.version) {
        None => None,
        Some(draft) => {
            let source =
                sqlx::query_scalar("SELECT source_revision_id FROM item_revision WHERE id = $1")
                    .bind(draft.id)
                    .fetch_one(conn)
                    .await
                    .context("failed to read what a draft was made from")?;
            Some(Words {
                version: Some(draft.id),
                title: draft.title,
                fields: draft.fields,
                status: draft.status,
                // One from before drafts said so is one all the same.
                state: draft.moderation_state.or_else(|| Some(DRAFT.to_string())),
                ai_generated: draft.ai_generated.unwrap_or(false),
                source,
                dated: Some(draft.created),
            })
        }
    };
    Ok(Some(InWork {
        id: stored.id,
        owner: stored.owner,
        created: stored.created,
        changed: stored.changed,
        row: stored.row,
        waiting,
    }))
}

impl InWork {
    /// The latest words as the translation of `item_id` into `language`.
    pub fn translation(&self, item_id: Uuid, language: &str) -> ItemTranslation {
        let words = self.latest();
        ItemTranslation {
            item_id,
            language: language.to_string(),
            title: words.title.clone(),
            fields: words.fields.clone(),
            created: self.created,
            changed: self.changed,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::content::moderation::{EDITORIAL, builtin_editorial};

    fn holding(transitions: &[&str]) -> UserContext {
        let permission = |t: &&str| format!("use {EDITORIAL} transition {t}");
        UserContext::authenticated(Uuid::now_v7(), transitions.iter().map(permission).collect())
    }

    fn translator() -> UserContext {
        holding(&["create_new_draft"])
    }

    fn editor() -> UserContext {
        holding(&["create_new_draft", "publish", "archive"])
    }

    fn words(status: i16, state: Option<&str>) -> Words {
        Words {
            version: Some(Uuid::now_v7()),
            title: String::new(),
            fields: serde_json::json!({}),
            status,
            state: state.map(str::to_string),
            ai_generated: false,
            source: None,
            dated: Some(100),
        }
    }

    /// What is stored: the row's words, and the draft beside them.
    fn stored(row: Words, waiting: Option<Words>) -> InWork {
        InWork {
            id: Uuid::now_v7(),
            owner: Uuid::nil(),
            created: 0,
            changed: 0,
            row,
            waiting,
        }
    }

    fn came_to(decided: &Decided) -> (i16, Option<&str>, bool) {
        (decided.status, decided.state.as_deref(), decided.forward)
    }

    /// An old version is added to a language that is there, under its current one.
    #[test]
    fn an_old_version_is_of_a_language_that_is_there() {
        let id = Uuid::now_v7();
        let why = refuse_past(None, id, 50).unwrap_err().to_string();
        assert!(why.contains("does not exist"), "{why}");
        let there = stored(words(1, None), None);
        assert!(refuse_past(Some(&there), id, 50).is_ok());
        assert!(refuse_past(Some(&there), Uuid::nil(), 100).is_ok());
        assert!(refuse_past(Some(&there), Uuid::max(), 100).is_err());
        assert!(refuse_past(Some(&there), Uuid::nil(), 101).is_err());
    }

    /// Without a workflow a save publishes, unless it asks for a draft or goes
    /// on with one; and a draft is beside published words only when there are
    /// some.
    #[test]
    fn without_a_workflow_a_save_publishes_unless_it_goes_on_with_a_draft() {
        let user = translator();
        let live = || words(1, None);
        let draft = || words(0, Some(DRAFT));
        let decide = |before: Option<&InWork>, request| {
            decide(None, before, Asked::Save(request, &user), false).unwrap()
        };
        let published = (1, None, false);
        let alone = (0, Some(DRAFT), false);
        let beside = (0, Some(DRAFT), true);

        assert_eq!(came_to(&decide(None, Request::Unnamed)), published);
        assert_eq!(came_to(&decide(None, Request::Status(0))), alone);
        let on_site = stored(live(), None);
        assert_eq!(
            came_to(&decide(Some(&on_site), Request::Unnamed)),
            published
        );
        assert_eq!(came_to(&decide(Some(&on_site), Request::Status(0))), beside);
        let waits = stored(live(), Some(draft()));
        assert_eq!(came_to(&decide(Some(&waits), Request::Unnamed)), beside);
        assert_eq!(
            came_to(&decide(Some(&waits), Request::Status(1))),
            published
        );
        let first = stored(draft(), None);
        assert_eq!(came_to(&decide(Some(&first), Request::Unnamed)), alone);
        // Saving the words of a removed translation brings it back.
        let removed = stored(words(0, None), None);
        assert_eq!(
            came_to(&decide(Some(&removed), Request::Unnamed)),
            published
        );
    }

    /// Without a workflow a removal records no state, which tells it from a
    /// draft, and going back to it takes the language off the site again.
    #[test]
    fn a_removal_is_told_from_a_draft() {
        let user = translator();
        let waits = stored(words(1, None), Some(words(0, Some(DRAFT))));
        let removal = decide(
            None,
            Some(&waits),
            Asked::Save(Request::Status(0), &user),
            true,
        );
        assert_eq!(came_to(&removal.unwrap()), (0, None, false));
        let back = |status, state| {
            let asked = Asked::Back(status, state, &user);
            decide(None, Some(&waits), asked, false).unwrap()
        };
        assert_eq!(came_to(&back(0, None)), (0, None, false));
        assert_eq!(came_to(&back(0, Some(DRAFT))), (0, Some(DRAFT), true));
        assert_eq!(came_to(&back(1, None)), (1, None, false));
    }

    /// With one, who may not publish makes drafts only, over published words
    /// and by themselves, and takes nothing off the site.
    #[test]
    fn a_workflow_refuses_what_its_transitions_do_not_give() {
        let workflow = builtin_editorial();
        let (translator, editor) = (translator(), editor());
        let on_site = stored(words(1, Some("published")), None);
        let ask = |before: Option<&InWork>, asked, removes| {
            decide(Some(&workflow), before, asked, removes).map(|d| {
                let (status, state, forward) = came_to(&d);
                (status, state.map(str::to_string), forward)
            })
        };
        let state = |s: &str| Some(s.to_string());

        for before in [None, Some(&on_site)] {
            let publish = Asked::Save(Request::State("published"), &translator);
            assert!(ask(before, publish, false).is_err());
            let draft = Asked::Save(Request::State("draft"), &translator);
            let made = ask(before, draft, false).unwrap();
            assert_eq!(made, (0, state("draft"), before.is_some()));
        }
        // A save that names nothing and going back to published words make a
        // draft, as they do of an item.
        let back = Asked::Back(1, Some("published"), &translator);
        for asked in [Asked::Save(Request::Unnamed, &translator), back] {
            let made = ask(Some(&on_site), asked, false).unwrap();
            assert_eq!(made, (0, state("draft"), true));
        }
        let remove = |user| ask(Some(&on_site), Asked::Save(Request::Status(0), user), true);
        assert!(remove(&translator).is_err());
        assert_eq!(remove(&editor).unwrap(), (0, state("archived"), false));
        let publish = Asked::Save(Request::State("published"), &editor);
        assert_eq!(
            ask(None, publish, false).unwrap(),
            (1, state("published"), false)
        );
    }

    /// The words a language had before there were states are published ones.
    #[test]
    fn a_translation_from_before_states_is_published() {
        let workflow = builtin_editorial();
        assert_eq!(state_of(&workflow, &words(1, None)), "published");
        let decided = Decided::new(1, Some("published".to_string()));
        assert!(decided.is_state_of(&words(1, None), Some(&workflow)));
        assert!(!decided.is_state_of(&words(0, Some("draft")), Some(&workflow)));
    }

    /// A version is dated after the one before it, whatever the clock says.
    #[test]
    fn a_version_is_the_newest_when_it_is_made() {
        let before = stored(words(1, None), None);
        let last = before.row.version.unwrap();
        let (lower, higher) = (Uuid::nil(), Uuid::max());
        assert!(lower < last && last < higher);
        assert_eq!(before.date_after(lower, 100), 101);
        assert_eq!(before.date_after(higher, 100), 100);
        assert_eq!(before.date_after(higher, 90), 101);
        assert_eq!(before.date_after(lower, 101), 101);
    }
}
