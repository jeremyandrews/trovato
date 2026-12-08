//! What the `bench` and `loadtest` binaries share: reading the kernel's
//! forms back the way a browser does, and deciding from a response whether a
//! sign in or an item save really happened.
//!
//! Every function here works on the HTML the kernel renders, so the tests
//! read real pages, saved under `benchmarks/load-test/fixtures/` from a
//! running server: the login form, an item's edit form, the page a save
//! lands on, and two failed saves (a rejected token, and a validation error
//! that answers `200` and echoes the posted title back).

pub mod resp;

/// Tera's default autoescape (`tera::utils::escape_html`) turns `&`, `<`,
/// `>`, `"`, `'` and `/` into `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#x27;` and
/// `&#x2F;` in every attribute value and element body it writes that is not
/// marked `safe`. Undoing exactly those six (`&amp;` last, so it cannot
/// create an entity the others already resolved) reads a field's value, or a
/// link's `href`, back the way a browser would.
#[must_use]
pub fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&")
}

/// The raw value of `tag`'s `name="..."` attribute. The attribute must
/// follow whitespace, as every attribute after the element name does, so
/// `name` never matches the tail of another attribute such as `data-name`.
#[must_use]
pub fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    let mut from = 0;
    while let Some(rel) = tag[from..].find(&needle) {
        let at = from + rel;
        let start = at + needle.len();
        if at > 0 && tag.as_bytes()[at - 1].is_ascii_whitespace() {
            let end = tag[start..].find('"')?;
            return Some(&tag[start..start + end]);
        }
        from = start;
    }
    None
}

/// Every `href="..."` value in `html`, decoded with [`unescape`].
#[must_use]
pub fn hrefs(html: &str) -> Vec<String> {
    let mut links = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("href=\"") {
        let value_start = start + "href=\"".len();
        let Some(end) = rest[value_start..].find('"') else {
            break;
        };
        links.push(unescape(&rest[value_start..value_start + end]));
        rest = &rest[value_start + end..];
    }
    links
}

/// The first `/item/<id>` link in `html`: on the front page, the newest item.
#[must_use]
pub fn first_item_link(html: &str) -> Option<String> {
    hrefs(html)
        .into_iter()
        .find(|href| href.starts_with("/item/"))
}

/// Every `/admin/content/<id>/edit` link `html` lists, in page order, each
/// once.
#[must_use]
pub fn edit_links(html: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    for href in hrefs(html) {
        if href.starts_with("/admin/content/") && href.ends_with("/edit") && !links.contains(&href)
        {
            links.push(href);
        }
    }
    links
}

/// The `<form ...>...</form>` block whose `action` is `path`, isolated from
/// every other form on the page (the admin search box, the logout button).
/// The admin theme writes `action` through plain autoescape (its slashes
/// come back `&#x2F;`) and the public one keeps them literal, so `action` is
/// compared after [`unescape`] either way.
#[must_use]
pub fn form_block<'a>(html: &'a str, path: &str) -> Option<&'a str> {
    let mut search_from = 0;
    while let Some(rel_start) = html[search_from..].find("<form") {
        let form_start = search_from + rel_start;
        let tag_end = html[form_start..].find('>')?;
        let tag = &html[form_start..form_start + tag_end];
        let content_start = form_start + tag_end + 1;
        if attr(tag, "action").map(unescape).as_deref() == Some(path) {
            let form_end = html[content_start..].find("</form>")? + content_start;
            return Some(&html[form_start..form_end + "</form>".len()]);
        }
        search_from = content_start;
    }
    None
}

/// Every `(name, value)` a browser posts back for the form `block` when it
/// is submitted with no button named: a checkbox or radio only when
/// `checked`, a `<select>`'s `selected` options, a `<textarea>`'s text, every
/// other `<input>` by its `value` (empty when it has none). Buttons, files
/// and resets are never posted; `<button>` elements are not read at all, so
/// the edit form's `preview` button never turns a save into a preview.
#[must_use]
pub fn scrape_form_fields(block: &str) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();

    let mut rest = block;
    while let Some(start) = rest.find("<input") {
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + end];
        rest = &rest[start + end + 1..];
        let kind = attr(tag, "type").unwrap_or("text");
        if matches!(kind, "submit" | "button" | "image" | "reset" | "file") {
            continue;
        }
        let Some(name) = attr(tag, "name") else {
            continue;
        };
        if matches!(kind, "checkbox" | "radio") && !has_flag(tag, "checked") {
            continue;
        }
        let value = attr(tag, "value").unwrap_or("");
        fields.push((unescape(name), unescape(value)));
    }

    let mut rest = block;
    while let Some(start) = rest.find("<textarea") {
        let Some(tag_end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + tag_end];
        let content_start = start + tag_end + 1;
        let Some(close) = rest[content_start..].find("</textarea>") else {
            break;
        };
        if let Some(name) = attr(tag, "name") {
            fields.push((
                unescape(name),
                unescape(&rest[content_start..content_start + close]),
            ));
        }
        rest = &rest[content_start + close + "</textarea>".len()..];
    }

    let mut rest = block;
    while let Some(start) = rest.find("<select") {
        let Some(tag_end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start..start + tag_end];
        let content_start = start + tag_end + 1;
        let Some(close) = rest[content_start..].find("</select>") else {
            break;
        };
        let content = &rest[content_start..content_start + close];
        if let Some(name) = attr(tag, "name") {
            let mut options = content;
            while let Some(opt_start) = options.find("<option") {
                let Some(opt_end) = options[opt_start..].find('>') else {
                    break;
                };
                let option = &options[opt_start..opt_start + opt_end];
                if has_flag(option, "selected")
                    && let Some(value) = attr(option, "value")
                {
                    fields.push((unescape(name), unescape(value)));
                }
                options = &options[opt_start + opt_end + 1..];
            }
        }
        rest = &rest[content_start + close + "</select>".len()..];
    }

    fields
}

/// Whether `tag` carries the boolean attribute `flag` (`checked`,
/// `selected`), written bare or with a value.
fn has_flag(tag: &str, flag: &str) -> bool {
    tag.split(|c: char| c.is_ascii_whitespace())
        .any(|word| word == flag || word.starts_with(&format!("{flag}=")))
}

/// The first value posted for `name` in `fields`.
#[must_use]
pub fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Replace every `name` entry in `fields` with one `value`, or add it.
pub fn set_field(fields: &mut Vec<(String, String)>, name: &str, value: String) {
    fields.retain(|(k, _)| k != name);
    fields.push((name.to_string(), value));
}

/// The first of `links` nobody has claimed yet, now claimed by the caller:
/// how each `editor` virtual user picks an item no other user edits.
#[must_use]
pub fn claim_first_unclaimed(claimed: &mut Vec<String>, links: &[String]) -> Option<String> {
    let link = links.iter().find(|l| !claimed.contains(l))?.clone();
    claimed.push(link.clone());
    Some(link)
}

/// Whether `html` is a page rendered for a signed in visitor: only those
/// carry the site navigation's logout form.
#[must_use]
pub fn is_signed_in_page(html: &str) -> bool {
    html.contains("site_logout_form")
}

/// Whether posting the edit form at `edit_path` with title `title` really
/// saved the item, judged from the response the redirects ended on.
///
/// A save answers `303` to the item's page, which shows the status message
/// "`<type> <title>` has been updated.". Every failure looks otherwise: a
/// rejected or reused form token answers `400` ("Invalid or expired form
/// token"), and a validation error answers `200` with the edit form again,
/// the posted title echoed back in its `value`. So a save counts only when
/// the response is a success, did not stay on the edit form, and carries
/// that status message for this title; a `200` alone, or the title alone,
/// proves nothing.
#[must_use]
pub fn save_succeeded(
    status: u16,
    final_path: &str,
    edit_path: &str,
    body: &str,
    title: &str,
) -> bool {
    (200..300).contains(&status)
        && final_path != edit_path
        && body.contains(&format!("{title} has been updated."))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN_FORM: &str = include_str!("../fixtures/login_form.html");
    const EDIT_FORM: &str = include_str!("../fixtures/edit_form.html");
    const SAVE_LANDING: &str = include_str!("../fixtures/save_landing.html");
    const SAVE_INVALID: &str = include_str!("../fixtures/save_invalid.html");
    const SAVE_BAD_TOKEN: &str = include_str!("../fixtures/save_bad_token.html");

    /// The item every edit fixture belongs to: the newest post of
    /// `trovato generate --seed 1`.
    const EDIT_PATH: &str = "/admin/content/a591c6c4-50e5-480f-1005-e982d8a76703/edit";

    fn form_fields(html: &str, path: &str) -> Vec<(String, String)> {
        let block = form_block(html, path);
        assert!(block.is_some(), "no form posts to {path}");
        scrape_form_fields(block.unwrap_or_default())
    }

    #[test]
    fn reads_build_id_and_token_from_the_real_login_form() {
        let fields = form_fields(LOGIN_FORM, "/user/login");
        assert_eq!(
            field(&fields, "_token"),
            Some("33b450d616d5c3d317160045ada5a06aa009026f1a70db8220d45d100612b81b")
        );
        assert_eq!(
            field(&fields, "_form_build_id"),
            Some("d37d52d2-1024-4883-b458-84cd27e80811")
        );
        assert_eq!(field(&fields, "username"), Some(""));
        assert_eq!(field(&fields, "password"), Some(""));
    }

    #[test]
    fn reads_build_id_token_and_fields_from_the_real_edit_form() {
        let fields = form_fields(EDIT_FORM, EDIT_PATH);
        assert_eq!(
            field(&fields, "_token"),
            Some("fb845da0e88b22a20d602ae3faf59db01d6332b5527445741b93d745ceced6e7")
        );
        assert_eq!(
            field(&fields, "_form_build_id"),
            Some("9ecafa01-6f40-41af-bfca-abe504a9783a")
        );
        assert_eq!(field(&fields, "title"), Some("Fixture replay"));
        // The body comes back decoded, the way a browser posts it.
        assert!(
            field(&fields, "field_body")
                .unwrap_or_default()
                .starts_with("<p>")
        );
        assert_eq!(field(&fields, "field_body_format"), Some("filtered_html"));
        // Checked boxes are posted, unchecked ones are not.
        assert_eq!(field(&fields, "status"), Some("1"));
        assert_eq!(field(&fields, "promote"), None);
        // No button is posted: `op` and, above all, `preview`.
        assert_eq!(field(&fields, "op"), None);
        assert_eq!(field(&fields, "preview"), None);
        // The admin search box on the same page is a different form.
        assert_eq!(field(&fields, "q"), None);
    }

    #[test]
    fn lists_the_edit_link_of_a_real_item_page() {
        // The comment's edit link on the same page is not an item's.
        assert_eq!(edit_links(SAVE_LANDING), vec![EDIT_PATH.to_string()]);
    }

    #[test]
    fn a_real_save_counts() {
        assert!(save_succeeded(
            200,
            "/item/a591c6c4-50e5-480f-1005-e982d8a76703",
            EDIT_PATH,
            SAVE_LANDING,
            "Fixture save one"
        ));
    }

    /// The kernel answers a validation error with `200` and the edit form
    /// again, echoing the posted title back: a check that accepted any `200`
    /// would count it as a save.
    #[test]
    fn a_200_error_page_is_not_a_save() {
        let title = "TP6 load test save 3-123456";
        assert!(
            SAVE_INVALID.contains(title),
            "the fixture echoes the title back"
        );
        assert!(!save_succeeded(
            200,
            EDIT_PATH,
            EDIT_PATH,
            SAVE_INVALID,
            title
        ));
    }

    #[test]
    fn a_rejected_token_is_not_a_save() {
        assert!(SAVE_BAD_TOKEN.contains("Invalid or expired form token"));
        assert!(!save_succeeded(
            400,
            EDIT_PATH,
            EDIT_PATH,
            SAVE_BAD_TOKEN,
            "Fixture rejected save"
        ));
    }

    /// The status message of an earlier save of another title does not
    /// count for this one.
    #[test]
    fn another_titles_message_is_not_this_save() {
        assert!(!save_succeeded(
            200,
            "/item/a591c6c4-50e5-480f-1005-e982d8a76703",
            EDIT_PATH,
            SAVE_LANDING,
            "TP6 load test save 3-123456"
        ));
    }

    #[test]
    fn the_signed_in_check_reads_the_logout_form() {
        assert!(is_signed_in_page(SAVE_LANDING));
        assert!(!is_signed_in_page(LOGIN_FORM));
    }

    #[test]
    fn attr_never_matches_the_tail_of_another_attribute() {
        let tag = r#"<input data-name="no" name="yes""#;
        assert_eq!(attr(tag, "name"), Some("yes"));
        assert_eq!(attr(r#"<input data-name="no""#, "name"), None);
    }

    #[test]
    fn unescapes_what_tera_escapes() {
        assert_eq!(
            unescape("&lt;p&gt;a &amp;amp; b&#x2F;c &quot;d&quot; &#x27;e&#x27;&lt;&#x2F;p&gt;"),
            "<p>a &amp; b/c \"d\" 'e'</p>"
        );
    }

    #[test]
    fn every_user_claims_a_different_item() {
        let links: Vec<String> = ["/a", "/b", "/c"].map(String::from).to_vec();
        let mut claimed = Vec::new();
        assert_eq!(
            claim_first_unclaimed(&mut claimed, &links).as_deref(),
            Some("/a")
        );
        // The list reordered between two users' starts (a save moved /b up):
        // the second user still gets an item nobody holds.
        let reordered: Vec<String> = ["/a", "/c", "/b"].map(String::from).to_vec();
        assert_eq!(
            claim_first_unclaimed(&mut claimed, &reordered).as_deref(),
            Some("/c")
        );
        assert_eq!(
            claim_first_unclaimed(&mut claimed, &links).as_deref(),
            Some("/b")
        );
        assert_eq!(claim_first_unclaimed(&mut claimed, &links), None);
    }
}
