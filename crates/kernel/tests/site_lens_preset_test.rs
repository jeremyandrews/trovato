#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin's lens preset is judged by the type the plugin ships, not by the main
//! site's own copy of it: what the main site changed decides nothing for the
//! other sites (hosted tenancy part S5, `docs/design/hosted-tenancy.md`).
//!
//! Alone in its binary: the presets are the process's, and each start of a
//! server loads them. Requires Postgres and Redis.

mod common;
#[path = "common/install.rs"]
mod install;

use install::Install;
use serde_json::json;
use trovato_kernel::display::plugin_defs;

const TYPE: &str = "s5_recipe";

#[tokio::test(flavor = "multi_thread")]
async fn the_main_sites_copy_decides_no_preset() {
    let install =
        Install::on(common::migrated_db::migrated_scratch_file_copy("bg57s5_preset").await);
    trovato_kernel::models::SiteConfig::mark_installed(install.db.pool())
        .await
        .unwrap();
    install.cookbook(&json!([{
        "machine_name": TYPE, "label": "Recipe", "description": "Something to cook",
        "fields": [{
            "field_name": "steps", "field_type": { "Text": { "max_length": null } },
            "label": "Steps", "required": false, "cardinality": 1, "settings": {},
        }],
    }]));
    let lenses = install.plugin_dir("cookbook").join("lenses");
    std::fs::create_dir_all(&lenses).unwrap();
    std::fs::write(
        lenses.join(format!("{TYPE}.card.toml")),
        "[[fields]]\nfield = \"steps\"\nlook = \"text_trimmed\"\nlabel = \"hidden\"\n",
    )
    .unwrap();
    let state = install.start().await;
    assert!(plugin_defs::preset(TYPE, "card").is_some(), "no preset");
    // The main site's own copy has a field of another kind, which the look
    // does not draw; the others still have the plugin's.
    trovato_kernel::models::ItemType::import_replace(
        install.db.pool(),
        trovato_kernel::models::CreateItemType {
            type_name: TYPE.to_string(),
            label: "Our recipe".to_string(),
            description: None,
            has_title: Some(true),
            title_label: None,
            plugin: "core".to_string(),
            settings: Some(json!({ "fields": [{
                "field_name": "steps", "field_type": "Integer", "label": "Steps",
                "required": false, "cardinality": 1, "settings": {},
            }] })),
            kind: "content".to_string(),
        },
    )
    .await
    .expect("the main site changes the type");
    drop(state);
    let state = install.start().await;
    let main = state.content_types().get(TYPE).expect("the type");
    assert!(
        matches!(
            main.fields[0].field_type,
            trovato_sdk::types::FieldType::Integer
        ),
        "the main site's copy is as shipped, so this shows nothing"
    );
    assert!(
        plugin_defs::preset(TYPE, "card").is_some(),
        "the main site's change took the plugin's preset from every site"
    );
}
