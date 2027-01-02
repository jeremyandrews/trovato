//! The admin listing pattern's query side: a text filter, a sort, a page.
//!
//! Every admin listing reads its query string through [`ListQuery`] and gives
//! its template a [`ListView`] under `list`. `templates/admin/macros/list.html`
//! draws the rest from it:
//! - the filter form keeps the sort;
//! - each sort button keeps the filters;
//! - each pager link keeps both;
//! - the result count says how many matched.
//!
//! All of it is GET, so it works without JavaScript and its addresses can be
//! shared.
//!
//! The words: `q` is the text filter, `sort` names a column, with a leading
//! `-` for descending, and `page` counts from 1. Other parameters (a type or
//! status select) belong to the listing and are kept as they are.

use std::collections::HashMap;

use serde::Serialize;

/// A sort expression in natural order: `natural!("lower(title)")` is
/// `lower(title) COLLATE trovato_natural`, so "Post 2" sorts before
/// "Post 10" (the collation is migration `20261218000001`). Only in sort
/// expressions, never a column's collation: the `q` filter's `ILIKE` and the
/// name prefix index depend on the default.
macro_rules! natural {
    ($e:literal) => {
        concat!($e, " COLLATE trovato_natural")
    };
}
pub(crate) use natural;

/// The name of a listing filter form's submit button.
const FILTER_SUBMIT: &str = "op";

/// Rows per page on a paged admin listing.
pub const PER_PAGE: i64 = 50;

/// The highest page an address may ask for. Far past any listing's last
/// page, and low enough that its row offset cannot overflow.
const MAX_PAGE: i64 = 1_000_000;

/// A listing's query: the text filter, the sort and the page.
#[derive(Debug, Clone)]
pub struct ListQuery {
    /// The text filter, trimmed; empty when there is none.
    pub q: String,
    /// The sort column's key, when the address names one.
    sort: Option<String>,
    /// Descending, when the sort parameter starts with `-`.
    desc: bool,
    /// The page, from 1.
    pub page: i64,
    /// Every parameter, for the links that keep them.
    params: Vec<(String, String)>,
}

impl ListQuery {
    /// Read the query from a handler's parameters.
    pub fn from_params(params: &HashMap<String, String>) -> Self {
        let q = params
            .get("q")
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let (sort, desc) = match params.get("sort").map(|s| s.trim()) {
            Some(s) if s.starts_with('-') && s.len() > 1 => (Some(s[1..].to_string()), true),
            Some(s) if !s.is_empty() => (Some(s.to_string()), false),
            _ => (None, false),
        };
        let page = params
            .get("page")
            .and_then(|p| p.parse::<i64>().ok())
            .filter(|p| *p >= 1)
            .map_or(1, |p| p.min(MAX_PAGE));
        // The filter form's own button (`op`, see `render_forms`) is not a
        // filter: pressing it with nothing set is an unfiltered listing, and
        // links need not carry it on.
        let mut params: Vec<(String, String)> = params
            .iter()
            .filter(|(k, v)| !v.is_empty() && k.as_str() != FILTER_SUBMIT)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        params.sort();
        Self {
            q,
            sort,
            desc,
            page,
            params,
        }
    }

    /// The text filter as a case-insensitive `ILIKE` pattern that matches
    /// anywhere, with `%`, `_` and `\` taken literally; `None` when there is
    /// no filter.
    pub fn like(&self) -> Option<String> {
        if self.q.is_empty() {
            return None;
        }
        let escaped = self
            .q
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        Some(format!("%{escaped}%"))
    }

    /// Whether `text` matches the text filter, for a listing that filters in
    /// memory: every word of the filter appears, ignoring case.
    pub fn matches(&self, texts: &[&str]) -> bool {
        if self.q.is_empty() {
            return true;
        }
        let haystack = texts.join(" ").to_lowercase();
        self.q
            .to_lowercase()
            .split_whitespace()
            .all(|word| haystack.contains(word))
    }

    /// The sort to use: the address's when it names one of `allowed`, else
    /// `default` (a key of `allowed` and whether it is descending). Returns
    /// the key, whether it is descending, and the column's SQL from `allowed`.
    /// Only the SQL in `allowed` ever reaches a query.
    pub fn sort<'a>(&self, allowed: &[(&'a str, &'a str)], default: (&'a str, bool)) -> Sort<'a> {
        if let Some(key) = &self.sort
            && let Some((k, sql)) = allowed.iter().find(|(k, _)| k == key)
        {
            return Sort {
                key: k,
                desc: self.desc,
                sql,
            };
        }
        let sql = allowed
            .iter()
            .find(|(k, _)| *k == default.0)
            .map(|(_, sql)| *sql)
            .unwrap_or(default.0);
        Sort {
            key: default.0,
            desc: default.1,
            sql,
        }
    }

    /// The row offset of the page.
    pub fn offset(&self) -> i64 {
        (self.page - 1).saturating_mul(PER_PAGE)
    }

    /// The view the template draws, for `total` matching rows of which
    /// `shown` are on this page, sorted by `sort` (when the listing sorts).
    pub fn view(&self, total: i64, shown: usize, sort: Option<&Sort<'_>>) -> ListView {
        let pages = if total <= 0 {
            1
        } else {
            (total + PER_PAGE - 1) / PER_PAGE
        };
        let encode = |skip: &[&str]| -> String {
            let mut s = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in &self.params {
                if !skip.contains(&k.as_str()) {
                    s.append_pair(k, v);
                }
            }
            s.finish()
        };
        let keep = |skip: &[&str]| -> Vec<(String, String)> {
            self.params
                .iter()
                .filter(|(k, _)| !skip.contains(&k.as_str()))
                .cloned()
                .collect()
        };
        ListView {
            q: self.q.clone(),
            sort: sort.map(|s| s.key.to_string()).unwrap_or_default(),
            desc: sort.is_some_and(|s| s.desc),
            sort_param: sort
                .map(|s| format!("{}{}", if s.desc { "-" } else { "" }, s.key))
                .unwrap_or_default(),
            page: self.page.min(pages),
            pages,
            total,
            shown,
            filtered: self.params.iter().any(|(k, _)| k != "sort" && k != "page"),
            query: encode(&["page"]),
            keep_for_sort: keep(&["sort", "page"]),
        }
    }
}

/// A listing's sort: the column's key, its direction, and its SQL.
#[derive(Debug, Clone, Copy)]
pub struct Sort<'a> {
    pub key: &'a str,
    pub desc: bool,
    pub sql: &'a str,
}

impl Sort<'_> {
    /// `ORDER BY` text: the column's SQL and direction. The SQL comes from the
    /// listing's own allowed list, never from the address.
    pub fn order_by(&self) -> String {
        format!("{} {}", self.sql, if self.desc { "DESC" } else { "ASC" })
    }
}

/// What a listing's template draws its filter, sort, count and pager from.
#[derive(Debug, Clone, Serialize)]
pub struct ListView {
    /// The text filter as typed.
    pub q: String,
    /// The sorted column's key; empty when the listing does not sort.
    pub sort: String,
    /// Whether the sort is descending.
    pub desc: bool,
    /// The sort as the address writes it (`title` or `-title`).
    pub sort_param: String,
    /// The page shown, and how many there are.
    pub page: i64,
    pub pages: i64,
    /// Rows that match, and rows on this page.
    pub total: i64,
    pub shown: usize,
    /// Whether any filter or sort is in the address.
    pub filtered: bool,
    /// The query without the page, for pager links.
    pub query: String,
    /// The parameters a sort button keeps: everything but the sort and page.
    pub keep_for_sort: Vec<(String, String)>,
}

/// Sort `rows` in memory by the key `sort` names; `keys` gives each allowed
/// column's sort text for a row. Text is compared in natural order, as the
/// SQL listings sort through `natural!`: without regard to case or
/// accents, with each run of digits compared as the number it spells
/// ("Post 2" before "Post 10"). Rows whose natural keys are equal ("Éclair"
/// and "eclair", "Post 02" and "Post 2") are ordered by the bytes of their
/// lowercased text, as Postgres breaks a tie under a deterministic
/// collation. Zero padded numbers (a weight, a count) order as before.
pub fn sort_rows<T>(rows: &mut [T], sort: &Sort<'_>, keys: &[(&str, fn(&T) -> String)]) {
    if let Some((_, key)) = keys.iter().find(|(k, _)| *k == sort.key) {
        rows.sort_by_cached_key(|row| {
            let lower = key(row).to_lowercase();
            (natural_key(&lower), lower)
        });
        if sort.desc {
            rows.reverse();
        }
    }
}

/// `text`'s natural sort key, as a string whose byte order is the natural
/// order: non-ASCII letters transliterated (`deunicode`) and lowercased, and
/// each run of digits written as `0`, its length (after leading zeros) in
/// five digits, then its digits, so numbers compare by length, then by
/// digit. ASCII is kept as it is, so a separator such as `\0` between two
/// numbers stays one.
pub fn natural_key(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            plain.push(c);
        } else if let Some(ascii) = deunicode::deunicode_char(c) {
            plain.push_str(ascii);
        }
    }
    let plain = plain.to_lowercase();
    let mut out = String::with_capacity(plain.len() + 8);
    let mut digits = String::new();
    let flush = |digits: &mut String, out: &mut String| {
        if digits.is_empty() {
            return;
        }
        let trimmed = digits.trim_start_matches('0');
        let number = if trimmed.is_empty() { "0" } else { trimmed };
        out.push('0');
        out.push_str(&format!("{:05}", number.len()));
        out.push_str(number);
        digits.clear();
    };
    for c in plain.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            flush(&mut digits, &mut out);
            out.push(c);
        }
    }
    flush(&mut digits, &mut out);
    out
}

/// How loudly a listing shows a row's state (docs/admin/design.md, "Icons
/// and status"): only a state that needs someone's attention stands out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusKind {
    /// Something failed or was refused: `--danger-surface`.
    Problem,
    /// Something waits for a person: `--warning-surface`.
    Attention,
    /// The ordinary state: a quiet neutral pill.
    Done,
}

/// Every state an admin listing shows for a row, in one place, so the same
/// state looks the same on every page and the common one (Published) is
/// never as loud as the rare one (Blocked). [`ListState::kind`] is the one
/// place a state's kind is set; `list::status(label, kind)` draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListState {
    Published,
    Unpublished,
    PendingReview,
    Spam,
    Active,
    Blocked,
    Enabled,
    Disabled,
    NotInstalled,
    Permanent,
    Temporary,
    Allow,
    Deny,
    LogError,
    LogWarn,
    LogInfo,
    TimerScheduled,
    TimerPaused,
    TimerRunning,
    TimerFailed,
    FailedToLoad,
}

impl ListState {
    /// Every state, once.
    pub const ALL: [ListState; 21] = [
        ListState::Published,
        ListState::Unpublished,
        ListState::PendingReview,
        ListState::Spam,
        ListState::Active,
        ListState::Blocked,
        ListState::Enabled,
        ListState::Disabled,
        ListState::NotInstalled,
        ListState::Permanent,
        ListState::Temporary,
        ListState::Allow,
        ListState::Deny,
        ListState::LogError,
        ListState::LogWarn,
        ListState::LogInfo,
        ListState::TimerScheduled,
        ListState::TimerPaused,
        ListState::TimerRunning,
        ListState::TimerFailed,
        ListState::FailedToLoad,
    ];

    /// The English word the listings show (the source a template passes to
    /// `t`): the words they showed before, so existing translations match.
    pub fn label(self) -> &'static str {
        match self {
            ListState::Published => "Published",
            ListState::Unpublished => "Unpublished",
            ListState::PendingReview => "Pending review",
            ListState::Spam => "Spam",
            ListState::Active => "Active",
            ListState::Blocked => "Blocked",
            ListState::Enabled => "Enabled",
            ListState::Disabled => "Disabled",
            ListState::NotInstalled => "Not installed",
            ListState::Permanent => "Permanent",
            ListState::Temporary => "Temporary",
            ListState::Allow => "Allow",
            ListState::Deny => "Deny",
            // The site log has always shown the stored level.
            ListState::LogError => "error",
            ListState::LogWarn => "warn",
            ListState::LogInfo => "info",
            ListState::TimerScheduled => "Scheduled",
            ListState::TimerPaused => "Paused",
            ListState::TimerRunning => "Running",
            ListState::TimerFailed => "Failed",
            ListState::FailedToLoad => "Enabled, failed to load",
        }
    }

    /// How loudly the state is shown.
    pub fn kind(self) -> StatusKind {
        match self {
            ListState::Blocked => StatusKind::Problem,
            ListState::Spam => StatusKind::Problem,
            ListState::LogError => StatusKind::Problem,
            ListState::TimerFailed => StatusKind::Problem,
            ListState::FailedToLoad => StatusKind::Problem,
            ListState::TimerPaused => StatusKind::Attention,
            ListState::Unpublished => StatusKind::Attention,
            ListState::PendingReview => StatusKind::Attention,
            ListState::Temporary => StatusKind::Attention,
            ListState::LogWarn => StatusKind::Attention,
            ListState::Published => StatusKind::Done,
            ListState::Active => StatusKind::Done,
            ListState::Enabled => StatusKind::Done,
            ListState::Disabled => StatusKind::Done,
            ListState::NotInstalled => StatusKind::Done,
            ListState::Permanent => StatusKind::Done,
            ListState::Allow => StatusKind::Done,
            ListState::Deny => StatusKind::Done,
            ListState::LogInfo => StatusKind::Done,
            ListState::TimerScheduled => StatusKind::Done,
            ListState::TimerRunning => StatusKind::Done,
        }
    }

    /// An item's `status` (1 published, anything else not).
    pub fn of_item(status: i16) -> Self {
        if status == 1 {
            ListState::Published
        } else {
            ListState::Unpublished
        }
    }

    /// A comment's status.
    pub fn of_comment(status: crate::models::comment::CommentStatus) -> Self {
        use crate::models::comment::CommentStatus;
        match status {
            CommentStatus::Unpublished => ListState::Unpublished,
            CommentStatus::Published => ListState::Published,
            CommentStatus::Pending => ListState::PendingReview,
            CommentStatus::Spam => ListState::Spam,
        }
    }

    /// An account's `status` (1 active, anything else blocked).
    pub fn of_account(status: i16) -> Self {
        if status == 1 {
            ListState::Active
        } else {
            ListState::Blocked
        }
    }

    /// A managed file's status.
    pub fn of_file(status: crate::file::service::FileStatus) -> Self {
        use crate::file::service::FileStatus;
        match status {
            FileStatus::Permanent => ListState::Permanent,
            FileStatus::Temporary => ListState::Temporary,
        }
    }

    /// Something that is on or off (an AI provider).
    pub fn of_enabled(enabled: bool) -> Self {
        if enabled {
            ListState::Enabled
        } else {
            ListState::Disabled
        }
    }

    /// A plugin: installed and enabled, installed and disabled, or not
    /// installed.
    pub fn of_plugin(installed: bool, enabled: bool) -> Self {
        match (installed, enabled) {
            (true, true) => ListState::Enabled,
            (true, false) => ListState::Disabled,
            (false, _) => ListState::NotInstalled,
        }
    }

    /// An access rule's effect.
    pub fn of_rule(status: crate::services::access_rule::RuleStatus) -> Self {
        use crate::services::access_rule::RuleStatus;
        match status {
            RuleStatus::Allow => ListState::Allow,
            RuleStatus::Deny => ListState::Deny,
        }
    }

    /// A site log entry's stored level: `error`, `warn` or `info` (anything
    /// else is shown as `info`, as the log's level sort treats it).
    pub fn of_log_level(level: &str) -> Self {
        match level {
            "error" => ListState::LogError,
            "warn" => ListState::LogWarn,
            _ => ListState::LogInfo,
        }
    }

    /// A precise timer's status: a failed timer is a problem, and a paused
    /// one waits for somebody to resume it.
    pub fn of_timer(status: crate::timer::TimerStatus) -> Self {
        use crate::timer::TimerStatus;
        match status {
            TimerStatus::Scheduled => ListState::TimerScheduled,
            TimerStatus::Paused => ListState::TimerPaused,
            TimerStatus::Running => ListState::TimerRunning,
            TimerStatus::Failed => ListState::TimerFailed,
        }
    }

    /// What a template draws: `{{ list::status(label=t(s=state.label), kind=state.kind) }}`.
    pub fn view(self) -> StateView {
        StateView {
            label: self.label(),
            kind: self.kind(),
        }
    }
}

/// A row's state as a template reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StateView {
    /// The English word, for `t`.
    pub label: &'static str,
    /// `problem`, `attention` or `done`.
    pub kind: StatusKind,
}

/// The rows of one page of an in-memory listing.
pub fn page_of<T: Clone>(rows: &[T], query: &ListQuery) -> Vec<T> {
    let start = usize::try_from(query.offset()).unwrap_or(0);
    rows.iter()
        .skip(start)
        .take(usize::try_from(PER_PAGE).unwrap_or(50))
        .cloned()
        .collect()
}

/// A listing's filter and sort forms, drawn through the form pipeline: what
/// the handler puts in its template's context as `filter_form` and
/// `sort_form`.
#[derive(Debug, Clone, Serialize)]
pub struct ListForms {
    /// The filter form: the text filter, the listing's own `fields`, the
    /// sort kept, and Filter (with Clear filter beside it once a filter is
    /// applied).
    pub filter_form: String,
    /// The hidden form each sort button submits through its `form`
    /// attribute, keeping the filters.
    pub sort_form: String,
}

impl ListForms {
    /// Put both forms in `context`.
    pub fn insert_into(&self, context: &mut tera::Context) {
        context.insert("filter_form", &self.filter_form);
        context.insert("sort_form", &self.sort_form);
    }
}

/// Build and render `list`'s filter and sort forms for `user` on the
/// listing at `action`. `label` names the filter form ("Filter content"),
/// `q_label` labels its text filter ("Title contains"); both are English
/// source strings, translated here. `fields` are the listing's own filters
/// (a type or status select), in order after the text filter; a select's
/// placeholder is its empty choice ("- Any -").
pub async fn render_forms(
    state: &crate::state::AppState,
    session: &tower_sessions::Session,
    user: &crate::models::User,
    list: &ListView,
    action: &str,
    label: &str,
    q_label: &str,
    fields: Vec<(&str, crate::form::FormElement)>,
) -> Result<ListForms, axum::response::Response> {
    use crate::form::{Form, FormElement};

    let viewer = super::helpers::user_context_for(state, user).await;
    let text = super::admin_nav::AdminText::for_page(state, &viewer, action).await;
    let label = crate::i18n::UiMessage::new(label).text(state.locale().map(|l| &**l), &text.lang);
    let clear = if list.filtered {
        format!(
            r#"<a class="filter-clear" href="{}">{}</a>"#,
            tera::escape_html(action),
            text.html("Clear filter", &[])
        )
    } else {
        String::new()
    };
    let mut filter = Form::new("list-filter")
        .method("get")
        .action(action)
        .attribute("class", "filter-form")
        .attribute("role", "search")
        .attribute("aria-label", label)
        .element(
            "q",
            FormElement::input("search")
                .title(q_label)
                .default_value(list.q.clone())
                .weight(0),
        );
    for (weight, (name, field)) in (1..).zip(fields) {
        filter = filter.element(name, field.weight(weight));
    }
    if !list.sort_param.is_empty() {
        filter = filter.element(
            "sort",
            FormElement::hidden()
                .default_value(list.sort_param.clone())
                .weight(98),
        );
    }
    let filter = filter.element(
        FILTER_SUBMIT,
        FormElement::submit("Filter")
            .attribute("class", "button--secondary")
            .suffix(clear)
            .weight(99),
    );
    // The filters now applied, kept as they came: several may share a name,
    // which form elements cannot, so they are one markup element.
    let kept: String = list
        .keep_for_sort
        .iter()
        .map(|(k, v)| {
            format!(
                r#"<input type="hidden" name="{}" value="{}">"#,
                tera::escape_html(k),
                tera::escape_html(v)
            )
        })
        .collect();
    let sort = Form::new("list-sort")
        .method("get")
        .action(action)
        .attribute("hidden", "hidden")
        .element("kept", FormElement::markup(kept));
    Ok(ListForms {
        filter_form: super::admin_form::render_in(state, session, &viewer, &text, filter, &[])
            .await?,
        sort_form: super::admin_form::render_in(state, session, &viewer, &text, sort, &[]).await?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn q(pairs: &[(&str, &str)]) -> ListQuery {
        ListQuery::from_params(
            &pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
        )
    }

    const COLUMNS: &[(&str, &str)] = &[("title", "lower(title)"), ("changed", "changed")];

    #[test]
    fn only_an_allowed_column_reaches_the_sql() {
        let s = q(&[("sort", "-title")]);
        let sort = s.sort(COLUMNS, ("changed", true));
        assert_eq!(sort.order_by(), "lower(title) DESC");
        let s = q(&[("sort", "id; DROP TABLE item")]);
        assert_eq!(
            s.sort(COLUMNS, ("changed", true)).order_by(),
            "changed DESC"
        );
    }

    #[test]
    fn a_huge_page_number_gives_a_finite_offset() {
        let s = q(&[("page", &i64::MAX.to_string())]);
        assert_eq!(s.page, MAX_PAGE);
        assert_eq!(s.offset(), (MAX_PAGE - 1) * PER_PAGE);
        assert!(s.offset() > 0);
        assert_eq!(s.view(3, 0, None).page, 1);
    }

    #[test]
    fn the_filter_is_a_literal_pattern() {
        assert_eq!(
            q(&[("q", " 50%_off ")]).like().as_deref(),
            Some("%50\\%\\_off%")
        );
        assert_eq!(q(&[("q", "  ")]).like(), None);
        assert!(q(&[("q", "about US")]).matches(&["About us", "page"]));
        assert!(!q(&[("q", "about them")]).matches(&["About us"]));
    }

    #[test]
    fn links_keep_the_rest_of_the_query() {
        let s = q(&[
            ("q", "a b"),
            ("type", "page"),
            ("sort", "title"),
            ("page", "3"),
        ]);
        let sort = s.sort(COLUMNS, ("changed", true));
        let view = s.view(120, 20, Some(&sort));
        assert_eq!(view.query, "q=a+b&sort=title&type=page");
        assert_eq!(
            view.keep_for_sort,
            vec![
                ("q".to_string(), "a b".to_string()),
                ("type".to_string(), "page".to_string())
            ]
        );
        assert_eq!(view.pages, 3);
        assert_eq!(view.page, 3);
        assert!(view.filtered);
    }

    /// Every state has its word and its kind, and only failures and work
    /// that waits stand out.
    #[test]
    fn every_list_state_maps_to_its_word_and_kind() {
        for state in ListState::ALL {
            assert!(!state.label().is_empty(), "{state:?}");
            let expected = match state.label() {
                "Blocked" | "Spam" | "error" | "Failed" | "Enabled, failed to load" => {
                    StatusKind::Problem
                }
                "Unpublished" | "Pending review" | "Temporary" | "warn" | "Paused" => {
                    StatusKind::Attention
                }
                _ => StatusKind::Done,
            };
            assert_eq!(state.kind(), expected, "{state:?}");
            assert_eq!(state.view().label, state.label());
            assert_eq!(state.view().kind, state.kind());
        }
        assert_eq!(
            serde_json::to_value(ListState::Spam.view()).unwrap(),
            serde_json::json!({ "label": "Spam", "kind": "problem" })
        );
        assert_eq!(ListState::of_log_level("warn"), ListState::LogWarn);
        assert_eq!(ListState::of_item(1), ListState::Published);
        assert_eq!(ListState::of_account(0), ListState::Blocked);
        assert_eq!(ListState::of_plugin(false, true), ListState::NotInstalled);
        assert_eq!(
            ListState::of_timer(crate::timer::TimerStatus::Failed),
            ListState::TimerFailed
        );
    }

    /// `ListState::ALL` lists every variant exactly once: the match below
    /// has no `_` arm, so a new variant fails to compile here until it is
    /// added to `ALL` too.
    #[test]
    fn list_state_all_holds_every_variant_once() {
        fn index(state: ListState) -> usize {
            match state {
                ListState::Published => 0,
                ListState::Unpublished => 1,
                ListState::PendingReview => 2,
                ListState::Spam => 3,
                ListState::Active => 4,
                ListState::Blocked => 5,
                ListState::Enabled => 6,
                ListState::Disabled => 7,
                ListState::NotInstalled => 8,
                ListState::Permanent => 9,
                ListState::Temporary => 10,
                ListState::Allow => 11,
                ListState::Deny => 12,
                ListState::LogError => 13,
                ListState::LogWarn => 14,
                ListState::LogInfo => 15,
                ListState::TimerScheduled => 16,
                ListState::TimerPaused => 17,
                ListState::TimerRunning => 18,
                ListState::TimerFailed => 19,
                ListState::FailedToLoad => 20,
            }
        }
        let mut seen = [0usize; 21];
        for state in ListState::ALL {
            seen[index(state)] += 1;
        }
        assert_eq!(seen, [1; 21]);
    }

    /// Natural order: numbers by value, case and accents ignored, ties by
    /// the lowercased bytes.
    #[test]
    fn rows_sort_in_natural_order() {
        let mut rows: Vec<String> = [
            "Post 10", "Zebra", "post 1", "Éclair", "Post 2", "eclair", "Post 02",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let sort = Sort {
            key: "name",
            desc: false,
            sql: "name",
        };
        sort_rows(&mut rows, &sort, &[("name", |r: &String| r.clone())]);
        assert_eq!(
            rows,
            [
                "eclair", "Éclair", "post 1", "Post 02", "Post 2", "Post 10", "Zebra"
            ]
        );
        // "Post 1: …" before "Post 10".
        let mut titles = vec!["Post 10: b".to_string(), "Post 1: a".to_string()];
        sort_rows(&mut titles, &sort, &[("name", |r: &String| r.clone())]);
        assert_eq!(titles, ["Post 1: a", "Post 10: b"]);
        // Zero padded numbers keep their order, and a separator between two
        // numbers is kept.
        assert!(natural_key("040001\u{0}9") > natural_key("040000\u{0}99"));
        assert!(natural_key("000000\u{0}a") < natural_key("039999\u{0}a"));
        assert_eq!(natural_key("Æble 007"), natural_key("aeble 7"));
    }

    #[test]
    fn the_filter_button_alone_is_not_a_filter() {
        let s = q(&[("q", ""), ("op", "Filter")]);
        let view = s.view(0, 0, None);
        assert!(
            !view.filtered,
            "an empty filter press is an unfiltered list"
        );
        assert_eq!(view.query, "");
        let s = q(&[("q", "news"), ("op", "Filter")]);
        let view = s.view(1, 1, None);
        assert!(view.filtered);
        assert_eq!(view.query, "q=news");
    }

    #[test]
    fn a_page_past_the_end_shows_the_last() {
        let s = q(&[("page", "99")]);
        assert_eq!(s.view(10, 10, None).page, 1);
        assert_eq!(q(&[("page", "-2")]).page, 1);
    }
}
