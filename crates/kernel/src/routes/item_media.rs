//! The `Media` fields of an item form, with no script (BG15 part 11): reading
//! what the form sends, what each field lists, its search and its uploads.
//!
//! A form that offers an upload is sent in parts ([`ItemPost`]). "Find media"
//! and "Show older" are submit buttons of the same form: the form comes back
//! with everything that was typed, one field's select listing what was found
//! (`searches`). What each field listed is kept in the form's state, on the
//! server, so a form shown again for any reason lists the same media.
//!
//! An upload is checked with the rest of the submission (`Pending::of`),
//! stored just before the save (`store`) and made a media item in the save's
//! own transaction ([`crate::content::media_uploads`]). The file of a save that
//! is refused is taken away again (`discard`).

use std::collections::{HashMap, HashSet};

use axum::body::Bytes;
use axum::extract::multipart::MultipartError;
use axum::extract::{DefaultBodyLimit, Form, FromRequest, Multipart, Request};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tower_sessions::Session;
use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition};
use uuid::Uuid;

use super::admin_nav::AdminText;
use crate::access::ViewerFacts;
use crate::access::media::may_create_media;
use crate::content::media::{ALT_FIELDS, DECORATIVE_FIELD, closest};
use crate::content::media_choices::{Found, Place};
use crate::content::media_uploads::MediaUpload;
use crate::content::menu_link_kind::MENU_LINK_TYPE;
use crate::content::submission::PostedForm;
use crate::content::{
    FieldMode, MediaUploadInput, MediaWidget, file_refs, media_field, media_parts,
};
use crate::error::AppError;
use crate::file::{UploadLimitSummary, UploadRejected, format_size, resolve_mime_type};
use crate::form::{FormState, ProcessError, ValidationError};
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// The key of a form's state holding what its `Media` fields listed.
const LISTED: &str = "media";
/// The button a browser presses for Enter in one of the form's inputs, unless
/// the type must be previewed: then it is the Preview button, with
/// [`ENTER_VALUE`].
const ENTER: &str = "_enter";
/// What the Preview button standing for Enter posts.
const ENTER_VALUE: &str = "enter";

// =============================================================================
// What the form sends
// =============================================================================

/// A submission of an item form: its values, and the files sent with them. The
/// name of each file is among the values too, under its input's name.
#[derive(Debug, Default)]
pub struct ItemPost {
    /// The values.
    pub form: PostedForm,
    /// The files, for a person who may create media.
    pub files: Vec<PostedFile>,
}

/// A file a form sent.
#[derive(Debug, Clone)]
pub struct PostedFile {
    /// The input it was chosen with.
    element: String,
    name: String,
    content_type: Option<String>,
    bytes: Bytes,
}

/// Whether a request's body is a form sent in parts.
pub(crate) fn is_multipart(req: &Request) -> bool {
    req.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/form-data"))
}

impl FromRequest<AppState> for ItemPost {
    type Rejection = AppError;

    /// A form body, in parts or urlencoded. A body in parts may be as large as
    /// an upload for a person who may create media; for anyone else its files
    /// are passed over unread, and it is held to the size of any form.
    async fn from_request(req: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        if !is_multipart(&req) {
            let Form(pairs) = Form::<Vec<(String, String)>>::from_request(req, state)
                .await
                .map_err(|e| AppError::bad_request(format!("invalid form body: {e}")))?;
            return Ok(Self {
                form: PostedForm(pairs),
                files: Vec::new(),
            });
        }
        let mut req = req;
        let user = match req.extensions().get::<Session>().cloned() {
            Some(session) => super::helpers::get_user_context(&session, state).await,
            None => UserContext::anonymous(),
        };
        let takes_files = may_create_media(&ViewerFacts::of(&user));
        if takes_files {
            DefaultBodyLimit::max(state.files().upload_body_limit()).apply(&mut req);
        }
        let ceiling = state.files().upload_ceiling();
        let refused = |e: MultipartError| {
            if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                AppError::with_status(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "The form is too large to save. Its files may have {} together.",
                        format_size(ceiling)
                    ),
                )
            } else {
                AppError::bad_request("The form could not be read.")
            }
        };
        let mut parts = Multipart::from_request(req, state)
            .await
            .map_err(|_| AppError::bad_request("The form could not be read."))?;
        let mut post = Self::default();
        let mut names = HashSet::new();
        while let Some(part) = parts.next_field().await.map_err(refused)? {
            let name = part.name().unwrap_or_default().to_string();
            let Some(filename) = part.file_name().map(str::to_string) else {
                names.insert(name.clone());
                post.form
                    .0
                    .push((name, part.text().await.map_err(refused)?));
                continue;
            };
            // An input no file was chosen with is sent all the same.
            // Of several files with one input the first is taken.
            if filename.is_empty() || !names.insert(name.clone()) {
                continue;
            }
            if takes_files {
                let content_type = part.content_type().map(str::to_string);
                post.files.push(PostedFile {
                    element: name.clone(),
                    name: filename.clone(),
                    content_type,
                    bytes: part.bytes().await.map_err(refused)?,
                });
            }
            post.form.0.push((name, filename));
        }
        Ok(post)
    }
}

// =============================================================================
// What each field lists
// =============================================================================

/// What a `Media` field listed when its form was last shown.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Listed {
    /// The media items, chosen or not, in the order they are listed.
    offered: Vec<Uuid>,
    /// The words searched for, trimmed.
    words: String,
    /// Whether it was searched at all.
    searched: bool,
    /// Where a search for older media goes on ([`Place::token`]). It is kept
    /// here and not on the page: it may name a media item the editor may not see.
    older: Option<String>,
}

/// What the `Media` fields of the form `state` was saved for listed, by field
/// name.
fn listed_in(state: &FormState) -> HashMap<String, Listed> {
    state
        .extra
        .get(LISTED)
        .and_then(|listed| serde_json::from_value(listed.clone()).ok())
        .unwrap_or_default()
}

/// A search a submission asks for.
struct Asked<'a> {
    field: &'a str,
    /// Past which media item; `None` from the newest.
    after: Option<Place>,
}

/// The search `posted` asks for, of a form that listed `listed`: by its button,
/// or by Enter in a field's words, which is told from Enter anywhere else by
/// the words being others than those last searched for.
fn asked<'a>(posted: &PostedForm, listed: &'a HashMap<String, Listed>) -> Option<Asked<'a>> {
    let words = |field: &str| {
        posted
            .get(&media_parts::words(field))
            .map_or("", str::trim)
            .to_string()
    };
    let mut fields: Vec<(&String, &Listed)> = listed.iter().collect();
    fields.sort_by_key(|(field, _)| *field);
    let enter =
        posted.contains(ENTER) || posted.get(crate::content::preview::BUTTON) == Some(ENTER_VALUE);
    for (field, was) in &fields {
        if posted.contains(&media_parts::older(field)) {
            // Older than what other words found means nothing for these.
            let same = words(field) == was.words;
            return Some(Asked {
                field,
                after: was.older.as_deref().and_then(Place::parse).filter(|_| same),
            });
        }
        if posted.contains(&media_parts::find(field)) {
            return Some(Asked { field, after: None });
        }
    }
    fields
        .into_iter()
        .filter(|(field, was)| enter && words(field) != was.words)
        .map(|(field, _)| Asked { field, after: None })
        .next()
}

/// Whether `posted` may ask for a search, which only its form's state tells for
/// certain: a submission by any other button reads no state for it.
fn may_ask(posted: &PostedForm) -> bool {
    posted.contains(ENTER)
        || posted.get(crate::content::preview::BUTTON) == Some(ENTER_VALUE)
        || posted
            .0
            .iter()
            .any(|(name, _)| name.ends_with("--find") || name.ends_with("--older"))
}

/// Whether `posted` asks to search a `Media` field, so that the form is to be
/// shown again and nothing saved. Its token is checked here, once, as
/// [`super::item_form::process`] checks that of a save.
///
/// # Errors
///
/// [`ProcessError::Csrf`].
pub(crate) async fn searches(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    posted: &PostedForm,
) -> Result<bool, ProcessError> {
    if !may_ask(posted) {
        return Ok(false);
    }
    let Some(form_state) = recall(state, user, content_type, item, posted).await else {
        // The save answers that the form has expired.
        return Ok(false);
    };
    if asked(posted, &listed_in(&form_state)).is_none() {
        return Ok(false);
    }
    let token = posted.get("_token").unwrap_or_default();
    if crate::form::csrf::verify_csrf_token(session, token)
        .await
        .unwrap_or(false)
    {
        Ok(true)
    } else {
        Err(ProcessError::Csrf)
    }
}

/// The state of the form `posted` was sent from, when that was a form of `item`
/// (or of a new item of `content_type`): a preview of one item allows no save of
/// another.
async fn recall(
    state: &AppState,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    posted: &PostedForm,
) -> Option<FormState> {
    let build_id = posted.get("_form_build_id").unwrap_or_default();
    let found = state.forms().recall(build_id, user.id).await?;
    (found.item_type.as_deref() == Some(content_type.machine_name.as_str())
        && found.item_id == item.map(|i| i.id))
    .then_some(found)
}

/// The `Media` fields of a form about to be built.
#[derive(Default)]
pub(crate) struct FormMedia {
    /// What each shows, by field name.
    pub widgets: HashMap<String, MediaWidget>,
    /// Whether one of them offers an upload, so the form is sent in parts.
    pub uploads: bool,
    /// Whether the form answers a search under a preview made before it.
    pub previewed: bool,
    /// Whether one of them can be changed.
    pub editable: bool,
    /// How large a file `user` may upload, when a field offers one.
    pub limit: Option<UploadLimitSummary>,
    text: Option<AdminText>,
    listed: HashMap<String, Listed>,
}

impl FormMedia {
    /// Keep what the fields list in the state of their form.
    pub fn remember(&self, form_state: &mut FormState) {
        if self.listed.is_empty() {
            return;
        }
        if let Ok(listed) = serde_json::to_value(&self.listed) {
            form_state.extra.insert(LISTED.to_string(), listed);
        }
    }

    /// The button a browser presses for Enter, the first of the form: not
    /// "Find media", which stands before Save. `None` when no field can be
    /// searched, where the form's own first button is the right one.
    ///
    /// `save` says whether the form offers Save.
    pub fn enter_button(&self, save: bool) -> Option<String> {
        let text = self.text.as_ref().filter(|_| self.editable)?;
        Some({
            let (name, value, label) = if save {
                (ENTER, "1", "Save")
            } else {
                (crate::content::preview::BUTTON, ENTER_VALUE, "Preview")
            };
            format!(
                r#"<button type="submit" name="{name}" value="{value}" class="visually-hidden" tabindex="-1" aria-hidden="true">{}</button>"#,
                text.html(label, &[])
            )
        })
    }
}

/// What a `Media` field's select says on a form with no search.
const NEWEST_HELP: &str = "The media chosen already come first, then only the newest 50 media \
                           items you may use.";

/// What each `Media` field of the form for `item` shows, for a form at `action`. A form
/// that reads neither a search nor an upload gives `None`: what may be chosen on it is
/// listed from the start, the media chosen and the newest others.
///
/// A form shown for the first time lists the media the item holds. One shown
/// again, for `posted`, lists what is chosen now and what it listed before, but
/// for the field `posted` asks to search, which lists what is found. All the
/// names are read in one statement; a search is one more.
///
/// # Errors
///
/// A statement's failure.
#[allow(clippy::too_many_arguments)] // One form's every input; a struct would only rename them.
pub(crate) async fn form_media(
    state: &AppState,
    user: &UserContext,
    content_type: &ContentTypeDefinition,
    item: Option<&Item>,
    posted: Option<&PostedForm>,
    modes: &HashMap<String, FieldMode>,
    action: Option<&str>,
) -> anyhow::Result<FormMedia> {
    let mode = |field: &FieldDefinition| modes.get(&field.field_name).copied().unwrap_or_default();
    let fields: Vec<&FieldDefinition> = content_type
        .fields
        .iter()
        .filter(|f| media_field::is_media_field(f) && mode(f) != FieldMode::Hidden)
        .collect();
    let mut out = FormMedia::default();
    if fields.is_empty() {
        return Ok(out);
    }
    let text = AdminText::for_page(state, user, action.unwrap_or_default()).await;
    let before_state = match posted {
        Some(posted) => recall(state, user, content_type, item, posted).await,
        None => None,
    };
    let before = before_state.as_ref().map(listed_in).unwrap_or_default();
    let search = posted.and_then(|posted| asked(posted, &before));
    out.previewed = search.is_some()
        && before_state.as_ref().is_some_and(|s| {
            s.extra.get(crate::content::preview::PREVIEWED) == Some(&Value::Bool(true))
        });

    let stored = |field: &FieldDefinition| {
        file_refs::distinct_uuids(item.and_then(|i| i.fields.get(&field.field_name)))
    };
    let mut named = HashMap::new();
    let mut chosen: HashMap<&str, Vec<Uuid>> = HashMap::new();
    for field in &fields {
        let name = field.field_name.as_str();
        let held = stored(field);
        let selected: Vec<Uuid> = match posted {
            Some(posted) if mode(field) == FieldMode::Editable => posted
                .checkbox_values(name)
                .into_iter()
                .filter_map(|id| id.trim().parse().ok())
                .collect(),
            _ => held.clone(),
        };
        let mut listed = before.get(name).cloned().unwrap_or(Listed {
            offered: held,
            ..Listed::default()
        });
        if let Some(search) = search.as_ref().filter(|s| s.field == name) {
            let words = posted
                .and_then(|p| p.get(&media_parts::words(name)))
                .unwrap_or_default()
                .trim();
            let types = media_field::allowed_types(field);
            let Found { media, older } = state
                .items()
                .find_media(user, &types, words, search.after)
                .await?;
            listed = Listed {
                offered: media.iter().map(|m| m.id).collect(),
                words: words.to_string(),
                searched: true,
                older: older.map(|place| place.token()),
            };
            named.extend(media.into_iter().map(|m| (m.id, m)));
        } else if action.is_none() && mode(field) == FieldMode::Editable {
            let types = media_field::allowed_types(field);
            let newest = state.items().find_media(user, &types, "", None).await?;
            listed.offered.extend(newest.media.iter().map(|m| m.id));
            named.extend(newest.media.into_iter().map(|m| (m.id, m)));
        }
        chosen.insert(name, selected);
        out.listed.insert(name.to_string(), listed);
    }

    // Every name still wanted, in one statement for all the fields.
    let mut wanted: Vec<Uuid> = fields
        .iter()
        .flat_map(|field| {
            let name = field.field_name.as_str();
            let selected = chosen.get(name).into_iter().flatten();
            selected.chain(out.listed.get(name).into_iter().flat_map(|l| &l.offered))
        })
        .copied()
        .filter(|id| !named.contains_key(id))
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    let held: Vec<Uuid> = fields.iter().flat_map(|field| stored(field)).collect();
    named.extend(state.items().media_listed(user, &wanted, &held).await?);

    let unseen = text.plain("A media item you may not see", &[]);
    let hidden = text.plain("not shown to visitors", &[]);
    let editable = fields
        .iter()
        .filter(|field| mode(field) == FieldMode::Editable);
    let offers = Uploads::offered(state, user, content_type, item, editable.copied()).await;
    for field in fields {
        let name = &field.field_name;
        let selected = chosen.remove(name.as_str()).unwrap_or_default();
        let listed = out.listed.get(name).cloned().unwrap_or_default();
        let mut seen = HashSet::new();
        let options: Vec<(String, String)> = selected
            .iter()
            .chain(&listed.offered)
            .filter(|id| seen.insert(**id))
            .map(|id| {
                let label = match named.get(id) {
                    Some(media) => {
                        let name = media.name.clone().unwrap_or_else(|| unseen.clone());
                        if media.shown {
                            name
                        } else {
                            format!("{name} ({hidden})")
                        }
                    }
                    None => unseen.clone(),
                };
                (id.to_string(), label)
            })
            .collect();
        if mode(field) == FieldMode::ReadOnly {
            out.listed.remove(name);
        } else {
            out.editable = true;
        }
        let offer = offers.for_field(field, &text).filter(|_| action.is_some());
        let upload = offer.map(|mut upload| {
            upload.again = posted.is_some_and(|p| p.get(&media_parts::upload(name)).is_some());
            upload
        });
        out.uploads |= upload.is_some() && mode(field) == FieldMode::Editable;
        let none_found = listed.searched && listed.offered.is_empty();
        out.widgets.insert(
            name.clone(),
            MediaWidget {
                help: match action {
                    Some(_) => help(
                        &listed,
                        none_found,
                        options.is_empty(),
                        field,
                        upload.is_some(),
                    ),
                    None => Some(NEWEST_HELP),
                },
                older: listed.older.is_some().then(|| {
                    let line = if none_found {
                        "There may be more, older ones: not all of the media were looked through."
                    } else {
                        "There may be more, older ones than these."
                    };
                    text.html(line, &[])
                }),
                options,
                words: listed.words,
                upload,
                action: action.map(str::to_string),
            },
        );
    }
    out.text = Some(text);
    out.limit = offers.limit;
    Ok(out)
}

/// What a field's select says beside itself.
fn help(
    listed: &Listed,
    none_found: bool,
    empty: bool,
    field: &FieldDefinition,
    uploads: bool,
) -> Option<&'static str> {
    if none_found && listed.words.is_empty() {
        Some("There is no media to choose.")
    } else if none_found {
        Some("No media match these words.")
    } else if empty && uploads {
        Some("Nothing is chosen. Find media, or upload a file.")
    } else if empty {
        Some("Nothing is chosen. Find media to choose from.")
    } else if crate::content::field_values::stores_a_list(field) {
        Some("To choose several, or to leave one out, hold Ctrl (Command on a Mac) and click.")
    } else {
        None
    }
}

// =============================================================================
// Uploads
// =============================================================================

/// A media type a file can be uploaded into, as a form offers it.
struct UploadType {
    name: String,
    accepts: &'static [&'static str],
    source: &'static crate::content::media::MediaSource,
    alt: bool,
    decorative: bool,
}

/// The uploads a form's `Media` fields offer one person.
#[derive(Default)]
struct Uploads {
    /// The media types of a file; none for a person who may not create media.
    types: Vec<UploadType>,
    /// How large a file they may upload.
    limit: Option<UploadLimitSummary>,
}

impl Uploads {
    /// The uploads offered to `user` on the form of `item`, for the `Media`
    /// fields they can change: none to who may not create media, nor on a
    /// comment, a tag or a menu link, which are saved by their own rules. The
    /// limit is read only when one of the `fields` takes a file.
    async fn offered<'f>(
        state: &AppState,
        user: &UserContext,
        content_type: &ContentTypeDefinition,
        item: Option<&Item>,
        mut fields: impl Iterator<Item = &'f FieldDefinition>,
    ) -> Self {
        use crate::content::kind::{COMMENT_CODE, TAG_CODE};
        let apart = content_type.machine_name == MENU_LINK_TYPE
            || item.is_some_and(|i| matches!(i.kind, COMMENT_CODE | TAG_CODE));
        if apart || !may_create_media(&ViewerFacts::of(user)) {
            return Self::default();
        }
        let types = upload_types(state);
        if !fields.any(|field| taken_by(&types, field).next().is_some()) {
            return Self::default();
        }
        // The limit is only shown: the upload enforces it.
        let limit = state.files().upload_limit_summary(user.id).await.ok();
        Self { types, limit }
    }

    /// The upload of `field`, when it takes a type a file makes.
    fn for_field(&self, field: &FieldDefinition, text: &AdminText) -> Option<MediaUploadInput> {
        let types: Vec<&UploadType> = taken_by(&self.types, field).collect();
        if types.is_empty() {
            return None;
        }
        let mut accept: Vec<&str> = types.iter().flat_map(|t| t.accepts).copied().collect();
        accept.sort_unstable();
        accept.dedup();
        // Of the types this field takes: another may be allowed larger files.
        let takes = |mime: &str| types.iter().any(|t| t.source.accepts(mime).is_some());
        let limit = self
            .limit
            .as_ref()
            .map(|limit| format_size(limit.largest_of(takes)));
        Some(MediaUploadInput {
            accept: (!accept.contains(&"*")).then(|| accept.join(",")),
            alt: types.iter().any(|t| t.alt),
            decorative: types.iter().any(|t| t.decorative),
            limit: limit
                .as_deref()
                .map(|size| text.html("A file may have up to {size}.", &[("size", size)])),
            again: false,
        })
    }
}

/// The media types of the site that a file makes.
fn upload_types(state: &AppState) -> Vec<UploadType> {
    state
        .content_types()
        .media_types()
        .into_iter()
        .filter_map(|(definition, settings)| {
            let source = settings?.source()?;
            let has = |name: &str| definition.fields.iter().any(|f| f.field_name == name);
            Some(UploadType {
                accepts: source.accepts,
                source,
                alt: ALT_FIELDS.into_iter().any(has),
                decorative: has(DECORATIVE_FIELD),
                name: definition.machine_name,
            })
        })
        .filter(|t| !t.accepts.is_empty())
        .collect()
}

/// Those of `types` that `field` takes.
fn taken_by<'t>(
    types: &'t [UploadType],
    field: &FieldDefinition,
) -> impl Iterator<Item = &'t UploadType> {
    let allowed = media_field::allowed_types(field);
    types
        .iter()
        .filter(move |t| allowed.is_empty() || allowed.contains(&t.name))
}

/// An upload of a submission, checked but not stored.
#[derive(Debug, Clone)]
pub(crate) struct Pending {
    upload: MediaUpload,
    mime: String,
    bytes: Bytes,
}

/// The uploads of a submission: those its fields take, and what is wrong with
/// the others.
#[derive(Debug, Default)]
pub(crate) struct Sent {
    pub uploads: Vec<Pending>,
    /// By field name.
    pub errors: HashMap<String, ValidationError>,
}

impl Pending {
    /// The files `post` sends for the `Media` fields of `content_type`, each to
    /// become a media item of the type its field takes files of its MIME type
    /// in.
    pub fn of(state: &AppState, content_type: &ContentTypeDefinition, post: &ItemPost) -> Sent {
        let mut sent = Sent::default();
        let mut types = None;
        for field in content_type
            .fields
            .iter()
            .filter(|f| media_field::is_media_field(f))
        {
            let name = &field.field_name;
            let element = media_parts::upload(name);
            if post.form.get(&element).is_none_or(str::is_empty) {
                continue;
            }
            let Some(file) = post.files.iter().find(|f| f.element == element) else {
                // Its bytes were not read: this person may not create media.
                let refused = ValidationError::form("You may not upload media.");
                sent.errors.insert(name.clone(), refused);
                continue;
            };
            let mime = resolve_mime_type(file.content_type.as_deref(), &file.name);
            let types = types.get_or_insert_with(|| upload_types(state));
            // The closest of the types: an image type before one of any file.
            let best = closest(taken_by(types, field), &mime, |t| (&t.name, t.source));
            let Some(taken) = best else {
                let refused = ValidationError::field(
                    element,
                    format!("{} does not take a file of this type.", field.label),
                );
                sent.errors.insert(name.clone(), refused);
                continue;
            };
            sent.uploads.push(Pending {
                upload: MediaUpload {
                    field: name.clone(),
                    id: Uuid::now_v7(),
                    file: Uuid::nil(),
                    media_type: taken.name.clone(),
                    name: file.name.clone(),
                    alt: post.form.get(&media_parts::alt(name)).map(str::to_string),
                    decorative: post.form.contains(&media_parts::decorative(name)),
                },
                mime,
                bytes: file.bytes.clone(),
            });
        }
        sent
    }

    /// The field it is for, and the id its media item gets.
    pub fn names(&self) -> (&str, Uuid) {
        (&self.upload.field, self.upload.id)
    }
}

/// Store the files of `uploads`, for the save that makes their media items.
///
/// # Errors
///
/// What refused one of them, beside its input; none is kept then.
pub(crate) async fn store(
    state: &AppState,
    user: &UserContext,
    uploads: Vec<Pending>,
) -> Result<Vec<MediaUpload>, Vec<ValidationError>> {
    let mut stored: Vec<MediaUpload> = Vec::with_capacity(uploads.len());
    let mut errors = Vec::new();
    for pending in uploads {
        let mut upload = pending.upload;
        match state
            .files()
            .upload(user.id, &upload.name, &pending.mime, &pending.bytes)
            .await
        {
            Ok(file) => {
                upload.file = file.id;
                stored.push(upload);
            }
            Err(e) => {
                let message = if e.is::<UploadRejected>() {
                    e.to_string()
                } else {
                    tracing::error!(error = %e, "a form's upload could not be stored");
                    "The file could not be stored. Try again.".to_string()
                };
                errors.push(ValidationError::field(
                    media_parts::upload(&upload.field),
                    message,
                ));
            }
        }
    }
    if errors.is_empty() {
        return Ok(stored);
    }
    discard(state, &stored).await;
    Err(errors)
}

/// Take the files of `uploads` away again, once the save they were for has been
/// refused. A file whose media item was made all the same (what failed came
/// after the save) stays. One that is not removed is a temporary file, which the
/// cron takes.
pub(crate) async fn discard(state: &AppState, uploads: &[MediaUpload]) {
    for upload in uploads {
        if !matches!(Item::find_by_id(state.db(), upload.id).await, Ok(None)) {
            continue;
        }
        if let Err(e) = state.files().delete(upload.file).await {
            tracing::warn!(error = %e, file_id = %upload.file, "a refused upload was not removed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn posted(pairs: &[(&str, &str)]) -> PostedForm {
        PostedForm(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn listed(words: &str) -> HashMap<String, Listed> {
        ["photos", "video"]
            .into_iter()
            .map(|field| {
                let listed = Listed {
                    words: words.to_string(),
                    ..Listed::default()
                };
                (field.to_string(), listed)
            })
            .collect()
    }

    #[test]
    fn a_button_names_the_field_it_searches() {
        let listed = listed("");
        let form = posted(&[("photos--words", "sea"), ("video--find", "")]);
        assert_eq!(asked(&form, &listed).map(|a| a.field), Some("video"));
        assert!(asked(&posted(&[("other--find", "")]), &listed).is_none());
        assert!(asked(&posted(&[("photos--words", "sea")]), &listed).is_none());
    }

    #[test]
    fn enter_searches_only_for_new_words() {
        let listed = listed("sea");
        let same = [("photos--words", " sea "), ("video--words", "sea")];
        let mut form = posted(&same);
        form.0.push((ENTER.to_string(), "1".to_string()));
        assert!(asked(&form, &listed).is_none());
        let mut form = posted(&[("photos--words", "sea"), ("video--words", "")]);
        form.0
            .push(("preview".to_string(), ENTER_VALUE.to_string()));
        assert_eq!(asked(&form, &listed).map(|a| a.field), Some("video"));
    }

    #[test]
    fn older_media_of_other_words_are_not_older() {
        let mut listed = listed("sea");
        let place = format!("{}.7", Uuid::from_u128(1));
        let ask = |listed: &HashMap<String, Listed>, words: &str| {
            asked(
                &posted(&[("photos--words", words), ("photos--older", "1")]),
                listed,
            )
            .and_then(|a| a.after)
        };
        assert_eq!(ask(&listed, "sea"), None, "it listed all there were");
        if let Some(photos) = listed.get_mut("photos") {
            photos.older = Some(place.clone());
        }
        assert_eq!(ask(&listed, "sea").map(|p| p.token()), Some(place));
        assert_eq!(ask(&listed, "land"), None);
    }
}
