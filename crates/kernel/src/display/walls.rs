//! The second wall around display templates: what a spread's, or a
//! plugin's layout's, template wrote is cleaned before it reaches the page
//! (`docs/design/display.md`, sections 4 and 8).
//!
//! The template lint ([`super::lint`]) is the first wall: it refuses a
//! template that prints anything unescaped but the plan's drawn markup.
//! This is the second: the template's output passes [`Policy::Spread`], so
//! whatever the template's own markup holds (a `<script>` built from two
//! halves, an `onclick` a setting completed, a `style`) is removed. The
//! rows, cells, fields and groups the template places are the kernel's own
//! drawing (lens templates, looks, text through its format) and are not
//! cleaned again, which would rewrite their markup: each is put in the
//! context as a slot, a marker [`Policy::Spread`] keeps only as text, and
//! put back in place of its marker after cleaning. A marker printed inside
//! an attribute loses the attribute, so drawn markup can only ever land
//! where text could.

use crate::content::{FilterPipeline, Policy, SPREAD_SLOT_MARK};

/// The kernel drawn markup a template places, by slot.
#[derive(Debug)]
pub struct Slots {
    /// This drawing's own token, so no value can name another's slot.
    nonce: String,
    /// The markup of each slot, by number.
    html: Vec<String>,
}

impl Default for Slots {
    fn default() -> Self {
        Self::new()
    }
}

impl Slots {
    /// No slots yet, with a fresh token.
    pub fn new() -> Self {
        Self {
            nonce: uuid::Uuid::new_v4().simple().to_string(),
            html: Vec::new(),
        }
    }

    /// Keep `html` and return the marker that stands for it.
    pub fn slot(&mut self, html: String) -> String {
        let marker = format!(
            "{SPREAD_SLOT_MARK}{}-{}{SPREAD_SLOT_MARK}",
            self.nonce,
            self.html.len()
        );
        self.html.push(html);
        marker
    }

    /// `rendered` cleaned with [`Policy::Spread`], each marker left in its
    /// text replaced by the markup it stands for, in one pass.
    pub fn clean(&self, rendered: &str) -> String {
        let cleaned = FilterPipeline::sanitize(Policy::Spread, rendered);
        if self.html.is_empty() {
            return cleaned;
        }
        let open = format!("{SPREAD_SLOT_MARK}{}-", self.nonce);
        let mut out =
            String::with_capacity(cleaned.len() + self.html.iter().map(String::len).sum::<usize>());
        let mut rest = cleaned.as_str();
        while let Some(start) = rest.find(&open) {
            out.push_str(&rest[..start]);
            let after = &rest[start + open.len()..];
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            let closes = after[digits..].starts_with(SPREAD_SLOT_MARK);
            match after[..digits].parse::<usize>().ok().filter(|_| closes) {
                Some(n) if n < self.html.len() => {
                    out.push_str(&self.html[n]);
                    rest = &after[digits + SPREAD_SLOT_MARK.len_utf8()..];
                }
                // Not one of ours after all: drop the opening and go on.
                _ => rest = after,
            }
        }
        out.push_str(rest);
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn drawn_markup_comes_back_where_text_could_be() {
        let mut slots = Slots::new();
        let row = slots.slot("<article class=\"lens\"><a href=\"/x\">X</a></article>".into());
        let page = format!("<ul class=\"ribbon\"><li>{row}</li></ul>");
        assert_eq!(
            slots.clean(&page),
            "<ul class=\"ribbon\"><li><article class=\"lens\"><a href=\"/x\">X</a></article></li></ul>"
        );
    }

    #[test]
    fn a_slot_printed_in_an_attribute_loses_the_attribute() {
        let mut slots = Slots::new();
        let row = slots.slot("\"><script>alert(1)</script>".into());
        let page = format!("<li title=\"{row}\" class=\"x\">ok</li>");
        let cleaned = slots.clean(&page);
        assert!(!cleaned.contains("script"), "{cleaned}");
        assert!(!cleaned.contains("title"), "{cleaned}");
        assert!(cleaned.contains("class=\"x\""), "{cleaned}");
    }

    #[test]
    fn a_slot_printed_as_an_attribute_name_loses_the_attribute() {
        let mut slots = Slots::new();
        let row = slots.slot("<div class=\"lens\">x</div>".into());
        let page = format!("<li data-{row} class=\"x\">ok</li>");
        let cleaned = slots.clean(&page);
        assert_eq!(cleaned, "<li class=\"x\">ok</li>");
    }

    #[test]
    fn the_templates_own_markup_is_cleaned() {
        let slots = Slots::new();
        for (bad, gone) in [
            ("<li onclick=\"go()\">a</li>", "onclick"),
            ("<li style=\"color:red\">a</li>", "style"),
            (
                "<scr<b></b>ipt>x</script><script>alert(1)</script>",
                "<script",
            ),
            ("<a href=\"javascript:go()\">a</a>", "javascript"),
            (
                "<iframe src=\"https://elsewhere.example/\"></iframe>",
                "iframe",
            ),
            (
                "<img src=\"https://elsewhere.example/p.gif\" onerror=\"go()\">",
                "onerror",
            ),
        ] {
            let cleaned = slots.clean(bad);
            assert!(!cleaned.contains(gone), "{bad} -> {cleaned}");
        }
    }

    #[test]
    fn what_the_core_spreads_need_is_kept() {
        let slots = Slots::new();
        let page = "<section class=\"spread\" aria-label=\"Slides\" aria-roledescription=\"carousel\" data-behaviour=\"carousel\" data-per-view-max=\"3\"><div id=\"rows-1\" tabindex=\"0\" role=\"group\" aria-controls=\"rows-1\"><a href=\"#rows-1\">x</a><img src=\"/f/a.jpg\" srcset=\"/f/a.jpg 1x\" sizes=\"100vw\" loading=\"lazy\" fetchpriority=\"high\" alt=\"\"><div inert=\"\" hidden=\"\"></div></div></section>";
        assert_eq!(slots.clean(page), page);
    }

    #[test]
    fn a_value_cannot_name_a_slot_it_does_not_know() {
        let mut slots = Slots::new();
        let _ = slots.slot("<b>row</b>".into());
        let forged = format!("<p>{SPREAD_SLOT_MARK}abc-0{SPREAD_SLOT_MARK}</p>");
        assert!(!slots.clean(&forged).contains("<b>"));
    }
}
