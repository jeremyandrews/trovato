//! Where the translation screen is for each kind of item (BG167, T11).
//!
//! [`super::admin_translation`] is one screen for every kind that is
//! translated. What differs is who opens it, which page of the admin it is
//! under, and where the original is edited, and it is all here.
//!
//! A kind that has no screens of its own yet (tags, until they are items) is
//! under the content list, as every item was.

use uuid::Uuid;

use super::item_tasks::edit_path;
use crate::content::TRANSLATE_CONTENT;
use crate::content::kind::{CONTENT_CODE, MEDIA_CODE, MENU_LINK_CODE, TILE_CODE};
use crate::i18n::UiMessage;
use crate::models::Item;
use crate::state::AppState;
use crate::tap::UserContext;

/// What the tile screens keep of a tile beside its fields: the same in every
/// language, as the fields that are.
const TILE_FACTS: [&str; 3] = ["Region", "Weight", "Visibility"];

/// Whether this site translates at all: the plugin that serves the screen is
/// on, and there is a language to translate into.
pub(super) fn offered(state: &AppState) -> bool {
    state.known_languages().len() > 1
        && state.is_plugin_enabled(crate::plugin::names::CONTENT_TRANSLATION)
}

/// Whether `viewer` may open the translation screen of `item`, which they may
/// see.
///
/// The form of content asks for `translate content` by name: whoever edits
/// content and lacks it translates with the tools and goes back in the history
/// ([`crate::content::ItemService::may_translate`]). Any other kind asks that
/// rule alone, which is who may edit the item: `translate content` opens none.
///
/// No screen translates a profile yet.
pub(super) async fn may_open(state: &AppState, viewer: &UserContext, item: &Item) -> bool {
    if item.kind == crate::content::kind::PROFILE_CODE {
        false
    } else if item.kind == CONTENT_CODE {
        viewer.can(TRANSLATE_CONTENT)
    } else {
        state.items().may_translate(item, viewer).await
    }
}

/// The address of the languages of item `id`.
pub(super) fn languages_path(id: Uuid) -> String {
    format!("/admin/content/{id}/translate")
}

/// Where a Translate link beside `item` leads, `None` when `viewer` is not to
/// have one.
pub(super) async fn link(state: &AppState, viewer: &UserContext, item: &Item) -> Option<String> {
    (offered(state) && may_open(state, viewer, item).await).then(|| languages_path(item.id))
}

/// Where an item belongs in the admin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Home {
    /// The page its screens are under, which the navigation marks; `None` for
    /// content, whose screens have their addresses there.
    under: Option<String>,
    /// Where the item itself is edited.
    pub original: String,
}

impl Home {
    /// Where `item` belongs, for `viewer`. A placement or a menu that cannot be
    /// read is logged, and leaves the list of the kind.
    pub async fn of(state: &AppState, viewer: &UserContext, item: &Item) -> Self {
        let under = |page: &str| Some(page.to_string());
        let unread = |e: anyhow::Error| {
            tracing::warn!(error = %e, item_id = %item.id, "where an item is edited could not be read");
        };
        match item.kind {
            MEDIA_CODE => Self {
                under: under("/admin/content/media"),
                original: edit_path(viewer, item.id),
            },
            TILE_CODE => {
                let tiles = "/admin/structure/tiles";
                let placed = crate::models::tile_placement::first_of_tile(state.db(), item.id)
                    .await
                    .map_err(unread)
                    .ok()
                    .flatten();
                Self {
                    under: under(tiles),
                    original: match placed {
                        Some(placement) => format!("{tiles}/{placement}/edit"),
                        None => tiles.to_string(),
                    },
                }
            }
            MENU_LINK_CODE => {
                let menus = "/admin/structure/menus";
                let menu = crate::content::menu_link_kind::menu_of(state.db(), item.id)
                    .await
                    .map_err(unread)
                    .ok()
                    .flatten();
                let original = match menu {
                    Some(menu) => format!("{menus}/{menu}"),
                    None => menus.to_string(),
                };
                Self {
                    under: Some(original.clone()),
                    original,
                }
            }
            _ => Self {
                under: None,
                original: format!("/admin/content/{}/edit", item.id),
            },
        }
    }

    /// What the admin shell places the screen at `path` by: `path` itself, or
    /// one under the page of the kind.
    pub fn place(&self, path: &str) -> String {
        match &self.under {
            Some(page) => format!("{page}/translate"),
            None => path.to_string(),
        }
    }
}

/// What is the same in every language of an item of kind `kind` and is no field
/// of it, as English labels.
pub(super) fn shared_facts(kind: i16) -> Vec<UiMessage> {
    let facts: &[&'static str] = if kind == TILE_CODE { &TILE_FACTS } else { &[] };
    facts.iter().map(|label| UiMessage::new(*label)).collect()
}
