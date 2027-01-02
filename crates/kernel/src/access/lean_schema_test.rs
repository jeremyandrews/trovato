//! The drift guard between the access facts and their Lean model (B400a).
//!
//! `verification/schema.txt` is what the Lean oracle prints with
//! `trovato_spec --schema`: every structure's fields and every enum's
//! variants, read from the Lean definitions. This test builds the same list
//! from serde and compares the two, so a field added to [`AccessFacts`] (or
//! anything it holds), or a variant added to [`AccessDecision`]'s step, fails
//! here until the Lean model changes too and the file is regenerated. The
//! differential test (`tests/access_lean_differential_test.rs`) checks that
//! the file is what the oracle prints.
//!
//! Each enum's variants are listed once, in a `variants!` call that also
//! makes an exhaustive match: a new variant is a compile error in this test
//! until it is listed, and once listed it is in the schema.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::decide::*;
use crate::group::RoleScope;

/// The schema file, relative to this crate.
const SCHEMA: &str = include_str!("../../../../verification/schema.txt");

/// One line: a head such as `struct AccessFacts` and its names, as a set
/// (serde_json without `preserve_order` sorts object keys).
type Schema = BTreeMap<String, BTreeSet<String>>;

fn parse(text: &str) -> Schema {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let (head, names) = line.split_once(':').expect("a `head: names` line");
            (
                head.to_string(),
                names.split_whitespace().map(str::to_string).collect(),
            )
        })
        .collect()
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .expect("a JSON object")
        .keys()
        .cloned()
        .collect()
}

fn json<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).expect("serializes")
}

/// A unit variant's serde name.
fn name<T: Serialize>(v: &T) -> String {
    json(v).as_str().expect("a unit variant").to_string()
}

/// The fields of one variant of a `#[serde(tag = "kind")]` enum, keyed by
/// its `kind`.
fn tagged<T: Serialize>(v: &T) -> (String, BTreeSet<String>) {
    let mut fields = keys(&json(v));
    fields.remove("kind");
    let kind = json(v)["kind"].as_str().expect("a kind").to_string();
    (kind, fields)
}

/// Every variant of an enum, as a `Vec`. The same list makes an exhaustive
/// match, so a variant added to the enum fails to compile here until it is
/// listed, and listing it puts it in the schema.
macro_rules! variants {
    ($t:ident: $($v:ident),* $(,)?) => {{
        #[allow(dead_code)] // Never called: it exists for the exhaustiveness check.
        fn exhaustive(x: $t) {
            match x {
                $($t::$v)|* => {}
            }
        }
        vec![$($t::$v),*]
    }};
}

/// The fields of each variant of a tagged enum, by `kind`. The same list
/// makes an exhaustive match.
macro_rules! tagged_variants {
    ($t:ident: $($v:ident $pat:tt => $sample:expr),* $(,)?) => {{
        #[allow(dead_code)] // Never called: it exists for the exhaustiveness check.
        fn exhaustive(x: &$t) {
            match x {
                $($t::$v $pat)|* => {}
            }
        }
        vec![$(tagged(&$sample)),*]
    }};
}

/// The schema as serde writes the Rust types.
fn rust_schema() -> Schema {
    let role = GroupRoleFacts {
        name: "r".to_string(),
        scope: RoleScope::Outsider,
        site_roles: vec![],
        admin: false,
        permissions: vec![],
    };
    let group_type = GroupTypeFacts {
        machine_name: "team".to_string(),
        private: true,
        governs: vec![],
        roles: vec![role.clone()],
    };
    let standing = Standing::default();
    let group = GroupStanding {
        group_type: group_type.clone(),
        standing: standing.clone(),
    };
    let read = GroupAccessFacts::Read {
        own_type: Some(group_type.clone()),
        own_standing: standing.clone(),
        listed_as_content: true,
        groups: vec![group.clone()],
    };
    let facts = AccessFacts {
        operation: "view".to_string(),
        viewer: ViewerFacts {
            id: Uuid::nil(),
            authenticated: true,
            admin: false,
            background: false,
            permissions: vec![],
            site_roles: vec![],
        },
        item: ItemFacts {
            id: Uuid::nil(),
            item_type: "page".to_string(),
            author_id: Uuid::nil(),
            published: true,
            kind: 0,
            // All set, so serde writes them: false and None are left out of a fact file.
            used_by_viewable: true,
            host_viewable: true,
            tag_owned: true,
            owner_permission: true,
            menu_permission: Some("administer menus".to_string()),
            target_viewable: true,
            original: Some(OriginalFacts::default()),
            tile_permission: Some("administer site tiles".to_string()),
            account_active: true,
        },
        stage: StageFacts::live(),
        groups: read.clone(),
        plugins: vec![],
    };
    let decision = decide_item_access(&facts);

    let mut s = Schema::new();
    let mut put = |head: String, names: BTreeSet<String>| {
        assert!(s.insert(head.clone(), names).is_none(), "{head} twice");
    };
    let names = |v: Vec<String>| v.into_iter().collect::<BTreeSet<_>>();
    put("struct AccessFacts".into(), keys(&json(&facts)));
    put("struct ViewerFacts".into(), keys(&json(&facts.viewer)));
    put("struct ItemFacts".into(), keys(&json(&facts.item)));
    put(
        "struct OriginalFacts".into(),
        keys(&json(&facts.item.original)),
    );
    put(
        "enum StageVisibilityFact".into(),
        names(
            variants!(StageVisibilityFact: Public, Accessible, Internal)
                .iter()
                .map(name)
                .collect(),
        ),
    );
    for (kind, fields) in tagged_variants!(StageFacts:
        Missing {} => StageFacts::Missing,
        OfAnotherSite {} => StageFacts::OfAnotherSite,
        Found { .. } => StageFacts::live(),
    ) {
        put(format!("tagged StageFacts.{kind}"), fields);
    }
    put("struct GroupRoleFacts".into(), keys(&json(&role)));
    put(
        "enum RoleScope".into(),
        names(
            variants!(RoleScope: Outsider, Insider, Individual)
                .iter()
                .map(name)
                .collect(),
        ),
    );
    put("struct GroupTypeFacts".into(), keys(&json(&group_type)));
    put(
        "enum Membership".into(),
        names(
            variants!(Membership: NotMember, Pending, Invited, Active)
                .iter()
                .map(name)
                .collect(),
        ),
    );
    put("struct Standing".into(), keys(&json(&standing)));
    put("struct GroupStanding".into(), keys(&json(&group)));
    for (kind, fields) in tagged_variants!(GroupAccessFacts:
        Unreadable {} => GroupAccessFacts::Unreadable,
        Read { .. } => read,
    ) {
        put(format!("tagged GroupAccessFacts.{kind}"), fields);
    }
    put(
        "enum PluginVerdict".into(),
        names(
            variants!(PluginVerdict: Grant, GrantUnpublished, Deny, Neutral)
                .iter()
                .map(name)
                .collect(),
        ),
    );
    put(
        "enum AccessStep".into(),
        names(
            variants!(AccessStep:
                Bypass, KindDeny, StageMissing, InternalStageAnonymous, GroupUnreadable,
                GroupAllow, GroupDeny, PublishedFastPath, PluginDeny, PluginGrant, RoleAny,
                RoleOwn, RoleOwnUnpublished, NoGrant, MediaAdminister, MediaAny, MediaOwn,
                MediaUsedBy, MediaCreate, MediaDeny, CommentPublished, CommentOwn,
                CommentAdminister, CommentAny, CommentCreate, CommentPluginGrant,
                CommentPluginDeny, CommentDeny, TagSiteWide, TagAdminister, TagTermPermission,
                TagOwnerPermission, TagOwnerGrant, TagOwnerDeny, TagDeny, LinkAdminister, LinkFollow, LinkDeny,
                TileAdminister, TileDeny, TranslationPublished, TranslationEdit, TranslationTranslate, TranslationDelete,
                TranslationDeny, ProfileOwn, ProfileAdminister, ProfileView, ProfileDeny,
            )
            .iter()
            .map(name)
            .collect(),
        ),
    );
    put("struct AccessDecision".into(), keys(&json(&decision)));
    s
}

#[test]
fn the_lean_model_has_every_field_and_variant_serde_has() {
    let lean = parse(SCHEMA);
    let rust = rust_schema();
    let mut diff = Vec::new();
    for head in lean.keys().chain(rust.keys()).collect::<BTreeSet<_>>() {
        let (l, r) = (lean.get(head), rust.get(head));
        if l != r {
            diff.push(format!("{head}:\n  Lean: {l:?}\n  serde: {r:?}"));
        }
    }
    assert!(
        diff.is_empty(),
        "the access facts and the Lean model (verification/schema.txt) differ; change \
         verification/Trovato/Access.lean to match, then regenerate the file with \
         `cd verification && lake exe trovato_spec --schema > schema.txt`:\n{}",
        diff.join("\n")
    );
}
