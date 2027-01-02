//! Live page builder blocks (B651): components a plugin's code draws each time
//! a page is viewed.
//!
//! A component whose file says `live = true` has no template. Before a page is
//! rendered, [`draw`] collects the live blocks of all its page builder fields
//! and calls each plugin's `tap_component` once, with all of that plugin's
//! blocks, as the viewer and under the limits and host interfaces of
//! `tap_page`. What it answers is settled here into finished HTML, which
//! `content::page_builder` puts where the block is:
//!
//! - `body` is cleaned as `tap_item_view` output is
//!   ([`crate::display::plugin_output::sanitize`]);
//! - `form` is built, drawn and later checked by the code that serves a
//!   `tap_page` form ([`super::plugin_api`]). It must name one of the plugin's
//!   own `POST` routes as its `action`. Its ids are made the block's own, so two
//!   copies on one page do not mix.
//!
//! A submission that fails its checks is answered by `show_failed`: the page
//! the block is on, drawn again for the same visitor, with the errors and what
//! they typed in that block, under 422. In the editor and the previews
//! ([`LiveMode::Preview`], [`LiveMode::Canvas`]) a form is drawn switched off: no token is minted and
//! no form state saved.
//!
//! A page holding a live block is kept by no cache
//! (`middleware::edge_cache::record_live_page`).

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Value, json};
use tower_sessions::Session;
use trovato_sdk::types::{LiveBlock, LiveBlockOutput, LiveBlockRequest};
use uuid::Uuid;

use super::helpers::PageReferences;
use super::plugin_api::FormTargets;
use crate::content::page_builder::{self, LiveBlockCall, LiveOutcome, MAX_LIVE_BLOCKS, PuckPage};
use crate::content::page_builder_components::LIVE_TAP;
use crate::content::submission::PostedForm;
use crate::form::{ElementType, Form, FormElement, ValidationError};
use crate::middleware::language::ResolvedLanguage;
use crate::state::AppState;
use crate::tap::{RequestState, UserContext};

/// The longest id an editor gave a block that is used as its key.
const MAX_KEY: usize = 200;

/// Where live blocks are being drawn, which says whether their forms work.
#[derive(Debug, Clone, Copy)]
pub enum LiveMode<'a> {
    /// A page a visitor looks at: a form can be sent, and a failed submission
    /// comes back to this page.
    Page(&'a LivePage<'a>),
    /// A revision or an unsaved item, as its page would be: a form is drawn with
    /// its controls switched off.
    Preview,
    /// The editor's canvas, whose sources are components each shown alone: as
    /// [`Self::Preview`], but the page's limit counts within each.
    Canvas,
}

/// What a page shows: which of the pages that draw page builder fields it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// An item's own page (the front page may be one).
    Item(Uuid),
    /// An account's page, by the account's id.
    Account(Uuid),
}

/// The page a visitor looks at, as its route knows it.
#[derive(Debug, Clone, Copy)]
pub struct LivePage<'a> {
    /// The visitor's session, which a form's token is minted in.
    pub session: &'a Session,
    /// What the page shows.
    pub shown: Shown,
    /// Its address as asked for, language prefix included.
    pub path: &'a str,
    /// The query string it was asked for with.
    pub query: Option<&'a str>,
    /// The stage the page is read in besides Live, if any.
    pub stage: Option<Uuid>,
    /// The form a visitor sent from this page that failed its checks.
    pub failed: Option<&'a FailedBlock<'a>>,
}

/// A submission of a live block's form that failed its checks, to show in the
/// block again.
#[derive(Debug)]
pub struct FailedBlock<'a> {
    /// The id of the form that was posted.
    form_id: &'a str,
    /// What the visitor posted.
    posted: &'a PostedForm,
    /// Why it was refused.
    errors: &'a [ValidationError],
    /// The block the form is in, from the saved form state.
    key: String,
    /// Set once the block has drawn the form again.
    drawn: AtomicBool,
}

impl<'a> FailedBlock<'a> {
    /// `posted`, a submission of the form `form_id`, refused for `errors`.
    pub(super) fn new(
        form_id: &'a str,
        posted: &'a PostedForm,
        errors: &'a [ValidationError],
    ) -> Self {
        Self {
            form_id,
            posted,
            errors,
            key: String::new(),
            drawn: AtomicBool::new(false),
        }
    }
}

/// One page builder value and where what its live blocks draw goes.
pub struct LiveSource<'a> {
    /// The value, its zones included when they are drawn with it.
    pub page: &'a PuckPage,
    /// Its resolved references, which gain the outcome of each live block.
    pub references: &'a mut PageReferences,
}

/// One live block found, waiting for its plugin.
struct Waiting {
    /// Which [`LiveSource`] it is in.
    source: usize,
    /// What its plugin answers by.
    key: String,
    call: LiveBlockCall,
}

/// Draw every live block of `sources`, which are shown together: each plugin is
/// called once, with all its blocks. `item` is the item shown, which the viewer
/// may see. Does nothing, and costs nothing, when there is none.
///
/// A plugin that does not run here is not called: on a hosted network that is
/// one the site does not run.
pub async fn draw(
    state: &AppState,
    viewer: &UserContext,
    language: &str,
    item: Option<Uuid>,
    mode: LiveMode<'_>,
    sources: &mut [LiveSource<'_>],
) {
    let registry = state.page_builder_components();
    let mut waiting: Vec<Waiting> = Vec::new();
    let mut keys: HashSet<String> = HashSet::new();
    for (n, source) in sources.iter().enumerate() {
        for call in
            page_builder::collect_live_blocks(source.page, registry, &source.references.resolved)
        {
            let key = own_key(&mut keys, call.id.as_deref(), format!("{n}:{}", call.path));
            waiting.push(Waiting {
                source: n,
                key,
                call,
            });
        }
    }
    if waiting.is_empty() {
        return;
    }
    // What a plugin that does not run here would have drawn is nothing, until a
    // change of its plugins, which empties the caches itself.
    if waiting
        .iter()
        .any(|block| state.is_plugin_enabled(&block.call.plugin))
    {
        crate::middleware::edge_cache::record_live_page();
    }
    for (block, outcome) in
        crate::shallow::shallow(ask_plugins(state, viewer, language, item, mode, waiting)).await
    {
        if let Some(source) = sources.get_mut(block.source) {
            source
                .references
                .resolved
                .insert_live(block.call.path, outcome);
        }
    }
}

/// The key of a block: the `id` an editor gave it, or its `place` on the page
/// when it has none, a long one or one already in `keys`. An editor may have
/// typed any id, a place among them, so a taken place is made longer.
fn own_key(keys: &mut HashSet<String>, id: Option<&str>, place: String) -> String {
    let mut key = match id {
        Some(id) if id.len() <= MAX_KEY && !keys.contains(id) => id.to_string(),
        _ => place,
    };
    while !keys.insert(key.clone()) {
        key.push('+');
    }
    key
}

/// What came of each of `waiting`, one call for each plugin among them.
async fn ask_plugins(
    state: &AppState,
    viewer: &UserContext,
    language: &str,
    item: Option<Uuid>,
    mode: LiveMode<'_>,
    waiting: Vec<Waiting>,
) -> Vec<(Waiting, LiveOutcome)> {
    let mut settled = Vec::with_capacity(waiting.len());
    // Each plugin's blocks, in page order, each with its number on the page.
    let mut plugins: Vec<(String, Vec<(usize, Waiting)>)> = Vec::new();
    // A page's blocks count together. The canvas sends every version of a block
    // its editor typed at once, each a source of its own.
    let mut asked: HashMap<usize, usize> = HashMap::new();
    for (n, block) in waiting.into_iter().enumerate() {
        if !state.is_plugin_enabled(&block.call.plugin) {
            settled.push((block, LiveOutcome::Absent));
            continue;
        }
        let on_page = match mode {
            LiveMode::Page(_) | LiveMode::Preview => asked.entry(0),
            LiveMode::Canvas => asked.entry(block.source),
        }
        .or_default();
        *on_page += 1;
        if *on_page > MAX_LIVE_BLOCKS {
            settled.push((block, LiveOutcome::OverLimit));
            continue;
        }
        match plugins
            .iter_mut()
            .find(|(name, _)| *name == block.call.plugin)
        {
            Some((_, blocks)) => blocks.push((n, block)),
            None => plugins.push((block.call.plugin.clone(), vec![(n, block)])),
        }
    }
    if plugins.is_empty() {
        return settled;
    }

    let (path, stage) = match mode {
        LiveMode::Page(page) => (page.path.to_string(), page.stage),
        LiveMode::Preview | LiveMode::Canvas => (
            item.map_or_else(|| "/".to_string(), |id| format!("/item/{id}")),
            None,
        ),
    };
    let tap_state = RequestState::new(viewer.clone(), state.tap_services().clone())
        .with_read_context(
            super::helpers::read_stages(state, viewer, stage).await,
            super::gather::query_language(state, language),
        );
    // Read when the first form is drawn, for all of them.
    let targets = OnceLock::new();
    for (plugin, blocks) in plugins {
        let mut request = LiveBlockRequest::default();
        request.path = path.clone();
        request.language = language.to_string();
        request.item_id = item.map(|id| id.to_string());
        request.user_id = viewer.id.to_string();
        request.authenticated = viewer.authenticated;
        request.blocks = blocks
            .iter()
            .map(|(_, block)| {
                let mut asked = LiveBlock::default();
                asked.key = block.key.clone();
                asked.component = block.call.component.clone();
                asked.fields = block.call.fields.clone();
                asked.variant_classes = block.call.variant_classes.clone();
                asked
            })
            .collect();
        let mut answers = call_plugin(state, &plugin, &request, &tap_state).await;
        for (n, block) in blocks {
            let outcome = match answers.as_mut().map(|a| a.remove(&block.key)) {
                // The whole call failed, and was logged.
                None => LiveOutcome::Failed,
                Some(None) => {
                    tracing::warn!(
                        plugin = %plugin,
                        component = %block.call.component,
                        key = %block.key,
                        "tap_component answered nothing for a live block; the block is hidden"
                    );
                    LiveOutcome::Failed
                }
                Some(Some(answer)) => {
                    match settle(
                        state, &plugin, &tap_state, mode, &targets, n, &block.key, answer,
                    )
                    .await
                    {
                        Ok(html) => LiveOutcome::Drawn(html),
                        Err(reason) => {
                            tracing::warn!(
                                plugin = %plugin,
                                component = %block.call.component,
                                key = %block.key,
                                "a live block is hidden: {reason:#}"
                            );
                            LiveOutcome::Failed
                        }
                    }
                }
            };
            settled.push((block, outcome));
        }
    }
    settled
}

/// Call `plugin`'s `tap_component` and read its answer's entries, by key.
/// `None`, logged, when it failed or its answer is not one: the dispatcher logs
/// a trap and a timeout itself.
async fn call_plugin(
    state: &AppState,
    plugin: &str,
    request: &LiveBlockRequest,
    tap_state: &RequestState,
) -> Option<HashMap<String, Value>> {
    let payload = serde_json::to_string(request).ok()?;
    let result = state
        .tap_dispatcher()
        .dispatch_to_plugin(LIVE_TAP, &payload, plugin, tap_state.clone())
        .await?;
    let answer = serde_json::from_str::<Value>(&result.output)
        .ok()
        .and_then(|mut answer| {
            serde_json::from_value(answer.get_mut("blocks").map(Value::take)?).ok()
        });
    if answer.is_none() {
        tracing::warn!(
            plugin = %plugin,
            blocks = request.blocks.len(),
            "tap_component returned an unreadable answer; its live blocks are hidden"
        );
    }
    answer
}

/// The finished HTML of one block from what its plugin answered for it: `n` is
/// its number on the page, `key` what the plugin knows it by, `targets` the
/// routes a form may post to, read on first use.
#[allow(clippy::too_many_arguments)] // One block's place in the page's one call.
async fn settle(
    state: &AppState,
    plugin: &str,
    tap_state: &RequestState,
    mode: LiveMode<'_>,
    targets: &OnceLock<FormTargets>,
    n: usize,
    key: &str,
    answer: Value,
) -> anyhow::Result<String> {
    use anyhow::Context as _;

    let output: LiveBlockOutput =
        serde_json::from_value(answer).context("its entry in the answer cannot be read")?;
    let mut html = clean_body(&output.body)?;
    let Some(form) = output.form.filter(|f| !f.is_null()) else {
        return Ok(html);
    };
    let targets = targets.get_or_init(|| FormTargets::here(state));
    let form = block_form(state, targets, plugin, form)?;
    let drawn = match mode {
        LiveMode::Preview | LiveMode::Canvas => {
            switched_off(&state.theme().render_form_with_errors(&form, &[])?)?
        }
        LiveMode::Page(page) => {
            let failed = page
                .failed
                .filter(|f| f.key == key && f.form_id == form.form_id);
            let drawn = super::plugin_api::draw_plugin_form(
                state,
                page.session,
                plugin,
                tap_state,
                form,
                (super::plugin_api::FORM_LIVE, page.record(key)),
                failed.map(|f| (f.posted, f.errors)),
            )
            .await?;
            if let Some(failed) = failed {
                failed.drawn.store(true, Ordering::Relaxed);
            }
            drawn
        }
    };
    html.push_str(&own_ids(&drawn, n)?);
    Ok(html)
}

/// A block's `body`, cleaned, with any `<h1>` made an `<h2>`: the page has its
/// heading already, and a block cannot know it.
fn clean_body(body: &str) -> anyhow::Result<String> {
    let clean = crate::display::plugin_output::sanitize(body);
    if !clean.contains("<h1") {
        return Ok(clean);
    }
    rewrite(
        &clean,
        vec![lol_html::element!("h1", |el| {
            el.set_tag_name("h2")?;
            Ok(())
        })],
    )
}

/// The form a live block answered with, as the kernel will build it: read by
/// the rules of a `tap_page` form, cleaned, and posting to one of the plugin's
/// own routes.
fn block_form(
    state: &AppState,
    targets: &FormTargets,
    plugin: &str,
    value: Value,
) -> anyhow::Result<Form> {
    let has_action = value
        .get("action")
        .and_then(Value::as_str)
        .is_some_and(|action| !action.is_empty());
    anyhow::ensure!(has_action, "its form names no action");
    let mut form =
        super::plugin_api::plugin_form(plugin, value, "").map_err(|e| anyhow::anyhow!(e))?;
    anyhow::ensure!(
        targets.posts_to(plugin, &form.action, |name| state.is_plugin_enabled(name)),
        "its form's action {:?} is not one of the plugin's own POST routes",
        form.action
    );
    anyhow::ensure!(
        !holds_widget(&form.elements),
        "its form holds a widget, which works only on an item's or an admin form"
    );
    let taken = crate::form::alter_guard::clean_block_form(&mut form);
    if !taken.is_empty() {
        tracing::warn!(
            plugin = %plugin,
            form_id = %form.form_id,
            "took out of a live block's form: {}",
            taken.join(", ")
        );
    }
    form.action = format!("{}{}", crate::i18n::request_language_prefix(), form.action);
    Ok(form)
}

/// Whether a scripted widget is among `elements`: its script finds its inputs
/// by ids, which a live block's form does not keep.
fn holds_widget(elements: &std::collections::BTreeMap<String, FormElement>) -> bool {
    elements.values().any(|element| {
        matches!(element.element_type, ElementType::Widget { .. })
            || holds_widget(&element.children)
    })
}

/// A rendered form that cannot be sent, for a preview: every control disabled,
/// its hidden token and build id gone, and its `<form>`, which the site's
/// stylesheets may name, left naming nowhere to go.
fn switched_off(html: &str) -> anyhow::Result<String> {
    rewrite(
        html,
        vec![
            lol_html::element!("input, select, textarea, button", |el| {
                let kernels = matches!(
                    el.get_attribute("name").as_deref(),
                    Some("_token" | "_form_build_id" | "_ajax_token")
                );
                if kernels {
                    el.remove();
                } else {
                    el.set_attribute("disabled", "")?;
                }
                Ok(())
            }),
            lol_html::element!("script", |el| {
                el.remove();
                Ok(())
            }),
            lol_html::element!("form", |el| {
                for name in ["action", "method", "data-form-pipeline"] {
                    el.remove_attribute(name);
                }
                Ok(())
            }),
        ],
    )
}

/// The attributes of a rendered form that name elements by id.
const ID_ATTRIBUTES: [&str; 12] = [
    "id",
    "for",
    "form",
    "list",
    "data-disabled-by",
    "aria-activedescendant",
    "aria-controls",
    "aria-describedby",
    "aria-details",
    "aria-errormessage",
    "aria-labelledby",
    "aria-owns",
];

/// A rendered form with every id in it, and every reference to one, made that
/// of the page's `n`th live block: two copies of one form never share an id.
fn own_ids(html: &str, n: usize) -> anyhow::Result<String> {
    rewrite(
        html,
        vec![lol_html::element!("*", |el| {
            for name in ID_ATTRIBUTES {
                let Some(value) = el.get_attribute(name) else {
                    continue;
                };
                let own = value
                    .split_whitespace()
                    .map(|id| format!("live{n}-{id}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                el.set_attribute(name, &own)?;
            }
            Ok(())
        })],
    )
}

/// `html` through `handlers`.
fn rewrite(
    html: &str,
    handlers: Vec<(
        std::borrow::Cow<'_, lol_html::Selector>,
        lol_html::ElementContentHandlers<'_>,
    )>,
) -> anyhow::Result<String> {
    lol_html::rewrite_str(
        html,
        lol_html::RewriteStrSettings {
            element_content_handlers: handlers,
            ..lol_html::RewriteStrSettings::default()
        },
    )
    .map_err(|e| anyhow::anyhow!("its HTML cannot be rewritten: {e}"))
}

impl LivePage<'_> {
    /// What the saved state of the form in the block `key` says of where it
    /// is, for [`show_failed`] to find again.
    fn record(&self, key: &str) -> Value {
        let (item, account) = match self.shown {
            Shown::Item(id) => (Some(id), None),
            Shown::Account(id) => (None, Some(id)),
        };
        json!({
            "item": item,
            "account": account,
            "path": self.path,
            "query": self.query,
            "front": super::front::is_front_page_request(),
            "key": key,
        })
    }
}

/// Answer a live block's form that failed its checks: the page the block is on
/// (`shown_on`, from the form's saved state), drawn again as the visitor sees it
/// now, under 422, with the errors and what they typed in that block. When the
/// page is no longer theirs to see, its own answer; when it no longer holds the
/// form, the errors alone.
pub(super) async fn show_failed(
    state: &AppState,
    session: &Session,
    language: ResolvedLanguage,
    shown_on: &Value,
    mut failed: FailedBlock<'_>,
) -> Response {
    let text = |name: &str| shown_on.get(name).and_then(Value::as_str);
    let id = |name: &str| text(name).and_then(|id| id.parse::<Uuid>().ok());
    failed.key = text("key").unwrap_or_default().to_string();
    let path = text("path").unwrap_or("/").to_string();
    let query = text("query").map(str::to_string);

    let (item, account) = (id("item"), id("account"));
    let page = crate::shallow::shallow(async {
        if let Some(item) = item {
            super::item::page_again(state, session, language, item, path, query, &failed).await
        } else if let Some(account) = account {
            super::user_profile::page_again(
                state,
                session,
                &language.0,
                account,
                &path,
                query.as_deref(),
                &failed,
            )
            .await
        } else {
            super::helpers::render_not_found()
        }
    });
    let mut response = if shown_on.get("front") == Some(&Value::Bool(true)) {
        super::front::as_front_page(page).await
    } else {
        page.await
    };
    if response.status() == StatusCode::OK && failed.drawn.load(Ordering::Relaxed) {
        *response.status_mut() = StatusCode::UNPROCESSABLE_ENTITY;
        return response;
    }
    if response.status().is_success() || response.status().is_redirection() {
        // The page no longer offers the form: say what was wrong on its own.
        let messages: Vec<&str> = failed.errors.iter().map(|e| e.message.as_str()).collect();
        return super::plugin_api::error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            &messages.join(" "),
        );
    }
    response
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// An editor may type any id, the place of another block among them.
    #[test]
    fn every_block_has_a_key_of_its_own() {
        let mut keys = HashSet::new();
        let place = |n: usize| format!("0:content[{n}]");
        let long = "x".repeat(MAX_KEY + 1);
        let given = [
            (Some("0:content[1]"), place(0)),
            (None, place(1)),
            (Some("0:content[1]+"), place(2)),
            (Some(long.as_str()), place(3)),
        ]
        .map(|(id, place)| own_key(&mut keys, id, place));
        assert_eq!(given[0], "0:content[1]");
        assert_eq!(keys.len(), 4, "{given:?}");
    }

    #[test]
    fn a_body_keeps_the_page_its_one_heading() {
        assert_eq!(
            clean_body(r#"<h1 class="a">Seats</h1><p onclick="x()">3 left</p>"#).unwrap(),
            r#"<h2 class="a">Seats</h2><p>3 left</p>"#
        );
    }

    #[test]
    fn every_id_and_every_reference_to_one_is_the_blocks_own() {
        let html = own_ids(
            r##"<form id="f"><label for="word">Word</label><input id="word" name="word" aria-describedby="description-word error-word"><p id="error-word">No</p></form>"##,
            3,
        )
        .unwrap();
        for own in [
            r#"<form id="live3-f">"#,
            r#"for="live3-word""#,
            r#"id="live3-word" name="word""#,
            r#"aria-describedby="live3-description-word live3-error-word""#,
            r#"<p id="live3-error-word">"#,
        ] {
            assert!(html.contains(own), "{own} in {html}");
        }
    }

    #[test]
    fn a_previewed_form_cannot_be_sent() {
        let html = switched_off(
            r#"<form id="f" action="/x" method="post" data-form-pipeline><input type="hidden" name="_token" value="t"><input name="a"><select name="b"><option>1</option></select><textarea name="c">x</textarea><button>Go</button></form>"#,
        )
        .unwrap();
        assert!(html.starts_with(r#"<form id="f">"#), "{html}");
        assert!(!html.contains("_token"), "{html}");
        assert_eq!(html.matches("disabled").count(), 4, "{html}");
    }
}
