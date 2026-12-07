//! B478c test fixture: a view tap that answers with markup no page may print.
//!
//! A plugin's `tap_item_view` string used to reach the item page as it came.
//! This fixture answers, for items of type [`VIEW_TYPE`] only, with a
//! `<script>`, an `onclick`, a `javascript:` link and a JSON-LD block whose
//! text tries to close its element, beside markup a page may keep, so a test
//! can show what the kernel prints of it. Every other item gets an empty
//! answer, so loading it changes no other page.

use trovato_sdk::prelude::*;

/// The item type whose items this plugin answers for.
pub const VIEW_TYPE: &str = "test_view_output";

/// The fixture's answer: unsafe markup, kept markup and structured data.
pub const OUTPUT: &str = concat!(
    r#"<div class="view-probe" data-probe="kept" onclick="steal()">Probe <a href="javascript:steal()">bad</a> <a href="/about" rel="next evil">good</a></div>"#,
    r#"<script>steal()</script>"#,
    r#"<script type="application/ld+json">{"@type":"Thing","name":"a <b> & c"}</script>"#,
);

#[plugin_tap]
pub fn tap_item_view(item: Item) -> String {
    if item.item_type == VIEW_TYPE {
        OUTPUT.to_string()
    } else {
        String::new()
    }
}
