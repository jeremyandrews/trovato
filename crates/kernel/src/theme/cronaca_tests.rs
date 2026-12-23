//! Cronaca's comment threads (`themes/cronaca/templates/elements`): each
//! reply's heading names whom it answers, and a disclosure wraps the replies
//! to each top level comment.

/// A page of a thread that starts with a reply to an earlier page's
/// comment, then a comment with two replies, one in the other, and a comment
/// with none.
fn cronaca_thread() -> String {
    let comment = |id: &str, depth: u8, author: &str, more: serde_json::Value| {
        let mut comment = serde_json::json!({
            "id": id, "depth": depth, "author_name": author, "created": 1_764_000_000,
            "body_html": "<p>Yes.</p>", "replies_follow": false, "lists_closed": 0,
            "thread_replies": 0, "ends_thread": false,
        });
        comment
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        comment
    };
    let comments = [
        comment(
            "c0",
            1,
            "Mei",
            serde_json::json!({ "in_reply_to_earlier_page": true }),
        ),
        comment(
            "c1",
            0,
            "Dmitri <b>",
            serde_json::json!({ "replies_follow": true, "thread_replies": 2 }),
        ),
        comment(
            "c2",
            1,
            "Aisha",
            serde_json::json!({ "in_reply_to": "Dmitri <b>", "replies_follow": true }),
        ),
        comment(
            "c3",
            2,
            "Tobias",
            serde_json::json!({ "in_reply_to": "Aisha", "lists_closed": 2, "ends_thread": true }),
        ),
        comment("c4", 0, "Priya", serde_json::json!({})),
    ];
    super::bolina_tests::draw(
        "cronaca",
        serde_json::json!({}),
        "elements/comments.html",
        serde_json::json!({
            "total": 60, "item_id": "i1", "can_reply": false, "comment_outcome": "", "can_comment": false,
            "comments_open": true, "user_logged_in": true, "comment_page": 2, "comment_pages": 2,
            "current_path": "/item/i1", "comments": comments,
        }),
    )
}

#[test]
fn a_reply_heading_names_whom_it_answers() {
    let html = cronaca_thread();
    let headings: Vec<&str> = html
        .split("class=\"comment__heading\">")
        .skip(1)
        .map(|rest| rest.split("</h").next().unwrap())
        .collect();
    for (heading, answers) in headings.iter().zip([
        Some("re: a comment on an earlier page"),
        None,
        Some("re: Dmitri &lt;b&gt;"),
        Some("re: Aisha"),
        None,
    ]) {
        match answers {
            Some(text) => assert!(
                heading.contains(&format!("<span class=\"comment__re\">{text}</span>")),
                "{heading}"
            ),
            None => assert!(!heading.contains("re:"), "{heading}"),
        }
    }
    assert_eq!(headings.len(), 5, "{html}");
}

#[test]
fn a_disclosure_wraps_the_replies_to_a_top_level_comment_and_nothing_else() {
    let html = cronaca_thread();
    let thread = html
        .split_once("<details class=\"comment-thread\" open>")
        .unwrap_or_else(|| panic!("{html}"));
    assert!(thread.0.contains("id=\"comment-c1\""), "{html}");
    let (inside, after) = thread.1.split_once("</details>").unwrap();
    assert!(
        inside
            .trim_start()
            .starts_with("<summary>Thread by Dmitri &lt;b&gt;, 2 replies</summary>"),
        "{inside}"
    );
    assert!(
        inside.contains("id=\"comment-c2\"") && inside.contains("id=\"comment-c3\""),
        "{inside}"
    );
    assert_eq!(
        inside.matches("<ol").count(),
        inside.matches("</ol>").count(),
        "{inside}"
    );
    assert!(after.contains("id=\"comment-c4\""), "{after}");
    assert!(!after.contains("<details"), "{after}");
}
