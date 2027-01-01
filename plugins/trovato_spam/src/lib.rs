//! AI comment moderation.
//!
//! Classifies each new comment in the background and publishes it, leaves it for
//! a human, or marks it as spam.
//!
//! # The pieces this uses, and why they were idle
//!
//! Every part of this existed before the plugin did. The classification is an
//! ordinary chat request, so it goes to the provider the admin AI screen names
//! for the Chat operation. (The registry's `Moderation` operation is one the
//! kernel does not serve: a request for it is refused before any provider is
//! looked up, so a plugin asking for it could never classify.) The `ai_background`
//! manifest capability authorizes an AI call made outside a web request. The queue
//! host interface has retries and a dead-letter tier. `tap_comment_insert` and
//! `tap_queue_worker` are both dispatched. What was missing was a comment status
//! to classify *into*, which is why this arrives with pending and spam statuses
//! rather than before them.
//!
//! # Flow
//!
//! 1. `tap_comment_insert` pushes a classification job. Nothing slow happens on
//!    the request that posted the comment.
//! 2. `tap_queue_worker` drains it under the background principal, asks the
//!    provider to classify the subject, the body and the text of the fields the
//!    comment's type adds, and saves the verdict through the item service, as any
//!    change of a comment's status is saved. A field that only some roles are
//!    shown, and a link to an item a visitor may not open, are not judged: their
//!    text is neither queued nor sent to the provider, and what they hold is for
//!    the people who may see it to moderate.
//!
//! # Failure posture: closed, into the review queue
//!
//! A comment is created in whatever status the site's `comment_default_status`
//! says, and this plugin only ever moves it *away* from pending on a verdict it
//! actually received:
//!
//! - No AI provider configured (`ERR_AI_NO_PROVIDER`) → the job finishes at
//!   once and the comment stays exactly where it was. Nothing can classify it,
//!   and retrying would only fill the dead letter queue with one job per
//!   comment, so a site that has this plugin on and no provider gets moderation
//!   exactly as if the plugin were off. Turning AI off (`ERR_AI_DISABLED`) is
//!   handled the same way.
//! - Any other failure (provider unreachable or refusing, or a response that
//!   cannot be read as a verdict) → the job traps, which the queue counts as a
//!   failed attempt and retries with backoff before dead lettering. The comment
//!   stays exactly where it was, which for a moderated site means waiting for a
//!   human.
//! - A `hold` verdict changes nothing, for the same reason.
//! - Only `publish` publishes, and only from pending: a comment a moderator has
//!   already decided on is not re-decided here.
//! - `spam` applies to a pending *or* published comment, because retroactively
//!   removing spam is the point of classifying asynchronously, but only while
//!   the comment is still in the status it was created in: a pending comment a
//!   moderator has approved stays approved.
//! - A verdict applies only to the text it was reached about: a comment edited
//!   after it was queued keeps its status until a human looks at it. The save
//!   names the revision that was read (`expected_revision_id`), so an edit or a
//!   decision between the reading and the save stands too.
//!
//! Every decision is logged, so a false positive can be found later rather than
//! inferred.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::{Value, json};
use trovato_sdk::host_errors::ERR_ITEM_CHANGED;
use trovato_sdk::plugin_tap;
use trovato_sdk::types::{AiMessage, AiOperationType, AiRequest, AiRequestOptions, Item};

/// This plugin's name, for the log trail.
const PLUGIN: &str = "trovato_spam";

/// Logical queue this plugin owns.
const QUEUE_NAME: &str = "comment_moderation";

/// The parts of a field's value that are not its words ([`text_of`]).
const NOT_WORDS: [&str; 6] = ["e164", "format", "id", "target_id", "timezone", "zone"];

/// How often a verdict is tried again when the comment was saved meanwhile
/// with its text and status as they were.
const SAVE_ATTEMPTS: usize = 5;

/// Comment status values, mirroring `CommentStatus` in the kernel.
///
/// Duplicated as integers rather than shared, because the kernel's enum is not
/// part of the plugin contract. The stored numbers are, and the kernel pins them
/// with a test.
const STATUS_PUBLISHED: i64 = 1;
const STATUS_PENDING: i64 = 2;
const STATUS_SPAM: i64 = 3;

/// What the classifier decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Not spam: publish it.
    Publish,
    /// Uncertain: leave it for a human.
    Hold,
    /// Spam: hide it, keep the row.
    Spam,
}

impl Verdict {
    /// Read a verdict out of the model's answer.
    ///
    /// Accepts a bare word or a JSON object with a `verdict` field, because a
    /// model asked for JSON sometimes returns prose around it. Anything else is
    /// `None`, which the caller treats as a failed classification rather than as
    /// permission to publish.
    fn parse(content: &str) -> Option<Self> {
        let trimmed = content.trim();

        // A JSON object, possibly inside a markdown fence.
        let unfenced = trimmed
            .split("```")
            .find(|part| part.contains('{'))
            .unwrap_or(trimmed);
        if let Ok(value) = serde_json::from_str::<Value>(unfenced.trim().trim_start_matches("json"))
            && let Some(word) = value.get("verdict").and_then(|v| v.as_str())
        {
            return Self::from_word(word);
        }

        Self::from_word(trimmed)
    }

    fn from_word(word: &str) -> Option<Self> {
        match word.trim().trim_matches('"').to_ascii_lowercase().as_str() {
            "publish" | "ham" | "not_spam" => Some(Self::Publish),
            "hold" | "review" | "uncertain" => Some(Self::Hold),
            "spam" => Some(Self::Spam),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Publish => "publish",
            Self::Hold => "hold",
            Self::Spam => "spam",
        }
    }
}

/// Declare the classification queue.
///
/// Concurrency 2: each job is one provider call, and the point of the queue is to
/// keep that off the request, not to fan out.
#[plugin_tap]
fn tap_queue_info() -> Value {
    json!([
        {
            "name": QUEUE_NAME,
            "concurrency": 2
        }
    ])
}

/// Queue a classification job for a new comment.
///
/// Receives the serialized comment. Enqueues regardless of the status it was
/// created in: on a site that publishes immediately, classification is what makes
/// retroactive spam removal possible, and on a moderated site it is what empties
/// the queue.
#[plugin_tap]
fn tap_comment_insert(comment: Value) -> Value {
    let Some(id) = comment.get("id").and_then(|v| v.as_str()) else {
        // Nothing to classify without an id; not an error worth failing the insert
        // over.
        return json!({ "queued": false, "reason": "no comment id" });
    };

    let job = job_of(id, &comment);

    match trovato_sdk::host::queue_push(QUEUE_NAME, &job) {
        Ok(()) => json!({ "queued": true, "comment_id": id }),
        Err(code) => {
            trovato_sdk::host::log(
                "error",
                PLUGIN,
                &format!("failed to queue comment {id} for classification: {code}"),
            );
            // The comment is already stored, in whatever status the site's default
            // says. Failing to queue leaves a moderated comment waiting for a
            // human, which is the safe direction.
            json!({ "queued": false, "reason": "queue push failed" })
        }
    }
}

/// The classification job for `comment`: what it says to everybody, who wrote it
/// and where, and the status it was created in.
fn job_of(id: &str, comment: &Value) -> Value {
    json!({
        "comment_id": id,
        "item_id": comment.get("item_id"),
        "author_id": comment.get("author_id"),
        "subject": comment.get("subject"),
        "body": comment.get("body"),
        "fields": public_texts(comment),
        "seal": seal_of(public_values(comment).map(|(name, _)| name), |name| {
            comment.get("fields").and_then(|fields| fields.get(name))
        }),
        "status_at_insert": comment.get("status"),
    })
}

/// What everybody is shown of the fields the comment's type adds: the kernel's
/// answer (`public_fields`), which leaves out a field limited to some roles, a
/// link to an item a visitor may not open, and the ids.
fn public_values(comment: &Value) -> impl Iterator<Item = (&String, &Value)> {
    let values = comment.get("public_fields").and_then(Value::as_object);
    values.into_iter().flatten()
}

/// The text of each of those fields, an empty one for a field that shows
/// nothing.
fn public_texts(comment: &Value) -> BTreeMap<String, String> {
    public_values(comment)
        .map(|(name, value)| (name.clone(), text_of(value)))
        .collect()
}

/// A number that says what the fields named hold, with what a visitor is not
/// shown of them: so an edit since is seen, of a link that was not judged too,
/// without its text in the job. `None` when no field is named.
fn seal_of<'a>(
    names: impl Iterator<Item = &'a String>,
    held: impl Fn(&str) -> Option<&'a Value>,
) -> Option<u64> {
    fn add(value: &Value, hasher: &mut DefaultHasher) {
        match value {
            Value::Null => 0u8.hash(hasher),
            Value::Array(values) => {
                (1u8, values.len()).hash(hasher);
                values.iter().for_each(|v| add(v, hasher));
            }
            Value::Object(parts) => {
                let sorted: BTreeMap<&String, &Value> = parts.iter().collect();
                (2u8, sorted.len()).hash(hasher);
                for (key, value) in sorted {
                    key.hash(hasher);
                    add(value, hasher);
                }
            }
            Value::String(text) => (3u8, text).hash(hasher),
            // The database may write a number otherwise than it was sent.
            Value::Bool(_) | Value::Number(_) => 4u8.hash(hasher),
        }
    }
    let mut hasher = DefaultHasher::new();
    let mut any = false;
    for name in names {
        any = true;
        name.hash(&mut hasher);
        add(held(name).unwrap_or(&Value::Null), &mut hasher);
    }
    any.then(|| hasher.finish())
}

/// The words of a field's value, one a line: every text in it but what says how
/// it is kept (its format, a time zone, the id of what it points at).
fn text_of(value: &Value) -> String {
    fn gather(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) if !text.trim().is_empty() => out.push(text.clone()),
            Value::Array(values) => values.iter().for_each(|v| gather(v, out)),
            Value::Object(parts) => parts
                .iter()
                .filter(|(key, _)| !NOT_WORDS.contains(&key.as_str()))
                .for_each(|(_, v)| gather(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    gather(value, &mut out);
    out.join("\n")
}

/// Classify one comment and apply the verdict.
///
/// # Panics
///
/// Panics when the provider cannot be reached or its answer cannot be read as a
/// verdict. That is deliberate: a WASM trap is how the queue is told an attempt
/// failed, so the job is retried with backoff and dead-lettered if the provider
/// stays down — and the comment stays where it was throughout. With no provider
/// configured at all there is nothing to wait for, so the job finishes instead.
#[plugin_tap]
fn tap_queue_worker(job: Value) -> Value {
    let Some(comment_id) = job.get("comment_id").and_then(|v| v.as_str()) else {
        // A job with no comment id can never succeed, so returning an error value
        // (rather than trapping) lets the queue drop it instead of retrying
        // forever.
        return json!({ "status": "error", "reason": "job has no comment_id" });
    };

    let words = Words::of_job(&job);
    if words.is_empty() {
        trovato_sdk::host::log(
            "info",
            PLUGIN,
            &format!("comment {comment_id}: nothing to classify, holding for review"),
        );
        return json!({ "status": "ok", "verdict": "hold", "applied": false });
    }

    let request = classification_request(&job, &words);

    let response = match trovato_sdk::host::ai_request(&request) {
        Ok(response) => response,
        Err(trovato_sdk::host_errors::ERR_AI_NO_PROVIDER) => {
            // Nothing is configured, so no retry can succeed: finish the job and
            // leave the comment where the site's default put it.
            trovato_sdk::host::log(
                "info",
                PLUGIN,
                &format!("comment {comment_id}: no AI provider is configured; leaving it as it is"),
            );
            return json!({"status":"skipped","reason":"no_ai_provider"});
        }
        Err(trovato_sdk::host_errors::ERR_AI_DISABLED) => {
            trovato_sdk::host::log(
                "info",
                PLUGIN,
                "Skipping classification because AI is turned off.",
            );
            return json!({"status":"skipped","reason":"ai_disabled"});
        }
        Err(code) => {
            trovato_sdk::host::log(
                "warn",
                PLUGIN,
                &format!(
                    "comment {comment_id}: classification unavailable ({code}); leaving it as it is"
                ),
            );
            // Trap: a failed attempt, retried with backoff. The comment does not
            // move.
            panic!("trovato_spam: ai_request failed with {code}");
        }
    };

    let Some(verdict) = Verdict::parse(&response.content) else {
        trovato_sdk::host::log(
            "warn",
            PLUGIN,
            &format!(
                "comment {comment_id}: unreadable verdict {:?}; leaving it as it is",
                truncate(&response.content, 200)
            ),
        );
        panic!("trovato_spam: unreadable verdict");
    };

    let status_at_insert = job.get("status_at_insert").and_then(Value::as_i64);
    let applied = apply(comment_id, verdict, &words, status_at_insert);

    trovato_sdk::host::log(
        "info",
        PLUGIN,
        &format!(
            "comment {comment_id}: verdict {} ({}applied)",
            verdict.as_str(),
            if applied { "" } else { "not " }
        ),
    );

    json!({
        "status": "ok",
        "comment_id": comment_id,
        "verdict": verdict.as_str(),
        "applied": applied,
    })
}

/// What the model is asked to do.
const SYSTEM_PROMPT: &str = "\
You are a comment moderation classifier for a website. Decide whether a comment \
is spam. Reply with exactly one word: publish, hold, or spam. Use `spam` for \
unsolicited advertising, link farming, or automated nonsense. Use `hold` when you \
are not sure, or when the comment may be abusive rather than spam, so a human \
reviews it. Use `publish` only for a comment that is plainly a genuine \
contribution. Reply with the single word and nothing else.";

/// The classification request for a job.
///
/// A Chat request, which is the operation the kernel serves and the one the
/// admin AI screen points at a provider. It sets no temperature: current
/// Anthropic models refuse any temperature with a 400, and a verdict is one
/// word, so the provider's default costs nothing.
fn classification_request(job: &Value, words: &Words) -> AiRequest {
    AiRequest::new(AiOperationType::Chat)
        .with_messages(vec![
            AiMessage::system(SYSTEM_PROMPT),
            AiMessage::user(classification_prompt(job, words)),
        ])
        // A verdict is a word; there is no reason to pay for more.
        .with_options(AiRequestOptions::new().with_max_tokens(64))
}

/// Build the classification prompt from the job.
///
/// The account signals are here because they are what a classifier needs to tell
/// a new account's first plausible-looking comment from an established
/// contributor's, and because the trust ladder built on top of this reads the
/// same fields.
fn classification_prompt(job: &Value, words: &Words) -> String {
    let author = job
        .get("author_id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");
    let item = job
        .get("item_id")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown");

    let subject = match words.subject() {
        "" => String::new(),
        subject => format!("Subject:\n{}\n\n", truncate(subject, 1000)),
    };
    let fields: String = words
        .fields
        .iter()
        .filter(|(_, text)| !text.is_empty())
        .map(|(name, text)| format!("\n\nField {name}:\n{}", truncate(text, 1000)))
        .collect();
    format!(
        "Comment on item {item}, by account {author}.\n\n{subject}Comment:\n{}{}\n\nOne word: publish, hold, or spam.",
        truncate(&words.body, 4000),
        truncate(&fields, 8000)
    )
}

/// What a verdict is about: a comment's subject, its body and the text of the
/// fields its type adds that everybody is shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Words {
    /// `None` in a job queued before subjects were judged.
    subject: Option<String>,
    body: String,
    /// By name; none in a job queued before the fields were judged.
    fields: BTreeMap<String, String>,
    /// What those fields held ([`seal_of`]).
    seal: Option<u64>,
}

impl Words {
    /// The words a job was queued with.
    fn of_job(job: &Value) -> Self {
        let text = |key: &str| job.get(key).and_then(Value::as_str).map(str::to_string);
        Self {
            subject: text("subject"),
            body: text("body").unwrap_or_default(),
            fields: job
                .get("fields")
                .and_then(|fields| serde_json::from_value(fields.clone()).ok())
                .unwrap_or_default(),
            seal: job.get("seal").and_then(Value::as_u64),
        }
    }

    /// Whether they are what the comment says now: its title, its body's text
    /// and what each field judged holds.
    fn are_of(&self, item: &Item) -> bool {
        let body = item.fields.get("body").and_then(|body| body.get("value"));
        self.subject.as_ref().is_none_or(|s| *s == item.title)
            && body.and_then(Value::as_str).unwrap_or_default() == self.body
            && self.seal == seal_of(self.fields.keys(), |name| item.fields.get(name))
    }

    fn is_empty(&self) -> bool {
        self.subject().trim().is_empty()
            && self.body.trim().is_empty()
            && self.fields.values().all(String::is_empty)
    }

    fn subject(&self) -> &str {
        self.subject.as_deref().unwrap_or_default()
    }
}

/// The save that applies `status` to `item`, or `None` when the verdict no
/// longer fits it: its words are not those classified, its status is none the
/// verdict may change, or it has no revision to name.
fn save_for(item: &Item, status: i64, words: &Words, from: &[i64]) -> Option<Value> {
    if !words.are_of(item) || !from.contains(&i64::from(item.status)) {
        return None;
    }
    Some(json!({
        "id": item.id,
        "status": status,
        "expected_revision_id": item.current_revision_id?,
    }))
}

/// Apply a verdict, returning whether the comment changed.
///
/// The save is a compare and set on what the verdict was reached about, so a
/// human decision or a later edit always stands: the comment is read, its words
/// and status compared, and saved only while the revision read is still its
/// latest. A comment saved in between is read and compared again.
fn apply(comment_id: &str, verdict: Verdict, words: &Words, status_at_insert: Option<i64>) -> bool {
    let new_status = match verdict {
        Verdict::Publish => STATUS_PUBLISHED,
        // A hold is what the comment is already doing.
        Verdict::Hold => return false,
        Verdict::Spam => STATUS_SPAM,
    };
    let from = expected_statuses(verdict, status_at_insert);
    let failed = |doing: &str, code: i32| {
        trovato_sdk::host::log(
            "error",
            PLUGIN,
            &format!("comment {comment_id}: failed to {doing}: {code}"),
        );
        false
    };

    for _ in 0..SAVE_ATTEMPTS {
        let item = match trovato_sdk::host::get_item(comment_id) {
            Ok(Some(item)) => item,
            // Deleted since.
            Ok(None) => return false,
            Err(code) => return failed("read it for its verdict", code),
        };
        let Some(save) = save_for(&item, new_status, words, &from) else {
            return false;
        };
        match trovato_sdk::host::save_item(&save) {
            Ok(saved) => return saved.is_some(),
            Err(ERR_ITEM_CHANGED) => {}
            Err(code) => return failed("write its verdict", code),
        }
    }
    failed(
        "write its verdict, saved by others each time",
        ERR_ITEM_CHANGED,
    )
}

/// The statuses a verdict may move a comment out of.
///
/// Publishing is only ever a promotion out of the queue. Spam applies to the
/// status the comment was created in, pending or published (taking spam down
/// after the fact is the point of classifying asynchronously), and to nothing
/// else: a pending comment a moderator has since approved stays approved.
fn expected_statuses(verdict: Verdict, status_at_insert: Option<i64>) -> Vec<i64> {
    match verdict {
        Verdict::Publish => vec![STATUS_PENDING],
        Verdict::Hold => Vec::new(),
        Verdict::Spam => match status_at_insert {
            Some(STATUS_PUBLISHED) => vec![STATUS_PUBLISHED],
            // A job with no recorded status is treated as the narrower case.
            Some(STATUS_PENDING) | None => vec![STATUS_PENDING],
            Some(_) => Vec::new(),
        },
    }
}

/// Truncate on a character boundary, so a multi-byte character cannot split.
fn truncate(text: &str, max_len: usize) -> String {
    if text.len() <= max_len {
        return text.to_string();
    }
    let mut end = max_len;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Words with no subject.
    fn body(text: &str) -> Words {
        Words {
            body: text.to_string(),
            ..Words::default()
        }
    }

    fn comment(subject: &str, text: &str, status: i64) -> Item {
        serde_json::from_value(json!({
            "id": "0193a5a0-0000-7000-8000-0000000000c1",
            "type": "comment",
            "title": subject,
            "fields": { "body": { "value": text, "format": "filtered_html" } },
            "status": status,
            "author_id": "0193a5a0-0000-7000-8000-0000000000a1",
            "current_revision_id": "0193a5a0-0000-7000-8000-0000000000d1",
            "created": 1,
            "changed": 1,
        }))
        .unwrap()
    }

    /// The save names the revision that was read, and there is none for a
    /// comment whose words or status are not those judged.
    #[test]
    fn a_verdict_is_saved_only_over_the_words_and_status_judged() {
        let words = Words {
            subject: Some("Buy".into()),
            body: "this".into(),
            ..Words::default()
        };
        let from = [STATUS_PENDING];
        let judged = comment("Buy", "this", STATUS_PENDING);
        assert_eq!(
            save_for(&judged, STATUS_SPAM, &words, &from),
            Some(json!({
                "id": judged.id,
                "status": STATUS_SPAM,
                "expected_revision_id": judged.current_revision_id,
            }))
        );
        for moved_on in [
            comment("Buy", "that", STATUS_PENDING),
            comment("Read", "this", STATUS_PENDING),
            comment("Buy", "this", STATUS_PUBLISHED),
        ] {
            assert_eq!(save_for(&moved_on, STATUS_SPAM, &words, &from), None);
        }
        // Queued before the upgrade: nothing says what the subject was.
        let queued_before = Words::of_job(&json!({ "body": "this" }));
        assert!(save_for(&judged, STATUS_SPAM, &queued_before, &from).is_some());
        let mut unrevised = judged;
        unrevised.current_revision_id = None;
        assert_eq!(save_for(&unrevised, STATUS_SPAM, &words, &from), None);
    }

    /// A subject alone is classified.
    #[test]
    fn a_subject_is_judged_with_the_body() {
        let words = Words::of_job(&json!({ "subject": "Cheap pills", "body": "" }));
        assert!(!words.is_empty());
        assert!(classification_prompt(&json!({}), &words).contains("Subject:\nCheap pills"));
        assert!(!classification_prompt(&json!({}), &body("hello")).contains("Subject:"));
    }

    /// The fields everybody is shown are judged with the rest: their words, not
    /// how they are kept. One that only some see is in no job, and one filled
    /// since the job was queued was not judged.
    #[test]
    fn the_fields_everybody_sees_are_judged() {
        let mut said = json!({
            "id": "c1",
            "body": "",
            "public_fields": {
                "note": { "value": "Cheap pills", "format": "filtered_html" },
                "place": null,
                "links": [{ "uri": "https://example.com/casino", "title": "Play" }],
                "rating": 5,
            },
            "fields": {
                "note": { "value": "Cheap pills", "format": "filtered_html" },
                "links": [
                    { "uri": "https://example.com/casino", "title": "Play" },
                    { "target_item": "0190-hidden", "title": "Merger with Acme" },
                ],
                "rating": 5,
                "secret": "kept",
            },
        });
        let job = job_of("c1", &said);
        assert_eq!(
            job["fields"],
            json!({
                "note": "Cheap pills",
                "place": "",
                "links": "Play\nhttps://example.com/casino",
                "rating": "",
            })
        );
        for kept in ["Merger", "0190-hidden", "secret"] {
            assert!(!job.to_string().contains(kept), "{kept}: {job}");
        }
        let words = Words::of_job(&job);
        assert!(!words.is_empty());
        let prompt = classification_prompt(&job, &words);
        assert!(prompt.contains("Field note:\nCheap pills"), "{prompt}");
        assert!(prompt.contains("casino") && !prompt.contains("Field place"));

        let mut stored = comment("", "", STATUS_PENDING);
        for (name, value) in said["fields"].as_object_mut().unwrap() {
            stored.fields.insert(name.clone(), value.take());
        }
        assert!(words.are_of(&stored));
        // What is not judged is not said to be so, and a change of it is seen.
        stored.fields.insert("secret".into(), json!("other"));
        assert!(words.are_of(&stored));
        for (field, value) in [
            ("place", json!("Casino")),
            (
                "links",
                json!([
                    { "uri": "https://example.com/casino", "title": "Play" },
                    { "target_item": "0190-hidden", "title": "Casino" },
                ]),
            ),
            (
                "links",
                json!([
                    { "uri": "https://example.com/casino", "title": "Play" },
                    { "target_item": "0190-open", "title": "Merger with Acme" },
                ]),
            ),
        ] {
            let was = stored.fields.insert(field.into(), value);
            assert!(!words.are_of(&stored), "{field}");
            match was {
                Some(was) => stored.fields.insert(field.into(), was),
                None => stored.fields.remove(field),
            };
        }
        assert!(words.are_of(&stored));
    }

    #[test]
    fn a_bare_verdict_word_is_read() {
        assert_eq!(Verdict::parse("spam"), Some(Verdict::Spam));
        assert_eq!(Verdict::parse("  Publish\n"), Some(Verdict::Publish));
        assert_eq!(Verdict::parse("HOLD"), Some(Verdict::Hold));
    }

    /// A model asked for one word sometimes answers with JSON anyway.
    #[test]
    fn a_json_verdict_is_read() {
        assert_eq!(
            Verdict::parse(r#"{"verdict": "spam", "reason": "link farm"}"#),
            Some(Verdict::Spam)
        );
        assert_eq!(
            Verdict::parse("```json\n{\"verdict\":\"publish\"}\n```"),
            Some(Verdict::Publish)
        );
    }

    #[test]
    fn synonyms_are_accepted() {
        assert_eq!(Verdict::parse("ham"), Some(Verdict::Publish));
        assert_eq!(Verdict::parse("not_spam"), Some(Verdict::Publish));
        assert_eq!(Verdict::parse("review"), Some(Verdict::Hold));
    }

    /// The important half: anything unreadable is *not* a verdict, so the caller
    /// traps and the comment stays where it is. Guessing "publish" here would
    /// publish spam on a bad response.
    #[test]
    fn an_unreadable_answer_is_not_a_verdict() {
        for content in [
            "",
            "I'm sorry, I can't help with that.",
            "{\"decision\": \"spam\"}",
            "maybe?",
        ] {
            assert_eq!(Verdict::parse(content), None, "{content:?}");
        }
    }

    #[test]
    fn a_hold_verdict_writes_nothing() {
        assert!(
            !apply(
                "00000000-0000-0000-0000-000000000000",
                Verdict::Hold,
                &body("text"),
                Some(STATUS_PENDING)
            ),
            "a hold must not touch the row"
        );
    }

    /// A spam verdict never reverses a moderator: it moves a comment only out of
    /// the status it was created in.
    #[test]
    fn a_spam_verdict_applies_only_from_the_status_at_insert() {
        assert_eq!(
            expected_statuses(Verdict::Spam, Some(STATUS_PENDING)),
            vec![STATUS_PENDING]
        );
        assert_eq!(
            expected_statuses(Verdict::Spam, Some(STATUS_PUBLISHED)),
            vec![STATUS_PUBLISHED]
        );
        assert_eq!(expected_statuses(Verdict::Spam, None), vec![STATUS_PENDING]);
        assert!(expected_statuses(Verdict::Spam, Some(STATUS_SPAM)).is_empty());
        assert_eq!(
            expected_statuses(Verdict::Publish, Some(STATUS_PUBLISHED)),
            vec![STATUS_PENDING]
        );
    }

    #[test]
    fn the_job_carries_what_the_classifier_needs() {
        let comment = json!({
            "id": "c1",
            "item_id": "i1",
            "author_id": "a1",
            "body": "hello",
            "status": 2,
        });

        let result = __inner_tap_comment_insert(comment);

        assert_eq!(result.get("queued").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            result.get("comment_id").and_then(|v| v.as_str()),
            Some("c1")
        );
    }

    #[test]
    fn a_comment_without_an_id_is_not_queued() {
        let result = __inner_tap_comment_insert(json!({ "body": "hello" }));

        assert_eq!(result.get("queued").and_then(|v| v.as_bool()), Some(false));
    }

    #[test]
    fn a_job_without_a_comment_id_is_dropped_not_retried() {
        let result = __inner_tap_queue_worker(json!({ "body": "hello" }));

        assert_eq!(
            result.get("status").and_then(|v| v.as_str()),
            Some("error"),
            "an error value is a completed dispatch, so the queue drops the job"
        );
    }

    /// An empty body cannot be classified, and is held rather than published.
    #[test]
    fn an_empty_body_is_held() {
        let result = __inner_tap_queue_worker(json!({ "comment_id": "c1", "body": "   " }));

        assert_eq!(result.get("verdict").and_then(|v| v.as_str()), Some("hold"));
        assert_eq!(result.get("applied").and_then(|v| v.as_bool()), Some(false));
    }

    /// The request is a Chat request with no temperature on the wire.
    #[test]
    fn the_classification_request_is_chat_with_no_temperature() {
        let request = classification_request(&json!({ "comment_id": "c1" }), &body("hello"));
        let wire = serde_json::to_value(&request).unwrap();

        assert_eq!(wire.get("operation").and_then(|v| v.as_str()), Some("chat"));
        let options = wire.get("options").cloned().unwrap_or_default();
        assert!(
            options.get("temperature").is_none_or(Value::is_null),
            "no temperature may be sent, got {wire}"
        );
        assert_eq!(options.get("max_tokens").and_then(|v| v.as_u64()), Some(64));
    }

    #[test]
    fn the_prompt_carries_the_account_and_item() {
        let job = json!({ "comment_id": "c1", "item_id": "i1", "author_id": "a1" });

        let prompt = classification_prompt(&job, &body("buy cheap things"));

        assert!(prompt.contains("i1"));
        assert!(prompt.contains("a1"));
        assert!(prompt.contains("buy cheap things"));
    }

    #[test]
    fn a_long_body_is_truncated_on_a_character_boundary() {
        let text = "é".repeat(3000);

        let prompt = classification_prompt(&json!({}), &body(&text));

        // Cut, and still valid UTF-8 (constructing the String would have panicked
        // otherwise).
        assert!(prompt.len() < text.len() + 200);
    }

    #[test]
    fn the_queue_is_declared_with_bounded_concurrency() {
        let declared = __inner_tap_queue_info();
        let queue = declared.get(0).expect("one queue");

        assert_eq!(queue.get("name").and_then(|v| v.as_str()), Some(QUEUE_NAME));
        assert_eq!(queue.get("concurrency").and_then(|v| v.as_i64()), Some(2));
    }
}
